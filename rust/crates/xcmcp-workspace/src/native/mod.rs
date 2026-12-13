mod assets;
mod library;
mod process;
mod project;
mod xml;

use project::Project;

use crate::encoding::{self, LegacyCodec, TextDocument};
use crate::io::{FileSystem, LocalFileSystem, DEFAULT_FILE_LIMIT};
use crate::registry::{WorkspaceHost, WorkspaceRequest};
use ring::digest::{digest, SHA256};
use serde_json::{json, Map, Value};
use std::fs;
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};
use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError};
use xcmcp_host_win::HostContext;

const MAX_FILE_BYTES: u64 = DEFAULT_FILE_LIMIT;
const MAX_XML_BYTES: u64 = 4 * 1024 * 1024;
const MAX_INVENTORY: usize = 100_000;

static NEXT_ID: AtomicU64 = AtomicU64::new(0);

/// Concrete Rust implementation for all 62 native workspace operations.
///
/// Shutdown is idempotent. It cancels and joins this adapter's own process,
/// reaper and private-IDE resources; it never targets the user IDE process.
pub struct NativeWorkspaceHost {
    host: Arc<dyn HostContext>,
    closing: AtomicBool,
    owned: Arc<Mutex<process::OwnedState>>,
    reaper: Mutex<Option<std::thread::JoinHandle<()>>>,
    reaper_stop: Arc<(Mutex<bool>, Condvar)>,
    active_processes: AtomicU64,
    active_lock: Mutex<()>,
    active_changed: Condvar,
}

impl NativeWorkspaceHost {
    pub fn new(host: Arc<dyn HostContext>) -> Self {
        Self {
            host,
            closing: AtomicBool::new(false),
            owned: Arc::new(Mutex::new(process::OwnedState::default())),
            reaper: Mutex::new(None),
            reaper_stop: Arc::new((Mutex::new(false), Condvar::new())),
            active_processes: AtomicU64::new(0),
            active_lock: Mutex::new(()),
            active_changed: Condvar::new(),
        }
    }

    /// Stop all process jobs, private IDEs and helper threads owned by this adapter.
    pub fn shutdown(&self) -> Result<(), ToolError> {
        self.closing.store(true, Ordering::Release);
        self.wake_reaper()?;
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        let _ = owned.shutdown();
        drop(owned);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
        let mut guard = self
            .active_lock
            .lock()
            .map_err(|_| operation("Workspace shutdown state is unavailable"))?;
        while self.active_processes.load(Ordering::Acquire) != 0 {
            let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
                return Err(host_unavailable(
                    "Owned workspace processes did not shut down within 10 seconds",
                ));
            };
            let (next, timeout) = self
                .active_changed
                .wait_timeout(guard, remaining)
                .map_err(|_| operation("Workspace shutdown state is unavailable"))?;
            guard = next;
            if timeout.timed_out() && self.active_processes.load(Ordering::Acquire) != 0 {
                return Err(host_unavailable(
                    "Owned workspace processes did not shut down within 10 seconds",
                ));
            }
        }
        self.stop_reaper()?;
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        let private_shutdown_result = owned.finish_shutdown();
        drop(owned);
        private_shutdown_result
    }

    fn ensure_open(&self) -> Result<(), ToolError> {
        if self.closing.load(Ordering::Acquire) {
            return Err(host_unavailable("Workspace host is shutting down"));
        }
        Ok(())
    }

    pub(in crate::native) fn register_process(
        &self,
        tree: Arc<xcmcp_host_win::workspace_native::ProcessTree>,
    ) -> Result<u64, ToolError> {
        self.ensure_open()?;
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        if self.closing.load(Ordering::Acquire) {
            return Err(host_unavailable("Workspace host is shutting down"));
        }
        owned.register(id, tree);
        Ok(id)
    }

    pub(in crate::native) fn register_private(
        &self,
        key: String,
        ide: Arc<Mutex<process::PrivateIde>>,
    ) -> Result<(), ToolError> {
        self.ensure_open()?;
        self.ensure_reaper()?;
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        if self.closing.load(Ordering::Acquire) {
            return Err(host_unavailable("Workspace host is shutting down"));
        }
        owned.insert_private(key, ide)
    }

    pub(in crate::native) fn private_instances(
        &self,
    ) -> Result<Vec<process::PrivateInstance>, ToolError> {
        let owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        Ok(owned.private_instances())
    }

    pub(in crate::native) fn private_instance(
        &self,
        key: &str,
    ) -> Result<Option<Arc<Mutex<process::PrivateIde>>>, ToolError> {
        let owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        Ok(owned.private_instance(key))
    }

    pub(in crate::native) fn remove_private(
        &self,
        key: &str,
    ) -> Result<Option<Arc<Mutex<process::PrivateIde>>>, ToolError> {
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        Ok(owned.remove_private(key))
    }

    fn ensure_reaper(&self) -> Result<(), ToolError> {
        let mut reaper = self
            .reaper
            .lock()
            .map_err(|_| operation("Workspace idle reaper state is unavailable"))?;
        if reaper.is_none() {
            *reaper = Some(process::start_idle_reaper(
                Arc::downgrade(&self.owned),
                Arc::clone(&self.reaper_stop),
            )?);
        }
        Ok(())
    }

    fn stop_reaper(&self) -> Result<(), ToolError> {
        self.wake_reaper()?;
        let mut reaper = self
            .reaper
            .lock()
            .map_err(|_| operation("Workspace idle reaper state is unavailable"))?;
        if let Some(reaper) = reaper.take() {
            reaper
                .join()
                .map_err(|_| operation("Workspace idle reaper did not finish"))?;
        }
        Ok(())
    }

    fn wake_reaper(&self) -> Result<(), ToolError> {
        let mut stopped = self
            .reaper_stop
            .0
            .lock()
            .map_err(|_| operation("Workspace idle reaper state is unavailable"))?;
        *stopped = true;
        self.reaper_stop.1.notify_all();
        Ok(())
    }

    pub(in crate::native) fn unregister_process(&self, id: u64) {
        if let Ok(mut owned) = self.owned.lock() {
            owned.unregister(id);
        }
    }

    pub(in crate::native) fn register_output_readers(
        &self,
        id: u64,
        stdout: std::thread::JoinHandle<Result<process::CapturedOutput, ToolError>>,
        stderr: std::thread::JoinHandle<Result<process::CapturedOutput, ToolError>>,
    ) {
        let mut owned = self
            .owned
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        owned.register_output_readers(id, stdout, stderr);
    }

    pub(in crate::native) fn finish_output_process(
        &self,
        id: u64,
    ) -> Result<(process::CapturedOutput, process::CapturedOutput), ToolError> {
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        owned.finish_output_process(id)
    }

    pub(in crate::native) fn register_http_cancellation(
        &self,
        id: u64,
        cancellation: xcmcp_host_win::workspace_native::PrivateHttpCancellation,
    ) -> Result<(), ToolError> {
        let mut owned = self
            .owned
            .lock()
            .map_err(|_| operation("Workspace process state is unavailable"))?;
        owned.register_http_cancellation(id, cancellation)
    }

    pub(in crate::native) fn unregister_http_cancellation(&self, id: u64) {
        if let Ok(mut owned) = self.owned.lock() {
            owned.unregister_http_cancellation(id);
        }
    }

    pub(super) fn active_process(&self) -> Result<ActiveProcess<'_>, ToolError> {
        self.ensure_open()?;
        self.active_processes.fetch_add(1, Ordering::AcqRel);
        if self.closing.load(Ordering::Acquire) {
            self.finish_active_process();
            return Err(host_unavailable("Workspace host is shutting down"));
        }
        Ok(ActiveProcess { owner: self })
    }

    fn finish_active_process(&self) {
        if self.active_processes.fetch_sub(1, Ordering::AcqRel) == 1 {
            self.active_changed.notify_all();
        }
    }
}

pub(super) struct ActiveProcess<'a> {
    owner: &'a NativeWorkspaceHost,
}

impl Drop for ActiveProcess<'_> {
    fn drop(&mut self) {
        self.owner.finish_active_process();
    }
}

impl WorkspaceHost for NativeWorkspaceHost {
    fn current_project(&self, context: &ToolContext<'_>) -> Result<Option<String>, ToolError> {
        self.ensure_open()?;
        context.check()?;
        let project = self.host.project(context)?;
        context.check()?;
        if project.file.is_empty() {
            Ok(None)
        } else {
            Ok(Some(project.file))
        }
    }

    fn validate_project(
        &self,
        project_file: &str,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.ensure_open()?;
        context.check()?;
        let project = canonical_path(Path::new(project_file))?;
        let _ = Project::load(&project, context)?;
        context.check()?;
        Ok(())
    }

    fn execute(
        &self,
        request: WorkspaceRequest<'_>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        self.ensure_open()?;
        context.check()?;
        let arguments = request
            .arguments
            .as_object()
            .ok_or_else(|| invalid("Tool arguments must be a JSON object"))?;
        let ide = resolve_ide(arguments, request.workspace_ide)?;
        let project = request
            .project
            .map(|value| canonical_path(Path::new(value)))
            .transpose()?;
        if let Some(project) = &project {
            let _ = Project::load(project, context)?;
        }
        let call = Call {
            arguments,
            ide: &ide,
            project: project.as_deref(),
            dry_run: request.dry_run,
            context,
            owner: self,
        };
        let result = dispatch(request.tool, call)?;
        context.check()?;
        Ok(result)
    }
}

#[derive(Clone, Copy)]
struct Call<'a> {
    arguments: &'a Map<String, Value>,
    ide: &'a Path,
    project: Option<&'a Path>,
    dry_run: bool,
    context: &'a ToolContext<'a>,
    owner: &'a NativeWorkspaceHost,
}

impl Call<'_> {
    fn require_project(&self) -> Result<&Path, ToolError> {
        self.project.ok_or_else(|| {
            ToolError::new(
                ErrorKind::MissingSelection,
                "No project selected for this workspace_session",
                RetrySafety::NotRetryable,
            )
        })
    }

    fn resolve(&self, raw: &str, allow_outside: bool) -> Result<PathBuf, ToolError> {
        let path = path_from_text(raw)?;
        let base = self.project.and_then(Path::parent).unwrap_or(self.ide);
        let candidate = if path.is_absolute() {
            path
        } else {
            base.join(path)
        };
        let candidate = canonical_path(&candidate)?;
        if !allow_outside
            && !is_within(&candidate, self.ide)
            && !self
                .project
                .and_then(Path::parent)
                .is_some_and(|root| is_within(&candidate, root))
        {
            return Err(invalid(
                "Path is outside the project and IDE; allow_outside_project is required",
            ));
        }
        Ok(candidate)
    }

    fn check(&self) -> Result<(), ToolError> {
        self.context.check()?;
        self.owner.ensure_open()
    }
}

fn dispatch(tool: &str, call: Call<'_>) -> Result<Value, ToolError> {
    call.check()?;
    match tool {
        "xcide_status" => Ok(json!({
            "backend": "native Rust",
            "application": "xcide",
            "ide_root": path_text(call.ide),
            "workspace_tools": 62,
        })),
        name if name.starts_with("xcide_project_") || name.starts_with("xcide_editor_") => {
            project::handle(name, call)
        }
        name if name.starts_with("xcide_module_")
            || name.starts_with("xcide_reference_")
            || name.starts_with("xcide_theme_")
            || name.starts_with("xcide_example_")
            || name.starts_with("xcide_ui_template_") =>
        {
            library::handle(name, call)
        }
        name if name.starts_with("xcide_interface_")
            || name.starts_with("xcide_resource_")
            || name.starts_with("xcide_archive_") =>
        {
            assets::handle(name, call)
        }
        "xcide_build"
        | "xcide_runtime_run"
        | "xcide_runtime_test"
        | "xcide_preview_recipes"
        | "xcide_preview_capture"
        | "xcide_preview_latest"
        | "xcide_ide_tools"
        | "xcide_ide_start"
        | "xcide_ide_list"
        | "xcide_ide_call"
        | "xcide_ide_stop" => process::handle(tool, call),
        _ => Err(invalid(format!("Unknown workspace tool: {tool}"))),
    }
}

fn resolve_ide(
    arguments: &Map<String, Value>,
    explicit: Option<&str>,
) -> Result<PathBuf, ToolError> {
    let root = if let Some(root) = explicit {
        canonical_path(Path::new(root))?
    } else if let Some(root) = arguments.get("workspace_ide").and_then(Value::as_str) {
        canonical_path(Path::new(root))?
    } else {
        xcmcp_host_win::host_paths()?.ide_root
    };
    if !root.join("炫彩IDE.exe").is_file() {
        return Err(operation("IDE installation does not contain 炫彩IDE.exe"));
    }
    Ok(root)
}

pub(super) fn str_arg<'a>(
    arguments: &'a Map<String, Value>,
    name: &str,
) -> Result<&'a str, ToolError> {
    match arguments.get(name) {
        Some(Value::String(value)) => Ok(value),
        Some(_) => Err(invalid(format!("Invalid argument type: {name}"))),
        None => Ok(""),
    }
}

pub(super) fn bool_arg(arguments: &Map<String, Value>, name: &str) -> bool {
    arguments
        .get(name)
        .and_then(Value::as_bool)
        .unwrap_or(false)
}

pub(super) fn number_arg(arguments: &Map<String, Value>, name: &str, default: i64) -> i64 {
    arguments
        .get(name)
        .and_then(Value::as_i64)
        .unwrap_or(default)
}

pub(super) fn path_from_text(value: &str) -> Result<PathBuf, ToolError> {
    if value.is_empty() || value.contains('\0') {
        return Err(invalid("Path is empty or contains NUL"));
    }
    Ok(PathBuf::from(value))
}

pub(super) fn canonical_path(path: &Path) -> Result<PathBuf, ToolError> {
    if path.as_os_str().is_empty() {
        return Err(invalid("Path is empty"));
    }
    let absolute = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map_err(|_| operation("Current directory is unavailable"))?
            .join(path)
    };
    let mut resolved = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                resolved.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(parent) = resolved.parent() {
                    resolved = parent.to_path_buf();
                } else if !resolved.is_absolute() {
                    resolved.push(component.as_os_str());
                }
            }
            Component::Normal(_) => {
                resolved.push(component.as_os_str());
                if resolved.exists() {
                    resolved = fs::canonicalize(&resolved)
                        .map_err(|_| operation("Path cannot be resolved"))?;
                }
            }
        }
    }
    Ok(normalize_windows_path(resolved))
}

fn normalize_windows_path(path: PathBuf) -> PathBuf {
    if !cfg!(windows) {
        return path;
    }
    let text = path.to_string_lossy();
    if let Some(unc) = text.strip_prefix("\\\\?\\UNC\\") {
        PathBuf::from(format!("\\\\{unc}"))
    } else if let Some(local) = text.strip_prefix("\\\\?\\") {
        PathBuf::from(local)
    } else {
        path
    }
}

pub(super) fn is_within(path: &Path, root: &Path) -> bool {
    let path = path_text(path);
    let root = path_text(root);
    if cfg!(windows) {
        let path = path.replace('/', "\\").to_lowercase();
        let mut root = root.replace('/', "\\").to_lowercase();
        if !root.ends_with('\\') {
            root.push('\\');
        }
        path == root.trim_end_matches('\\') || path.starts_with(&root)
    } else {
        Path::new(&path).starts_with(Path::new(&root))
    }
}

pub(super) fn same_path(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        path_text(left)
            .replace('/', "\\")
            .eq_ignore_ascii_case(&path_text(right).replace('/', "\\"))
    } else {
        left == right
    }
}

pub(super) fn path_text(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

pub(super) fn generic_path(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub(super) fn lower(value: &str) -> String {
    value.to_lowercase()
}

pub(super) fn sha256(bytes: &[u8]) -> String {
    digest(&SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

pub(super) fn unique() -> String {
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| duration.as_nanos());
    format!(
        "{}-{}-{nanos}",
        std::process::id(),
        NEXT_ID.fetch_add(1, Ordering::Relaxed)
    )
}

pub(super) fn read_bytes(path: &Path, limit: u64) -> Result<Vec<u8>, ToolError> {
    let root = path
        .parent()
        .ok_or_else(|| operation("File path has no parent directory"))?;
    let relative = path
        .file_name()
        .ok_or_else(|| operation("File path has no name"))?
        .to_string_lossy();
    LocalFileSystem::default().read(root, &relative, limit)
}

pub(super) fn read_text(bytes: &[u8]) -> Result<TextDocument, ToolError> {
    encoding::decode(bytes, Some(&WindowsLegacyCodec))
}

pub(super) fn write_text(document: &TextDocument) -> Result<Vec<u8>, ToolError> {
    encoding::encode(document, Some(&WindowsLegacyCodec))
}

struct WindowsLegacyCodec;
impl LegacyCodec for WindowsLegacyCodec {
    fn decode_gb18030(&self, input: &[u8]) -> Result<String, ToolError> {
        xcmcp_host_win::workspace_native::decode_gb18030(input)
    }

    fn encode_gb18030(&self, input: &str) -> Result<Vec<u8>, ToolError> {
        xcmcp_host_win::workspace_native::encode_gb18030(input)
    }
}

pub(super) fn write_atomic(path: &Path, bytes: &[u8], replace: bool) -> Result<(), ToolError> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(operation("File exceeds size limit"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| operation("Target has no parent directory"))?;
    fs::create_dir_all(parent).map_err(|_| operation("Target directory cannot be created"))?;
    let name = path
        .file_name()
        .ok_or_else(|| operation("Target has no filename"))?
        .to_string_lossy();
    LocalFileSystem::default().write_atomic(parent, &name, bytes, replace)
}

pub(super) fn write_atomic_without_parent_creation(
    path: &Path,
    bytes: &[u8],
    replace: bool,
) -> Result<(), ToolError> {
    if bytes.len() as u64 > MAX_FILE_BYTES {
        return Err(operation("File exceeds size limit"));
    }
    let parent = path
        .parent()
        .ok_or_else(|| operation("Target has no parent directory"))?;
    let name = path
        .file_name()
        .ok_or_else(|| operation("Target has no filename"))?
        .to_string_lossy();
    LocalFileSystem::default().write_atomic_without_parent_creation(parent, &name, bytes, replace)
}

pub(super) fn copy_tree(
    source: &Path,
    destination: &Path,
    context: &ToolContext<'_>,
) -> Result<(), ToolError> {
    let source = canonical_path(source)?;
    let destination = canonical_path(destination)?;
    if is_within(&destination, &source) {
        return Err(invalid("Copy destination is inside source"));
    }
    if destination.exists() {
        return Err(operation("Destination already exists"));
    }
    let paths = files(&source, true, false, context)?;
    fs::create_dir_all(&destination).map_err(|_| operation("Destination cannot be created"))?;
    for path in paths {
        context.check()?;
        let target = destination.join(
            path.strip_prefix(&source)
                .map_err(|_| operation("Copy path escaped source"))?,
        );
        let parent = target
            .parent()
            .ok_or_else(|| operation("Copy destination has no parent"))?;
        fs::create_dir_all(parent).map_err(|_| operation("Copy directory cannot be created"))?;
        fs::copy(&path, &target).map_err(|_| operation("File copy failed"))?;
    }
    Ok(())
}

pub(super) fn cleanup_staging_failure(
    staging: &Path,
    original: ToolError,
    operation: &str,
) -> ToolError {
    match fs::remove_dir_all(staging) {
        Ok(()) => original,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => original,
        Err(error) => ToolError::new(
            original.kind,
            format!(
                "{}; {operation} staging remains at {}: {error}",
                original.message,
                path_text(staging)
            ),
            RetrySafety::OutcomeUnknown,
        ),
    }
}

pub(super) fn files(
    root: &Path,
    recursive: bool,
    include_generated: bool,
    context: &ToolContext<'_>,
) -> Result<Vec<PathBuf>, ToolError> {
    matching_files(root, recursive, include_generated, context, |_, _| true)
}

fn matching_files(
    root: &Path,
    recursive: bool,
    include_generated: bool,
    context: &ToolContext<'_>,
    include: impl Fn(&Path, bool) -> bool,
) -> Result<Vec<PathBuf>, ToolError> {
    const GENERATED: &[&str] = &[
        ".git",
        ".svn",
        "__pycache__",
        ".cli-anything",
        "debug",
        "debug64",
        "release",
        "release64",
        "obj",
        "bin",
    ];
    if !root.is_dir() {
        return Err(operation(format!(
            "Directory does not exist: {}",
            path_text(root)
        )));
    }
    // Keep the caller's root spelling for catalog-relative IDs. A private IDE
    // mounts its catalog roots as junctions into the installation.
    let mut pending = vec![root.to_path_buf()];
    let mut output = Vec::new();
    while let Some(directory) = pending.pop() {
        context.check()?;
        let mut entries = Vec::new();
        for entry in fs::read_dir(&directory).map_err(|_| {
            operation(format!(
                "Directory cannot be read: {}",
                path_text(&directory)
            ))
        })? {
            context.check()?;
            entries.push(entry.map_err(|_| operation("Directory entry cannot be read"))?);
        }
        entries.sort_by_key(|entry| entry.file_name());
        for entry in entries.into_iter().rev() {
            context.check()?;
            let path = entry.path();
            let metadata = entry
                .metadata()
                .map_err(|_| operation("Directory entry cannot be read"))?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
                if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    continue;
                }
            }
            if metadata.file_type().is_symlink() || !include(&path, metadata.is_dir()) {
                continue;
            }
            if metadata.is_dir() {
                if recursive
                    && (include_generated
                        || !GENERATED.iter().any(|name| {
                            entry
                                .file_name()
                                .to_string_lossy()
                                .eq_ignore_ascii_case(name)
                        }))
                {
                    pending.push(path);
                }
            } else if metadata.is_file() {
                output.push(path);
                if output.len() > MAX_INVENTORY {
                    return Err(operation("Directory has too many files"));
                }
            }
        }
    }
    output.sort();
    Ok(output)
}

pub(super) fn page(items: &[Value], args: &Map<String, Value>, key: &str) -> Value {
    let query = args
        .get("query")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_lowercase();
    let filtered = items
        .iter()
        .filter(|item| query.is_empty() || item.to_string().to_lowercase().contains(&query))
        .collect::<Vec<_>>();
    let offset = number_arg(args, "offset", 0).max(0) as usize;
    let limit = number_arg(args, "limit", 100).max(0) as usize;
    let slice = filtered
        .iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .cloned()
        .collect::<Vec<_>>();
    let mut result = Map::new();
    result.insert("total".into(), Value::from(filtered.len()));
    result.insert("count".into(), Value::from(slice.len()));
    result.insert("offset".into(), Value::from(offset));
    result.insert(key.to_owned(), Value::Array(slice));
    Value::Object(result)
}

pub(super) fn valid_name(name: &str) -> Result<(), ToolError> {
    if name.is_empty()
        || name == "."
        || name == ".."
        || name.starts_with(' ')
        || name.ends_with([' ', '.'])
    {
        return Err(invalid("Invalid Windows filename"));
    }
    if name
        .chars()
        .any(|ch| ch < ' ' || "<>:\"/\\|?*".contains(ch))
    {
        return Err(invalid("Invalid Windows filename"));
    }
    let stem = name.split('.').next().unwrap_or("").to_lowercase();
    if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
        || matches!(stem.as_bytes(), [b'c', b'o', b'm' | b'l', digit] if (b'1'..=b'9').contains(digit))
    {
        return Err(invalid("Reserved Windows filename"));
    }
    Ok(())
}

pub(super) fn trim(value: &str) -> &str {
    value.trim_matches([' ', '\t', '\r', '\n'])
}

pub(super) fn string_field<'a>(value: &'a Value, name: &str) -> &'a str {
    value.get(name).and_then(Value::as_str).unwrap_or("")
}

pub(super) fn decode_text(bytes: &[u8]) -> Result<TextDocument, ToolError> {
    read_text(bytes)
}

fn with_project(call: &Call<'_>) -> Result<project::Project, ToolError> {
    let path = call.require_project()?;
    Project::load(path, call.context)
}

pub(super) fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorKind::InvalidInput, message, RetrySafety::NotRetryable)
}

pub(super) fn operation(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        message,
        RetrySafety::NotRetryable,
    )
}

pub(super) fn host_unavailable(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}

pub(super) fn validate_source_path(path: &str) -> Result<PathBuf, ToolError> {
    let normalized = path.replace('\\', "/");
    if path.is_empty()
        || normalized.starts_with('/')
        || normalized.contains(':')
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid("Source must be a safe project-relative path"));
    }
    let extension = Path::new(&normalized)
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if !matches!(extension.as_str(), "xc" | "xcs") {
        return Err(invalid("Expected .xc or .xcs source"));
    }
    Ok(PathBuf::from(normalized))
}

pub(super) fn verify_file_unchanged(path: &Path, original: &[u8]) -> Result<(), ToolError> {
    if read_bytes(path, MAX_FILE_BYTES)? != original {
        return Err(operation(
            "Project changed externally; reread before retrying",
        ));
    }
    Ok(())
}

pub(super) fn inventory(root: &Path, context: &ToolContext<'_>) -> Result<Vec<Value>, ToolError> {
    files(root, true, false, context)?
        .into_iter()
        .map(|path| {
            context.check()?;
            let bytes = fs::metadata(&path)
                .map_err(|_| operation("File metadata is unavailable"))?
                .len();
            Ok(json!({
                "file": generic_path(path.strip_prefix(root).map_err(|_| operation("Inventory escaped root"))?),
                "bytes": bytes,
            }))
        })
        .collect()
}
