use super::project::Project;
use super::{
    bool_arg, canonical_path, host_unavailable, invalid, operation, path_text, read_bytes,
    read_text, sha256, str_arg, unique, with_project, write_atomic, Call, MAX_FILE_BYTES,
};
use serde_json::{json, Value};
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};
use xcmcp_core::{ErrorKind, RetrySafety, ToolError};

const MAX_PROCESS_OUTPUT: usize = 4 * 1024 * 1024;

pub(super) fn uses_process_dry_run_plan(tool: &str) -> bool {
    matches!(
        tool,
        "xcide_build" | "xcide_runtime_run" | "xcide_runtime_test" | "xcide_ide_call"
    )
}

pub(super) type PrivateInstance = (String, std::sync::Arc<std::sync::Mutex<PrivateIde>>);
type OutputReader = thread::JoinHandle<Result<CapturedOutput, ToolError>>;

struct OutputReaders {
    stdout: OutputReader,
    stderr: OutputReader,
}

#[derive(Default)]
pub(super) struct OwnedState {
    jobs: std::collections::BTreeMap<
        u64,
        std::sync::Arc<xcmcp_host_win::workspace_native::ProcessTree>,
    >,
    private_instances:
        std::collections::BTreeMap<String, std::sync::Arc<std::sync::Mutex<PrivateIde>>>,
    output_readers: std::collections::BTreeMap<u64, Vec<OutputReaders>>,
    http_cancellations:
        std::collections::BTreeMap<u64, xcmcp_host_win::workspace_native::PrivateHttpCancellation>,
}

impl OwnedState {
    pub(super) fn register(
        &mut self,
        id: u64,
        tree: std::sync::Arc<xcmcp_host_win::workspace_native::ProcessTree>,
    ) {
        self.jobs.insert(id, tree);
    }

    pub(super) fn unregister(&mut self, id: u64) {
        self.jobs.remove(&id);
    }

    pub(super) fn register_output_readers(
        &mut self,
        id: u64,
        stdout: OutputReader,
        stderr: OutputReader,
    ) {
        self.output_readers
            .entry(id)
            .or_default()
            .push(OutputReaders { stdout, stderr });
    }

    pub(super) fn finish_output_process(
        &mut self,
        id: u64,
    ) -> Result<(CapturedOutput, CapturedOutput), ToolError> {
        if let Some(tree) = self.jobs.get(&id) {
            tree.terminate()?;
            tree.wait_terminated(5000)?;
        }
        let readers = self.output_readers.remove(&id);
        let mut output = None;
        let mut first_error = None;
        if let Some(readers) = readers {
            for readers in readers {
                match join_output_readers(readers) {
                    Ok(joined) if output.is_none() => output = Some(joined),
                    Ok(_) => {}
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
        }
        self.jobs.remove(&id);
        if let Some(error) = first_error {
            return Err(error);
        }
        output.ok_or_else(|| operation("Runtime output readers are unavailable"))
    }

    pub(super) fn register_http_cancellation(
        &mut self,
        id: u64,
        cancellation: xcmcp_host_win::workspace_native::PrivateHttpCancellation,
    ) -> Result<(), ToolError> {
        if !self.jobs.contains_key(&id) {
            return Err(operation("Private IDE process ownership is unavailable"));
        }
        self.http_cancellations.insert(id, cancellation);
        Ok(())
    }

    pub(super) fn unregister_http_cancellation(&mut self, id: u64) {
        self.http_cancellations.remove(&id);
    }

    pub(super) fn cancel_http_requests(&self) {
        for cancellation in self.http_cancellations.values() {
            cancellation.cancel();
        }
    }

    pub(super) fn insert_private(
        &mut self,
        key: String,
        ide: std::sync::Arc<std::sync::Mutex<PrivateIde>>,
    ) -> Result<(), ToolError> {
        if self.private_instances.contains_key(&key) {
            return Err(operation("Private IDE session directory is already owned"));
        }
        self.private_instances.insert(key, ide);
        Ok(())
    }

    pub(super) fn private_instances(&self) -> Vec<PrivateInstance> {
        self.private_instances
            .iter()
            .map(|(key, ide)| (key.clone(), ide.clone()))
            .collect()
    }

    pub(super) fn private_instance(
        &self,
        key: &str,
    ) -> Option<std::sync::Arc<std::sync::Mutex<PrivateIde>>> {
        self.private_instances.get(key).cloned()
    }

    pub(super) fn remove_private(
        &mut self,
        key: &str,
    ) -> Option<std::sync::Arc<std::sync::Mutex<PrivateIde>>> {
        self.private_instances.remove(key)
    }

    pub(super) fn finish_shutdown(&mut self) -> Result<(), ToolError> {
        let mut first_error = None;
        let reader_ids = self.output_readers.keys().copied().collect::<Vec<_>>();
        for id in reader_ids {
            if let Err(error) = self.finish_output_process(id) {
                first_error.get_or_insert(error);
            }
        }
        let private_processes = self
            .jobs
            .iter()
            .filter(|(id, _)| !self.output_readers.contains_key(id))
            .map(|(id, tree)| (*id, tree.clone()))
            .collect::<Vec<_>>();
        for (id, tree) in private_processes {
            match tree.terminate() {
                Ok(()) => {
                    self.jobs.remove(&id);
                }
                Err(error) => {
                    first_error.get_or_insert(error);
                }
            }
        }
        let instances = self.private_instances();
        for (key, instance) in instances {
            match instance.lock() {
                Ok(mut ide) => {
                    let process_owner_id = ide.process_owner_id;
                    match ide.terminate_for_cleanup("terminated") {
                        Ok(()) => {
                            self.forget_reaped_private(&key, &instance, process_owner_id);
                        }
                        Err(error) => {
                            first_error.get_or_insert(error);
                        }
                    }
                }
                Err(_) => {
                    first_error.get_or_insert(operation("Private IDE state is unavailable"));
                }
            }
        }
        if let Some(error) = first_error {
            Err(error)
        } else {
            Ok(())
        }
    }

    fn forget_reaped_private(
        &mut self,
        key: &str,
        expected: &std::sync::Arc<std::sync::Mutex<PrivateIde>>,
        process_owner_id: u64,
    ) {
        if self
            .private_instances
            .get(key)
            .is_some_and(|current| std::sync::Arc::ptr_eq(current, expected))
        {
            self.private_instances.remove(key);
            self.jobs.remove(&process_owner_id);
        }
    }

    pub(super) fn shutdown(&mut self) -> Result<(), ToolError> {
        self.cancel_http_requests();
        let jobs = self.jobs.values().cloned().collect::<Vec<_>>();
        let mut first_error = None;
        for tree in jobs {
            if let Err(error) = tree.terminate() {
                first_error.get_or_insert(error);
            }
        }
        if let Some(error) = first_error {
            Err(error)
        } else {
            Ok(())
        }
    }
}

fn join_output_readers(
    readers: OutputReaders,
) -> Result<(CapturedOutput, CapturedOutput), ToolError> {
    let stdout = readers.stdout.join();
    let stderr = readers.stderr.join();
    let stdout = stdout.map_err(|_| operation("Runtime stdout reader did not finish"))?;
    let stderr = stderr.map_err(|_| operation("Runtime stderr reader did not finish"))?;
    Ok((stdout?, stderr?))
}

pub(super) fn start_idle_reaper(
    state: std::sync::Weak<std::sync::Mutex<OwnedState>>,
    stop: std::sync::Arc<(std::sync::Mutex<bool>, std::sync::Condvar)>,
) -> Result<thread::JoinHandle<()>, ToolError> {
    thread::Builder::new()
        .name("xcide-private-ide-reaper".to_owned())
        .spawn(move || loop {
            let stopped = match stop.0.lock() {
                Ok(stopped) => stopped,
                Err(_) => return,
            };
            let (stopped, _) = match stop.1.wait_timeout(stopped, Duration::from_millis(500)) {
                Ok(state) => state,
                Err(_) => return,
            };
            if *stopped {
                return;
            }
            drop(stopped);

            let Some(state) = state.upgrade() else {
                return;
            };
            let instances = match state.lock() {
                Ok(state) => state.private_instances(),
                Err(_) => return,
            };
            for (key, instance) in instances {
                let Ok(mut ide) = instance.try_lock() else {
                    continue;
                };
                if !ide.expired() {
                    continue;
                }
                let process_owner_id = ide.process_owner_id;
                let cleanup = ide.reap_expired();
                let finished = ide.cleaned;
                if cleanup.is_err() && !finished {
                    // Keep the dead instance owned so an explicit stop or
                    // adapter shutdown can retry cleanup without hot-looping.
                    ide.touched = Instant::now();
                }
                drop(ide);
                if finished {
                    if let Ok(mut state) = state.lock() {
                        state.forget_reaped_private(&key, &instance, process_owner_id);
                    }
                }
            }
        })
        .map_err(|_| operation("Workspace idle reaper could not be started"))
}

pub(super) struct PrivateIde {
    base: PathBuf,
    registry: PathBuf,
    state_directory: Option<PathBuf>,
    project: PathBuf,
    desktop: xcmcp_host_win::workspace_native::PrivateDesktop,
    child: xcmcp_host_win::workspace_native::OwnedChild,
    identity: Value,
    touched: Instant,
    idle_timeout: Duration,
    process_owner_id: u64,
    junctions: Vec<PathBuf>,
    cleaned: bool,
}

impl PrivateIde {
    fn start(
        call: &Call<'_>,
        project: &Path,
        state_directory: Option<PathBuf>,
        idle_timeout: Duration,
        startup_timeout: Duration,
    ) -> Result<Self, ToolError> {
        let _active_process = call.owner.active_process()?;
        call.check()?;
        let plugin = xcmcp_host_win::host_paths()?.plugin_file;
        let base = std::env::temp_dir().join(format!("xcmcp-native-{}", unique()));
        let mut junctions = Vec::new();
        stage_private_installation(call, &base, project, &plugin, &mut junctions)?;
        let desktop = match xcmcp_host_win::workspace_native::PrivateDesktop::create() {
            Ok(desktop) => desktop,
            Err(error) => {
                cleanup_private(&base, &junctions)?;
                return Err(error);
            }
        };
        let registry = base.join("registry");
        let executable = base.join("炫彩IDE.exe");
        let environment = vec![
            ("XC_MCP_PORT".to_owned(), std::ffi::OsString::from("0")),
            (
                "XC_MCP_INSTANCE_DIR".to_owned(),
                registry.as_os_str().to_os_string(),
            ),
            (
                "LOCALAPPDATA".to_owned(),
                base.join("user").as_os_str().to_os_string(),
            ),
            (
                "XC_IDE_ROOT".to_owned(),
                call.ide.as_os_str().to_os_string(),
            ),
        ];
        let mut child = match xcmcp_host_win::workspace_native::OwnedChild::spawn(
            &executable,
            &[path_text(project)],
            &base,
            desktop.name(),
            &environment,
            false,
            false,
        ) {
            Ok(child) => child,
            Err(error) => {
                cleanup_private(&base, &junctions)?;
                return Err(error);
            }
        };
        let process_owner_id = match call.owner.register_process(child.process_tree()) {
            Ok(id) => id,
            Err(error) => {
                if let Err(cleanup) = child.terminate() {
                    return Err(outcome_unknown(format!(
                        "Private IDE startup raced shutdown and could not reap its process: {}",
                        cleanup.message
                    )));
                }
                cleanup_private(&base, &junctions)?;
                return Err(error);
            }
        };
        let mut ide = Self {
            base,
            registry,
            state_directory,
            project: project.to_path_buf(),
            desktop,
            child,
            identity: Value::Null,
            touched: Instant::now(),
            idle_timeout,
            process_owner_id,
            junctions,
            cleaned: false,
        };
        if let Err(error) = ide.wait_ready(call, startup_timeout) {
            let cleanup = ide.child.terminate();
            if let Err(cleanup) = cleanup {
                return Err(outcome_unknown(format!(
                    "Private IDE did not start and could not be reaped: {}",
                    cleanup.message
                )));
            }
            call.owner.unregister_process(ide.process_owner_id);
            return Err(error);
        }
        Ok(ide)
    }

    fn wait_ready(&mut self, call: &Call<'_>, timeout: Duration) -> Result<(), ToolError> {
        let deadline = Instant::now() + timeout;
        let mut last_error = "MCP instance record is not ready".to_owned();
        while Instant::now() < deadline {
            call.check()?;
            if self.child.pump(100, false)? {
                return Err(operation(format!(
                    "Private IDE exited during startup (0x{:08X})",
                    self.child.exit_code()
                )));
            }
            if self.registry.is_dir() {
                let entries = fs::read_dir(&self.registry)
                    .map_err(|_| operation("Private IDE registry cannot be read"))?;
                for entry in entries {
                    call.check()?;
                    let entry = entry
                        .map_err(|_| operation("Private IDE registry entry cannot be read"))?;
                    if entry
                        .path()
                        .extension()
                        .and_then(|extension| extension.to_str())
                        != Some("json")
                    {
                        continue;
                    }
                    let record_bytes = match read_bytes(&entry.path(), MAX_FILE_BYTES) {
                        Ok(bytes) => bytes,
                        Err(error) => {
                            last_error = error.message;
                            continue;
                        }
                    };
                    let record: Value = match serde_json::from_slice(&record_bytes) {
                        Ok(record) => record,
                        Err(_) => {
                            last_error = "Private IDE instance record is invalid JSON".to_owned();
                            continue;
                        }
                    };
                    if record.get("pid").and_then(Value::as_u64)
                        != Some(u64::from(self.child.pid()))
                    {
                        continue;
                    }
                    let port = record
                        .get("port")
                        .and_then(Value::as_u64)
                        .and_then(|port| u16::try_from(port).ok())
                        .filter(|port| *port != 0);
                    let instance_id = record.get("instanceId").and_then(Value::as_str);
                    let (Some(port), Some(instance_id)) = (port, instance_id) else {
                        last_error =
                            "Private IDE instance record has no valid port or identity".to_owned();
                        continue;
                    };
                    match xcmcp_host_win::workspace_native::private_http_request(
                        port,
                        "/health",
                        instance_id,
                        None,
                        1000,
                    ) {
                        Ok(health_bytes) => {
                            let health: Value = match serde_json::from_slice(&health_bytes) {
                                Ok(health) => health,
                                Err(_) => {
                                    last_error =
                                        "Private IDE health response is invalid JSON".to_owned();
                                    continue;
                                }
                            };
                            let health_project = health
                                .get("projectFile")
                                .and_then(Value::as_str)
                                .map(Path::new)
                                .map(canonical_path)
                                .transpose()?;
                            if health.get("pid").and_then(Value::as_u64)
                                == Some(u64::from(self.child.pid()))
                                && health.get("instanceId").and_then(Value::as_str)
                                    == Some(instance_id)
                                && health_project
                                    .as_deref()
                                    .is_some_and(|path| super::same_path(path, &self.project))
                            {
                                self.identity = health;
                                self.touched = Instant::now();
                                return Ok(());
                            }
                            last_error =
                                "Private IDE health identity does not match its selected project"
                                    .to_owned();
                        }
                        Err(error) => last_error = error.message,
                    }
                }
            }
        }
        Err(operation(format!(
            "Private IDE startup timed out: {last_error}"
        )))
    }

    fn invoke(
        &mut self,
        call: &Call<'_>,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<Value, ToolError> {
        call.check()?;
        if self.child.pump(0, false)? {
            return Err(operation("Private IDE exited"));
        }
        let port = self
            .identity
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|port| u16::try_from(port).ok())
            .ok_or_else(|| operation("Private IDE has no active MCP port"))?;
        let instance_id = self
            .identity
            .get("instanceId")
            .and_then(Value::as_str)
            .map(str::to_owned)
            .ok_or_else(|| operation("Private IDE has no instance identity"))?;
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        });
        let body = serde_json::to_vec(&request)
            .map_err(|_| operation("Private IDE request could not be encoded"))?;
        self.touched = Instant::now();
        let timeout_ms = timeout.as_millis().min(u128::from(u32::MAX)).max(1) as u32;
        let cancellation = xcmcp_host_win::workspace_native::PrivateHttpCancellation::new();
        call.owner
            .register_http_cancellation(self.process_owner_id, cancellation.clone())?;
        let sender_cancellation = cancellation.clone();
        let sender = thread::Builder::new()
            .name("xcide-private-ide-request".to_owned())
            .spawn(move || {
                xcmcp_host_win::workspace_native::private_http_request_cancellable(
                    port,
                    "/mcp",
                    &instance_id,
                    Some(&body),
                    timeout_ms,
                    &sender_cancellation,
                )
            });
        let sender = match sender {
            Ok(sender) => sender,
            Err(_) => {
                call.owner
                    .unregister_http_cancellation(self.process_owner_id);
                return Err(operation("Private IDE request worker could not be started"));
            }
        };
        let deadline = Instant::now() + timeout;
        let mut failure = None;
        while !sender.is_finished() {
            if let Err(error) = call.check() {
                failure = Some(error);
                break;
            }
            match self.child.pump(20, false) {
                Ok(true) => {
                    failure = Some(operation("Private IDE exited during its tool call"));
                    break;
                }
                Ok(false) => {}
                Err(error) => {
                    failure = Some(error);
                    break;
                }
            }
            if Instant::now() >= deadline {
                failure = Some(ToolError::new(
                    ErrorKind::TimedOut,
                    "Private IDE tool call timed out",
                    RetrySafety::OutcomeUnknown,
                ));
                break;
            }
        }
        if let Some(error) = failure {
            cancellation.cancel();
            let response = sender.join();
            call.owner
                .unregister_http_cancellation(self.process_owner_id);
            let message = match response {
                Ok(Ok(_)) => error.message,
                Ok(Err(response_error)) => format!(
                    "{}; private IDE response ended without a confirmed result: {}",
                    error.message, response_error.message
                ),
                Err(_) => format!(
                    "{}; private IDE request worker panicked before returning a result",
                    error.message
                ),
            };
            return Err(self.abort_after_uncertain_call(ToolError::new(
                error.kind,
                message,
                RetrySafety::OutcomeUnknown,
            )));
        }
        let response = match sender.join() {
            Ok(Ok(response)) => response,
            Ok(Err(error)) => {
                call.owner
                    .unregister_http_cancellation(self.process_owner_id);
                return Err(self.abort_after_uncertain_call(outcome_unknown(format!(
                    "Private IDE response was not received after tool call: {}",
                    error.message
                ))));
            }
            Err(_) => {
                call.owner
                    .unregister_http_cancellation(self.process_owner_id);
                return Err(self.abort_after_uncertain_call(outcome_unknown(
                    "Private IDE request worker panicked before returning a result",
                )));
            }
        };
        call.owner
            .unregister_http_cancellation(self.process_owner_id);
        if let Err(error) = call.check() {
            return Err(self.abort_after_uncertain_call(ToolError::new(
                error.kind,
                error.message,
                RetrySafety::OutcomeUnknown,
            )));
        }
        self.decode_tool_response(&response)
    }

    fn abort_after_uncertain_call(&mut self, error: ToolError) -> ToolError {
        if !self.child.exited() {
            if let Err(terminate_error) = self.child.terminate() {
                return outcome_unknown(format!(
                    "{}; the isolated IDE process could not be reaped: {}",
                    error.message, terminate_error.message
                ));
            }
        }
        if let Err(cleanup_error) = self.terminate_for_cleanup("terminated") {
            return outcome_unknown(format!(
                "{}; private IDE state cleanup failed: {}",
                error.message, cleanup_error.message
            ));
        }
        ToolError::new(error.kind, error.message, RetrySafety::OutcomeUnknown)
    }

    fn invoke_unchecked(
        &mut self,
        tool: &str,
        arguments: &Value,
        timeout: Duration,
    ) -> Result<Value, ToolError> {
        if self.child.pump(0, false)? {
            return Err(operation("Private IDE exited"));
        }
        let port = self
            .identity
            .get("port")
            .and_then(Value::as_u64)
            .and_then(|port| u16::try_from(port).ok())
            .ok_or_else(|| operation("Private IDE has no active MCP port"))?;
        let instance_id = self
            .identity
            .get("instanceId")
            .and_then(Value::as_str)
            .ok_or_else(|| operation("Private IDE has no instance identity"))?;
        let request = json!({
            "jsonrpc": "2.0",
            "id": 1,
            "method": "tools/call",
            "params": {"name": tool, "arguments": arguments},
        });
        let body = serde_json::to_vec(&request)
            .map_err(|_| operation("Private IDE request could not be encoded"))?;
        let response = xcmcp_host_win::workspace_native::private_http_request(
            port,
            "/mcp",
            instance_id,
            Some(&body),
            timeout.as_millis().min(u128::from(u32::MAX)).max(1) as u32,
        )?;
        self.decode_tool_response(&response)
    }

    fn decode_tool_response(&self, response: &[u8]) -> Result<Value, ToolError> {
        let envelope: Value = serde_json::from_slice(response)
            .map_err(|_| operation("Private IDE returned invalid JSON"))?;
        if envelope.get("error").is_some() {
            return Err(operation(format!(
                "Private IDE returned a JSON-RPC error: {}",
                envelope["error"]
            )));
        }
        let result = envelope
            .get("result")
            .ok_or_else(|| operation("Private IDE returned no result"))?;
        let text = result
            .get("content")
            .and_then(Value::as_array)
            .and_then(|content| content.first())
            .and_then(|content| content.get("text"))
            .and_then(Value::as_str)
            .ok_or_else(|| operation("Private IDE returned no tool content"))?;
        let payload: Value = serde_json::from_str(text)
            .map_err(|_| operation("Private IDE tool payload is invalid JSON"))?;
        if result.get("isError").and_then(Value::as_bool) == Some(true) {
            return Err(operation(format!("Private IDE tool failed: {payload}")));
        }
        Ok(payload)
    }

    fn state(&mut self, status: &str) -> Result<Value, ToolError> {
        self.child.pump(0, false)?;
        Ok(json!({
            "status": if self.child.exited() { "stopped" } else { status },
            "pid": self.child.pid(),
            "project": path_text(&self.project),
            "directory": self.state_directory.as_deref().map(path_text).unwrap_or_default(),
            "ide_root": path_text(&self.base),
            "identity": self.identity,
        }))
    }

    fn persist(&mut self, status: &str) -> Result<(), ToolError> {
        let Some(directory) = &self.state_directory else {
            return Ok(());
        };
        let path = directory.join("instance.json");
        let state = self.state(status)?;
        let bytes = serde_json::to_vec_pretty(&state)
            .map_err(|_| operation("Private IDE state could not be encoded"))?;
        write_atomic(&path, &bytes, true)
    }

    fn close(&mut self, call: &Call<'_>) -> Result<(), ToolError> {
        self.close_inner(Some(call))
    }

    fn close_for_reaper(&mut self) -> Result<(), ToolError> {
        self.close_inner(None)
    }

    fn close_inner(&mut self, call: Option<&Call<'_>>) -> Result<(), ToolError> {
        if let Some(call) = call {
            call.check()?;
        }
        if self.child.pump(0, false)? {
            return self.child.terminate();
        }
        let pid = self.child.pid();
        if let (Some(port), Some(instance_id)) = (
            self.identity
                .get("port")
                .and_then(Value::as_u64)
                .and_then(|port| u16::try_from(port).ok()),
            self.identity.get("instanceId").and_then(Value::as_str),
        ) {
            if let Ok(bytes) = xcmcp_host_win::workspace_native::private_http_request(
                port,
                "/health",
                instance_id,
                None,
                1000,
            ) {
                if let Ok(health) = serde_json::from_slice::<Value>(&bytes) {
                    if health.get("pid").and_then(Value::as_u64) == Some(u64::from(pid))
                        && health.get("instanceId").and_then(Value::as_str) == Some(instance_id)
                    {
                        self.identity = health;
                    }
                }
            }
        }
        let reported = self
            .identity
            .get("hwnd")
            .and_then(Value::as_f64)
            .filter(|window| *window > 0.0)
            .map(|window| window as usize as isize);
        let candidates = self.desktop.windows(pid)?;
        let window = reported
            .filter(|reported| candidates.iter().any(|window| window.handle == *reported))
            .or_else(|| {
                (candidates.len() == 1)
                    .then(|| candidates.first().map(|window| window.handle))
                    .flatten()
            })
            .ok_or_else(|| {
                operation("Cannot identify or close private IDE window on its desktop")
            })?;
        if let Some(call) = call {
            call.check()?;
        }
        self.desktop.post_close(window, pid)?;
        let deadline = Instant::now() + Duration::from_secs(15);
        while Instant::now() < deadline {
            if let Some(call) = call {
                call.check()?;
            }
            if self.child.pump(50, false)? {
                return self.child.terminate();
            }
        }
        // A failed read-only diagnostic must not abort the user's private IDE.
        if let Some(call) = call {
            call.check()?;
        }
        let dialogs = self.invoke_unchecked("xc_get_dialogs", &json!({}), Duration::from_secs(1));
        if let Some(call) = call {
            call.check()?;
        }
        Err(operation(format!(
            "Private IDE did not exit normally: {}",
            dialogs.map_or_else(|error| error.message, |value| value.to_string())
        )))
    }

    fn reap_expired(&mut self) -> Result<(), ToolError> {
        let mut status = "stopped";
        if let Err(close_error) = self.close_for_reaper() {
            status = "terminated";
            self.child.terminate().map_err(|terminate_error| {
                outcome_unknown(format!(
                    "Idle private IDE could not be closed or reaped: {}; {}",
                    close_error.message, terminate_error.message
                ))
            })?;
        } else {
            self.child.terminate()?;
        }
        let persist = self.persist(status);
        let cleanup = self.cleanup();
        persist.and(cleanup)
    }

    fn stop(&mut self, call: &Call<'_>) -> Result<Value, ToolError> {
        if let Err(error) = self.close(call) {
            // Leave a full idle interval to resolve a dialog or retry the stop.
            self.touched = Instant::now();
            return Err(error);
        }
        self.persist("stopped")?;
        self.cleanup()?;
        self.state("stopped")
    }

    fn finish_build(&mut self, call: &Call<'_>) -> Result<(), ToolError> {
        // Build instances have no session through which a caller could retry.
        let close = self.close(call);
        if close.is_err() {
            self.child.terminate()?;
        }
        self.cleanup()?;
        close
    }

    fn terminate_for_cleanup(&mut self, status: &str) -> Result<(), ToolError> {
        self.child.terminate()?;
        self.persist(status)?;
        self.cleanup()
    }

    fn expired(&self) -> bool {
        self.touched.elapsed() >= self.idle_timeout
    }

    fn cleanup(&mut self) -> Result<(), ToolError> {
        if self.cleaned {
            return Ok(());
        }
        cleanup_private(&self.base, &self.junctions)?;
        self.cleaned = true;
        Ok(())
    }
}

impl Drop for PrivateIde {
    fn drop(&mut self) {
        let _ = self.child.terminate();
        let _ = self.cleanup();
    }
}

fn stage_private_installation(
    call: &Call<'_>,
    base: &Path,
    project: &Path,
    plugin: &Path,
    junctions: &mut Vec<PathBuf>,
) -> Result<(), ToolError> {
    fs::create_dir(base).map_err(|_| operation("Private IDE directory cannot be created"))?;
    let staged = (|| {
        fs::copy(call.ide.join("炫彩IDE.exe"), base.join("炫彩IDE.exe"))
            .map_err(|_| operation("IDE executable cannot be copied to the private directory"))?;
        let needed = [
            "xcgui.dll",
            "msdia140.dll",
            "msdia140x64.dll",
            "libgcc_s_seh-1.dll",
            "libgfortran-5.dll",
            "libquadmath-0.dll",
            "libwinpthread-1.dll",
            "liblapack.dll",
            "libcrypto-1_1-x64.dll",
            "libssl-1_1-x64.dll",
            "libcurl.dll",
            "libssh2.dll",
            "openblas.dll",
            "onnxruntime.dll",
            "faiss.dll",
        ];
        for entry in fs::read_dir(call.ide)
            .map_err(|_| operation("IDE installation directory cannot be read"))?
        {
            call.check()?;
            let entry = entry.map_err(|_| operation("IDE installation entry cannot be read"))?;
            if entry
                .file_type()
                .map_err(|_| operation("IDE installation entry cannot be read"))?
                .is_file()
                && needed.iter().any(|name| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(name)
                })
            {
                fs::copy(entry.path(), base.join(entry.file_name())).map_err(|_| {
                    operation("IDE dependency cannot be copied to the private directory")
                })?;
            }
        }
        let data = call.ide.join("data");
        fs::create_dir(base.join("data"))
            .map_err(|_| operation("Private IDE data directory cannot be created"))?;
        super::copy_tree(
            &data.join("config"),
            &base.join("data/config"),
            call.context,
        )?;
        let shared = [
            "xc-module",
            "xc-module-dev",
            "vc",
            "template",
            "font",
            "image",
            "theme",
            "svg",
            "xml",
            "tool",
            "skin_black",
            "skin_white",
            "示例",
        ];
        for entry in
            fs::read_dir(&data).map_err(|_| operation("IDE data directory cannot be read"))?
        {
            call.check()?;
            let entry = entry.map_err(|_| operation("IDE data entry cannot be read"))?;
            let metadata = fs::symlink_metadata(entry.path())
                .map_err(|_| operation("IDE data entry cannot be read"))?;
            // A private host installation already uses junctions for its
            // shared assets. Follow only these known directory names.
            if entry.path().is_dir()
                && shared.iter().any(|name| {
                    entry
                        .file_name()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(name)
                })
            {
                let link = base.join("data").join(entry.file_name());
                xcmcp_host_win::workspace_native::create_junction(&link, &entry.path())?;
                junctions.push(link);
            } else if metadata.is_file() {
                fs::copy(entry.path(), base.join("data").join(entry.file_name())).map_err(
                    |_| operation("IDE data file cannot be copied to the private directory"),
                )?;
            }
        }
        let plugin_dir = base.join("data/plug");
        fs::create_dir_all(&plugin_dir)
            .map_err(|_| operation("Private IDE plugin directory cannot be created"))?;
        fs::copy(plugin, plugin_dir.join("plug_xcmcp.dll")).map_err(|_| {
            operation("Loaded workspace plugin cannot be copied to the private IDE")
        })?;

        let config_file = base.join("data/config/config.config");
        let config_bytes = read_bytes(&config_file, MAX_FILE_BYTES)?;
        let mut config = super::xml::parse_xml(&config_bytes, false)?;
        let projects = config.ensure("projects");
        projects.children.clear();
        projects
            .attrs
            .insert("activate".to_owned(), path_text(project));
        let mut item = super::xml::XmlNode::new("item");
        item.attrs.insert("path".to_owned(), path_text(project));
        item.attrs.insert("open".to_owned(), "1".to_owned());
        projects.children.push(item);
        write_atomic(&config_file, config.dump().as_bytes(), true)?;
        fs::create_dir(base.join("user"))
            .map_err(|_| operation("Private IDE user directory cannot be created"))?;
        Ok(())
    })();
    if let Err(error) = staged {
        cleanup_private(base, junctions)?;
        junctions.clear();
        return Err(error);
    }
    Ok(())
}

fn cleanup_private(base: &Path, junctions: &[PathBuf]) -> Result<(), ToolError> {
    if !base
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.starts_with("xcmcp-native-"))
    {
        return Err(ToolError::new(
            ErrorKind::PolicyDenied,
            "Refusing to clean an unrelated private IDE path",
            RetrySafety::NotRetryable,
        ));
    }
    for link in junctions.iter().rev() {
        if link.exists() {
            xcmcp_host_win::workspace_native::remove_junction(link)?;
        }
    }
    if base.exists() {
        fs::remove_dir_all(base)
            .map_err(|_| operation("Private IDE files could not be removed"))?;
    }
    Ok(())
}

pub(super) fn handle(tool: &str, call: super::Call<'_>) -> Result<Value, ToolError> {
    if call.dry_run && uses_process_dry_run_plan(tool) {
        return Ok(dry_run_plan(tool, &call));
    }
    match tool {
        "xcide_build" => build(&call),
        "xcide_runtime_run" => runtime_run(&call),
        "xcide_runtime_test" => runtime_test(&call),
        "xcide_preview_recipes" => Ok(json!({"recipes": [
            {"recipe": "project", "kind": "capture"},
            {"recipe": "executable", "kind": "capture"}
        ]})),
        "xcide_preview_capture" => preview_capture(&call),
        "xcide_preview_latest" => preview_latest(&call),
        "xcide_ide_tools" => ide_tools(),
        "xcide_ide_start" => ide_start(&call),
        "xcide_ide_list" => ide_list(&call),
        "xcide_ide_call" => ide_call(&call),
        "xcide_ide_stop" => ide_stop(&call),
        _ => Err(invalid(format!("Unknown process operation: {tool}"))),
    }
}

fn dry_run_plan(tool: &str, call: &super::Call<'_>) -> Value {
    let mut plan = call
        .arguments
        .clone()
        .into_iter()
        .collect::<serde_json::Map<_, _>>();
    plan.insert(
        "operation".to_owned(),
        Value::String(tool.strip_prefix("xcide_").unwrap_or(tool).to_owned()),
    );
    if let Some(project) = call.project {
        plan.insert("project".to_owned(), Value::String(path_text(project)));
    }
    Value::Object(plan)
}

fn ide_tools() -> Result<Value, ToolError> {
    let catalog: Value = serde_json::from_str(xcmcp_core::LIVE_TOOL_CATALOG_JSON)
        .map_err(|_| operation("IDE tool catalog is invalid"))?;
    let tools = catalog
        .as_array()
        .ok_or_else(|| operation("IDE tool catalog is not an array"))?
        .iter()
        .filter(|tool| {
            tool.get("name")
                .and_then(Value::as_str)
                .is_some_and(|name| name.starts_with("xc_"))
        })
        .cloned()
        .collect::<Vec<_>>();
    Ok(json!({"tools": tools}))
}

fn ide_start(call: &Call<'_>) -> Result<Value, ToolError> {
    let _active_process = call.owner.active_process()?;
    let project = call.require_project()?;
    let idle_timeout = seconds_argument(call, "idle_timeout", 1800.0, 10.0, 86400.0)?;
    let startup_timeout = seconds_argument(call, "timeout", 120.0, 5.0, 180.0)?;
    let directory = session_directory(call)?;
    if directory.exists() {
        return Err(operation("Private IDE session directory already exists"));
    }
    if call.dry_run {
        return Ok(json!({"directory": path_text(&directory)}));
    }
    call.check()?;
    let parent = directory
        .parent()
        .ok_or_else(|| invalid("Private IDE session directory has no parent"))?;
    fs::create_dir_all(parent)
        .map_err(|_| operation("Private IDE session parent cannot be created"))?;
    fs::create_dir(&directory)
        .map_err(|_| operation("Private IDE session directory already exists"))?;
    let mut ide = match PrivateIde::start(
        call,
        project,
        Some(directory.clone()),
        Duration::from_secs_f64(idle_timeout),
        Duration::from_secs_f64(startup_timeout),
    ) {
        Ok(ide) => ide,
        Err(error) => {
            remove_empty_directory(&directory);
            return Err(error);
        }
    };
    if let Err(error) = ide.persist("running") {
        let process_owner_id = ide.process_owner_id;
        let cleanup = ide.terminate_for_cleanup("terminated");
        if ide.child.exited() {
            call.owner.unregister_process(process_owner_id);
        }
        remove_empty_directory(&directory);
        return match cleanup {
            Ok(()) => Err(error),
            Err(cleanup) => Err(outcome_unknown(format!(
                "Private IDE state could not be written and cleanup failed: {}",
                cleanup.message
            ))),
        };
    }
    let status = match ide.state("running") {
        Ok(status) => status,
        Err(error) => {
            let process_owner_id = ide.process_owner_id;
            let cleanup = ide.terminate_for_cleanup("terminated");
            if ide.child.exited() {
                call.owner.unregister_process(process_owner_id);
            }
            remove_state_record(&directory);
            remove_empty_directory(&directory);
            return match cleanup {
                Ok(()) => Err(error),
                Err(cleanup) => Err(outcome_unknown(format!(
                    "Private IDE state could not be read and cleanup failed: {}",
                    cleanup.message
                ))),
            };
        }
    };
    let key = private_instance_key(&directory);
    let instance = std::sync::Arc::new(std::sync::Mutex::new(ide));
    if let Err(error) = call
        .owner
        .register_private(key, std::sync::Arc::clone(&instance))
    {
        let (cleanup, process_owner_id, exited) = match instance.lock() {
            Ok(mut ide) => {
                let cleanup = ide.terminate_for_cleanup("terminated");
                (cleanup, ide.process_owner_id, ide.child.exited())
            }
            Err(_) => (Err(operation("Private IDE state is unavailable")), 0, false),
        };
        if exited {
            call.owner.unregister_process(process_owner_id);
        }
        remove_state_record(&directory);
        remove_empty_directory(&directory);
        return match cleanup {
            Ok(()) => Err(error),
            Err(cleanup) => Err(outcome_unknown(format!(
                "Private IDE could not be registered and its process cleanup failed: {}",
                cleanup.message
            ))),
        };
    }
    Ok(status)
}

fn session_directory(call: &Call<'_>) -> Result<PathBuf, ToolError> {
    if let Some(directory) = call.arguments.get("directory") {
        let directory = directory
            .as_str()
            .ok_or_else(|| invalid("Invalid argument type: directory"))?;
        return canonical_path(Path::new(directory));
    }
    Ok(std::env::temp_dir()
        .join(format!("xc-mcp-native-sessions-{}", std::process::id()))
        .join(unique()))
}

fn ide_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let _active_process = call.owner.active_process()?;
    let root = match call.arguments.get("root") {
        Some(value) => {
            let root = value
                .as_str()
                .ok_or_else(|| invalid("Invalid argument type: root"))?;
            canonical_path(Path::new(root))?
        }
        None => std::env::temp_dir().join(format!("xc-mcp-native-sessions-{}", std::process::id())),
    };
    let mut instances = Vec::new();
    for (_, instance) in call.owner.private_instances()? {
        call.check()?;
        let mut ide = instance
            .lock()
            .map_err(|_| operation("Private IDE state is unavailable"))?;
        if ide
            .state_directory
            .as_deref()
            .is_some_and(|directory| super::is_within(directory, &root))
        {
            instances.push(ide.state("running")?);
        }
    }
    Ok(json!({"count": instances.len(), "instances": instances}))
}

fn ide_call(call: &Call<'_>) -> Result<Value, ToolError> {
    let _active_process = call.owner.active_process()?;
    let (key, instance) = owned_instance(call)?;
    let args_json = call.arguments.get("args_json");
    let args_file = call.arguments.get("args_file");
    if args_json.is_some() && args_file.is_some() {
        return Err(invalid("Use one argument source"));
    }
    let arguments = if let Some(value) = args_json {
        let text = value
            .as_str()
            .ok_or_else(|| invalid("Invalid argument type: args_json"))?;
        serde_json::from_str::<Value>(text)
            .map_err(|_| invalid("IDE tool arguments must be valid JSON"))?
    } else if let Some(value) = args_file {
        let path = value
            .as_str()
            .ok_or_else(|| invalid("Invalid argument type: args_file"))?;
        let path = canonical_path(Path::new(path))?;
        let bytes = read_bytes(&path, MAX_FILE_BYTES)?;
        let document = super::decode_text(&bytes)?;
        serde_json::from_str::<Value>(&document.text)
            .map_err(|_| invalid("IDE tool arguments must be valid JSON"))?
    } else {
        json!({})
    };
    if !arguments.is_object() {
        return Err(invalid("Tool arguments must be an object"));
    }
    let tool = str_arg(call.arguments, "tool")?;
    if !tool.starts_with("xc_") {
        return Err(invalid("IDE tool name must start with xc_"));
    }
    let timeout = seconds_argument(call, "timeout", 15.0, 0.1, 180.0)?;
    if call.dry_run {
        return Ok(json!({"tool": tool, "arguments": arguments}));
    }
    call.check()?;
    let (result, finished, process_owner_id) = {
        let mut ide = instance
            .lock()
            .map_err(|_| operation("Private IDE state is unavailable"))?;
        let result = ide.invoke(call, tool, &arguments, Duration::from_secs_f64(timeout));
        (
            result,
            ide.child.exited() && ide.cleaned,
            ide.process_owner_id,
        )
    };
    if finished {
        call.owner.unregister_process(process_owner_id);
        call.owner.remove_private(&key)?;
    }
    result
}

fn ide_stop(call: &Call<'_>) -> Result<Value, ToolError> {
    let _active_process = call.owner.active_process()?;
    let (key, instance) = owned_instance(call)?;
    if call.dry_run {
        let mut ide = instance
            .lock()
            .map_err(|_| operation("Private IDE state is unavailable"))?;
        return ide.state("stopped");
    }
    call.check()?;
    let (result, finished, process_owner_id) = {
        let mut ide = instance
            .lock()
            .map_err(|_| operation("Private IDE state is unavailable"))?;
        let result = ide.stop(call);
        (result, ide.cleaned, ide.process_owner_id)
    };
    if finished {
        call.owner.unregister_process(process_owner_id);
        call.owner.remove_private(&key)?;
    }
    result
}

fn owned_instance(
    call: &Call<'_>,
) -> Result<(String, std::sync::Arc<std::sync::Mutex<PrivateIde>>), ToolError> {
    let raw = str_arg(call.arguments, "instance")?;
    if raw.is_empty() {
        return Err(invalid("Instance directory is required"));
    }
    let path = canonical_path(Path::new(raw))?;
    let key = private_instance_key(&path);
    let instance = call
        .owner
        .private_instance(&key)?
        .ok_or_else(|| host_unavailable("Instance is not owned by this workspace host"))?;
    Ok((key, instance))
}

fn private_instance_key(path: &Path) -> String {
    let path = path_text(path).replace('/', "\\");
    if cfg!(windows) {
        path.to_lowercase()
    } else {
        path
    }
}

fn remove_empty_directory(path: &Path) {
    let _ = fs::remove_dir(path);
}

fn remove_state_record(path: &Path) {
    let _ = fs::remove_file(path.join("instance.json"));
}

fn seconds_argument(
    call: &Call<'_>,
    name: &str,
    default: f64,
    minimum: f64,
    maximum: f64,
) -> Result<f64, ToolError> {
    let value = match call.arguments.get(name) {
        Some(value) => value
            .as_f64()
            .ok_or_else(|| invalid(format!("Invalid argument type: {name}")))?,
        None => default,
    };
    if !value.is_finite() || value < minimum || value > maximum {
        return Err(invalid(format!(
            "{name} must be between {minimum} and {maximum}"
        )));
    }
    Ok(value)
}

fn build(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = with_project(call)?;
    let expected = expected_executable(&project)?;
    let result = json!({
        "project": project.info(call.context)?,
        "expected_executable": path_text(&expected),
    });
    if call.dry_run {
        return Ok(result);
    }
    let timeout = seconds_argument(call, "timeout", 240.0, 30.0, 1200.0)?;
    let before = fs::metadata(&expected).ok().and_then(|metadata| {
        metadata
            .modified()
            .ok()
            .map(|modified| (modified, metadata.len()))
    });
    let _active_process = call.owner.active_process()?;
    let project_file = project.file.clone();
    let mut ide = PrivateIde::start(
        call,
        &project_file,
        None,
        Duration::from_secs(1800),
        Duration::from_secs(30),
    )?;
    let process_owner_id = ide.process_owner_id;
    let desktop = ide.desktop.name().to_owned();
    let mut compiler = json!({});
    let mut executable = Value::Null;
    let mut failure = None;
    let compile = compile_project(
        call,
        &mut ide,
        &expected,
        before,
        Duration::from_secs_f64(timeout),
        &mut compiler,
    );
    if let Err(error) = compile {
        if is_context_stop(&error) {
            let close = ide.finish_build(call);
            let cleaned = ide.cleaned;
            if cleaned {
                call.owner.unregister_process(process_owner_id);
            }
            if !cleaned {
                return Err(outcome_unknown(format!(
                    "Compilation was interrupted and the private IDE could not be cleaned up: {}",
                    close.err().map_or_else(
                        || "unknown cleanup failure".to_owned(),
                        |error| error.message
                    )
                )));
            }
            return Err(error);
        }
        failure = Some(error);
    }
    let close = ide.finish_build(call);
    if ide.cleaned {
        call.owner.unregister_process(process_owner_id);
    } else {
        return Err(outcome_unknown(format!(
            "Private IDE did not stop after compilation: {}",
            close.err().map_or_else(
                || "cleanup could not be confirmed".to_owned(),
                |error| error.message
            )
        )));
    }
    if failure.is_none() {
        if let Err(error) = close {
            failure = Some(error);
        }
    }
    if compiler.get("ok").and_then(Value::as_bool) == Some(true) && failure.is_none() {
        if let Ok(image) = inspect_pe(&expected) {
            let architecture = project
                .root
                .find("vc")
                .map(|vc| vc.attr("platform"))
                .unwrap_or("");
            let expected_architecture = if architecture == "x64" {
                "AMD64"
            } else {
                "x86"
            };
            if image.get("architecture").and_then(Value::as_str) == Some(expected_architecture) {
                executable = image;
            } else {
                failure = Some(operation("Compiled PE has wrong architecture"));
            }
        } else {
            failure = Some(operation(
                "Compiler reported success but output executable is invalid",
            ));
        }
    }
    let mut result = result;
    result["ok"] = Value::Bool(failure.is_none() && !executable.is_null());
    result["ide_pid"] = json!(ide.child.pid());
    result["exe"] = executable;
    result["compiler"] = compiler.clone();
    result["diagnostics"] = compiler.get("diagnostics").cloned().unwrap_or(Value::Null);
    if let Some(error) = &failure {
        result["error"] = Value::String(error.message.clone());
    }
    result["automation"] = json!({
        "desktop": desktop,
        "foreground_input": false,
    });
    if result["ok"].as_bool() == Some(false) {
        result["error_code"] = json!(if failure
            .as_ref()
            .is_some_and(|error| error.kind == ErrorKind::TimedOut)
        {
            "timeout"
        } else {
            "compile_failed"
        });
        result["retry_safety"] = json!(failure
            .as_ref()
            .map(|error| retry_safety_text(error.retry_safety))
            .unwrap_or("not_retryable"));
    }
    Ok(result)
}

fn retry_safety_text(retry_safety: RetrySafety) -> &'static str {
    match retry_safety {
        RetrySafety::SafeToRetry => "safe_to_retry",
        RetrySafety::OutcomeUnknown => "outcome_unknown",
        RetrySafety::NotRetryable => "not_retryable",
    }
}

fn is_context_stop(error: &ToolError) -> bool {
    error.kind == ErrorKind::Cancelled
        || (error.kind == ErrorKind::TimedOut && error.message == "operation deadline expired")
        || (error.kind == ErrorKind::HostUnavailable
            && error.message == "Workspace host is shutting down")
}

fn compiler_output(call: &Call<'_>, ide: &mut PrivateIde) -> Result<String, ToolError> {
    let output = ide.invoke(
        call,
        "xc_get_output",
        &json!({"tailLines": 0, "maxChars": 1_000_000}),
        Duration::from_secs(15),
    )?;
    let text = output["text"]
        .as_str()
        .ok_or_else(|| operation("Missing compiler output"))?;
    if output["truncated"] == true
        || (text.is_empty() && output["length"].as_u64().unwrap_or(0) > 0)
    {
        return Err(operation("Incomplete compiler output; cannot verify build"));
    }
    Ok(text.to_owned())
}

// Keep a failure across pane resets. While the IDE is appending the diagnostic
// location, message and footer, continue to collect the more complete snapshot.
fn update_compiler(compiler: &mut Value, text: &str) {
    let snapshot = parse_compiler(text);
    if compiler["failed"] == true {
        let appended = text.starts_with(compiler["output"].as_str().unwrap_or_default());
        let more_details = snapshot["diagnostics"].as_array().map(Vec::len)
            > compiler["diagnostics"].as_array().map(Vec::len);
        if snapshot["failed"] != true || !(appended || more_details) {
            return;
        }
    }
    *compiler = snapshot;
}

fn compile_project(
    call: &Call<'_>,
    ide: &mut PrivateIde,
    expected: &Path,
    before: Option<(std::time::SystemTime, u64)>,
    timeout: Duration,
    compiler: &mut Value,
) -> Result<(), ToolError> {
    let startup_deadline = Instant::now() + Duration::from_secs(30);
    let mut initial_text = String::new();
    let mut stable_since = Instant::now();
    let mut ready = false;
    while Instant::now() < startup_deadline {
        call.check()?;
        if ide.child.pump(100, false)? {
            return Err(operation("Private IDE exited during initial parsing"));
        }
        let text = compiler_output(call, ide)?;
        if text != initial_text {
            update_compiler(compiler, &text);
            initial_text = text;
            stable_since = Instant::now();
        }
        let parsing = ide.invoke(call, "xc_parse_status", &json!({}), Duration::from_secs(15))?;
        if (initial_text.contains("错误列表:") || compiler["failed"] == true)
            && parsing.get("parsing").and_then(Value::as_bool) != Some(true)
            && stable_since.elapsed() >= Duration::from_millis(1200)
        {
            ready = true;
            break;
        }
        thread::sleep(Duration::from_millis(100));
    }
    // This private IDE has just opened this project. Its initial check is part
    // of this build, not stale output to discard when recompile clears the pane.
    if compiler["failed"] == true {
        return Ok(());
    }
    if !ready {
        return Err(operation("Private IDE initial parsing timed out"));
    }
    *compiler = json!({});
    let command = json!({"command": "recompile"});
    ide.invoke(call, "xc_menu_cmd", &command, Duration::from_secs(15))?;
    let deadline = Instant::now() + timeout;
    let mut last_text = String::new();
    let mut output_stable_since = Instant::now();
    let mut previous_artifact = before;
    let mut artifact_stable_since = Instant::now();
    let mut artifact_changed = false;
    while Instant::now() < deadline {
        call.check()?;
        if ide.child.pump(100, false)? {
            return Err(operation("Compiler IDE exited"));
        }
        let snapshot = compiler_output(call, ide)?;
        let text = snapshot.strip_prefix(&initial_text).unwrap_or(&snapshot);
        if text != last_text {
            update_compiler(compiler, text);
            last_text = text.to_owned();
            output_stable_since = Instant::now();
        }
        let current_artifact = fs::metadata(expected).ok().and_then(|metadata| {
            metadata
                .modified()
                .ok()
                .map(|modified| (modified, metadata.len()))
        });
        if current_artifact.is_some() && current_artifact != before {
            if current_artifact != previous_artifact {
                previous_artifact = current_artifact;
                artifact_stable_since = Instant::now();
            } else if !artifact_changed {
                artifact_changed = true;
                artifact_stable_since = Instant::now();
            }
        }
        if compiler.get("terminal").and_then(Value::as_bool) == Some(true)
            && compiler.get("ok").and_then(Value::as_bool) != Some(true)
            && output_stable_since.elapsed() > Duration::from_millis(700)
        {
            return Ok(());
        }
        if artifact_changed
            && compiler.get("ok").and_then(Value::as_bool) == Some(true)
            && artifact_stable_since.elapsed() > Duration::from_secs(2)
            && output_stable_since.elapsed() > Duration::from_millis(700)
        {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(100));
    }
    if compiler.get("failed").and_then(Value::as_bool) == Some(true) {
        Ok(())
    } else {
        Err(ToolError::new(
            ErrorKind::TimedOut,
            "Compilation did not produce a verified executable before timeout",
            RetrySafety::OutcomeUnknown,
        ))
    }
}

fn parse_compiler(output: &str) -> Value {
    let lines = output.lines().collect::<Vec<_>>();
    let mut diagnostics = Vec::new();
    let mut errors = 0i64;
    let mut warnings = 0i64;
    for (index, raw_line) in lines.iter().enumerate() {
        let line = raw_line.trim_end_matches('\r');
        if let Some(diagnostic) = parse_language_diagnostic(line, lines.get(index + 1).copied()) {
            errors += 1;
            diagnostics.push(diagnostic);
        } else if let Some((file, severity, code, message)) = parse_native_diagnostic(line) {
            if severity == "warning" {
                warnings += 1;
            } else {
                errors += 1;
            }
            diagnostics.push(json!({
                "file": file,
                "message": message,
                "severity": severity,
                "code": code,
            }));
        }
    }
    let reported = parse_reported_error_count(output);
    if let Some(reported) = reported {
        errors = errors.max(reported);
    }
    if xcmcp_core::code_check_failed(output) {
        errors = errors.max(1);
    }
    let completed = output
        .split_once("编译完成,")
        .is_some_and(|(_, suffix)| suffix.trim_start().starts_with("耗时"));
    let skipped = output.contains("跳过编译");
    let failed = output.contains("编译失败") || errors > 0;
    let compiled = completed && !failed && !skipped;
    let terminal = completed || failed || skipped;
    let ok = compiled && reported == Some(0);
    json!({
        "compiled": compiled,
        "skipped": skipped,
        "failed": failed,
        "errorCount": if reported.is_some() || errors > 0 { json!(errors) } else { Value::Null },
        "warningCount": warnings,
        "diagnostics_available": true,
        "diagnostics": diagnostics,
        "output": output,
        "terminal": terminal,
        "ok": ok,
    })
}

fn parse_language_diagnostic(line: &str, next_line: Option<&str>) -> Option<Value> {
    let suffix = ["解析错误:", "检查错误:", "解析错误：", "检查错误："]
        .iter()
        .find_map(|label| line.split_once(label))?
        .1
        .trim_start();
    let delimiter = suffix.rfind("),")?;
    let open = suffix[..delimiter].rfind('(')?;
    let file = suffix[..open].trim();
    let line_number = suffix[open + 1..delimiter].parse::<i64>().ok()?;
    let column_range = suffix[delimiter + 2..].trim().strip_prefix("列(")?;
    let column_range = column_range.split_once(')')?.0;
    let (column_start, column_end) = column_range.split_once('-')?;
    let column_start = column_start.trim().parse::<i64>().ok()?;
    let _column_end = column_end.trim().parse::<i64>().ok()?;
    let message = next_line.unwrap_or(line).trim_end_matches('\r');
    Some(json!({
        "file": file,
        "line": line_number,
        "column": column_start,
        "message": message,
        "severity": "error",
    }))
}

fn parse_native_diagnostic(line: &str) -> Option<(String, &'static str, String, String)> {
    for (marker, severity) in [
        ("fatal error", "error"),
        ("致命错误", "error"),
        ("warning", "warning"),
        ("警告", "warning"),
        ("error", "error"),
        ("错误", "error"),
    ] {
        let mut search_start = 0;
        while let Some(relative) = line[search_start..].find(marker) {
            let start = search_start + relative;
            let before = &line[..start];
            let after = &line[start + marker.len()..];
            let code_part = after.trim_start();
            if (start == 0 || before.ends_with(' ')) && code_part.contains(':') {
                let Some((code, message)) = code_part.split_once(':') else {
                    search_start = start + marker.len();
                    continue;
                };
                let code = code.trim();
                if !code.is_empty()
                    && code
                        .bytes()
                        .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())
                    && code.bytes().any(|byte| byte.is_ascii_alphabetic())
                    && code.bytes().any(|byte| byte.is_ascii_digit())
                {
                    let file = before.trim().trim_end_matches(':').trim().to_owned();
                    return Some((
                        file,
                        severity,
                        code.to_owned(),
                        message.trim_start().to_owned(),
                    ));
                }
            }
            search_start = start + marker.len();
        }
    }
    None
}

fn parse_reported_error_count(output: &str) -> Option<i64> {
    let mut reported = None;
    for (index, _) in output.match_indices("错误列表:") {
        let count = output[index + "错误列表:".len()..].trim_start();
        let digits = if let Some(value) = count.strip_prefix("共有(") {
            let Some((digits, _)) = value.split_once(")个错误") else {
                continue;
            };
            digits
        } else if let Some(value) = count.strip_prefix("错误(") {
            let Some((digits, _)) = value.split_once(')') else {
                continue;
            };
            digits
        } else {
            continue;
        };
        if let Ok(count) = digits.parse::<i64>() {
            reported = Some(count.max(reported.unwrap_or(0)));
        }
    }
    reported
}

fn expected_executable(project: &Project) -> Result<PathBuf, ToolError> {
    let vc = project
        .root
        .find("vc")
        .ok_or_else(|| invalid("Missing compiler settings"))?;
    let settings = vc
        .find("setting")
        .ok_or_else(|| invalid("Missing compiler settings"))?;
    let architecture = vc.attr("platform");
    if !matches!(architecture, "x64" | "x86") {
        return Err(invalid("Unknown architecture"));
    }
    let selected = settings
        .children
        .iter()
        .filter(|entry| entry.attr("name") == vc.attr("config"))
        .collect::<Vec<_>>();
    if selected.len() != 1 {
        return Err(invalid(if selected.is_empty() {
            "Missing selected architecture"
        } else {
            "Ambiguous active configuration"
        }));
    }
    let architecture_settings = selected[0]
        .find(architecture)
        .ok_or_else(|| invalid("Missing selected architecture"))?;
    let common = architecture_settings.find("common");
    let output = architecture_settings.find("out");
    if common
        .map(|common| common.attr_or("type", "exe"))
        .is_some_and(|kind| !matches!(kind, "exe" | "应用程序(.exe)"))
    {
        return Err(invalid("Build verification requires EXE output"));
    }
    let mut name = output
        .map(|output| output.attr("name"))
        .filter(|name| !name.is_empty())
        .unwrap_or_else(|| {
            project
                .file
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("")
        })
        .to_owned();
    let mut directory = output
        .map(|output| output.attr("out_path"))
        .unwrap_or("")
        .to_owned();
    if format!("{name}{directory}").contains("$(") || format!("{name}{directory}").contains('%') {
        return Err(invalid("Output path contains unresolved variables"));
    }
    super::valid_name(&name)?;
    if Path::new(&name)
        .extension()
        .and_then(|extension| extension.to_str())
        != Some("exe")
    {
        name.push_str(".exe");
    }
    if directory.is_empty() {
        let debug = common
            .map(|common| common.attr("debug"))
            .filter(|value| !value.is_empty())
            .unwrap_or(if vc.attr("config") == "调试版" {
                "1"
            } else {
                "0"
            });
        directory = format!(
            "{}{}",
            if debug == "1" { "Debug" } else { "Release" },
            if architecture == "x64" { "64" } else { "" }
        );
    }
    canonical_path(
        &project
            .file
            .parent()
            .unwrap_or(Path::new("."))
            .join(directory)
            .join(name),
    )
}

fn runtime_run(call: &Call<'_>) -> Result<Value, ToolError> {
    let exe_raw = str_arg(call.arguments, "exe")?;
    let exe_input = Path::new(exe_raw);
    let base = call.project.and_then(Path::parent).unwrap_or(call.ide);
    let exe_path = if exe_input.is_absolute() {
        exe_input.to_path_buf()
    } else {
        base.join(exe_input)
    };
    let exe = canonical_path(&exe_path)?;
    let image = inspect_pe(&exe)?;
    let cwd = match call.arguments.get("cwd").and_then(Value::as_str) {
        Some(cwd) => canonical_path(Path::new(cwd))?,
        None => exe
            .parent()
            .ok_or_else(|| invalid("Executable has no parent directory"))?
            .to_path_buf(),
    };
    if !cwd.is_dir() {
        return Err(invalid("Runtime working directory missing"));
    }
    let expected = call
        .arguments
        .get("expected_exit_code")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    if expected > u64::from(u32::MAX) {
        return Err(invalid(
            "Expected exit code is outside the Windows exit-code range",
        ));
    }
    let timeout = call
        .arguments
        .get("timeout")
        .and_then(Value::as_f64)
        .unwrap_or(30.0);
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err(invalid("Runtime timeout must be greater than zero"));
    }
    let output_root = canonical_path(Path::new(str_arg(call.arguments, "output")?))?;
    if call.dry_run {
        return Ok(json!({
            "exe": image,
            "cwd": path_text(&cwd),
            "expected_exit_code": expected,
            "planned_output": path_text(&output_root),
        }));
    }
    call.check()?;
    fs::create_dir_all(&output_root)
        .map_err(|_| operation("Runtime output directory cannot be created"))?;
    let directory = output_root.join(format!("run-{}", unique()));
    fs::create_dir(&directory).map_err(|_| operation("Runtime report directory already exists"))?;
    let arguments = call
        .arguments
        .get("arguments")
        .and_then(Value::as_array)
        .map(|arguments| {
            arguments
                .iter()
                .map(|argument| {
                    argument
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| invalid("Invalid argument type: arguments[]"))
                })
                .collect::<Result<Vec<_>, _>>()
        })
        .transpose()?
        .unwrap_or_default();
    let _active_process = call.owner.active_process()?;
    let desktop = xcmcp_host_win::workspace_native::PrivateDesktop::create()?;
    let mut child = xcmcp_host_win::workspace_native::OwnedChild::spawn(
        &exe,
        &arguments,
        &cwd,
        desktop.name(),
        &[],
        true,
        true,
    )?;
    let process_id = child.pid();
    let (stdout, stderr) = match child.take_pipes() {
        Ok(pipes) => pipes,
        Err(error) => {
            if let Err(cleanup) = child.terminate() {
                return Err(outcome_unknown(format!(
                    "Runtime output pipes were unavailable and the owned process could not be reaped: {}",
                    cleanup.message
                )));
            }
            return Err(error);
        }
    };
    let owner_id = match call.owner.register_process(child.process_tree()) {
        Ok(id) => id,
        Err(error) => {
            if let Err(cleanup) = child.terminate() {
                return Err(outcome_unknown(format!(
                    "Workspace shutdown raced process registration; cleanup failed: {}",
                    cleanup.message
                )));
            }
            return Err(error);
        }
    };
    let stdout_reader = thread::spawn(move || read_capped(stdout));
    let stderr_reader = thread::spawn(move || read_capped(stderr));
    call.owner
        .register_output_readers(owner_id, stdout_reader, stderr_reader);
    let deadline = Instant::now() + Duration::from_secs_f64(timeout.min(1200.0));
    let mut timed_out = false;
    let mut failure = None;
    loop {
        if let Err(error) = call.check() {
            failure = Some(error);
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        match child.pump(20, true) {
            Ok(true) => break,
            Ok(false) => {}
            Err(error) => {
                failure = Some(error);
                break;
            }
        }
    }
    let termination = child.terminate();
    let (stdout, stderr) = call
        .owner
        .finish_output_process(owner_id)
        .map_err(|error| {
            outcome_unknown(format!(
                "Owned runtime output cleanup failed: {}",
                error.message
            ))
        })?;
    if let Err(error) = termination {
        return Err(outcome_unknown(format!(
            "Owned runtime process could not be reaped: {}",
            error.message
        )));
    }
    if let Some(error) = failure.as_ref().filter(|error| is_context_stop(error)) {
        return Err(error.clone());
    }
    let exit_code = i64::from(child.exit_code());
    let unhandled_exception = child.unhandled_exception();
    let ok =
        failure.is_none() && !timed_out && exit_code == expected as i64 && !unhandled_exception;
    let output_truncated = stdout.truncated || stderr.truncated;
    let stdout = String::from_utf8_lossy(&stdout.bytes).into_owned();
    let stderr = String::from_utf8_lossy(&stderr.bytes).into_owned();
    let mut report = json!({
        "ok": ok,
        "exe": image,
        "pid": process_id,
        "expected_exit_code": expected,
        "exit_code": exit_code,
        "terminated": child.terminated(),
        "unhandled_exception": unhandled_exception,
        "debug_output": child.debug_output(),
        "stdout": stdout,
        "stderr": stderr,
        "output_truncated": output_truncated,
        "steps": [],
        "automation": {
            "desktop": desktop.name(),
            "foreground_input": false,
            "screen_capture": false,
        },
        "directory": path_text(&directory),
        "report": path_text(&directory.join("report.json")),
    });
    if let Some(error) = failure {
        report["error"] = Value::String(error.message);
    } else if timed_out {
        report["error"] = json!("Runtime step timed out");
        report["error_code"] = json!("timeout");
        report["retry_safety"] = json!("outcome_unknown");
    } else if !ok {
        report["error"] = json!("Unexpected exit code or unhandled exception");
    }
    call.check()?;
    let bytes = serde_json::to_vec_pretty(&report)
        .map_err(|_| operation("Runtime report could not be encoded"))?;
    write_atomic(&directory.join("report.json"), &bytes, false)?;
    Ok(report)
}

fn outcome_unknown(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        message,
        RetrySafety::OutcomeUnknown,
    )
}

pub(super) struct CapturedOutput {
    bytes: Vec<u8>,
    truncated: bool,
}

fn read_capped(mut reader: impl Read) -> Result<CapturedOutput, ToolError> {
    let mut output = Vec::with_capacity(MAX_PROCESS_OUTPUT.min(64 * 1024));
    let mut buffer = [0; 64 * 1024];
    let mut truncated = false;
    loop {
        let read = reader
            .read(&mut buffer)
            .map_err(|_| operation("Runtime output pipe read failed"))?;
        if read == 0 {
            return Ok(CapturedOutput {
                bytes: output,
                truncated,
            });
        }
        let remaining = MAX_PROCESS_OUTPUT.saturating_sub(output.len());
        output.extend_from_slice(&buffer[..read.min(remaining)]);
        truncated |= read > remaining;
    }
}

fn wait_for<F>(
    call: &Call<'_>,
    child: &mut xcmcp_host_win::workspace_native::OwnedChild,
    deadline: Instant,
    mut predicate: F,
) -> Result<(), ToolError>
where
    F: FnMut(&xcmcp_host_win::workspace_native::OwnedChild) -> Result<bool, ToolError>,
{
    loop {
        call.check()?;
        if predicate(child)? {
            return Ok(());
        }
        if child.exited() {
            return Err(operation("Program exited before requested state"));
        }
        let remaining = deadline
            .checked_duration_since(Instant::now())
            .filter(|remaining| !remaining.is_zero())
            .ok_or_else(|| operation("Runtime step timed out"))?;
        child.pump(remaining.as_millis().clamp(1, 20) as u32, true)?;
    }
}

#[repr(C)]
#[derive(Clone)]
struct RuntimeRequest {
    version: u32,
    operation: u32,
    sequence: u32,
    x: i32,
    y: i32,
    key: u32,
    token: [u16; 33],
    text: [u16; 4097],
}

const _: [(); 8284] = [(); std::mem::size_of::<RuntimeRequest>()];

impl RuntimeRequest {
    fn new(
        operation: u32,
        sequence: u32,
        x: i32,
        y: i32,
        key: u32,
        token: &str,
        text: &str,
    ) -> Result<Self, ToolError> {
        let mut request = Self {
            version: 1,
            operation,
            sequence,
            x,
            y,
            key,
            token: [0; 33],
            text: [0; 4097],
        };
        copy_utf16(&mut request.token, token)?;
        copy_utf16(&mut request.text, text)?;
        Ok(request)
    }

    fn to_bytes(&self) -> Vec<u8> {
        let mut output = Vec::with_capacity(std::mem::size_of::<Self>());
        output.extend_from_slice(&self.version.to_le_bytes());
        output.extend_from_slice(&self.operation.to_le_bytes());
        output.extend_from_slice(&self.sequence.to_le_bytes());
        output.extend_from_slice(&self.x.to_le_bytes());
        output.extend_from_slice(&self.y.to_le_bytes());
        output.extend_from_slice(&self.key.to_le_bytes());
        for unit in self.token.iter().chain(self.text.iter()) {
            output.extend_from_slice(&unit.to_le_bytes());
        }
        debug_assert_eq!(output.len(), std::mem::size_of::<Self>());
        output
    }
}

fn copy_utf16(target: &mut [u16], value: &str) -> Result<(), ToolError> {
    if value.contains('\0') {
        return Err(invalid("Runtime automation text contains NUL"));
    }
    let wide = value.encode_utf16().collect::<Vec<_>>();
    if wide.len() >= target.len() {
        return Err(invalid("Runtime automation text exceeds its buffer"));
    }
    target[..wide.len()].copy_from_slice(&wide);
    Ok(())
}

struct RuntimeRequestOptions<'a> {
    window: isize,
    process_id: u32,
    op_code: u32,
    x: i32,
    y: i32,
    key: u32,
    text: &'a str,
    deadline: Instant,
}

fn send_runtime_request(
    call: &Call<'_>,
    child: &mut xcmcp_host_win::workspace_native::OwnedChild,
    desktop: std::sync::Arc<xcmcp_host_win::workspace_native::PrivateDesktop>,
    options: RuntimeRequestOptions<'_>,
    sequence: &mut u32,
) -> Result<u32, ToolError> {
    call.check()?;
    *sequence = sequence
        .checked_add(1)
        .ok_or_else(|| operation("Runtime sequence overflow"))?;
    let request = RuntimeRequest::new(
        options.op_code,
        *sequence,
        options.x,
        options.y,
        options.key,
        desktop.token(),
        options.text,
    )?;
    let mut payload = request.to_bytes();
    let remaining = options
        .deadline
        .checked_duration_since(Instant::now())
        .filter(|remaining| !remaining.is_zero())
        .ok_or_else(|| operation("Runtime step timed out"))?;
    let timeout = remaining.as_millis().clamp(1, u128::from(u32::MAX)) as u32;
    let window = options.window;
    let process_id = options.process_id;
    let deadline = options.deadline;
    let op_code = options.op_code;
    let sender = thread::spawn(move || {
        desktop.send_copydata(window, process_id, 0x5843_5431, &mut payload, timeout)
    });
    let mut failure = None;
    while !sender.is_finished() {
        if let Err(error) = call.check() {
            failure = Some(error);
            break;
        }
        if Instant::now() >= deadline {
            failure = Some(operation("Runtime step timed out"));
            break;
        }
        if let Err(error) = child.pump(20, true) {
            failure = Some(error);
            break;
        }
    }
    if let Some(error) = failure {
        if let Err(cleanup) = child.terminate() {
            return Err(outcome_unknown(format!(
                "Automation request failed and its child could not be reaped: {}",
                cleanup.message
            )));
        }
        let sender_result = sender
            .join()
            .map_err(|_| operation("Runtime automation sender did not finish"))?;
        if let Err(sender_error) = sender_result {
            return Err(ToolError::new(
                error.kind,
                format!(
                    "{}; native automation sender ended: {}",
                    error.message, sender_error.message
                ),
                error.retry_safety,
            ));
        }
        return Err(error);
    }
    let answer = sender
        .join()
        .map_err(|_| operation("Runtime automation sender did not finish"))??;
    let expected = if op_code == 1 { 0x5843_5431 } else { 1 };
    if answer != expected {
        return Err(operation("Native automation bridge rejected the request"));
    }
    Ok(*sequence)
}

fn virtual_key(value: &str) -> Result<u32, ToolError> {
    let key = match value {
        "ENTER" => 0x0d,
        "TAB" => 0x09,
        "BACKSPACE" => 0x08,
        "SPACE" => 0x20,
        "ESC" | "ESCAPE" => 0x1b,
        "LEFT" => 0x25,
        "UP" => 0x26,
        "RIGHT" => 0x27,
        "DOWN" => 0x28,
        "HOME" => 0x24,
        "END" => 0x23,
        "DELETE" => 0x2e,
        "PAGEUP" => 0x21,
        "PAGEDOWN" => 0x22,
        _ => return Err(invalid("Unsupported scenario key")),
    };
    Ok(key)
}

fn bmp_to_png(bitmap: &Path, output: &Path) -> Result<Value, ToolError> {
    use flate2::write::ZlibEncoder;
    use flate2::Compression;
    use std::io::Write;

    let bytes = read_bytes(bitmap, 64 * 1024 * 1024 + 54)?;
    if bytes.len() < 54 || &bytes[..2] != b"BM" {
        return Err(invalid("Invalid capture bitmap"));
    }
    let pixel_offset =
        u32::from_le_bytes(bytes[10..14].try_into().expect("four-byte range")) as usize;
    let width = i32::from_le_bytes(bytes[18..22].try_into().expect("four-byte range"));
    let signed_height = i32::from_le_bytes(bytes[22..26].try_into().expect("four-byte range"));
    let bits = u16::from_le_bytes(bytes[28..30].try_into().expect("two-byte range"));
    let compression = u32::from_le_bytes(bytes[30..34].try_into().expect("four-byte range"));
    if width <= 0
        || width > 8192
        || signed_height == 0
        || !(-8192..=8192).contains(&signed_height)
        || bits != 32
        || compression != 0
    {
        return Err(invalid("Unsupported capture bitmap"));
    }
    let height = signed_height.unsigned_abs() as usize;
    let width = width as usize;
    let pixel_count = width
        .checked_mul(height)
        .filter(|count| *count <= 16_777_216)
        .ok_or_else(|| invalid("Capture bitmap exceeds its pixel limit"))?;
    let input_length = pixel_count
        .checked_mul(4)
        .ok_or_else(|| invalid("Capture bitmap size overflows"))?;
    if pixel_offset > bytes.len() || input_length > bytes.len() - pixel_offset {
        return Err(invalid("Truncated capture bitmap"));
    }
    let stride = width * 3;
    let mut raw = Vec::with_capacity((stride + 1) * height);
    let mut sums = [0.0f64; 3];
    let mut squares = [0.0f64; 3];
    for y in 0..height {
        raw.push(0);
        let source_y = if signed_height < 0 { y } else { height - 1 - y };
        for x in 0..width {
            let offset = pixel_offset + (source_y * width + x) * 4;
            let blue = bytes[offset];
            let green = bytes[offset + 1];
            let red = bytes[offset + 2];
            for (channel, value) in [red, green, blue].into_iter().enumerate() {
                let value = f64::from(value);
                sums[channel] += value;
                squares[channel] += value * value;
                raw.push(value as u8);
            }
        }
    }
    let mut encoder = ZlibEncoder::new(Vec::new(), Compression::default());
    encoder
        .write_all(&raw)
        .map_err(|_| operation("Screenshot pixels could not be encoded"))?;
    let compressed = encoder
        .finish()
        .map_err(|_| operation("Screenshot pixels could not be encoded"))?;
    let mut png = Vec::new();
    png.extend_from_slice(b"\x89PNG\r\n\x1a\n");
    let mut header = Vec::with_capacity(13);
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 2, 0, 0, 0]);
    png_chunk(&mut png, b"IHDR", &header);
    png_chunk(&mut png, b"IDAT", &compressed);
    png_chunk(&mut png, b"IEND", &[]);
    write_atomic(output, &png, false)?;
    let count = pixel_count as f64;
    let mean = sums.map(|sum| sum / count);
    let variance = std::array::from_fn::<_, 3, _>(|channel| {
        squares[channel] / count - mean[channel] * mean[channel]
    });
    let nonblank = mean
        .iter()
        .zip(variance.iter())
        .any(|(mean, variance)| *mean > 1.0 && *variance > 1.0);
    Ok(json!({
        "path": path_text(output),
        "sha256": sha256(&png),
        "nonblank": nonblank,
        "mean": mean,
        "variance": variance,
        "size": [width, height],
        "method": "xcgui-native-gdi-offscreen",
    }))
}

fn png_chunk(output: &mut Vec<u8>, name: &[u8; 4], contents: &[u8]) {
    output.extend_from_slice(&(contents.len() as u32).to_be_bytes());
    output.extend_from_slice(name);
    output.extend_from_slice(contents);
    let checksum = crc32(&output[output.len() - contents.len() - name.len()..]);
    output.extend_from_slice(&checksum.to_be_bytes());
}

fn crc32(input: &[u8]) -> u32 {
    let mut checksum = !0u32;
    for byte in input {
        checksum ^= u32::from(*byte);
        for _ in 0..8 {
            checksum = if checksum & 1 != 0 {
                (checksum >> 1) ^ 0xedb8_8320
            } else {
                checksum >> 1
            };
        }
    }
    !checksum
}

fn runtime_test(call: &Call<'_>) -> Result<Value, ToolError> {
    let scenario_path = Path::new(str_arg(call.arguments, "scenario")?);
    let base = call.project.and_then(Path::parent).unwrap_or(call.ide);
    let scenario_file = if scenario_path.is_absolute() {
        scenario_path.to_path_buf()
    } else {
        base.join(scenario_path)
    };
    let path = canonical_path(&scenario_file)?;
    let scenario_bytes = read_bytes(&path, 1024 * 1024)?;
    let scenario_text = read_text(&scenario_bytes)?.text;
    let scenario: Value = serde_json::from_str(&scenario_text)
        .map_err(|_| invalid("Invalid runtime scenario JSON"))?;
    validate_scenario(&scenario)?;
    let exe_raw = str_arg(call.arguments, "exe")?;
    let exe_input = Path::new(exe_raw);
    let base = call.project.and_then(Path::parent).unwrap_or(call.ide);
    let exe_input = if exe_input.is_absolute() {
        exe_input.to_path_buf()
    } else {
        base.join(exe_input)
    };
    let exe = canonical_path(&exe_input)?;
    let image = inspect_pe(&exe)?;
    let cwd = match call.arguments.get("cwd").and_then(Value::as_str) {
        Some(cwd) => canonical_path(Path::new(cwd))?,
        None => exe
            .parent()
            .ok_or_else(|| invalid("Executable has no parent directory"))?
            .to_path_buf(),
    };
    if !cwd.is_dir() {
        return Err(invalid("Runtime working directory missing"));
    }
    let timeout = call
        .arguments
        .get("timeout")
        .and_then(Value::as_f64)
        .unwrap_or(30.0);
    if !timeout.is_finite() || timeout <= 0.0 {
        return Err(invalid("Runtime timeout must be greater than zero"));
    }
    let expected = scenario
        .get("expected_exit_code")
        .and_then(Value::as_u64)
        .or_else(|| {
            call.arguments
                .get("expected_exit_code")
                .and_then(Value::as_u64)
        })
        .unwrap_or(0);
    if expected > u64::from(u32::MAX) {
        return Err(invalid("Invalid expected exit code"));
    }
    let output_root = canonical_path(Path::new(str_arg(call.arguments, "output")?))?;
    if call.dry_run {
        return Ok(json!({
            "scenario": path_text(&path),
            "exe": image,
            "cwd": path_text(&cwd),
            "expected_exit_code": expected,
            "steps": scenario["steps"],
            "planned_output": path_text(&output_root),
            "planned": true,
        }));
    }
    call.check()?;
    fs::create_dir_all(&output_root)
        .map_err(|_| operation("Runtime output directory cannot be created"))?;
    let directory = output_root.join(format!("run-{}", unique()));
    fs::create_dir(&directory).map_err(|_| operation("Runtime report directory already exists"))?;

    let mut arguments = Vec::new();
    if let Some(values) = call.arguments.get("arguments").and_then(Value::as_array) {
        for value in values {
            arguments.push(
                value
                    .as_str()
                    .ok_or_else(|| invalid("Invalid argument type: arguments[]"))?
                    .to_owned(),
            );
        }
    }
    let desktop = std::sync::Arc::new(xcmcp_host_win::workspace_native::PrivateDesktop::create()?);
    let environment = [
        (
            "CLI_ANYTHING_XCIDE_TEST_TOKEN".to_owned(),
            std::ffi::OsString::from(desktop.token()),
        ),
        (
            "CLI_ANYTHING_XCIDE_TEST_DIR".to_owned(),
            directory.as_os_str().to_os_string(),
        ),
    ];
    let _active_process = call.owner.active_process()?;
    let mut child = xcmcp_host_win::workspace_native::OwnedChild::spawn(
        &exe,
        &arguments,
        &cwd,
        desktop.name(),
        &environment,
        true,
        true,
    )?;
    let pid = child.pid();
    let (stdout, stderr) = match child.take_pipes() {
        Ok(pipes) => pipes,
        Err(error) => {
            if let Err(cleanup) = child.terminate() {
                return Err(outcome_unknown(format!(
                    "Runtime scenario output pipes were unavailable and the owned process could not be reaped: {}",
                    cleanup.message
                )));
            }
            return Err(error);
        }
    };
    let owner_id = match call.owner.register_process(child.process_tree()) {
        Ok(id) => id,
        Err(error) => {
            if let Err(cleanup) = child.terminate() {
                return Err(outcome_unknown(format!(
                    "Workspace shutdown raced process registration; cleanup failed: {}",
                    cleanup.message
                )));
            }
            return Err(error);
        }
    };
    let stdout_reader = thread::spawn(move || read_capped(stdout));
    let stderr_reader = thread::spawn(move || read_capped(stderr));
    call.owner
        .register_output_readers(owner_id, stdout_reader, stderr_reader);
    let deadline = Instant::now() + Duration::from_secs_f64(timeout.min(1200.0));
    let mut completed_steps = Vec::new();
    let mut failure = None;
    let mut window = None;
    let mut debug_boundary = 0;
    let mut sequence = 0u32;
    for (index, step) in scenario["steps"]
        .as_array()
        .expect("scenario validation ensures steps")
        .iter()
        .enumerate()
    {
        if let Err(error) = call.check() {
            failure = Some(error);
            break;
        }
        if Instant::now() >= deadline {
            failure = Some(operation("Runtime total timeout"));
            break;
        }
        let action = step["action"]
            .as_str()
            .expect("scenario validation ensures action");
        let timeout = step.get("timeout").and_then(Value::as_f64).unwrap_or(5.0);
        let action_deadline = if action == "wait" && step.get("timeout").is_none() {
            deadline
        } else {
            deadline.min(Instant::now() + Duration::from_secs_f64(timeout))
        };
        let mut row = json!({"action": action, "index": index});
        let result = (|| -> Result<(), ToolError> {
            match action {
                "wait_window" => {
                    let requested = step["title_contains"].as_str().expect("validated title");
                    wait_for(call, &mut child, action_deadline, |_| {
                        let matches = desktop
                            .windows(pid)?
                            .into_iter()
                            .filter(|candidate| candidate.title.contains(requested))
                            .collect::<Vec<_>>();
                        if matches.len() > 1 {
                            return Err(operation(
                                "Multiple matching windows; specify title_contains",
                            ));
                        }
                        if let Some(found) = matches.first() {
                            window = Some(found.handle);
                            Ok(true)
                        } else {
                            Ok(false)
                        }
                    })?;
                    let hwnd =
                        window.ok_or_else(|| operation("Target window was not identified"))?;
                    send_runtime_request(
                        call,
                        &mut child,
                        desktop.clone(),
                        RuntimeRequestOptions {
                            window: hwnd,
                            process_id: pid,
                            op_code: 1,
                            x: 0,
                            y: 0,
                            key: 0,
                            text: "",
                            deadline: action_deadline,
                        },
                        &mut sequence,
                    )?;
                    Ok(())
                }
                "assert_debug" => {
                    let contains = step["contains"].as_str().expect("validated assertion");
                    let start = if step
                        .get("after_action")
                        .and_then(Value::as_bool)
                        .unwrap_or(true)
                    {
                        debug_boundary
                    } else {
                        0
                    };
                    wait_for(call, &mut child, action_deadline, |child| {
                        Ok(
                            child.debug_output()[start.min(child.debug_output().len())..]
                                .contains(contains),
                        )
                    })?;
                    row["matched"] = Value::String(contains.to_owned());
                    Ok(())
                }
                "assert_title" => {
                    let hwnd =
                        window.ok_or_else(|| operation("Target window was not identified"))?;
                    let contains = step["contains"].as_str().expect("validated assertion");
                    let mut latest = String::new();
                    wait_for(call, &mut child, action_deadline, |_| {
                        latest = desktop.window_title(hwnd, pid)?;
                        Ok(latest.contains(contains))
                    })?;
                    row["title"] = Value::String(latest);
                    Ok(())
                }
                "wait" => {
                    let seconds = step["seconds"].as_f64().expect("validated duration");
                    let wake = Instant::now() + Duration::from_secs_f64(seconds);
                    let until = if step.get("timeout").is_some() {
                        action_deadline
                    } else {
                        deadline
                    };
                    wait_for(call, &mut child, until, |_| Ok(Instant::now() >= wake))
                }
                "wait_exit" => {
                    wait_for(
                        call,
                        &mut child,
                        action_deadline,
                        |child| Ok(child.exited()),
                    )
                }
                "close" => {
                    let hwnd =
                        window.ok_or_else(|| operation("Target window was not identified"))?;
                    desktop.post_close(hwnd, pid)?;
                    wait_for(
                        call,
                        &mut child,
                        action_deadline,
                        |child| Ok(child.exited()),
                    )
                }
                "screenshot" => {
                    let hwnd =
                        window.ok_or_else(|| operation("Target window was not identified"))?;
                    let sequence = send_runtime_request(
                        call,
                        &mut child,
                        desktop.clone(),
                        RuntimeRequestOptions {
                            window: hwnd,
                            process_id: pid,
                            op_code: 5,
                            x: 0,
                            y: 0,
                            key: 0,
                            text: "",
                            deadline: action_deadline,
                        },
                        &mut sequence,
                    )?;
                    let name = step["name"].as_str().expect("validated screenshot name");
                    let bitmap = directory.join(format!("capture-{sequence}.bmp"));
                    let png = directory.join(format!("{index}-{name}.png"));
                    let capture = bmp_to_png(&bitmap, &png)?;
                    fs::remove_file(&bitmap)
                        .map_err(|_| operation("Capture bitmap could not be removed"))?;
                    row["screenshot"] = capture;
                    Ok(())
                }
                "click" | "text" | "key" => {
                    let hwnd =
                        window.ok_or_else(|| operation("Target window was not identified"))?;
                    let _ = desktop.window_title(hwnd, pid)?;
                    for _ in 0..16 {
                        child.pump(0, true)?;
                    }
                    debug_boundary = child.debug_output().len();
                    let (operation, x, y, key, text) = match action {
                        "click" => {
                            let (width, height) = desktop.client_size(hwnd, pid)?;
                            let x = step["x"].as_f64().expect("validated coordinate") as i32;
                            let y = step["y"].as_f64().expect("validated coordinate") as i32;
                            if x >= width || y >= height {
                                return Err(operation("Click outside client bounds"));
                            }
                            (2, x, y, 0, "")
                        }
                        "text" => (3, 0, 0, 0, step["text"].as_str().expect("validated text")),
                        _ => (
                            4,
                            0,
                            0,
                            virtual_key(step["key"].as_str().expect("validated key"))?,
                            "",
                        ),
                    };
                    send_runtime_request(
                        call,
                        &mut child,
                        desktop.clone(),
                        RuntimeRequestOptions {
                            window: hwnd,
                            process_id: pid,
                            op_code: operation,
                            x,
                            y,
                            key,
                            text,
                            deadline: action_deadline,
                        },
                        &mut sequence,
                    )?;
                    let wake = Instant::now() + Duration::from_millis(150);
                    wait_for(call, &mut child, action_deadline, |_| {
                        Ok(Instant::now() >= wake)
                    })
                }
                _ => Err(invalid("Unknown scenario action")),
            }
        })();
        if let Err(error) = result {
            failure = Some(error);
            break;
        }
        row["ok"] = Value::Bool(true);
        completed_steps.push(row);
    }

    if failure.is_none() {
        if !child.exited() {
            failure = Some(operation("Program exited before requested state"));
        } else if u64::from(child.exit_code()) != expected {
            failure = Some(operation("Unexpected exit code"));
        } else if child.unhandled_exception() {
            failure = Some(operation("Runtime process raised an unhandled exception"));
        }
    }
    let context_stopped = failure.as_ref().is_some_and(is_context_stop);
    let termination = child.terminate();
    let (stdout, stderr) = call
        .owner
        .finish_output_process(owner_id)
        .map_err(|error| {
            outcome_unknown(format!(
                "Runtime scenario output cleanup failed: {}",
                error.message
            ))
        })?;
    if let Err(cleanup) = termination {
        return Err(outcome_unknown(format!(
            "Runtime scenario child could not be reaped: {}",
            cleanup.message
        )));
    }
    if context_stopped {
        return Err(failure.expect("context stop was checked"));
    }
    let mut report = json!({
        "ok": failure.is_none(),
        "scenario": path_text(&path),
        "exe": image,
        "pid": pid,
        "expected_exit_code": expected,
        "exit_code": child.exit_code(),
        "terminated": child.terminated(),
        "unhandled_exception": child.unhandled_exception(),
        "debug_output": child.debug_output(),
        "stdout": String::from_utf8_lossy(&stdout.bytes),
        "stderr": String::from_utf8_lossy(&stderr.bytes),
        "output_truncated": stdout.truncated || stderr.truncated,
        "steps": completed_steps,
        "automation": {
            "desktop": desktop.name(),
            "foreground_input": false,
            "screen_capture": false,
        },
        "directory": path_text(&directory),
        "report": path_text(&directory.join("report.json")),
    });
    if let Some(error) = failure {
        report["error"] = Value::String(error.message);
    }
    call.check()?;
    let encoded = serde_json::to_vec_pretty(&report)
        .map_err(|_| operation("Runtime report could not be encoded"))?;
    write_atomic(&directory.join("report.json"), &encoded, false)?;
    Ok(report)
}

fn validate_scenario(value: &Value) -> Result<(), ToolError> {
    if value.get("version").and_then(Value::as_u64) != Some(1) {
        return Err(invalid("Scenario must be version=1"));
    }
    let fields = ["version", "steps", "expected_exit_code"];
    if value.as_object().map_or(true, |object| {
        object.keys().any(|key| !fields.contains(&key.as_str()))
    }) {
        return Err(invalid("Unknown scenario field"));
    }
    let steps = value["steps"]
        .as_array()
        .ok_or_else(|| invalid("Scenario requires 1..200 steps"))?;
    if steps.is_empty() || steps.len() > 200 {
        return Err(invalid("Scenario requires 1..200 steps"));
    }
    if value.get("expected_exit_code").is_some_and(|code| {
        code.as_u64()
            .map_or(true, |code| code > u64::from(u32::MAX))
    }) {
        return Err(invalid("Invalid expected exit code"));
    }
    let fields: [(&str, &[&str]); 10] = [
        ("wait_window", &["title_contains"]),
        ("click", &["x", "y"]),
        ("text", &["text"]),
        ("key", &["key"]),
        ("wait", &["seconds"]),
        ("assert_debug", &["contains", "after_action"]),
        ("assert_title", &["contains"]),
        ("screenshot", &["name"]),
        ("close", &[]),
        ("wait_exit", &[]),
    ];
    let keys = [
        "ENTER",
        "TAB",
        "BACKSPACE",
        "SPACE",
        "ESC",
        "ESCAPE",
        "LEFT",
        "RIGHT",
        "UP",
        "DOWN",
        "HOME",
        "END",
        "DELETE",
        "PAGEUP",
        "PAGEDOWN",
    ];
    let mut assertions = 0;
    for step in steps {
        let object = step
            .as_object()
            .ok_or_else(|| invalid("Unknown scenario action"))?;
        let action = step
            .get("action")
            .and_then(Value::as_str)
            .ok_or_else(|| invalid("Unknown scenario action"))?;
        let allowed = fields
            .iter()
            .find_map(|(name, allowed)| (*name == action).then_some(*allowed))
            .ok_or_else(|| invalid("Unknown scenario action"))?;
        if object
            .keys()
            .any(|key| key != "action" && key != "timeout" && !allowed.contains(&key.as_str()))
        {
            return Err(invalid("Unknown scenario step field"));
        }
        let timeout = step
            .get("timeout")
            .map_or(Some(5.0), Value::as_f64)
            .filter(|timeout| timeout.is_finite() && *timeout > 0.0 && *timeout <= 120.0)
            .ok_or_else(|| invalid("Step timeout must be (0,120]"))?;
        let _ = timeout;
        for field in ["title_contains", "contains", "text", "name"] {
            if allowed.contains(&field) {
                let text = step
                    .get(field)
                    .and_then(Value::as_str)
                    .filter(|text| !text.is_empty() && !text.contains('\0'))
                    .ok_or_else(|| invalid("Invalid scenario text"))?;
                if text.encode_utf16().count() > 4096 {
                    return Err(invalid("Invalid scenario text"));
                }
            }
        }
        if action == "click" {
            for key in ["x", "y"] {
                if step
                    .get(key)
                    .and_then(Value::as_i64)
                    .map_or(true, |coordinate| !(0..32768).contains(&coordinate))
                {
                    return Err(invalid("Invalid click coordinate"));
                }
            }
        }
        if action == "key"
            && !step
                .get("key")
                .and_then(Value::as_str)
                .is_some_and(|key| keys.contains(&key))
        {
            return Err(invalid("Unsupported scenario key"));
        }
        if action == "wait"
            && step
                .get("seconds")
                .and_then(Value::as_f64)
                .map_or(true, |seconds| {
                    !seconds.is_finite() || !(0.0..=30.0).contains(&seconds)
                })
        {
            return Err(invalid("Wait must be [0,30] seconds"));
        }
        if action == "screenshot" {
            let name = step["name"].as_str().expect("validated scenario text");
            if name.len() > 80
                || !name
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
            {
                return Err(invalid("Invalid screenshot name"));
            }
        }
        if action == "assert_debug" {
            if step
                .get("after_action")
                .is_some_and(|value| !value.is_boolean())
            {
                return Err(invalid("after_action must be boolean"));
            }
            assertions += 1;
        } else if action == "assert_title" {
            assertions += 1;
        }
    }
    if assertions == 0 {
        return Err(invalid("Scenario requires a state assertion"));
    }
    if !matches!(
        steps.last().and_then(|step| step["action"].as_str()),
        Some("close" | "wait_exit")
    ) {
        return Err(invalid("Scenario must end with close or wait_exit"));
    }
    Ok(())
}

fn preview_capture(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = with_project(call)?;
    let recipe = call
        .arguments
        .get("recipe")
        .and_then(Value::as_str)
        .unwrap_or("project");
    if !matches!(recipe, "project" | "executable") {
        return Err(invalid("Invalid preview recipe"));
    }
    let info = project.info(call.context)?;
    let mut warnings = Vec::new();
    let mut fingerprint = project.original.clone();
    fingerprint.extend_from_slice(format!("|{recipe}").as_bytes());
    let mut executable_metadata = None;
    if recipe == "executable" {
        let root = project
            .file
            .parent()
            .ok_or_else(|| operation("Project has no directory"))?;
        let executables = super::files(root, true, true, call.context)?
            .into_iter()
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("exe"))
            })
            .collect::<Vec<_>>();
        if executables.len() == 1 {
            let metadata = inspect_pe(&executables[0])?;
            fingerprint.extend_from_slice(metadata["sha256"].as_str().unwrap_or("").as_bytes());
            executable_metadata = Some(metadata.clone());
        } else {
            warnings.push(format!(
                "Expected one unambiguous executable; found {}",
                executables.len()
            ));
            let candidates = Value::Array(
                executables
                    .iter()
                    .map(|path| Value::String(path_text(path)))
                    .collect(),
            );
            fingerprint.extend_from_slice(
                serde_json::to_string(&candidates)
                    .map_err(|_| operation("Preview candidates could not be encoded"))?
                    .as_bytes(),
            );
        }
    }
    if let Some(entries) = info["entrypoints"].as_array() {
        for entry in entries {
            call.check()?;
            if let Some(entry) = entry.as_str() {
                let entrypoint =
                    read_bytes(&project.file.parent().unwrap().join(entry), MAX_FILE_BYTES)?;
                fingerprint.extend_from_slice(sha256(&entrypoint).as_bytes());
            }
        }
    }
    let fingerprint = sha256(&fingerprint);
    let root = preview_root(call, &project)?;
    let index = preview_index(&project.file, recipe);
    let index_path = root.join(index);
    if !bool_arg(call.arguments, "force") && index_path.is_file() {
        let cached = read_json(&index_path)?;
        if cached.get("fingerprint").and_then(Value::as_str) == Some(&fingerprint) {
            let mut cached = cached;
            cached["cached"] = Value::Bool(true);
            return Ok(cached);
        }
    }
    let mut bundle_id = format!("bundle-{}", unique());
    bundle_id.make_ascii_lowercase();
    let bundle = root.join(&bundle_id);
    let artifacts = json!([{"path": "artifacts/ide-state.json", "kind": "inspection"}]);
    let mut result = json!({
        "status": if warnings.is_empty() { "ok" } else { "partial" },
        "warnings": warnings,
        "fingerprint": fingerprint,
        "cached": false,
        "bundle_id": bundle_id,
        "recipe": recipe,
        "project": info,
        "bundle_dir": path_text(&bundle),
        "manifest_path": path_text(&bundle.join("report.json")),
        "artifacts": artifacts,
    });
    if recipe == "executable" {
        result["exe"] = executable_metadata.unwrap_or(Value::Null);
    }
    if call.dry_run {
        return Ok(result);
    }
    call.check()?;
    if root.exists() && !root.is_dir() {
        return Err(operation("Preview root is not a directory"));
    }
    fs::create_dir_all(bundle.join("artifacts"))
        .map_err(|_| operation("Preview bundle cannot be created"))?;
    let bytes = serde_json::to_vec_pretty(&result)
        .map_err(|_| operation("Preview manifest could not be encoded"))?;
    write_atomic(&bundle.join("artifacts/ide-state.json"), &bytes, false)?;
    write_atomic(&bundle.join("report.json"), &bytes, false)?;
    write_atomic(&index_path, &bytes, true)?;
    call.check()?;
    Ok(result)
}

fn preview_latest(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = with_project(call)?;
    let root = preview_root(call, &project)?;
    let requested = call.arguments.get("recipe").and_then(Value::as_str);
    let candidates = requested.map_or_else(|| vec!["project", "executable"], |recipe| vec![recipe]);
    let mut found = None;
    for recipe in candidates {
        let path = root.join(preview_index(&project.file, recipe));
        if path.is_file() {
            let modified = fs::metadata(&path)
                .and_then(|metadata| metadata.modified())
                .ok();
            if found.as_ref().map_or(
                true,
                |(_, previous): &(Value, Option<std::time::SystemTime>)| modified > *previous,
            ) {
                found = Some((read_json(&path)?, modified));
            }
        }
    }
    let Some((value, _)) = found else {
        return Err(operation("No preview for selected project and recipe"));
    };
    Ok(value)
}

fn preview_root(call: &Call<'_>, project: &Project) -> Result<PathBuf, ToolError> {
    let default = project
        .file
        .parent()
        .ok_or_else(|| operation("Project has no directory"))?
        .join(".xcmcp-preview");
    let root = call
        .arguments
        .get("root_dir")
        .and_then(Value::as_str)
        .map(Path::new)
        .map(canonical_path)
        .transpose()?
        .unwrap_or(canonical_path(&default)?);
    Ok(root)
}

fn preview_index(project: &Path, recipe: &str) -> String {
    format!(
        "{}.json",
        sha256(format!("{}|{}", path_text(project).to_lowercase(), recipe).as_bytes())
    )
}

fn read_json(path: &Path) -> Result<Value, ToolError> {
    let bytes = read_bytes(path, MAX_FILE_BYTES)?;
    serde_json::from_slice(&bytes).map_err(|_| operation("Preview index is invalid JSON"))
}

fn inspect_pe(path: &Path) -> Result<Value, ToolError> {
    let bytes = read_bytes(path, 256 * 1024 * 1024)?;
    if bytes.len() < 64 || &bytes[..2] != b"MZ" {
        return Err(invalid("Invalid DOS header"));
    }
    let pe_offset = u32::from_le_bytes(bytes[60..64].try_into().expect("four-byte range")) as usize;
    let signature = bytes.get(pe_offset..pe_offset.saturating_add(4));
    if signature != Some(b"PE\0\0") || bytes.len().saturating_sub(pe_offset) < 24 {
        return Err(invalid("Invalid PE signature"));
    }
    let machine = u16::from_le_bytes(
        bytes[pe_offset + 4..pe_offset + 6]
            .try_into()
            .expect("two-byte range"),
    );
    let architecture = match machine {
        0x8664 => "AMD64",
        0x014c => "x86",
        0xaa64 => "ARM64",
        _ => "unknown",
    };
    Ok(json!({
        "path": path_text(path),
        "architecture": architecture,
        "bytes": bytes.len(),
        "sha256": sha256(&bytes),
    }))
}

#[cfg(all(windows, test))]
#[path = "../../tests/support/mod.rs"]
mod support;

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(windows)]
    #[test]
    fn nested_private_ide_stages_shared_junctions_and_cleans_only_its_links() {
        use crate::NativeWorkspaceHost;
        use std::sync::Arc;
        use xcmcp_core::{Cancellation, ToolContext};

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let source = root.join("安装目录");
        let outer = root.join("xcmcp-native-outer");
        let child = root.join("xcmcp-native-child");
        let project = root.join("sample.xcproj");
        let plugin = root.join("plug_xcmcp.dll");
        let resource = Path::new("data/XC-Module/共享.txt");
        fs::create_dir_all(source.join("data/config")).unwrap();
        fs::create_dir(source.join("data/XC-Module")).unwrap();
        fs::write(source.join(resource), b"shared").unwrap();
        fs::write(source.join("data/config/config.config"), "<config/>").unwrap();
        fs::write(source.join("炫彩IDE.exe"), b"fixture").unwrap();
        fs::write(&plugin, b"fixture").unwrap();

        let owner = NativeWorkspaceHost::new(Arc::new(support::TestHost {
            project: String::new(),
        }));
        let mut call = Call {
            arguments: &serde_json::Map::new(),
            ide: &source,
            project: Some(&project),
            dry_run: false,
            context: &ToolContext {
                cancellation: &Cancellation::default(),
                deadline: None,
            },
            owner: &owner,
        };
        let mut outer_links = Vec::new();
        stage_private_installation(&call, &outer, &project, &plugin, &mut outer_links).unwrap();
        call.ide = &outer;
        let mut child_links = Vec::new();
        stage_private_installation(&call, &child, &project, &plugin, &mut child_links).unwrap();
        assert_eq!(child_links, [child.join("data/XC-Module")]);
        assert_eq!(
            fs::canonicalize(child.join(resource)).unwrap(),
            fs::canonicalize(source.join(resource)).unwrap()
        );
        assert_eq!(fs::read(child.join(resource)).unwrap(), b"shared");
        cleanup_private(&child, &child_links).unwrap();
        assert!(!child.exists());
        assert_eq!(fs::read(outer.join(resource)).unwrap(), b"shared");
        cleanup_private(&outer, &outer_links).unwrap();
        assert!(!outer.exists());
        assert_eq!(fs::read(source.join(resource)).unwrap(), b"shared");
        owner.shutdown().unwrap();
    }

    #[cfg(windows)]
    #[test]
    fn private_stop_child_fixture() {
        let Some(release) = std::env::var_os("XCMCP_STOP_FIXTURE_RELEASE") else {
            return;
        };
        let deadline = Instant::now() + Duration::from_secs(30);
        while !Path::new(&release).exists() && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[cfg(windows)]
    #[test]
    fn failed_private_stop_retains_live_process_session_and_retry() {
        use crate::NativeWorkspaceHost;
        use std::sync::{Arc, Mutex};
        use xcmcp_core::{Cancellation, ToolContext};
        use xcmcp_host_win::workspace_native::{OwnedChild, PrivateDesktop};

        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path();
        let base = root.join("xcmcp-native-stop-fixture");
        let session = root.join("session");
        fs::create_dir(&base).unwrap();
        fs::create_dir(&session).unwrap();
        let release = root.join("release");
        let desktop = PrivateDesktop::create().unwrap();
        let child = OwnedChild::spawn(
            &std::env::current_exe().unwrap(),
            &[
                "--exact".into(),
                "native::process::tests::private_stop_child_fixture".into(),
            ],
            root,
            desktop.name(),
            &[(
                "XCMCP_STOP_FIXTURE_RELEASE".into(),
                release.clone().into_os_string(),
            )],
            false,
            false,
        )
        .unwrap();
        let owner = NativeWorkspaceHost::new(Arc::new(support::TestHost {
            project: String::new(),
        }));
        let process_owner_id = owner.register_process(child.process_tree()).unwrap();
        let mut ide = PrivateIde {
            registry: base.join("registry"),
            base: base.clone(),
            state_directory: Some(session.clone()),
            project: root.join("sample.xcproj"),
            desktop,
            child,
            identity: Value::Null,
            touched: Instant::now(),
            idle_timeout: Duration::from_secs(60),
            process_owner_id,
            junctions: vec![],
            cleaned: false,
        };
        ide.persist("running").unwrap();
        let record = session.join("instance.json");
        let original = fs::read(&record).unwrap();
        let key = private_instance_key(&canonical_path(&session).unwrap());
        let instance = Arc::new(Mutex::new(ide));
        owner
            .register_private(key.clone(), instance.clone())
            .unwrap();
        let arguments = json!({"instance": session});
        let cancellation = Cancellation::default();
        let call = Call {
            arguments: arguments.as_object().unwrap(),
            ide: root,
            project: None,
            dry_run: false,
            context: &ToolContext {
                cancellation: &cancellation,
                deadline: None,
            },
            owner: &owner,
        };

        let failure = ide_stop(&call).unwrap_err();
        assert_eq!(
            failure.message,
            "Cannot identify or close private IDE window on its desktop"
        );
        assert!(Arc::ptr_eq(
            &owner.private_instance(&key).unwrap().unwrap(),
            &instance
        ));
        assert!(owner
            .owned
            .lock()
            .unwrap()
            .jobs
            .contains_key(&process_owner_id));
        assert_eq!(fs::read(&record).unwrap(), original);
        assert!(base.is_dir());
        {
            let mut ide = instance.lock().unwrap();
            assert!(!ide.child.pump(0, false).unwrap());
            fs::write(release, b"exit").unwrap();
            assert!(ide.child.pump(5000, false).unwrap());
            assert_eq!(ide.child.exit_code(), 0);
        }
        assert_eq!(ide_stop(&call).unwrap()["status"], "stopped");
        assert!(owner.private_instance(&key).unwrap().is_none());
        assert!(!owner
            .owned
            .lock()
            .unwrap()
            .jobs
            .contains_key(&process_owner_id));
        let state: Value = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        assert_eq!(state["status"], "stopped");
        assert!(!base.exists());
        owner.shutdown().unwrap();
    }

    #[test]
    fn compiler_output_matches_native_diagnostic_fields() {
        let output = concat!(
            "错误列表: 共有(1)个错误\r\n",
            "解析错误: C:\\fixture\\main.xc(2), 列(3-7)\r\n",
            "    不存在的函数()\r\n",
            "C:\\fixture\\native.cpp : warning C4996: deprecated API\r\n",
            "编译失败"
        );
        let compiler = parse_compiler(output);
        assert_eq!(compiler["compiled"], false);
        assert_eq!(compiler["failed"], true);
        assert_eq!(compiler["terminal"], true);
        assert_eq!(compiler["ok"], false);
        assert_eq!(compiler["errorCount"], 1);
        assert_eq!(compiler["warningCount"], 1);
        assert_eq!(compiler["diagnostics"][0]["file"], "C:\\fixture\\main.xc");
        assert_eq!(compiler["diagnostics"][0]["line"], 2);
        assert_eq!(compiler["diagnostics"][0]["column"], 3);
        assert_eq!(compiler["diagnostics"][0]["message"], "    不存在的函数()");
        assert_eq!(compiler["diagnostics"][1]["severity"], "warning");
        assert_eq!(compiler["diagnostics"][1]["code"], "C4996");
        assert_eq!(compiler["diagnostics"][1]["message"], "deprecated API");
    }

    #[test]
    fn compiler_success_requires_reported_zero_errors_and_new_completion_marker() {
        let success = parse_compiler("错误列表: 共有(0)个错误\n编译完成, 耗时 1.25 秒");
        assert_eq!(success["compiled"], true);
        assert_eq!(success["terminal"], true);
        assert_eq!(success["ok"], true);
        assert_eq!(success["errorCount"], 0);

        let incomplete = parse_compiler("编译完成, 耗时 1.25 秒");
        assert_eq!(incomplete["compiled"], true);
        assert_eq!(incomplete["errorCount"], Value::Null);
        assert_eq!(incomplete["ok"], false);
    }

    #[test]
    fn compiler_never_lets_a_zero_summary_erase_an_error() {
        let output = concat!(
            "错误列表: 共有(0)个错误\n",
            "编译中...\n",
            "错误列表: 共有(1)个错误\n",
            "编译完成, 耗时 12ms\n错误列表: 错误(0)"
        );
        let compiler = parse_compiler(output);
        assert_eq!(compiler["errorCount"], 1);
        assert_eq!(compiler["failed"], true);
        assert_eq!(compiler["compiled"], false);
        assert_eq!(compiler["ok"], false);
    }

    #[test]
    fn compiler_preserves_check_diagnostics_across_output_changes() {
        let failed = concat!(
            "检查代码失败\r\n----- 🐞错误列表: -----\r\n",
            "🐛检查错误: E:\\app\\src\\regression\\regression_host_game.xc(452), 列(154-166)\r\n",
            "未定义:minimize_box\r\n"
        );
        let success = "编译完成, 耗时 12ms\n错误列表: 错误(0)";
        let mut compiler = json!({});
        update_compiler(&mut compiler, "🐞*代码检查失败, path: main.xc(452)");
        update_compiler(&mut compiler, failed);
        update_compiler(&mut compiler, &format!("{failed}{success}"));
        update_compiler(&mut compiler, "");
        update_compiler(&mut compiler, success);
        assert_eq!(compiler["errorCount"], 1);
        assert_eq!(compiler["compiled"], false);
        assert_eq!(compiler["ok"], false);
        assert_eq!(
            compiler["diagnostics"][0]["file"],
            r"E:\app\src\regression\regression_host_game.xc"
        );
        assert_eq!(compiler["diagnostics"][0]["line"], 452);
        assert_eq!(compiler["diagnostics"][0]["column"], 154);
        assert_eq!(compiler["diagnostics"][0]["message"], "未定义:minimize_box");
    }

    #[test]
    fn compiler_does_not_need_a_footer_to_detect_check_failure() {
        for line in [
            "检查代码失败",
            "🐞*代码检查失败, path: main.xc(2)",
            "🐛检查错误：未定义:minimize_box",
            "解析代码失败",
        ] {
            let compiler = parse_compiler(line);
            assert_eq!(compiler["failed"], true, "{line}");
            assert_eq!(compiler["terminal"], true);
            assert_eq!(compiler["errorCount"], 1);
        }
        let warning = parse_compiler("C:\\检查代码失败\\test.cpp : warning C4996: deprecated\n编译完成, 耗时 12ms\n错误列表: 错误(0)");
        assert_eq!(warning["warningCount"], 1);
        assert_eq!(warning["ok"], true);
    }

    #[test]
    fn compiler_parser_matches_the_existing_crlf_fixture() {
        let output = "source.cpp(4) : error C1234: message\r\nother.cpp : 警告 C4567: 注意\r\n";
        let compiler = parse_compiler(output);
        assert_eq!(compiler["errorCount"], 1);
        assert_eq!(compiler["warningCount"], 1);
        assert_eq!(compiler["output"], output);
        assert_eq!(compiler["diagnostics"][0]["file"], "source.cpp(4)");
        assert_eq!(compiler["diagnostics"][0]["message"], "message");
        assert_eq!(compiler["diagnostics"][1]["file"], "other.cpp");
        assert_eq!(compiler["diagnostics"][1]["message"], "注意");
    }

    #[test]
    fn shutdown_cancels_owned_stalled_http_before_joining_the_idle_reaper() {
        use std::io::{Read, Write};
        use std::net::{Ipv4Addr, TcpListener};
        use std::sync::mpsc;

        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (accepted_tx, accepted_rx) = mpsc::channel();
        let server = thread::spawn(move || {
            let (mut socket, _) = listener.accept().unwrap();
            let mut request = Vec::new();
            let mut byte = [0u8; 1];
            while !request.ends_with(b"\r\n\r\n") {
                if socket.read(&mut byte).unwrap_or(0) == 0 {
                    return;
                }
                request.push(byte[0]);
            }
            socket
                .write_all(
                    b"HTTP/1.1 200 OK\r\nContent-Length: 4096\r\nConnection: keep-alive\r\n\r\n",
                )
                .unwrap();
            accepted_tx.send(()).unwrap();
            let _ = socket.read(&mut byte);
        });
        let cancellation = xcmcp_host_win::workspace_native::PrivateHttpCancellation::new();
        let state = std::sync::Arc::new(std::sync::Mutex::new(OwnedState::default()));
        state
            .lock()
            .unwrap()
            .http_cancellations
            .insert(1, cancellation.clone());
        let stop = std::sync::Arc::new((std::sync::Mutex::new(false), std::sync::Condvar::new()));
        let reaper = start_idle_reaper(std::sync::Arc::downgrade(&state), stop.clone()).unwrap();
        let request_cancellation = cancellation.clone();
        let request = thread::spawn(move || {
            xcmcp_host_win::workspace_native::private_http_request_cancellable(
                port,
                "/mcp",
                "fixture",
                Some(b"{}"),
                5000,
                &request_cancellation,
            )
        });
        accepted_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let started = Instant::now();
        state.lock().unwrap().shutdown().unwrap();
        assert!(request.join().unwrap().is_err());
        *stop.0.lock().unwrap() = true;
        stop.1.notify_all();
        reaper.join().unwrap();
        server.join().unwrap();
        assert!(started.elapsed() < Duration::from_millis(300));
    }

    #[test]
    fn preview_index_matches_cpp_lowercase_project_key() {
        let upper = preview_index(Path::new("C:/Work/DEMO.XCPROJ"), "project");
        let lower = preview_index(Path::new("c:/work/demo.xcproj"), "project");
        assert_eq!(upper, lower);
    }
}
