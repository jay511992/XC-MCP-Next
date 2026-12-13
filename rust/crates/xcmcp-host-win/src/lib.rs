//! Audited boundary for the measured IDE `funSet` ABI and Windows UI handles.
//!
//! Host pointers never escape this crate as callable Rust values. Every raw
//! dereference and host call is isolated in `abi`; callers receive safe errors.

#![deny(unsafe_op_in_unsafe_fn)]

use std::ptr::NonNull;
use std::sync::Arc;
use xcmcp_core::{ErrorKind, ToolContext, ToolError};

mod ui_dispatch;
pub mod workspace_native;
pub use ui_dispatch::{UiDispatcherShutdown, UiThreadDispatcher};
mod log_pane;
pub use log_pane::{LogPaneStats, McpLogPane};
mod dialogs;
pub use dialogs::{DialogDiagnostic, DialogReadResult, DialogRow};
#[cfg(all(feature = "ide-acceptance", windows))]
mod dialog_fixture;

/// Test-build lifecycle evidence for the isolated IDE fixture only.
#[cfg(feature = "ide-acceptance")]
pub fn trace_lifecycle(event: &str) {
    use std::io::Write;
    if let Ok(paths) = host_paths() {
        let path = paths.plugin_file.with_extension("events");
        if let Ok(mut file) = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)
        {
            let _ = writeln!(
                file,
                "{} {} {}",
                std::process::id(),
                ui_dispatch::current_thread_id(),
                event
            );
        }
    }
}

pub const EVENT_CREATE_VIEW: i32 = 11;
pub const PANE_FILEVIEW: i32 = 1001;
pub const PANE_OUTPUT_DEBUG: i32 = 1012;
pub const PANE_OUTPUT_DEBUG_EDIT: i32 = 1101;
pub const PANE_ID_MIN: i32 = 1000;
pub const PANE_ID_MAX: i32 = 1101;
pub const SET_BIND_EVENT: i32 = 1;
pub const SET_DEBUG_ADDSTRING: i32 = 2;
pub const SET_GET_HELE: i32 = 6;
pub const SET_GET_PROJECT: i32 = 8;
pub const SET_IMPORT_FILE: i32 = 12;
pub const SET_GET_CODE_EDITOR: i32 = 16;
pub const SET_MODULE_INFO: i32 = 17;
const MAX_EDITOR_TEXT_UNITS: usize = 32 * 1024 * 1024;

/// The running IDE installation and the loaded plugin module.
///
/// These paths are derived from the process image and the module containing
/// this adapter; the current working directory is not involved.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostPaths {
    pub ide_root: std::path::PathBuf,
    pub plugin_file: std::path::PathBuf,
}

/// Resolve the same host and plugin locations used by the native workspace
/// implementation: the executable's parent directory and this loaded module.
pub fn host_paths() -> Result<HostPaths, ToolError> {
    #[cfg(windows)]
    {
        abi::host_paths()
    }
    #[cfg(not(windows))]
    {
        Err(host_unavailable("Windows IDE host paths are unavailable"))
    }
}

/// Append one UTF-8 lifecycle line beside the loaded plugin DLL.
///
/// File logging is best-effort for callers: an unavailable path or disk write
/// is returned as an error so it cannot change plugin initialization or exit
/// success. Embedded line breaks are flattened to keep each record readable.
pub fn append_plugin_log_line(message: &str) -> Result<(), ToolError> {
    let path = host_paths()?.plugin_file.with_file_name("xc_mcp_next.log");
    let _guard = plugin_log_lock()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    write_plugin_log_line(&path, &plugin_log_timestamp(), message)
        .map_err(|error| plugin_log_error(format!("cannot append plugin log: {error}")))
}

fn plugin_log_lock() -> &'static std::sync::Mutex<()> {
    static LOCK: std::sync::OnceLock<std::sync::Mutex<()>> = std::sync::OnceLock::new();
    LOCK.get_or_init(|| std::sync::Mutex::new(()))
}

fn flatten_log_line(message: &str) -> String {
    message
        .chars()
        .map(|character| match character {
            '\r' | '\n' => ' ',
            other => other,
        })
        .collect()
}

fn write_plugin_log_line(
    path: &std::path::Path,
    timestamp: &str,
    message: &str,
) -> std::io::Result<()> {
    use std::io::Write;

    let mut file = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)?;
    let line = format!("[{timestamp}] {}\n", flatten_log_line(message));
    file.write_all(line.as_bytes())
}

fn plugin_log_error(message: String) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        message,
        xcmcp_core::RetrySafety::NotRetryable,
    )
}

#[cfg(windows)]
fn plugin_log_timestamp() -> String {
    abi::local_timestamp()
}

#[cfg(not(windows))]
fn plugin_log_timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let seconds = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:03}Z",
        seconds / 3600 % 24,
        seconds / 60 % 60,
        seconds % 60,
        elapsed.subsec_millis()
    )
}

/// Own one extra loader reference to the module containing this adapter.
///
/// The plugin acquires this lease before it creates a dispatcher or any other
/// runtime resource. If shutdown fails, retaining the lease keeps callbacks
/// and owned worker code resident while the host ignores the exit result and
/// calls `FreeLibrary`. Drop it only while the caller still owns a reference.
pub struct ModuleLease {
    #[cfg(windows)]
    module: NonNull<core::ffi::c_void>,
}

// The lease is only an owned loader count. It does not expose or call through
// the module pointer, so moving it between lifecycle-owner threads is safe.
unsafe impl Send for ModuleLease {}

impl Drop for ModuleLease {
    fn drop(&mut self) {
        #[cfg(windows)]
        {
            // SAFETY: `module` is the owned reference returned by
            // GetModuleHandleExW and is released exactly once here.
            unsafe { abi::release_module(self.module.as_ptr()) };
        }
    }
}

/// Acquire the loader reference that protects this plugin while its resources
/// are being created and torn down.
pub fn acquire_plugin_module_lease() -> Result<ModuleLease, ToolError> {
    #[cfg(windows)]
    {
        abi::acquire_plugin_module_lease()
    }
    #[cfg(not(windows))]
    {
        Err(host_unavailable(
            "Windows plugin module leases are unavailable on this platform",
        ))
    }
}

/// Inject one module-lease acquisition failure in the isolated loaded-DLL
/// harness. This symbol is absent from normal product builds.
#[cfg(xcmcp_loader_harness)]
pub fn fail_next_module_lease_acquisition_for_loader_harness() {
    #[cfg(windows)]
    abi::fail_next_module_lease_acquisition_for_loader_harness();
}

/// Measured x64 host payload: two 32-bit fields followed by 31 pointer slots.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct Data {
    pub r#type: i32,
    pub id: i32,
    pub v: [*mut core::ffi::c_void; 31],
}

impl Data {
    pub const fn zeroed(r#type: i32, id: i32) -> Self {
        Self {
            r#type,
            id,
            v: [core::ptr::null_mut(); 31],
        }
    }

    pub fn get(&self, index: usize) -> Option<*mut core::ffi::c_void> {
        self.v.get(index).copied()
    }

    pub fn put(&mut self, index: usize, value: *mut core::ffi::c_void) -> bool {
        if let Some(slot) = self.v.get_mut(index) {
            *slot = value;
            true
        } else {
            false
        }
    }
}

// Match hexDump in tools.cpp, including a space after every eight bytes.
// Serialize the initialized x64 fields only. Never follow an output handle.
fn pane_dump(data: &Data) -> String {
    use std::fmt::Write;
    let mut dump = String::with_capacity(16 * 17);
    let first = (data.r#type as u32 as u64) | ((data.id as u32 as u64) << 32);
    for word in std::iter::once(first).chain(data.v[..15].iter().map(|slot| *slot as usize as u64))
    {
        write!(dump, "{:016X} ", word.swap_bytes()).expect("writing to String cannot fail");
    }
    dump
}

/// The host invokes the function with a pointer to a writable `Data` payload.
pub type FunSet = unsafe extern "system" fn(*mut Data) -> i32;

/// The sole platform-independent raw-pointer conversion/call module.
mod boundary {
    use super::{Data, FunSet, HostHandles};
    use core::ffi::c_void;

    // The host-provided function and frame pointers remain valid only while the
    // plugin is loaded; call sites serialize and invalidate before shutdown.
    unsafe impl Send for HostHandles {}
    unsafe impl Sync for HostHandles {}

    pub(super) unsafe fn decode_fun_set(pointer: *mut c_void) -> FunSet {
        // SAFETY: Caller guarantees that this is the function pointer supplied
        // by the IDE's measured init ABI.
        unsafe { core::mem::transmute::<*mut c_void, FunSet>(pointer) }
    }

    pub(super) unsafe fn invoke(fun_set: FunSet, data: *mut Data) -> i32 {
        // SAFETY: Caller holds host lifetime/call serialization and supplies a
        // valid stack-owned Data payload for the measured synchronous ABI.
        unsafe { fun_set(data) }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ProjectInfo {
    pub name: String,
    pub file: String,
    pub directory: String,
}

/// Live health metadata copied on the IDE UI thread. `hwnd` is an integer for
/// instance metadata only; it is not accepted by host calls or tool results.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostMetadata {
    pub hwnd: u64,
    pub project_file: String,
    pub project_dir: String,
    pub project_name: String,
}

/// Read-only numeric identities used to preserve diagnostic JSON fields.
/// These values are never accepted back as callable host or Win32 handles.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct HostDiagnostics {
    pub version: i32,
    pub fun_set: u64,
    pub main_frame: u64,
    pub ide_image: String,
    pub parse_count_writable: bool,
    pub parse_count_block_reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseCountStatus {
    pub count: Option<i32>,
    pub image_tag: String,
    pub writable: bool,
    pub block_reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ParseCountReset {
    pub wrote: bool,
    pub before: Option<i32>,
    pub after: Option<i32>,
    pub image_tag: String,
    pub block_reason: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SymbolInfo {
    pub kind: i32,
    pub line: i32,
    pub column: i32,
    pub end_column: i32,
    pub extra1: i32,
    pub extra2: i32,
    pub name: String,
    pub alias: String,
    pub file: String,
}

/// `getSymbol` writes this record inline, starting at the selected `Data.v`
/// slot. The first six fields occupy the first 24 bytes; string pointers follow.
#[repr(C)]
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct SymbolRecord {
    kind: i32,
    line: i32,
    column: i32,
    end_column: i32,
    extra1: i32,
    extra2: i32,
    name: *const core::ffi::c_void,
    alias: *const core::ffi::c_void,
    file: *const core::ffi::c_void,
}

fn symbol_record_slot(has_location: bool) -> usize {
    if has_location {
        2
    } else {
        1
    }
}

fn symbol_record_start(data: &Data, slot: usize) -> *const SymbolRecord {
    core::ptr::addr_of!(data.v[slot]).cast()
}

fn read_inline_symbol_record(data: &Data, slot: usize) -> SymbolRecord {
    let address = symbol_record_start(data, slot);
    // SAFETY: The host writes into this local Data payload synchronously. The
    // measured x64 slots v[1] and v[2] each have at least 48 bytes of inline
    // storage remaining, and SymbolRecord has the matching repr(C) layout.
    unsafe { address.read_unaligned() }
}

fn decode_symbol_record_result(
    data: &Data,
    host_result: i32,
    record_slot: usize,
) -> Result<SymbolRecord, ToolError> {
    if host_result == 0 {
        return Err(ToolError::new(
            ErrorKind::OperationFailed,
            "IDE symbol was not found",
            xcmcp_core::RetrySafety::SafeToRetry,
        ));
    }
    Ok(read_inline_symbol_record(data, record_slot))
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CodeEditor {
    pub file: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditorIdentity {
    pub file: String,
    pub handle_identity: Option<u64>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GotoFunctionResult {
    pub symbol: SymbolInfo,
    pub moved: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuildResult {
    pub sent: bool,
    pub main_frame_identity: u64,
    pub hwnd_identity: u64,
    pub main_frame_is_window: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditorSnapshot {
    pub file: String,
    pub text: String,
    pub length: i32,
    pub rows: i32,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleInfo {
    pub path: String,
    pub name: String,
    pub module: String,
    pub author: String,
    pub version: String,
    pub date: String,
    pub note: String,
    pub md5: String,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct EditorText {
    pub text: String,
    pub length: i32,
    pub rows: i32,
    pub truncated: bool,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ModuleLookup<'a> {
    Path(&'a str),
    FileName(&'a str),
    ModuleAuthor { module: &'a str, author: &'a str },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MenuCommand {
    SaveAll,
    Build,
    Rebuild,
    BuildAll,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum KeyCommand {
    Build,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HostElement(*mut core::ffi::c_void);

impl HostElement {
    /// Reports whether the host returned a null XCGUI element handle.
    pub fn is_null(self) -> bool {
        self.0.is_null()
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MainWindow(*mut core::ffi::c_void);

impl MainWindow {
    /// Reports whether the ownership-checked HWND is null.
    pub fn is_null(self) -> bool {
        self.0.is_null()
    }
}

pub struct HostHandles {
    fun_set: FunSet,
    main_frame: *mut core::ffi::c_void,
    version: i32,
    init_thread_id: u32,
    call_lock: std::sync::Mutex<()>,
    active: std::sync::atomic::AtomicBool,
}

impl HostHandles {
    /// # Safety
    /// `fun_set` and `main_frame` must be the live values supplied by the IDE;
    /// they remain valid only until plugin shutdown begins.
    pub unsafe fn from_init(
        fun_set: *mut core::ffi::c_void,
        main_frame: *mut core::ffi::c_void,
        version: i32,
    ) -> Result<Self, ToolError> {
        if fun_set.is_null() || main_frame.is_null() {
            return Err(host_unavailable("IDE supplied a null host handle"));
        }
        // SAFETY: The ABI contract identifies this opaque argument as the IDE's
        // function pointer; callers may only provide the raw init argument.
        let fun_set = unsafe { boundary::decode_fun_set(fun_set) };
        Ok(Self {
            fun_set,
            main_frame,
            version,
            init_thread_id: ui_dispatch::current_thread_id(),
            call_lock: std::sync::Mutex::new(()),
            active: std::sync::atomic::AtomicBool::new(true),
        })
    }

    pub fn version(&self) -> i32 {
        self.version
    }

    fn call_pane(&self, pane_id: i32) -> Result<*mut core::ffi::c_void, ToolError> {
        self.query_pane(pane_id).map(|(_, data)| data.v[0])
    }

    fn query_pane(&self, pane_id: i32) -> Result<(i32, Data), ToolError> {
        if !(PANE_ID_MIN..=PANE_ID_MAX).contains(&pane_id) {
            return Err(ToolError::new(
                ErrorKind::InvalidInput,
                "pane id is outside the measured range",
                xcmcp_core::RetrySafety::NotRetryable,
            ));
        }
        let _guard = self
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !self.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        let mut data = Data::zeroed(SET_GET_HELE, pane_id);
        // SAFETY: type 6/getHELE is measured, and the stack payload has the
        // measured repr(C) layout. The host writes only the opaque output slot.
        let rc = unsafe { boundary::invoke(self.fun_set, &mut data) };
        Ok((rc, data))
    }

    fn main_window(&self) -> Result<*mut core::ffi::c_void, ToolError> {
        if ui_dispatch::current_thread_id() != self.init_thread_id {
            return Err(host_unavailable(
                "IDE main window can only be queried on the plugin initialization thread",
            ));
        }
        let _guard = self
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !self.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        #[cfg(windows)]
        {
            abi::main_window(self.main_frame)
        }
        #[cfg(not(windows))]
        {
            let _ = self.main_frame;
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }

    pub fn invalidate(&self) {
        if let Ok(_guard) = self.call_lock.lock() {
            self.active
                .store(false, std::sync::atomic::Ordering::Release);
        }
    }
}

/// Safe surface for transport and tool crates. UI work is explicitly marshalled
/// through `dispatch_ui`; implementations must not run it on the caller thread
/// unless that thread is the IDE UI thread.
pub trait HostContext: Send + Sync {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;
    /// Send-capable variant for callers that need to marshal a borrowed
    /// operation from a request worker to the UI thread. Existing host adapters
    /// may use the default implementation when they already dispatch safely.
    fn dispatch_ui_send(
        &self,
        operation: &mut (dyn FnMut() -> Result<(), ToolError> + Send),
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.dispatch_ui(operation, context)
    }
    /// Returns current, dispatch-routed health metadata without exposing a raw
    /// callable handle. Test adapters may leave this unavailable by default.
    fn metadata(&self, _context: &ToolContext<'_>) -> Result<HostMetadata, ToolError> {
        Err(host_unavailable(
            "live host metadata is unavailable from this adapter",
        ))
    }
    fn diagnostics(&self, _context: &ToolContext<'_>) -> Result<HostDiagnostics, ToolError> {
        Err(host_unavailable(
            "numeric host diagnostic identities are unavailable from this adapter",
        ))
    }
    /// Reads current error dialogs after marshaling their controls to the IDE
    /// UI thread. Existing host adapters may leave this optional capability
    /// unavailable.
    fn dialogs(
        &self,
        _max_chars: usize,
        _context: &ToolContext<'_>,
    ) -> Result<DialogReadResult, ToolError> {
        Err(host_unavailable(
            "IDE dialog reading is unavailable from this adapter",
        ))
    }
    fn parse_count_status(
        &self,
        _context: &ToolContext<'_>,
    ) -> Result<ParseCountStatus, ToolError> {
        Err(host_unavailable(
            "IDE parse-count status is unavailable from this adapter",
        ))
    }
    fn reset_parse_count(&self, _context: &ToolContext<'_>) -> Result<ParseCountReset, ToolError> {
        Err(host_unavailable(
            "IDE parse-count reset is unavailable from this adapter",
        ))
    }
    /// Read-only type-6 diagnostic. No caller-provided command or pointer
    /// crosses the host boundary. The string is the C++ diagnostic hex dump.
    fn pane_diagnostic(
        &self,
        _pane_id: i32,
        _context: &ToolContext<'_>,
    ) -> Result<(i32, String), ToolError> {
        Err(host_unavailable("IDE pane diagnostics are unavailable"))
    }
    fn pane_handle(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError>;
    fn log(&self, message: &str, context: &ToolContext<'_>) -> Result<(), ToolError>;
    fn main_window(&self, context: &ToolContext<'_>) -> Result<MainWindow, ToolError>;
    fn project(&self, context: &ToolContext<'_>) -> Result<ProjectInfo, ToolError>;
    fn symbol(
        &self,
        name: &str,
        location: Option<(&str, i32)>,
        context: &ToolContext<'_>,
    ) -> Result<SymbolInfo, ToolError>;
    fn active_editor(&self, context: &ToolContext<'_>) -> Result<Option<CodeEditor>, ToolError>;
    fn active_editor_identity(
        &self,
        context: &ToolContext<'_>,
    ) -> Result<Option<EditorIdentity>, ToolError> {
        self.active_editor(context).map(|editor| {
            editor.map(|editor| EditorIdentity {
                file: editor.file,
                handle_identity: None,
            })
        })
    }
    fn goto_function(
        &self,
        _name: &str,
        _context: &ToolContext<'_>,
    ) -> Result<GotoFunctionResult, ToolError> {
        Err(host_unavailable(
            "IDE caret movement is unavailable from this adapter",
        ))
    }
    fn build(&self, _context: &ToolContext<'_>) -> Result<BuildResult, ToolError> {
        Err(host_unavailable(
            "IDE build dispatch diagnostics are unavailable from this adapter",
        ))
    }
    fn editor_text(
        &self,
        pane_id: i32,
        max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError>;
    /// Reads a complete editor or pane snapshot for callers that apply their
    /// own tail/response limits after the host read. The snapshot remains
    /// bounded to 32 Mi UTF-16 units for existing host adapters.
    fn editor_text_full(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError> {
        self.editor_text(pane_id, MAX_EDITOR_TEXT_UNITS, context)
    }
    fn active_editor_snapshot(
        &self,
        max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<Option<EditorSnapshot>, ToolError>;
    fn module_info(
        &self,
        lookup: ModuleLookup<'_>,
        context: &ToolContext<'_>,
    ) -> Result<ModuleInfo, ToolError>;
    fn import_file(
        &self,
        path: &str,
        open: bool,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;
    fn send_menu_command(
        &self,
        command: MenuCommand,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;
    fn post_key_command(
        &self,
        command: KeyCommand,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;
}

/// A context without the IDE UI dispatcher cannot safely perform UI work.
/// Composition must supply the actual IDE dispatcher before UI tools are enabled.
pub struct HostContextHandle {
    handles: HostHandles,
    dispatcher: Option<Arc<dyn UiDispatcher>>,
    dialog_main_window: std::sync::Mutex<Option<usize>>,
}

pub trait UiDispatcher: Send + Sync {
    /// Queue a `Send` operation onto the IDE UI thread; if invoked from that
    /// thread, run it inline. Never block the UI thread on queued work. Queued
    /// work is removed on cancellation, deadline or shutdown. Once it starts,
    /// the caller waits for the borrowed operation to finish before returning;
    /// cancellation/deadline after that point is `OutcomeUnknown`.
    fn dispatch(
        &self,
        operation: &mut (dyn FnMut() -> Result<(), ToolError> + Send),
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;

    /// Run a non-`Send` callback only when already on the UI thread. It cannot
    /// be safely moved to another thread, so worker-thread callers are rejected.
    fn dispatch_local(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError>;
}

impl HostContextHandle {
    pub fn new(handles: HostHandles, dispatcher: Option<Arc<dyn UiDispatcher>>) -> Self {
        Self {
            handles,
            dispatcher,
            dialog_main_window: std::sync::Mutex::new(None),
        }
    }

    /// Capture the HWND used to exclude the IDE's main window during dialog
    /// enumeration. Call on the plugin initialization/UI thread after the
    /// actual dispatcher has been installed.
    pub fn enable_dialog_reader(&self) -> Result<(), ToolError> {
        if ui_dispatch::current_thread_id() != self.handles.init_thread_id {
            return Err(host_unavailable(
                "dialog reader must be enabled on the plugin initialization thread",
            ));
        }
        let main_window = self.handles.main_window()? as usize;
        let mut installed = self
            .dialog_main_window
            .lock()
            .map_err(|_| host_unavailable("dialog reader state is unavailable"))?;
        *installed = Some(main_window);
        Ok(())
    }

    pub fn invalidate(&self) {
        self.handles.invalidate();
        if let Ok(mut main_window) = self.dialog_main_window.lock() {
            *main_window = None;
        }
    }

    fn dispatch_result<T>(
        &self,
        context: &ToolContext<'_>,
        operation: &mut (dyn FnMut() -> Result<T, ToolError> + Send),
    ) -> Result<T, ToolError>
    where
        T: Send,
    {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        let mut result = None;
        let mut wrapped = || {
            result = Some(operation());
            result
                .as_ref()
                .expect("just set")
                .as_ref()
                .map(|_| ())
                .map_err(Clone::clone)
        };
        dispatcher.dispatch(&mut wrapped, context)?;
        context.check()?;
        result.ok_or_else(|| host_unavailable("IDE UI dispatcher completed without a result"))?
    }
}

impl HostContext for HostContextHandle {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        dispatcher.dispatch_local(operation, context)?;
        context.check()
    }
    fn dispatch_ui_send(
        &self,
        operation: &mut (dyn FnMut() -> Result<(), ToolError> + Send),
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        dispatcher.dispatch(operation, context)?;
        context.check()
    }
    fn metadata(&self, context: &ToolContext<'_>) -> Result<HostMetadata, ToolError> {
        self.dispatch_result(context, &mut || {
            let hwnd = self.handles.main_window()? as usize as u64;
            #[cfg(windows)]
            {
                let project = abi::project(&self.handles)?;
                Ok(HostMetadata {
                    hwnd,
                    project_file: project.file,
                    project_dir: project.directory,
                    project_name: project.name,
                })
            }
            #[cfg(not(windows))]
            {
                let _ = hwnd;
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }
    fn diagnostics(&self, context: &ToolContext<'_>) -> Result<HostDiagnostics, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                let image = abi::image_status();
                Ok(HostDiagnostics {
                    version: self.handles.version(),
                    fun_set: self.handles.fun_set as *const () as usize as u64,
                    main_frame: self.handles.main_frame as usize as u64,
                    ide_image: image.image_tag,
                    parse_count_writable: image.writable,
                    parse_count_block_reason: image.block_reason,
                })
            }
            #[cfg(not(windows))]
            {
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }
    fn dialogs(
        &self,
        max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<DialogReadResult, ToolError> {
        context.check()?;
        if !(128..=65536).contains(&max_chars) {
            return Ok(DialogReadResult::failure("invalid_arguments", None));
        }
        if self.dispatcher.is_none() {
            return Ok(DialogReadResult::failure("reader_unavailable", None));
        }
        if ui_dispatch::current_thread_id() == self.handles.init_thread_id {
            return Ok(DialogReadResult::failure("ui_thread_unavailable", None));
        }
        let main_window = self
            .dialog_main_window
            .lock()
            .map_err(|_| host_unavailable("dialog reader state is unavailable"))?
            .ok_or_else(|| host_unavailable("IDE dialog reader is not initialized"))?;
        #[cfg(windows)]
        {
            let started = std::time::Instant::now();
            let reader_deadline = started + std::time::Duration::from_millis(1800);
            let discovery =
                dialogs::win32::discover(main_window, self.handles.init_thread_id, reader_deadline);
            if discovery.windows.is_empty() {
                if let Some(error) = discovery.error {
                    return Ok(DialogReadResult::from_parts(
                        Vec::new(),
                        vec![dialogs::diagnostic(&error, None)],
                    ));
                }
                return Ok(DialogReadResult::empty());
            }

            let outer_deadline = context.deadline;
            let local_deadline =
                outer_deadline.map_or(reader_deadline, |deadline| deadline.min(reader_deadline));
            let bounded_context = ToolContext {
                cancellation: context.cancellation,
                deadline: Some(local_deadline),
            };
            let mut result = None;
            let mut operation = || {
                result = Some(dialogs::win32::inspect(
                    discovery.clone(),
                    max_chars,
                    reader_deadline,
                    &bounded_context,
                )?);
                Ok(())
            };
            match self.dispatch_result(&bounded_context, &mut operation) {
                Ok(()) => result.ok_or_else(|| {
                    host_unavailable("IDE dialog reader completed without a result")
                }),
                Err(error)
                    if error.kind == ErrorKind::TimedOut
                        && !context.cancellation.is_cancelled()
                        && outer_deadline.map_or(true, |deadline| reader_deadline < deadline) =>
                {
                    Ok(dialogs::win32::failure(discovery, "ui_timeout"))
                }
                Err(error) => Err(error),
            }
        }
        #[cfg(not(windows))]
        {
            let _ = (main_window, max_chars, context);
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }
    fn parse_count_status(&self, context: &ToolContext<'_>) -> Result<ParseCountStatus, ToolError> {
        context.check()?;
        let _guard = self
            .handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !self
            .handles
            .active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        #[cfg(windows)]
        {
            let status = abi::parse_count_status();
            context.check()?;
            Ok(status)
        }
        #[cfg(not(windows))]
        {
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }
    fn reset_parse_count(&self, context: &ToolContext<'_>) -> Result<ParseCountReset, ToolError> {
        context.check()?;
        let _guard = self
            .handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !self
            .handles
            .active
            .load(std::sync::atomic::Ordering::Acquire)
        {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        #[cfg(windows)]
        {
            abi::reset_parse_count(context)
        }
        #[cfg(not(windows))]
        {
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }
    fn pane_diagnostic(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<(i32, String), ToolError> {
        self.dispatch_result(context, &mut || {
            let (rc, data) = self.handles.query_pane(pane_id)?;
            Ok((rc, pane_dump(&data)))
        })
    }

    fn pane_handle(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError> {
        context.check()?;
        let dispatcher = self
            .dispatcher
            .as_ref()
            .ok_or_else(|| host_unavailable("IDE UI-thread dispatcher is not installed"))?;
        let mut result = None;
        let mut operation = || {
            result = NonNull::new(self.handles.call_pane(pane_id)?)
                .map(|pointer| pointer.as_ptr() as usize);
            Ok(())
        };
        dispatcher.dispatch(&mut operation, context)?;
        context.check()?;
        Ok(result.map(|pointer| HostElement(pointer as *mut _)))
    }
    fn log(&self, message: &str, context: &ToolContext<'_>) -> Result<(), ToolError> {
        #[cfg(windows)]
        {
            self.dispatch_result(context, &mut || abi::log(&self.handles, message))
        }
        #[cfg(not(windows))]
        {
            let _ = (message, context);
            Err(host_unavailable("Windows IDE host is unavailable"))
        }
    }
    fn main_window(&self, context: &ToolContext<'_>) -> Result<MainWindow, ToolError> {
        self.dispatch_result(context, &mut || {
            self.handles.main_window().map(|window| window as usize)
        })
        .map(|window| MainWindow(window as *mut _))
    }

    fn project(&self, context: &ToolContext<'_>) -> Result<ProjectInfo, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                abi::project(&self.handles)
            }
            #[cfg(not(windows))]
            {
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn symbol(
        &self,
        name: &str,
        location: Option<(&str, i32)>,
        context: &ToolContext<'_>,
    ) -> Result<SymbolInfo, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                abi::symbol(&self.handles, name, location)
            }
            #[cfg(not(windows))]
            {
                let _ = (name, location);
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn goto_function(
        &self,
        name: &str,
        context: &ToolContext<'_>,
    ) -> Result<GotoFunctionResult, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                let symbol = abi::symbol(&self.handles, name, None)?;
                let editor = abi::active_editor(&self.handles)?;
                let moved = match editor {
                    Some((_file, element)) if symbol.line > 0 => {
                        abi::set_caret(&self.handles, element, symbol.line, symbol.column.max(0))?
                    }
                    _ => false,
                };
                Ok(GotoFunctionResult { symbol, moved })
            }
            #[cfg(not(windows))]
            {
                let _ = name;
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn build(&self, context: &ToolContext<'_>) -> Result<BuildResult, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                abi::build(&self.handles)
            }
            #[cfg(not(windows))]
            {
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn active_editor(&self, context: &ToolContext<'_>) -> Result<Option<CodeEditor>, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                Ok(abi::active_editor(&self.handles)?.map(|(file, _element)| CodeEditor { file }))
            }
            #[cfg(not(windows))]
            {
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn active_editor_identity(
        &self,
        context: &ToolContext<'_>,
    ) -> Result<Option<EditorIdentity>, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                Ok(
                    abi::active_editor(&self.handles)?.map(|(file, element)| EditorIdentity {
                        file,
                        handle_identity: Some(element as usize as u64),
                    }),
                )
            }
            #[cfg(not(windows))]
            {
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn editor_text(
        &self,
        pane_id: i32,
        max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                let element = self.handles.call_pane(pane_id)?;
                if element.is_null() {
                    return Err(host_unavailable("IDE pane is unavailable"));
                }
                abi::editor_text(HostElement(element), max_chars)
            }
            #[cfg(not(windows))]
            {
                let _ = (pane_id, max_chars);
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn active_editor_snapshot(
        &self,
        max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<Option<EditorSnapshot>, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                let Some((file, element)) = abi::active_editor(&self.handles)? else {
                    return Ok(None);
                };
                let text = abi::editor_text(HostElement(element), max_chars)?;
                Ok(Some(EditorSnapshot {
                    file,
                    text: text.text,
                    length: text.length,
                    rows: text.rows,
                    truncated: text.truncated,
                }))
            }
            #[cfg(not(windows))]
            {
                let _ = max_chars;
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn module_info(
        &self,
        lookup: ModuleLookup<'_>,
        context: &ToolContext<'_>,
    ) -> Result<ModuleInfo, ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                abi::module_info(&self.handles, lookup.clone())
            }
            #[cfg(not(windows))]
            {
                let _ = lookup.clone();
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn import_file(
        &self,
        path: &str,
        open: bool,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.dispatch_result(context, &mut || {
            context.check()?;
            #[cfg(windows)]
            {
                abi::import_file(&self.handles, path, open)
            }
            #[cfg(not(windows))]
            {
                let _ = (path, open);
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn send_menu_command(
        &self,
        command: MenuCommand,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                abi::send_menu_command(&self.handles, command)
            }
            #[cfg(not(windows))]
            {
                let _ = command;
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }

    fn post_key_command(
        &self,
        command: KeyCommand,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.dispatch_result(context, &mut || {
            #[cfg(windows)]
            {
                abi::post_key_command(&self.handles, command)
            }
            #[cfg(not(windows))]
            {
                let _ = command;
                Err(host_unavailable("Windows IDE host is unavailable"))
            }
        })
    }
}

fn host_unavailable(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        xcmcp_core::RetrySafety::SafeToRetry,
    )
}

/// All Windows FFI, raw handle conversion and pointer interpretation lives here.
#[cfg(windows)]
mod abi {
    use super::*;
    use std::ffi::c_void;
    use windows_sys::Win32::Foundation::SYSTEMTIME;

    #[link(name = "user32")]
    extern "system" {
        fn IsWindow(hwnd: *mut c_void) -> i32;
        fn GetWindowThreadProcessId(hwnd: *mut c_void, pid: *mut u32) -> u32;
    }
    #[link(name = "kernel32")]
    extern "system" {
        fn GetCurrentProcessId() -> u32;
        fn GetLocalTime(time: *mut SYSTEMTIME);
        fn GetCurrentProcess() -> *mut c_void;
        fn ReadProcessMemory(
            process: *mut c_void,
            address: *const c_void,
            output: *mut c_void,
            size: usize,
            read: *mut usize,
        ) -> i32;
        fn GetModuleHandleW(name: *const u16) -> *mut c_void;
        fn GetModuleHandleExW(
            flags: u32,
            name_or_address: *const u16,
            module: *mut *mut c_void,
        ) -> i32;
        fn FreeLibrary(module: *mut c_void) -> i32;
        fn GetModuleFileNameW(module: *mut c_void, path: *mut u16, size: u32) -> u32;
        fn VirtualQuery(address: *const c_void, information: *mut c_void, length: usize) -> usize;
        fn WriteProcessMemory(
            process: *mut c_void,
            address: *mut c_void,
            input: *const c_void,
            size: usize,
            written: *mut usize,
        ) -> i32;
        fn GetProcAddress(module: *mut c_void, name: *const i8) -> *mut c_void;
    }
    #[link(name = "user32")]
    extern "system" {
        fn PostMessageW(hwnd: *mut c_void, message: u32, wparam: usize, lparam: isize) -> i32;
    }

    pub(super) unsafe fn xcgui_proc(name: &'static [u8]) -> Result<*mut c_void, ToolError> {
        let module_name: Vec<u16> = "XCGUI.dll".encode_utf16().chain(Some(0)).collect();
        // SAFETY: module/name are NUL-terminated strings for the Win32 loader.
        let module = unsafe { GetModuleHandleW(module_name.as_ptr()) };
        if module.is_null() {
            return Err(host_unavailable(
                "XCGUI.dll is not loaded in the IDE process",
            ));
        }
        // SAFETY: Name is a static NUL-terminated symbol string.
        let function = unsafe { GetProcAddress(module, name.as_ptr().cast()) };
        if function.is_null() {
            return Err(host_unavailable("required XCGUI export is unavailable"));
        }
        Ok(function)
    }

    #[inline(never)]
    fn host_module_anchor() {}

    #[cfg(xcmcp_loader_harness)]
    static FAIL_NEXT_MODULE_LEASE_ACQUISITION: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[cfg(xcmcp_loader_harness)]
    pub(super) fn fail_next_module_lease_acquisition_for_loader_harness() {
        FAIL_NEXT_MODULE_LEASE_ACQUISITION.store(true, std::sync::atomic::Ordering::Release);
    }

    pub(super) fn acquire_plugin_module_lease() -> Result<ModuleLease, ToolError> {
        #[cfg(xcmcp_loader_harness)]
        if FAIL_NEXT_MODULE_LEASE_ACQUISITION.swap(false, std::sync::atomic::Ordering::AcqRel) {
            return Err(host_unavailable(
                "loader harness injected module-lease acquisition failure",
            ));
        }
        const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;
        let anchor = host_module_anchor as *const () as *const u16;
        let mut module = std::ptr::null_mut();
        // SAFETY: `anchor` is an address inside this loaded module. Omitting
        // UNCHANGED_REFCOUNT asks the loader for one owned module reference.
        let found = unsafe {
            GetModuleHandleExW(GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS, anchor, &mut module)
        };
        if found == 0 {
            return Err(host_unavailable(
                "Windows could not acquire the plugin module lease",
            ));
        }
        NonNull::new(module)
            .map(|module| ModuleLease { module })
            .ok_or_else(|| host_unavailable("Windows returned an empty plugin module lease"))
    }

    pub(super) unsafe fn release_module(module: *mut c_void) {
        // SAFETY: The caller owns exactly one loader reference for `module`.
        let _ = unsafe { FreeLibrary(module) };
    }

    #[cfg(target_pointer_width = "64")]
    #[repr(C)]
    struct MemoryBasicInformation {
        base_address: *mut c_void,
        allocation_base: *mut c_void,
        allocation_protect: u32,
        partition_id: u16,
        region_size: usize,
        state: u32,
        protect: u32,
        kind: u32,
    }

    fn module_file(module: *mut c_void) -> Result<std::path::PathBuf, ToolError> {
        use std::os::windows::ffi::OsStringExt;

        let mut units = vec![0u16; 32768];
        // SAFETY: The buffer is writable for the reported size and remains
        // alive for the duration of this Win32 API call.
        let length = unsafe { GetModuleFileNameW(module, units.as_mut_ptr(), units.len() as u32) };
        if length == 0 || length as usize >= units.len() {
            return Err(host_unavailable(
                "Windows could not resolve a complete host module path",
            ));
        }
        units.truncate(length as usize);
        let path = std::path::PathBuf::from(std::ffi::OsString::from_wide(&units));
        if path.as_os_str().is_empty() {
            return Err(host_unavailable("Windows returned an empty module path"));
        }
        Ok(path)
    }

    pub(super) fn local_timestamp() -> String {
        let mut time = SYSTEMTIME::default();
        // SAFETY: GetLocalTime writes one caller-owned SYSTEMTIME synchronously.
        unsafe { GetLocalTime(&mut time) };
        format!(
            "{:02}:{:02}:{:02}.{:03}",
            time.wHour, time.wMinute, time.wSecond, time.wMilliseconds
        )
    }

    const PARSE_COUNT_RVA: usize = 0x4B83EC;
    const VALID_PARSE_IMAGE_TAG: &str = "ts=69DB26DC,image=597000";

    struct ImageHeaders {
        base: usize,
        image_size: usize,
        image_tag: String,
    }

    pub(super) struct ImageStatus {
        pub(super) image_tag: String,
        pub(super) writable: bool,
        pub(super) block_reason: Option<String>,
    }

    fn read_process_memory(address: usize, size: usize) -> Result<Vec<u8>, String> {
        let mut bytes = vec![0u8; size];
        let mut read = 0usize;
        // SAFETY: Win32 writes at most `size` bytes into the owned output
        // buffer; `address` is only inspected by ReadProcessMemory.
        let read_ok = unsafe {
            ReadProcessMemory(
                GetCurrentProcess(),
                address as *const c_void,
                bytes.as_mut_ptr().cast(),
                size,
                &mut read,
            )
        };
        if read_ok == 0 || read != size {
            return Err("IDE image memory could not be read safely".into());
        }
        Ok(bytes)
    }

    fn image_headers_at(base: usize) -> Result<ImageHeaders, String> {
        if base == 0 {
            return Err("IDE main module is unavailable".into());
        }
        let dos = read_process_memory(base, 64)?;
        if u16::from_le_bytes([dos[0], dos[1]]) != 0x5A4D {
            return Err("IDE main module has an invalid DOS header".into());
        }
        let pe_offset = i32::from_le_bytes(dos[0x3C..0x40].try_into().unwrap());
        if pe_offset <= 0 || pe_offset > 0x100000 {
            return Err("IDE main module has an invalid PE-header offset".into());
        }
        let pe_address = base
            .checked_add(pe_offset as usize)
            .ok_or_else(|| "IDE PE-header address overflowed".to_string())?;
        let pe = read_process_memory(pe_address, 84)?;
        if u32::from_le_bytes(pe[0..4].try_into().unwrap()) != 0x00004550 {
            return Err("IDE main module has an invalid PE signature".into());
        }
        if u16::from_le_bytes(pe[4..6].try_into().unwrap()) != 0x8664
            || u16::from_le_bytes(pe[24..26].try_into().unwrap()) != 0x20B
        {
            return Err("IDE main module is not the measured x64 image format".into());
        }
        let optional_header_size = u16::from_le_bytes(pe[20..22].try_into().unwrap());
        if optional_header_size < 60 {
            return Err("IDE main module has a truncated optional PE header".into());
        }
        let timestamp = u32::from_le_bytes(pe[8..12].try_into().unwrap());
        let image_size = u32::from_le_bytes(pe[80..84].try_into().unwrap()) as usize;
        let image_tag = format!("ts={timestamp:08X},image={image_size:X}");
        Ok(ImageHeaders {
            base,
            image_size,
            image_tag,
        })
    }

    #[cfg(target_pointer_width = "64")]
    fn writable_region(address: usize, size: usize, allocation_base: usize) -> Result<(), String> {
        const MEM_COMMIT: u32 = 0x1000;
        const PAGE_GUARD: u32 = 0x100;
        const PAGE_NOACCESS: u32 = 0x01;
        const WRITABLE: [u32; 4] = [0x04, 0x08, 0x40, 0x80];

        let end = address
            .checked_add(size)
            .ok_or_else(|| "parse-count address range overflowed".to_string())?;
        let mut current = address;
        while current < end {
            // SAFETY: The output struct matches the 64-bit MEMORY_BASIC_INFORMATION
            // layout and remains alive for the VirtualQuery call.
            let mut information: MemoryBasicInformation = unsafe { std::mem::zeroed() };
            let queried = unsafe {
                VirtualQuery(
                    current as *const c_void,
                    (&mut information as *mut MemoryBasicInformation).cast(),
                    std::mem::size_of::<MemoryBasicInformation>(),
                )
            };
            if queried != std::mem::size_of::<MemoryBasicInformation>() {
                return Err("VirtualQuery failed for the parse-count address".into());
            }
            if information.state != MEM_COMMIT {
                return Err("parse-count memory is not committed".into());
            }
            if information.allocation_base as usize != allocation_base {
                return Err("parse-count memory is outside the IDE image allocation".into());
            }
            if information.protect & PAGE_GUARD != 0 {
                return Err("parse-count memory has PAGE_GUARD".into());
            }
            if information.protect & PAGE_NOACCESS != 0 {
                return Err("parse-count memory has PAGE_NOACCESS".into());
            }
            if !WRITABLE.contains(&(information.protect & 0xFF)) {
                return Err("parse-count memory is not writable".into());
            }
            let region_end = (information.base_address as usize)
                .checked_add(information.region_size)
                .ok_or_else(|| "parse-count memory region overflowed".to_string())?;
            if region_end <= current {
                return Err("parse-count memory region is invalid".into());
            }
            current = region_end.min(end);
        }
        Ok(())
    }

    #[cfg(not(target_pointer_width = "64"))]
    fn writable_region(
        _address: usize,
        _size: usize,
        _allocation_base: usize,
    ) -> Result<(), String> {
        Err("parse-count access requires the measured x64 IDE image".into())
    }

    fn parse_count_address(headers: &ImageHeaders) -> Result<usize, String> {
        if headers.image_tag != VALID_PARSE_IMAGE_TAG {
            return Err(format!(
                "IDE image {} is not the validated parse-count build ({VALID_PARSE_IMAGE_TAG})",
                headers.image_tag
            ));
        }
        let end_rva = PARSE_COUNT_RVA
            .checked_add(std::mem::size_of::<i32>())
            .ok_or_else(|| "parse-count RVA range overflowed".to_string())?;
        if end_rva > headers.image_size {
            return Err("parse-count RVA is outside the IDE image".into());
        }
        let address = headers
            .base
            .checked_add(PARSE_COUNT_RVA)
            .ok_or_else(|| "parse-count address overflowed".to_string())?;
        writable_region(address, std::mem::size_of::<i32>(), headers.base)?;
        Ok(address)
    }

    fn image_status_at(base: usize) -> ImageStatus {
        let headers = match image_headers_at(base) {
            Ok(headers) => headers,
            Err(reason) => {
                return ImageStatus {
                    image_tag: String::new(),
                    writable: false,
                    block_reason: Some(reason),
                }
            }
        };
        match parse_count_address(&headers) {
            Ok(_) => ImageStatus {
                image_tag: headers.image_tag,
                writable: true,
                block_reason: None,
            },
            Err(reason) => ImageStatus {
                image_tag: headers.image_tag,
                writable: false,
                block_reason: Some(reason),
            },
        }
    }

    pub(super) fn image_status() -> ImageStatus {
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        image_status_at(base)
    }

    fn parse_count_status_at(base: usize) -> ParseCountStatus {
        let image = image_status_at(base);
        if !image.writable {
            return ParseCountStatus {
                count: None,
                image_tag: image.image_tag,
                writable: false,
                block_reason: image.block_reason,
            };
        }
        let headers = match image_headers_at(base) {
            Ok(headers) => headers,
            Err(reason) => {
                return ParseCountStatus {
                    count: None,
                    image_tag: image.image_tag,
                    writable: true,
                    block_reason: Some(reason),
                }
            }
        };
        let address = match parse_count_address(&headers) {
            Ok(address) => address,
            Err(reason) => {
                return ParseCountStatus {
                    count: None,
                    image_tag: image.image_tag,
                    writable: false,
                    block_reason: Some(reason),
                }
            }
        };
        match read_process_memory(address, std::mem::size_of::<i32>()) {
            Ok(bytes) => ParseCountStatus {
                count: Some(i32::from_le_bytes(bytes.try_into().unwrap())),
                image_tag: image.image_tag,
                writable: true,
                block_reason: None,
            },
            Err(reason) => ParseCountStatus {
                count: None,
                image_tag: image.image_tag,
                writable: true,
                block_reason: Some(reason),
            },
        }
    }

    pub(super) fn parse_count_status() -> ParseCountStatus {
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        parse_count_status_at(base)
    }

    trait ParseCountMemory {
        fn status(&mut self) -> ParseCountStatus;
        fn validate_for_write(&mut self) -> Result<(), String>;
        fn write_zero(&mut self) -> Result<(), String>;
        fn readback(&mut self) -> Result<i32, String>;
    }

    fn reset_parse_count_with(
        memory: &mut impl ParseCountMemory,
        context: &ToolContext<'_>,
    ) -> Result<ParseCountReset, ToolError> {
        context.check().map_err(|error| {
            ToolError::new(
                error.kind,
                error.message,
                xcmcp_core::RetrySafety::SafeToRetry,
            )
        })?;
        let status = memory.status();
        let Some(before) = status.count else {
            return Ok(ParseCountReset {
                wrote: false,
                before: None,
                after: None,
                image_tag: status.image_tag,
                block_reason: status.block_reason,
            });
        };
        if !status.writable {
            return Ok(ParseCountReset {
                wrote: false,
                before: None,
                after: None,
                image_tag: status.image_tag,
                block_reason: status.block_reason,
            });
        }

        if let Err(reason) = memory.validate_for_write() {
            return Ok(ParseCountReset {
                wrote: false,
                before: None,
                after: None,
                image_tag: status.image_tag,
                block_reason: Some(reason),
            });
        }
        context.check().map_err(|error| {
            ToolError::new(
                error.kind,
                error.message,
                xcmcp_core::RetrySafety::SafeToRetry,
            )
        })?;

        if let Err(reason) = memory.write_zero() {
            return Err(ToolError::new(
                ErrorKind::OperationFailed,
                format!("parse-count write result is unknown ({reason}); read the counter before retrying"),
                xcmcp_core::RetrySafety::OutcomeUnknown,
            ));
        }
        if let Err(error) = context.check() {
            return Err(ToolError::new(
                error.kind,
                format!(
                    "parse-count write may have completed before {}; read the counter before retrying",
                    error.message
                ),
                xcmcp_core::RetrySafety::OutcomeUnknown,
            ));
        }
        let after = memory.readback().map_err(|reason| {
            ToolError::new(
                ErrorKind::OperationFailed,
                format!("parse-count write completed but readback failed ({reason})"),
                xcmcp_core::RetrySafety::OutcomeUnknown,
            )
        })?;
        Ok(ParseCountReset {
            wrote: true,
            before: Some(before),
            after: Some(after),
            image_tag: status.image_tag,
            block_reason: None,
        })
    }

    struct ProcessParseCountMemory {
        base: usize,
        address: Option<usize>,
    }

    impl ParseCountMemory for ProcessParseCountMemory {
        fn status(&mut self) -> ParseCountStatus {
            parse_count_status_at(self.base)
        }

        fn validate_for_write(&mut self) -> Result<(), String> {
            let headers = image_headers_at(self.base)?;
            self.address = Some(parse_count_address(&headers)?);
            Ok(())
        }

        fn write_zero(&mut self) -> Result<(), String> {
            let address = self
                .address
                .ok_or_else(|| "parse-count address was not revalidated".to_string())?;
            let reset = 0i32;
            let mut written = 0usize;
            // SAFETY: The address is confined to the validated parse-count RVA
            // of the exact measured image and passed fresh writable-page checks.
            let write_ok = unsafe {
                WriteProcessMemory(
                    GetCurrentProcess(),
                    address as *mut c_void,
                    (&reset as *const i32).cast(),
                    std::mem::size_of::<i32>(),
                    &mut written,
                )
            };
            if write_ok == 0 || written != std::mem::size_of::<i32>() {
                return Err("WriteProcessMemory reported failure or a short write".into());
            }
            Ok(())
        }

        fn readback(&mut self) -> Result<i32, String> {
            let address = self
                .address
                .ok_or_else(|| "parse-count address was not revalidated".to_string())?;
            let bytes = read_process_memory(address, std::mem::size_of::<i32>())?;
            Ok(i32::from_le_bytes(bytes.try_into().unwrap()))
        }
    }

    pub(super) fn reset_parse_count(
        context: &ToolContext<'_>,
    ) -> Result<ParseCountReset, ToolError> {
        let base = unsafe { GetModuleHandleW(std::ptr::null()) } as usize;
        let mut memory = ProcessParseCountMemory {
            base,
            address: None,
        };
        reset_parse_count_with(&mut memory, context)
    }

    pub(super) fn host_paths() -> Result<HostPaths, ToolError> {
        const GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT: u32 = 0x2;
        const GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS: u32 = 0x4;

        let executable = module_file(std::ptr::null_mut())?;
        let ide_root = executable
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .ok_or_else(|| host_unavailable("Windows executable path has no parent directory"))?
            .to_path_buf();

        let anchor = host_module_anchor as *const () as *const u16;
        let mut plugin_module = std::ptr::null_mut();
        // SAFETY: `anchor` is an address of code in this loaded module. The
        // FROM_ADDRESS flag tells Win32 not to interpret it as a string.
        let found = unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS
                    | GET_MODULE_HANDLE_EX_FLAG_UNCHANGED_REFCOUNT,
                anchor,
                &mut plugin_module,
            )
        };
        if found == 0 || plugin_module.is_null() {
            return Err(host_unavailable(
                "Windows could not resolve the loaded plugin module",
            ));
        }

        Ok(HostPaths {
            ide_root,
            plugin_file: module_file(plugin_module)?,
        })
    }

    macro_rules! xcgui_call {
        ($name:literal, $signature:ty, $($arg:expr),* $(,)?) => {{
            let pointer = unsafe { xcgui_proc(concat!($name, "\0").as_bytes())? };
            // SAFETY: Signatures match the checked-in src/xcgui_min.h declarations.
            let function: $signature = unsafe { core::mem::transmute(pointer) };
            unsafe { function($($arg),*) }
        }};
    }

    fn call(handles: &HostHandles, data: &mut Data) -> Result<i32, ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        // SAFETY: Caller builds a measured payload for a documented type; it
        // and any input buffers outlive this synchronous function call.
        Ok(unsafe { boundary::invoke(handles.fun_set, data) })
    }

    fn read_wide(pointer: *const c_void, max_units: usize) -> Result<String, ToolError> {
        if pointer.is_null() {
            return Ok(String::new());
        }
        let mut units = Vec::new();
        let process = unsafe { GetCurrentProcess() };
        for index in 0..max_units {
            let mut unit = 0u16;
            let mut read = 0usize;
            // SAFETY: ReadProcessMemory probes each host-owned UTF-16 code unit
            // in this process and reports invalid/unreadable addresses instead
            // of dereferencing a borrowed pointer directly.
            let ok = unsafe {
                ReadProcessMemory(
                    process,
                    (pointer as *const u16).add(index).cast(),
                    (&mut unit as *mut u16).cast(),
                    2,
                    &mut read,
                )
            };
            if ok == 0 || read != 2 {
                return Err(host_unavailable(
                    "IDE returned an unreadable borrowed string",
                ));
            }
            if unit == 0 {
                return String::from_utf16(&units)
                    .map_err(|_| host_unavailable("IDE returned invalid UTF-16"));
            }
            units.push(unit);
        }
        Err(host_unavailable(
            "IDE string exceeded the documented copy bound",
        ))
    }

    pub(super) fn project(handles: &HostHandles) -> Result<ProjectInfo, ToolError> {
        let mut data = Data::zeroed(SET_GET_PROJECT, 0);
        call(handles, &mut data)?;
        if data.v[..3].iter().all(|value| value.is_null()) {
            return Err(host_unavailable(
                "IDE getProject returned no active project",
            ));
        }
        Ok(ProjectInfo {
            name: read_wide(data.v[0], 4096)?,
            file: read_wide(data.v[1], 32768)?,
            directory: read_wide(data.v[2], 32768)?,
        })
    }

    pub(super) fn symbol(
        handles: &HostHandles,
        name: &str,
        location: Option<(&str, i32)>,
    ) -> Result<SymbolInfo, ToolError> {
        let name_wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        let path_wide =
            location.map(|(path, _)| path.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
        let has_location = location.is_some();
        let record_slot = symbol_record_slot(has_location);
        let mut data = Data::zeroed(
            if has_location { 4 } else { 3 },
            location.map_or(0, |(_, line)| line),
        );
        if let Some(path) = path_wide.as_ref() {
            data.v[0] = path.as_ptr() as *mut c_void;
            data.v[1] = name_wide.as_ptr() as *mut c_void;
        } else {
            data.v[0] = name_wide.as_ptr() as *mut c_void;
        }
        let host_result = call(handles, &mut data)?;
        let record = decode_symbol_record_result(&data, host_result, record_slot)?;
        Ok(SymbolInfo {
            kind: record.kind,
            line: record.line,
            column: record.column,
            end_column: record.end_column,
            extra1: record.extra1,
            extra2: record.extra2,
            name: read_wide(record.name, 4096)?,
            alias: read_wide(record.alias, 4096)?,
            file: read_wide(record.file, 32768)?,
        })
    }

    pub(super) fn active_editor(
        handles: &HostHandles,
    ) -> Result<Option<(String, *mut c_void)>, ToolError> {
        let mut data = Data::zeroed(SET_GET_CODE_EDITOR, 0);
        call(handles, &mut data)?;
        if data.v[1].is_null() {
            return Ok(None);
        }
        Ok(Some((read_wide(data.v[0], 32768)?, data.v[1])))
    }

    pub(super) fn editor_text(
        editor: HostElement,
        max_chars: usize,
    ) -> Result<EditorText, ToolError> {
        let cap = max_chars.min(i32::MAX as usize - 1);
        let length: i32 = xcgui_call!(
            "XEdit_GetLength",
            unsafe extern "system" fn(*mut c_void) -> i32,
            editor.0
        );
        if length < 0 {
            return Err(host_unavailable("XCGUI returned an invalid editor length"));
        }
        let wanted = (length as usize).min(cap);
        if wanted > MAX_EDITOR_TEXT_UNITS {
            return Err(host_unavailable(
                "XCGUI editor text exceeds the 32 Mi UTF-16-unit read limit",
            ));
        }
        let capacity = wanted
            .checked_add(1)
            .ok_or_else(|| host_unavailable("XCGUI editor length overflowed"))?;
        let mut text = Vec::new();
        text.try_reserve_exact(capacity).map_err(|_| {
            ToolError::new(
                ErrorKind::OperationFailed,
                "could not allocate a bounded XCGUI editor text snapshot",
                xcmcp_core::RetrySafety::SafeToRetry,
            )
        })?;
        text.resize(capacity, 0u16);
        let got: i32 = xcgui_call!(
            "XEdit_GetText",
            unsafe extern "system" fn(*mut c_void, *mut u16, i32) -> i32,
            editor.0,
            text.as_mut_ptr(),
            text.len() as i32
        );
        if got < 0 || got as usize > wanted {
            return Err(host_unavailable("XCGUI editor text read failed"));
        }
        text.truncate(got as usize);
        Ok(EditorText {
            text: String::from_utf16(&text)
                .map_err(|_| host_unavailable("XCGUI editor returned invalid UTF-16"))?,
            length,
            rows: xcgui_call!(
                "XEdit_GetRowCount",
                unsafe extern "system" fn(*mut c_void) -> i32,
                editor.0
            ),
            truncated: length as usize > cap,
        })
    }

    pub(super) fn module_info(
        handles: &HostHandles,
        lookup: ModuleLookup<'_>,
    ) -> Result<ModuleInfo, ToolError> {
        let mut storage = Vec::new();
        let mut data = Data::zeroed(SET_MODULE_INFO, 0);
        match lookup {
            ModuleLookup::Path(path) => {
                storage.push(path.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
                data.v[0] = storage[0].as_ptr() as *mut c_void;
            }
            ModuleLookup::FileName(name) => {
                storage.push(name.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
                data.v[1] = storage[0].as_ptr() as *mut c_void;
            }
            ModuleLookup::ModuleAuthor { module, author } => {
                storage.push(module.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
                storage.push(author.encode_utf16().chain(Some(0)).collect::<Vec<_>>());
                data.v[2] = storage[0].as_ptr() as *mut c_void;
                data.v[3] = storage[1].as_ptr() as *mut c_void;
            }
        }
        if call(handles, &mut data)? == 0 {
            return Err(ToolError::new(
                ErrorKind::OperationFailed,
                "IDE module was not found",
                xcmcp_core::RetrySafety::SafeToRetry,
            ));
        }
        Ok(ModuleInfo {
            path: read_wide(data.v[0], 32768)?,
            name: read_wide(data.v[1], 4096)?,
            module: read_wide(data.v[2], 4096)?,
            author: read_wide(data.v[3], 4096)?,
            version: read_wide(data.v[4], 256)?,
            date: read_wide(data.v[5], 256)?,
            note: read_wide(data.v[6], 4096)?,
            md5: read_wide(data.v[7], 256)?,
        })
    }

    pub(super) fn import_file(
        handles: &HostHandles,
        path: &str,
        open: bool,
    ) -> Result<(), ToolError> {
        let wide: Vec<u16> = path.encode_utf16().chain(Some(0)).collect();
        let mut data = Data::zeroed(SET_IMPORT_FILE, 0);
        data.v[0] = wide.as_ptr() as *mut c_void;
        data.v[1] = open as usize as *mut c_void;
        if call(handles, &mut data)? == 0 {
            return Err(ToolError::new(
                ErrorKind::OperationFailed,
                "IDE importFile failed",
                xcmcp_core::RetrySafety::OutcomeUnknown,
            ));
        }
        Ok(())
    }

    pub(super) fn send_menu_command(
        handles: &HostHandles,
        command: MenuCommand,
    ) -> Result<(), ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        let hwnd = main_window(handles.main_frame)?;
        // These IDs, direct-child menu bar lookup, object type 31 and event 59
        // are the measured 2026-11-27 path recorded in doc/abi.md/source tools.
        let count: i32 = xcgui_call!(
            "XWnd_GetChildCount",
            unsafe extern "system" fn(*mut c_void) -> i32,
            handles.main_frame
        );
        if !(0..=512).contains(&count) {
            return Err(host_unavailable("IDE main window child count is invalid"));
        }
        let mut menu_bar: *mut c_void = core::ptr::null_mut();
        for index in 0..count {
            let child: *mut c_void = xcgui_call!(
                "XWnd_GetChildByIndex",
                unsafe extern "system" fn(*mut c_void, i32) -> *mut c_void,
                handles.main_frame,
                index
            );
            let is_element: i32 = if child.is_null() {
                0
            } else {
                xcgui_call!(
                    "XC_IsHELE",
                    unsafe extern "system" fn(*mut c_void) -> i32,
                    child
                )
            };
            let object_type: i32 = if is_element == 0 {
                0
            } else {
                xcgui_call!(
                    "XC_GetObjectType",
                    unsafe extern "system" fn(*mut c_void) -> i32,
                    child
                )
            };
            if is_element != 0 && object_type == 31 {
                if !menu_bar.is_null() {
                    return Err(host_unavailable("IDE has ambiguous direct menu bars"));
                }
                menu_bar = child;
            }
        }
        if menu_bar.is_null() {
            return Err(host_unavailable("IDE menu bar was not found"));
        }
        let id = match command {
            MenuCommand::SaveAll => 0x16E,
            MenuCommand::Build => 0x171,
            MenuCommand::Rebuild => 0x174,
            MenuCommand::BuildAll => 0x172,
        };
        let _ = hwnd;
        // The C++ baseline intentionally ignores the event-handler return; the
        // return is not documented as an acceptance/success signal.
        let _: i32 = xcgui_call!(
            "XEle_SendEvent",
            unsafe extern "system" fn(*mut c_void, i32, usize, isize) -> i32,
            menu_bar,
            59,
            id as usize,
            0
        );
        Ok(())
    }

    pub(super) fn post_key_command(
        handles: &HostHandles,
        command: KeyCommand,
    ) -> Result<(), ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        let hwnd = main_window(handles.main_frame)?;
        let key = match command {
            KeyCommand::Build => 0x76u32,
        };
        let down = unsafe { PostMessageW(hwnd, 0x0100, key as usize, 1) } != 0;
        let up = unsafe { PostMessageW(hwnd, 0x0101, key as usize, 0xC0000001u32 as isize) } != 0;
        if !down || !up {
            return Err(ToolError::new(
                ErrorKind::OperationFailed,
                "IDE key event could not be queued",
                xcmcp_core::RetrySafety::OutcomeUnknown,
            ));
        }
        Ok(())
    }

    pub(super) fn set_caret(
        handles: &HostHandles,
        element: *mut c_void,
        line: i32,
        column: i32,
    ) -> Result<bool, ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        if element.is_null() {
            return Ok(false);
        }
        Ok(xcgui_call!(
            "XEdit_SetCurPosEx",
            unsafe extern "system" fn(*mut c_void, i32, i32) -> i32,
            element,
            line,
            column
        ) != 0)
    }

    pub(super) fn build(handles: &HostHandles) -> Result<BuildResult, ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }

        let main_frame_identity = handles.main_frame as usize as u64;
        let (hwnd, main_frame_is_window) = match main_window(handles.main_frame) {
            Ok(hwnd) => (hwnd, true),
            Err(_) => (std::ptr::null_mut(), false),
        };
        let mut sent = false;
        if main_frame_is_window {
            let down = unsafe { PostMessageW(hwnd, 0x0100, 0x76, 1) } != 0;
            let up = unsafe { PostMessageW(hwnd, 0x0101, 0x76, 0xC0000001u32 as isize) } != 0;
            sent = down && up;
        }
        Ok(BuildResult {
            sent,
            main_frame_identity,
            hwnd_identity: hwnd as usize as u64,
            main_frame_is_window,
        })
    }

    pub(super) fn main_window(main_frame: *mut c_void) -> Result<*mut c_void, ToolError> {
        // SAFETY: The frame is the live XCGUI handle captured at initialization.
        let hwnd: *mut c_void = xcgui_call!(
            "XWnd_GetHWND",
            unsafe extern "system" fn(*mut c_void) -> *mut c_void,
            main_frame
        );
        let mut pid = 0;
        // SAFETY: Win32 functions validate the HWND and write one u32 PID.
        let valid = !hwnd.is_null()
            && unsafe { IsWindow(hwnd) } != 0
            && unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } != 0
            && pid == unsafe { GetCurrentProcessId() };
        if valid {
            Ok(hwnd)
        } else {
            Err(host_unavailable(
                "IDE main window is invalid or belongs to another process",
            ))
        }
    }

    pub(super) fn log(handles: &HostHandles, message: &str) -> Result<(), ToolError> {
        let _guard = handles
            .call_lock
            .lock()
            .map_err(|_| host_unavailable("IDE host call lock is unavailable"))?;
        if !handles.active.load(std::sync::atomic::Ordering::Acquire) {
            return Err(host_unavailable("IDE host is shutting down"));
        }
        let wide: Vec<u16> = message.encode_utf16().chain(Some(0)).collect();
        let mut data = Data::zeroed(2, 0);
        data.v[0] = wide.as_ptr() as *mut c_void;
        // SAFETY: The UTF-16 buffer and Data live for the synchronous call; type
        // 2 is the measured debug_addString ABI branch.
        unsafe { boundary::invoke(handles.fun_set, &mut data) };
        Ok(())
    }

    #[cfg(test)]
    mod parse_count_tests {
        use super::*;
        use std::sync::Arc;
        use xcmcp_core::Cancellation;

        struct Memory {
            status: ParseCountStatus,
            validate_result: Result<(), String>,
            write_result: Result<(), String>,
            read_result: Result<i32, String>,
            current: i32,
            writes: usize,
            cancellation_after_write: Option<Arc<Cancellation>>,
        }

        impl ParseCountMemory for Memory {
            fn status(&mut self) -> ParseCountStatus {
                self.status.clone()
            }

            fn validate_for_write(&mut self) -> Result<(), String> {
                self.validate_result.clone()
            }

            fn write_zero(&mut self) -> Result<(), String> {
                self.writes += 1;
                // A failed process write may still have partially changed the
                // destination, so the injected boundary mutates before it can
                // report a failure.
                self.current = 0;
                if let Some(cancellation) = &self.cancellation_after_write {
                    cancellation.cancel();
                }
                self.write_result.clone()
            }

            fn readback(&mut self) -> Result<i32, String> {
                self.read_result.clone().map(|_| self.current)
            }
        }

        fn eligible_memory() -> Memory {
            Memory {
                status: ParseCountStatus {
                    count: Some(41),
                    image_tag: VALID_PARSE_IMAGE_TAG.into(),
                    writable: true,
                    block_reason: None,
                },
                validate_result: Ok(()),
                write_result: Ok(()),
                read_result: Ok(0),
                current: 41,
                writes: 0,
                cancellation_after_write: None,
            }
        }

        fn context(cancellation: &Cancellation) -> ToolContext<'_> {
            ToolContext {
                cancellation,
                deadline: None,
            }
        }

        #[test]
        fn validated_parse_count_reset_writes_and_reads_back_zero() {
            let cancellation = Cancellation::default();
            let mut memory = eligible_memory();

            let result = reset_parse_count_with(&mut memory, &context(&cancellation)).unwrap();

            assert_eq!(memory.writes, 1);
            assert_eq!(result.before, Some(41));
            assert_eq!(result.after, Some(0));
            assert!(result.wrote);
            assert_eq!(result.image_tag, VALID_PARSE_IMAGE_TAG);
        }

        #[test]
        fn wrong_image_is_refused_without_mutation() {
            let cancellation = Cancellation::default();
            let mut memory = eligible_memory();
            memory.status = ParseCountStatus {
                count: None,
                image_tag: "ts=00000000,image=1000".into(),
                writable: false,
                block_reason: Some("IDE image is not the validated parse-count build".into()),
            };

            let result = reset_parse_count_with(&mut memory, &context(&cancellation)).unwrap();

            assert!(!result.wrote);
            assert_eq!(memory.current, 41);
            assert_eq!(memory.writes, 0);
            assert!(result.block_reason.unwrap().contains("not the validated"));
        }

        #[test]
        fn changed_page_protection_is_refused_before_write() {
            let cancellation = Cancellation::default();
            let mut memory = eligible_memory();
            memory.validate_result = Err("parse-count memory is not writable".into());

            let result = reset_parse_count_with(&mut memory, &context(&cancellation)).unwrap();

            assert!(!result.wrote);
            assert_eq!(memory.current, 41);
            assert_eq!(memory.writes, 0);
            assert_eq!(
                result.block_reason.as_deref(),
                Some("parse-count memory is not writable")
            );
        }

        #[test]
        fn cancellation_after_possible_write_is_outcome_unknown() {
            let cancellation = Arc::new(Cancellation::default());
            let mut memory = eligible_memory();
            memory.cancellation_after_write = Some(Arc::clone(&cancellation));

            let error = reset_parse_count_with(&mut memory, &context(&cancellation)).unwrap_err();

            assert_eq!(memory.current, 0);
            assert_eq!(memory.writes, 1);
            assert_eq!(error.kind, ErrorKind::Cancelled);
            assert_eq!(error.retry_safety, xcmcp_core::RetrySafety::OutcomeUnknown);
            assert!(error.message.contains("read the counter before retrying"));
        }

        #[test]
        fn partial_write_and_readback_failures_are_outcome_unknown() {
            let cancellation = Cancellation::default();
            let mut write_failure = eligible_memory();
            write_failure.write_result = Err("WriteProcessMemory returned a short write".into());
            let error =
                reset_parse_count_with(&mut write_failure, &context(&cancellation)).unwrap_err();
            assert_eq!(write_failure.current, 0);
            assert_eq!(write_failure.writes, 1);
            assert_eq!(error.retry_safety, xcmcp_core::RetrySafety::OutcomeUnknown);

            let mut read_failure = eligible_memory();
            read_failure.read_result = Err("ReadProcessMemory failed".into());
            let error =
                reset_parse_count_with(&mut read_failure, &context(&cancellation)).unwrap_err();
            assert_eq!(read_failure.current, 0);
            assert_eq!(read_failure.writes, 1);
            assert_eq!(error.retry_safety, xcmcp_core::RetrySafety::OutcomeUnknown);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, size_of};
    use xcmcp_core::Cancellation;

    unsafe extern "system" fn unused_fun_set(_data: *mut Data) -> i32 {
        panic!("host must not be called without a UI dispatcher")
    }

    fn test_context<'a>(cancellation: &'a Cancellation) -> ToolContext<'a> {
        ToolContext {
            cancellation,
            deadline: Some(std::time::Instant::now() + std::time::Duration::from_secs(1)),
        }
    }

    #[test]
    fn plugin_lifecycle_log_appends_utf8_lines_and_flattens_newlines() {
        let directory = std::env::temp_dir().join(format!(
            "xcmcp-plugin-log-{}-{:?}",
            std::process::id(),
            std::thread::current().id()
        ));
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("xc_mcp_next.log");
        let _ = std::fs::remove_file(&path);

        write_plugin_log_line(&path, "12:34:56.789", "OnPlugInit 工程\r\n启动").unwrap();
        write_plugin_log_line(&path, "12:34:57.001", "OnPlugExit").unwrap();

        let bytes = std::fs::read(&path).unwrap();
        let text = std::str::from_utf8(&bytes).unwrap();
        assert_eq!(
            text,
            "[12:34:56.789] OnPlugInit 工程  启动\n[12:34:57.001] OnPlugExit\n"
        );
        std::fs::remove_file(path).unwrap();
        std::fs::remove_dir(directory).unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn host_paths_use_the_process_image_and_loaded_adapter_module() {
        let paths = host_paths().unwrap();
        let executable = std::env::current_exe().unwrap();
        assert_eq!(paths.ide_root, executable.parent().unwrap());
        assert_eq!(
            std::fs::canonicalize(paths.plugin_file).unwrap(),
            std::fs::canonicalize(executable).unwrap()
        );
    }

    #[cfg(windows)]
    #[test]
    fn parse_count_image_gate_reads_the_current_pe_and_rejects_the_test_executable() {
        let image = abi::image_status();
        assert!(!image.image_tag.is_empty());
        assert!(!image.writable);
        assert!(image
            .block_reason
            .as_deref()
            .is_some_and(|reason| reason.contains("not the validated parse-count build")));

        let status = abi::parse_count_status();
        assert_eq!(status.count, None);
        assert!(!status.writable);
    }

    fn write_record_field<T: Copy>(record_start: *mut u8, offset: usize, value: T) {
        // SAFETY: Callers use the local Data storage beginning at v[1] or v[2],
        // with field offsets that stay within its 48-byte measured record.
        unsafe {
            record_start.add(offset).cast::<T>().write_unaligned(value);
        }
    }

    fn assert_inline_symbol_record(has_location: bool, expected_slot: usize) {
        assert_eq!(size_of::<usize>(), 8, "the measured symbol record is x64");
        assert_eq!(size_of::<SymbolRecord>(), 48);

        let data_type = if has_location { 4 } else { 3 };
        let mut data = Data::zeroed(data_type, 0);
        assert_eq!(symbol_record_slot(has_location), expected_slot);
        data.v[0] = 0x1111usize as *mut _;
        if has_location {
            data.v[1] = 0x2222usize as *mut _;
        }

        let name = 0x1234usize as *const core::ffi::c_void;
        let alias = 0x2345usize as *const core::ffi::c_void;
        let file = 0x3456usize as *const core::ffi::c_void;
        let record_start = core::ptr::addr_of_mut!(data.v[expected_slot]).cast::<u8>();
        write_record_field(record_start, 0x00, 1002_i32);
        write_record_field(record_start, 0x04, 16_i32);
        write_record_field(record_start, 0x08, 19_i32);
        write_record_field(record_start, 0x0c, 7_i32);
        write_record_field(record_start, 0x10, 12_i32);
        write_record_field(record_start, 0x14, -3_i32);
        write_record_field(record_start, 0x18, name);
        write_record_field(record_start, 0x20, alias);
        write_record_field(record_start, 0x28, file);

        assert_eq!(
            symbol_record_start(&data, expected_slot),
            core::ptr::addr_of!(data.v[expected_slot]).cast::<SymbolRecord>()
        );
        assert_eq!(
            read_inline_symbol_record(&data, expected_slot),
            SymbolRecord {
                kind: 1002,
                line: 16,
                column: 19,
                end_column: 7,
                extra1: 12,
                extra2: -3,
                name,
                alias,
                file,
            }
        );
    }

    #[test]
    fn measured_x64_data_layout() {
        if size_of::<usize>() == 8 {
            let data = Data::zeroed(0, 0);
            let base = &data as *const Data as usize;
            assert_eq!(core::ptr::addr_of!(data.r#type) as usize - base, 0);
            assert_eq!(core::ptr::addr_of!(data.id) as usize - base, 4);
            assert_eq!(core::ptr::addr_of!(data.v) as usize - base, 8);
            assert_eq!(align_of::<Data>(), 8);
            assert_eq!(size_of::<Data>(), 256);
        }
    }

    #[test]
    fn pane_diagnostic_preserves_the_cpp_grouping_and_byte_order() {
        let mut data = Data::zeroed(SET_GET_HELE, PANE_OUTPUT_DEBUG_EDIT);
        data.v[0] = 0x29eusize as *mut _;
        assert_eq!(
            pane_dump(&data),
            format!(
                "060000004D040000 9E02000000000000 {}",
                "0000000000000000 ".repeat(14)
            )
        );
    }

    #[test]
    fn slots_are_bounds_checked_and_initialized_null() {
        let mut data = Data::zeroed(6, PANE_OUTPUT_DEBUG_EDIT);
        assert!(data.v.iter().all(|value| value.is_null()));
        assert!(data.put(30, 1usize as *mut _));
        assert_eq!(data.get(30), Some(1usize as *mut _));
        assert!(!data.put(31, core::ptr::null_mut()));
        assert_eq!(data.get(31), None);
    }

    #[test]
    fn type3_symbol_decodes_inline_record_at_v1() {
        assert_inline_symbol_record(false, 1);
    }

    #[test]
    fn type4_symbol_decodes_inline_record_at_v2() {
        assert_inline_symbol_record(true, 2);
    }

    #[test]
    fn zero_kind_and_line_with_name_is_a_found_inline_record() {
        assert_eq!(size_of::<usize>(), 8, "the measured symbol record is x64");

        for (has_location, input_type, mutated_type) in [(false, 3, 4), (true, 4, 3)] {
            let record_slot = symbol_record_slot(has_location);
            let mut data = Data::zeroed(input_type, 0);
            let name = 0x1234usize as *const core::ffi::c_void;
            let record_start = core::ptr::addr_of_mut!(data.v[record_slot]).cast::<u8>();
            write_record_field(record_start, 0x00, 0_i32);
            write_record_field(record_start, 0x04, 0_i32);
            write_record_field(record_start, 0x18, name);

            // The host may change the input fields; slot selection must remain
            // tied to the requested lookup operation, not this output value.
            data.r#type = mutated_type;
            let record = decode_symbol_record_result(&data, 1, record_slot).unwrap();

            assert_eq!(record.kind, 0);
            assert_eq!(record.line, 0);
            assert_eq!(record.name, name);
            assert_eq!(
                decode_symbol_record_result(&data, 0, record_slot)
                    .unwrap_err()
                    .kind,
                ErrorKind::OperationFailed
            );
        }
    }

    #[test]
    fn host_calls_stay_unavailable_without_a_real_dispatcher() {
        let handles = unsafe {
            HostHandles::from_init(
                unused_fun_set as *mut core::ffi::c_void,
                1usize as *mut _,
                3,
            )
            .unwrap()
        };
        let host = HostContextHandle::new(handles, None);
        let cancellation = Cancellation::default();
        let context = test_context(&cancellation);
        let error = host.project(&context).unwrap_err();
        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert_eq!(
            host.import_file("C:\\test.xc", true, &context)
                .unwrap_err()
                .kind,
            ErrorKind::HostUnavailable
        );
        assert_eq!(
            host.send_menu_command(MenuCommand::Build, &context)
                .unwrap_err()
                .kind,
            ErrorKind::HostUnavailable
        );
    }
}
