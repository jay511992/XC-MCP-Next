//! Rust-owned exports and lifecycle for the Windows plugin ABI.
//!
//! DllMain is deliberately absent: initialization, waits, logging and thread
//! joins all happen through explicit host entrypoints, never under loader lock.

#![deny(unsafe_op_in_unsafe_fn)]

pub use xcmcp_core as core;

use serde_json::Value;
use std::collections::HashMap;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::{self, JoinHandle, ThreadId};
use std::time::Duration;
use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError, ToolRegistry};
use xcmcp_host_win::{
    HostContext, HostContextHandle, HostHandles, McpLogPane, ModuleLease, UiDispatcherShutdown,
    UiThreadDispatcher,
};
use xcmcp_ide_tools::{
    LiveRuntime, LiveTools, RuntimeLogStats, RuntimeStatus, ServerAction, ServerActionResult,
};
use xcmcp_mcp::Mcp;
use xcmcp_transport::{
    request_handler, HostMetadata as TransportHostMetadata, Transport, TransportConfig,
};
use xcmcp_workspace::{NativeWorkspaceHost, WorkspaceHost, WorkspaceTools};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Phase {
    Fresh,
    Initializing,
    Active,
    Closing,
    Closed,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum RegistryOwner {
    Live,
    Workspace,
}

/// One registry composed directly from the two canonical catalogs. Calls are
/// dispatched by the catalog owner, never tried against both registries.
pub struct PluginToolRegistry {
    live: Arc<dyn ToolRegistry>,
    workspace: Arc<dyn ToolRegistry>,
    owners: HashMap<String, RegistryOwner>,
    catalog_json: String,
}

impl PluginToolRegistry {
    pub fn new(
        live: Arc<dyn ToolRegistry>,
        workspace: Arc<dyn ToolRegistry>,
    ) -> Result<Self, ToolError> {
        let live_definitions = parse_catalog(live.list_json()?, "live")?;
        let workspace_definitions = parse_catalog(workspace.list_json()?, "workspace")?;
        let mut owners = HashMap::new();
        for (definitions, owner) in [
            (&live_definitions, RegistryOwner::Live),
            (&workspace_definitions, RegistryOwner::Workspace),
        ] {
            for definition in definitions {
                let name = definition
                    .get("name")
                    .and_then(Value::as_str)
                    .ok_or_else(|| catalog_error("tool definition has no string name"))?;
                if owners.insert(name.to_owned(), owner).is_some() {
                    return Err(catalog_error(
                        "live and workspace catalogs contain a duplicate name",
                    ));
                }
            }
        }
        let definitions = live_definitions
            .into_iter()
            .chain(workspace_definitions)
            .collect::<Vec<_>>();
        let catalog_json = serde_json::to_string(&definitions)
            .map_err(|_| catalog_error("composed catalog could not be encoded"))?;
        Ok(Self {
            live,
            workspace,
            owners,
            catalog_json,
        })
    }
}

impl ToolRegistry for PluginToolRegistry {
    fn list_json(&self) -> Result<String, ToolError> {
        Ok(self.catalog_json.clone())
    }

    fn call_json(
        &self,
        name: &str,
        arguments_json: &str,
        context: &ToolContext<'_>,
    ) -> Result<String, ToolError> {
        match self.owners.get(name) {
            Some(RegistryOwner::Live) => self.live.call_json(name, arguments_json, context),
            Some(RegistryOwner::Workspace) => {
                self.workspace.call_json(name, arguments_json, context)
            }
            None => Err(ToolError::new(
                ErrorKind::InvalidInput,
                format!("unknown MCP tool: {name}"),
                RetrySafety::NotRetryable,
            )),
        }
    }
}

fn parse_catalog(json: String, owner: &str) -> Result<Vec<Value>, ToolError> {
    serde_json::from_str::<Vec<Value>>(&json)
        .map_err(|_| catalog_error(&format!("{owner} tool catalog is not a JSON array")))
}

fn catalog_error(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        format!("plugin tool composition failed: {message}"),
        RetrySafety::NotRetryable,
    )
}

trait UiShutdown: Send + Sync {
    fn quiesce(&self) -> Result<(), String>;
    fn destroy(&self) -> Result<(), String>;

    #[cfg(all(xcmcp_loader_harness, windows))]
    fn loader_harness_window_alive(&self) -> bool {
        false
    }
}

#[cfg(test)]
trait WorkspaceShutdown: Send + Sync {
    fn shutdown(&self) -> Result<(), String>;
}

struct WindowsUiShutdown(UiDispatcherShutdown);

impl UiShutdown for WindowsUiShutdown {
    fn quiesce(&self) -> Result<(), String> {
        #[cfg(xcmcp_loader_harness)]
        match LOADER_TEST_SHUTDOWN_FAULT.swap(0, std::sync::atomic::Ordering::AcqRel) {
            1 => panic!("loader harness injected dispatcher shutdown panic"),
            2 => return Err("loader harness injected dispatcher shutdown failure".into()),
            _ => {}
        }
        self.0.quiesce().map_err(format_tool_error)
    }

    fn destroy(&self) -> Result<(), String> {
        self.0.destroy().map_err(format_tool_error)
    }

    #[cfg(all(xcmcp_loader_harness, windows))]
    fn loader_harness_window_alive(&self) -> bool {
        self.0.is_window_alive_for_loader_harness()
    }
}

fn format_tool_error(error: ToolError) -> String {
    format!("{:?}: {}", error.kind, error.message)
}

struct HostOwner {
    context: Arc<dyn HostContext>,
    invalidate: Box<dyn Fn() + Send + Sync>,
}

impl HostOwner {
    fn from_handle(handle: Arc<HostContextHandle>) -> Self {
        let context: Arc<dyn HostContext> = handle.clone();
        Self {
            context,
            invalidate: Box::new(move || handle.invalidate()),
        }
    }

    fn invalidate(&self) {
        (self.invalidate)();
    }
}

trait RuntimeTransport: Send + Sync {
    fn start(&self) -> Result<(), String>;
    fn startup_notice(&self, result: &Result<(), String>) -> String {
        match result {
            Ok(()) => "MCP HTTP server started".into(),
            Err(error) => format!("MCP HTTP server did not start: {error}"),
        }
    }
    fn request_stop(&self);
    fn stop(&self);
}

struct HttpTransport(OnceLock<Transport>);

impl HttpTransport {
    fn new() -> Self {
        Self(OnceLock::new())
    }

    fn install(&self, transport: Transport) -> Result<(), String> {
        self.0
            .set(transport)
            .map_err(|_| "HTTP transport was already installed".to_string())
    }

    fn transport(&self) -> Result<&Transport, String> {
        self.0
            .get()
            .ok_or_else(|| "HTTP transport is not installed".to_string())
    }
}

impl RuntimeTransport for HttpTransport {
    fn start(&self) -> Result<(), String> {
        self.0
            .get()
            .ok_or_else(|| "HTTP transport is not installed".to_string())?
            .start()
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn startup_notice(&self, result: &Result<(), String>) -> String {
        match result {
            Ok(()) => self
                .transport()
                .ok()
                .and_then(Transport::server_info)
                .map(|server| {
                    format!(
                        "MCP 服务已启动  http://127.0.0.1:{}/mcp  instance={}",
                        server.port, server.instance_id
                    )
                })
                .unwrap_or_else(|| "MCP HTTP server started".into()),
            Err(error) => format!("MCP 服务启动失败: {error}"),
        }
    }

    fn request_stop(&self) {
        if let Some(transport) = self.0.get() {
            transport.request_stop();
        }
    }

    fn stop(&self) {
        if let Some(transport) = self.0.get() {
            transport.stop();
        }
    }
}

struct HttpLiveRuntime {
    transport: Weak<HttpTransport>,
    pane: Option<Arc<McpLogPane>>,
}

impl HttpLiveRuntime {
    fn transport(&self) -> Result<Arc<HttpTransport>, ToolError> {
        self.transport.upgrade().ok_or_else(|| {
            ToolError::new(
                ErrorKind::HostUnavailable,
                "plugin HTTP runtime is shutting down",
                RetrySafety::SafeToRetry,
            )
        })
    }
}

impl LiveRuntime for HttpLiveRuntime {
    fn status(&self, context: &ToolContext<'_>) -> Result<RuntimeStatus, ToolError> {
        context.check()?;
        let owner = self.transport()?;
        let transport = owner.transport().map_err(runtime_error)?;
        let info = transport.server_info();
        let pane = self
            .pane
            .as_ref()
            .map(|owner| owner.stats())
            .unwrap_or_default();
        let status = RuntimeStatus {
            running: transport.is_running(),
            port: info
                .as_ref()
                .map_or_else(|| transport.preferred_port(), |server| server.port),
            instance_id: info.map_or_else(String::new, |server| server.instance_id),
            pid: std::process::id(),
            log: RuntimeLogStats {
                pane: pane.pane,
                visible: pane.visible,
                rows: pane.rows.max(0) as u32,
                pending: pane.pending,
                exchanges: transport.transcript_stats().exchanges,
                lines: pane.lines,
                dropped: pane.dropped,
            },
        };
        context.check()?;
        Ok(status)
    }

    fn server_action(
        &self,
        action: ServerAction,
        context: &ToolContext<'_>,
    ) -> Result<ServerActionResult, ToolError> {
        context.check()?;
        let owner = self.transport()?;
        let transport = owner.transport().map_err(runtime_error)?;
        let ok = match action {
            ServerAction::Status => true,
            ServerAction::Start => transport.start().is_ok(),
            // A request worker may stop its own listener. The plugin lifecycle
            // owner performs joins later, after the response worker can exit.
            ServerAction::Stop => {
                transport.request_stop();
                true
            }
        };
        let info = transport.server_info();
        let result = ServerActionResult {
            ok,
            running: transport.is_running(),
            port: info
                .as_ref()
                .map_or_else(|| transport.preferred_port(), |server| server.port),
            instance_id: info.map_or_else(String::new, |server| server.instance_id),
            pid: std::process::id(),
        };
        context.check()?;
        Ok(result)
    }
}

fn runtime_error(message: String) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}

struct StartupControl {
    cancelled: Mutex<bool>,
    changed: Condvar,
    /// Serializes the final cancellation check with `Transport::start`, so a
    /// delayed worker cannot create a listener after shutdown has stopped it.
    start_gate: Mutex<()>,
    result: Mutex<Option<Result<(), String>>>,
}

impl StartupControl {
    fn new() -> Self {
        Self {
            cancelled: Mutex::new(false),
            changed: Condvar::new(),
            start_gate: Mutex::new(()),
            result: Mutex::new(None),
        }
    }

    fn cancel(&self) {
        *lock(&self.cancelled) = true;
        self.changed.notify_all();
    }

    fn wait_for_host_ready(&self, delay: Duration) -> bool {
        let cancelled = lock(&self.cancelled);
        if *cancelled {
            return false;
        }
        let (cancelled, _) = self
            .changed
            .wait_timeout_while(cancelled, delay, |cancelled| !*cancelled)
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        !*cancelled
    }

    fn finish(&self, result: Result<(), String>) {
        *lock(&self.result) = Some(result);
    }

    fn result(&self) -> Option<Result<(), String>> {
        lock(&self.result).clone()
    }
}

struct RuntimeResources {
    owner_thread: ThreadId,
    module_lease: Option<ModuleLease>,
    startup: Arc<StartupControl>,
    startup_worker: Option<JoinHandle<()>>,
    ui_shutdown: Option<Box<dyn UiShutdown>>,
    transport: Option<Arc<dyn RuntimeTransport>>,
    workspace: Option<Arc<NativeWorkspaceHost>>,
    pane: Option<Arc<McpLogPane>>,
    mcp: Option<Arc<Mcp<PluginToolRegistry>>>,
    tools: Option<Arc<PluginToolRegistry>>,
    host: Option<HostOwner>,
    #[cfg(test)]
    startup_worker_exit: Option<Arc<dyn Fn() + Send + Sync>>,
    #[cfg(test)]
    test_workspace_shutdown: Option<Arc<dyn WorkspaceShutdown>>,
}

impl RuntimeResources {
    #[cfg(test)]
    fn new(
        owner_thread: ThreadId,
        ui_shutdown: Box<dyn UiShutdown>,
        host: HostOwner,
        tools: Arc<PluginToolRegistry>,
        mcp: Arc<Mcp<PluginToolRegistry>>,
        transport: Arc<dyn RuntimeTransport>,
    ) -> Self {
        Self {
            owner_thread,
            module_lease: None,
            startup: Arc::new(StartupControl::new()),
            startup_worker: None,
            ui_shutdown: Some(ui_shutdown),
            transport: Some(transport),
            workspace: None,
            pane: None,
            mcp: Some(mcp),
            tools: Some(tools),
            host: Some(host),
            #[cfg(test)]
            startup_worker_exit: None,
            test_workspace_shutdown: None,
        }
    }

    fn partial(module_lease: ModuleLease) -> Self {
        Self {
            owner_thread: thread::current().id(),
            module_lease: Some(module_lease),
            startup: Arc::new(StartupControl::new()),
            startup_worker: None,
            ui_shutdown: None,
            transport: None,
            workspace: None,
            pane: None,
            mcp: None,
            tools: None,
            host: None,
            #[cfg(test)]
            startup_worker_exit: None,
            #[cfg(test)]
            test_workspace_shutdown: None,
        }
    }

    fn start_worker(&mut self, host_ready_delay: Duration) -> Result<(), String> {
        let startup = Arc::clone(&self.startup);
        let pane = self.pane.clone();
        let transport = Arc::clone(self.transport.as_ref().expect("transport is installed"));
        #[cfg(test)]
        let worker_exit = self.startup_worker_exit.clone();
        let worker = thread::Builder::new()
            .name("xc-mcp-host-ready".into())
            .spawn(move || {
                let result = if startup.wait_for_host_ready(host_ready_delay) {
                    let _start_guard = lock(&startup.start_gate);
                    if *lock(&startup.cancelled) {
                        Err("plugin startup was cancelled".to_string())
                    } else {
                        catch_unwind(AssertUnwindSafe(|| transport.start()))
                            .unwrap_or_else(|_| Err("MCP transport startup panicked".to_string()))
                    }
                } else {
                    Err("plugin startup was cancelled".to_string())
                };
                let notice = transport.startup_notice(&result);
                if let Some(pane) = pane {
                    pane.notice(&notice);
                }
                best_effort_plugin_log(|| notice);
                startup.finish(result);
                #[cfg(test)]
                if let Some(worker_exit) = worker_exit {
                    worker_exit();
                }
            })
            .map_err(|error| format!("cannot start cancellable host-ready worker: {error}"))?;
        self.startup_worker = Some(worker);
        Ok(())
    }

    fn request_stop(&self) {
        self.startup.cancel();
        if let Some(transport) = self.transport.as_ref() {
            transport.request_stop();
        }
    }

    fn shutdown(&mut self) -> Result<(), String> {
        if thread::current().id() != self.owner_thread {
            return Err("plugin shutdown is not running on the dispatcher owner thread".into());
        }

        // Stop accepting new requests, then reject/cancel their queued UI work
        // before joining callers that may be waiting for the dispatcher.
        self.request_stop();
        if let Some(ui_shutdown) = self.ui_shutdown.as_ref() {
            ui_shutdown.quiesce()?;
        }

        // The first request_stop is deliberately lock-free: transport startup
        // can be holding start_gate while waiting for a UI-dispatched metadata
        // request. Once UI work is quiesced, reacquire the gate to close the
        // race where startup passed its cancellation check just before stop.
        {
            let _start_guard = lock(&self.startup.start_gate);
            if let Some(transport) = self.transport.as_ref() {
                transport.request_stop();
            }
        }

        if let Some(worker) = self.startup_worker.take() {
            let _ = worker.join();
        }
        if let Some(transport) = self.transport.as_ref() {
            transport.stop();
        }

        // The transport join above is the barrier that prevents new workspace
        // calls. Keep the workspace owner and host context alive until its
        // private processes and reaper have finished cleanup. On error, retain
        // every owner so the loader-residency path can retry safely.
        if let Some(workspace) = self.workspace.as_ref() {
            workspace.shutdown().map_err(format_tool_error)?;
        }
        self.workspace.take();
        #[cfg(test)]
        if let Some(workspace) = self.test_workspace_shutdown.as_ref() {
            workspace.shutdown()?;
        }
        #[cfg(test)]
        self.test_workspace_shutdown.take();

        if let Some(pane) = self.pane.as_ref() {
            pane.shutdown().map_err(format_tool_error)?;
        }
        self.pane.take();

        // The dispatcher is destroyed only after transport callers and private
        // workspace work are gone; a failure above leaves it quiesced and owned
        // so this owner-thread shutdown can be retried safely.
        if let Some(ui_shutdown) = self.ui_shutdown.as_ref() {
            ui_shutdown.destroy()?;
        }
        self.ui_shutdown.take();

        // Transport owns the MCP request closure. Release request-facing and
        // host objects only after transport and startup workers are joined.
        self.transport.take();
        self.mcp.take();
        self.tools.take();
        if let Some(host) = self.host.as_ref() {
            host.invalidate();
        }
        self.host.take();
        Ok(())
    }

    fn last_startup_error(&self) -> Option<String> {
        self.startup.result().and_then(Result::err)
    }
}

struct LifecycleState {
    phase: Phase,
    owner_thread: Option<ThreadId>,
    // A refused exit can occur even while the init guard or the owner thread
    // holds resources outside this mutex. Remember it for the whole generation.
    host_may_have_unloaded: bool,
    resources: Option<RuntimeResources>,
    last_error: Option<String>,
}

impl Default for LifecycleState {
    fn default() -> Self {
        Self {
            phase: Phase::Fresh,
            owner_thread: None,
            host_may_have_unloaded: false,
            resources: None,
            last_error: None,
        }
    }
}

impl LifecycleState {
    fn refuse_exit(&mut self, message: String) -> bool {
        self.host_may_have_unloaded = true;
        self.last_error = Some(message);
        false
    }

    fn finish_cleanup(&mut self, resources: &mut RuntimeResources, phase: Phase) {
        if self.host_may_have_unloaded {
            // The loader may already have called FreeLibrary. A retry cannot
            // release the last reference from inside the executing DLL.
            std::mem::forget(resources.module_lease.take());
        }
        self.phase = phase;
        self.owner_thread = None;
    }
}

struct LifecycleManager {
    state: Mutex<LifecycleState>,
}

impl LifecycleManager {
    fn new() -> Self {
        Self {
            state: Mutex::new(LifecycleState::default()),
        }
    }

    /// Returns true only to the initializer that must build a fresh generation.
    fn begin_init(&self) -> Result<bool, ()> {
        let mut state = lock(&self.state);
        match state.phase {
            Phase::Fresh | Phase::Closed => {
                state.phase = Phase::Initializing;
                state.host_may_have_unloaded = false;
                state.owner_thread = Some(thread::current().id());
                state.last_error = None;
                Ok(true)
            }
            Phase::Initializing | Phase::Active => Ok(false),
            Phase::Closing => Err(()),
        }
    }

    fn complete_init(&self, resources: RuntimeResources) -> Option<RuntimeResources> {
        let mut state = lock(&self.state);
        if state.phase != Phase::Initializing || state.host_may_have_unloaded {
            return Some(resources);
        }
        state.resources = Some(resources);
        state.phase = Phase::Active;
        None
    }

    fn fail_init(&self, message: String) {
        let mut state = lock(&self.state);
        if state.phase == Phase::Initializing {
            state.phase = Phase::Fresh;
            state.owner_thread = None;
            state.last_error = Some(message);
        }
    }

    fn abort_init(&self, mut resources: RuntimeResources, message: String) {
        let cleanup = catch_unwind(AssertUnwindSafe(|| resources.shutdown()))
            .unwrap_or_else(|_| Err("plugin initialization cleanup panicked".into()));
        let mut state = lock(&self.state);
        match cleanup {
            Ok(()) => {
                state.finish_cleanup(&mut resources, Phase::Fresh);
                state.last_error = Some(message);
            }
            Err(cleanup_error) => {
                state.host_may_have_unloaded = true;
                state.phase = Phase::Closing;
                state.owner_thread = Some(resources.owner_thread);
                state.resources = Some(resources);
                state.last_error = Some(format!(
                    "{message}; cleanup remains blocked: {cleanup_error}"
                ));
            }
        }
    }

    fn active_host_context(&self) -> Option<Arc<dyn HostContext>> {
        let state = lock(&self.state);
        if state.phase != Phase::Active {
            return None;
        }
        state
            .resources
            .as_ref()?
            .host
            .as_ref()
            .map(|host| Arc::clone(&host.context))
    }

    fn startup_error(&self) -> Option<String> {
        let state = lock(&self.state);
        state
            .last_error
            .clone()
            .or_else(|| state.resources.as_ref()?.last_startup_error())
    }

    #[cfg(xcmcp_loader_harness)]
    fn dispatch_loader_test_callback(&self) -> bool {
        let context = {
            let state = lock(&self.state);
            state
                .resources
                .as_ref()
                .and_then(|resources| resources.host.as_ref())
                .map(|host| Arc::clone(&host.context))
        };
        let Some(context) = context else {
            return false;
        };
        let cancellation = xcmcp_core::Cancellation::default();
        let call_context = ToolContext {
            cancellation: &cancellation,
            deadline: Some(std::time::Instant::now() + Duration::from_secs(5)),
        };
        let mut operation = || {
            loader_test_callback();
            Ok(())
        };
        context
            .dispatch_ui_send(&mut operation, &call_context)
            .is_ok()
    }

    #[cfg(all(xcmcp_loader_harness, windows))]
    fn loader_harness_dispatcher_alive(&self) -> bool {
        let state = lock(&self.state);
        state
            .resources
            .as_ref()
            .and_then(|resources| resources.ui_shutdown.as_ref())
            .is_some_and(|shutdown| shutdown.loader_harness_window_alive())
    }

    fn shutdown(&self) -> bool {
        let mut state = lock(&self.state);
        match state.phase {
            Phase::Fresh | Phase::Closed => {
                state.phase = Phase::Closed;
                return true;
            }
            Phase::Initializing => {
                return state.refuse_exit("plugin initialization is still in progress".into());
            }
            Phase::Active | Phase::Closing => {}
        }
        if state.owner_thread != Some(thread::current().id()) {
            if let Some(resources) = state.resources.as_ref() {
                resources.request_stop();
            }
            return state.refuse_exit(
                "plugin shutdown must run on the UI thread that installed the dispatcher".into(),
            );
        }
        // A nested exit on the owner thread must not wait for itself.
        let Some(mut resources) = state.resources.take() else {
            return state.refuse_exit("plugin shutdown is already in progress".into());
        };
        state.phase = Phase::Closing;
        state.last_error = None;
        drop(state);

        let result = catch_unwind(AssertUnwindSafe(|| {
            resources.shutdown()?;
            #[cfg(feature = "ide-acceptance")]
            acceptance_fail_first_exit_after_cleanup()?;
            Ok(())
        }))
        .unwrap_or_else(|_| Err("plugin runtime shutdown panicked".into()));
        let mut state = lock(&self.state);
        match result {
            Ok(()) => {
                state.finish_cleanup(&mut resources, Phase::Closed);
                state.last_error = None;
                true
            }
            Err(error) => {
                state.resources = Some(resources);
                state.refuse_exit(error)
            }
        }
    }
}

/// This test-build-only fault measures whether the real loader retries FALSE.
/// It is deliberately injected after all runtime resources have been cleaned
/// up, while the module lease is still owned. A later exit can therefore retry
/// the ordinary lifecycle without keeping active callbacks or processes alive.
#[cfg(feature = "ide-acceptance")]
fn acceptance_fail_first_exit_after_cleanup() -> Result<(), String> {
    let Ok(paths) = xcmcp_host_win::host_paths() else {
        return Ok(());
    };
    let flag = paths.plugin_file.with_extension("fail-first-exit");
    if std::fs::read_to_string(&flag).ok().as_deref()
        == Some("xcmcp-ide-acceptance: fail first exit after cleanup\n")
        && std::fs::remove_file(flag).is_ok()
    {
        xcmcp_host_win::trace_lifecycle("exit.injected_failure_after_cleanup");
        return Err("isolated IDE acceptance injected a first-exit failure after cleanup".into());
    }
    Ok(())
}

static RUNTIME: OnceLock<LifecycleManager> = OnceLock::new();

fn runtime() -> &'static LifecycleManager {
    RUNTIME.get_or_init(LifecycleManager::new)
}

fn compose_tool_registry(
    host: Arc<dyn HostContext>,
    workspace_host: Arc<dyn WorkspaceHost>,
    runtime: Arc<dyn LiveRuntime>,
) -> Result<Arc<PluginToolRegistry>, ToolError> {
    let workspace = WorkspaceTools::new(workspace_host);
    let live = LiveTools::with_host_and_runtime(host, runtime)
        .with_additional_tools(workspace.tool_count());
    PluginToolRegistry::new(Arc::new(live), Arc::new(workspace)).map(Arc::new)
}

struct RuntimeBuildGuard {
    manager: &'static LifecycleManager,
    resources: Option<RuntimeResources>,
}

impl RuntimeBuildGuard {
    fn new(manager: &'static LifecycleManager, resources: RuntimeResources) -> Self {
        Self {
            manager,
            resources: Some(resources),
        }
    }

    fn resources_mut(&mut self) -> &mut RuntimeResources {
        self.resources
            .as_mut()
            .expect("partial runtime resources are owned")
    }

    fn into_resources(mut self) -> RuntimeResources {
        self.resources
            .take()
            .expect("completed runtime resources are owned")
    }
}

impl Drop for RuntimeBuildGuard {
    fn drop(&mut self) {
        if let Some(resources) = self.resources.take() {
            self.manager.abort_init(
                resources,
                "plugin initialization unwound while building runtime resources".into(),
            );
        }
    }
}

#[cfg(xcmcp_loader_harness)]
static LOADER_TEST_BUILD_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);
#[cfg(xcmcp_loader_harness)]
static LOADER_TEST_SHUTDOWN_FAULT: std::sync::atomic::AtomicU32 =
    std::sync::atomic::AtomicU32::new(0);

#[cfg(xcmcp_loader_harness)]
static LOADER_TEST_CALLBACK_CALLS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

#[cfg(xcmcp_loader_harness)]
extern "system" fn loader_test_callback() {
    LOADER_TEST_CALLBACK_CALLS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
}

fn build_production_runtime(
    resources: &mut RuntimeResources,
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
) -> Result<(), String> {
    // SAFETY: These are the opaque values supplied by the host init ABI and are
    // consumed only by the audited xcmcp-host-win adapter.
    let handles = unsafe { HostHandles::from_init(fun_set, main_frame, version) }
        .map_err(format_tool_error)?;
    let (dispatcher, ui_shutdown) =
        UiThreadDispatcher::install(&handles).map_err(format_tool_error)?;
    resources.ui_shutdown = Some(Box::new(WindowsUiShutdown(ui_shutdown)));

    // Store the partial owner before creating any class, HWND or event binding.
    // The acceptance build exercises the measured IDE only.
    #[cfg(feature = "log-pane")]
    {
        let pane = match McpLogPane::prepare(&handles) {
            Ok(pane) => Arc::new(pane),
            Err(error) => return Err(format_tool_error(error)),
        };
        resources.pane = Some(Arc::clone(&pane));
        if let Err(error) = pane.install(&handles) {
            return Err(format_tool_error(error));
        }
    }
    let handle = Arc::new(HostContextHandle::new(handles, Some(dispatcher)));
    let host = HostOwner::from_handle(Arc::clone(&handle));
    let host_context = Arc::clone(&host.context);
    resources.host = Some(host);
    handle.enable_dialog_reader().map_err(format_tool_error)?;

    let workspace_owner = Arc::new(NativeWorkspaceHost::new(Arc::clone(&host_context)));
    let workspace_host: Arc<dyn WorkspaceHost> = workspace_owner.clone();
    resources.workspace = Some(Arc::clone(&workspace_owner));
    let transport = Arc::new(HttpTransport::new());
    let live_runtime: Arc<dyn LiveRuntime> = Arc::new(HttpLiveRuntime {
        transport: Arc::downgrade(&transport),
        pane: resources.pane.clone(),
    });
    let tools = compose_tool_registry(Arc::clone(&host_context), workspace_host, live_runtime)
        .map_err(format_tool_error)?;
    let mcp = Arc::new(Mcp::new(Arc::clone(&tools)));
    let request_mcp = Arc::clone(&mcp);
    let handler = request_handler(move |body, context| request_mcp.handle(body, context));
    let metadata_host = Arc::clone(&host_context);
    let metadata_provider = Arc::new(move |context: &ToolContext<'_>| {
        let metadata = metadata_host.metadata(context).map_err(format_tool_error)?;
        Ok(TransportHostMetadata {
            hwnd: metadata.hwnd,
            project_file: metadata.project_file,
            project_dir: metadata.project_dir,
            project_name: metadata.project_name,
        })
    });
    let mut listener = Transport::new(TransportConfig::new(metadata_provider), handler);
    if let Some(pane) = resources.pane.clone() {
        listener = listener.with_exchange_logger(move |request, response| {
            pane.record_exchange(request, response);
        });
    }
    transport.install(listener)?;
    resources.tools = Some(tools);
    resources.mcp = Some(mcp);
    resources.transport = Some(transport);
    resources.start_worker(Duration::from_secs(6))
}

#[cfg(xcmcp_loader_harness)]
unsafe extern "system" fn loader_test_fun_set(_data: *mut xcmcp_host_win::Data) -> i32 {
    0
}

#[cfg(xcmcp_loader_harness)]
fn build_loader_harness_runtime(
    resources: &mut RuntimeResources,
    main_hwnd: *mut std::ffi::c_void,
    init_fault: u32,
) -> Result<(), String> {
    LOADER_TEST_BUILD_CALLS.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
    // The harness supplies a real same-process HWND, but does not need the
    // user's XCGUI DLL or IDE. The production dispatcher and lifecycle own it.
    let handles = unsafe {
        HostHandles::from_init(loader_test_fun_set as *mut std::ffi::c_void, main_hwnd, 0)
    }
    .map_err(format_tool_error)?;
    let (dispatcher, ui_shutdown) =
        UiThreadDispatcher::install_for_loader_harness(main_hwnd).map_err(format_tool_error)?;
    resources.ui_shutdown = Some(Box::new(WindowsUiShutdown(ui_shutdown)));
    let host = Arc::new(HostContextHandle::new(handles, Some(dispatcher)));
    resources.host = Some(HostOwner::from_handle(host));

    match init_fault {
        1 => panic!("loader harness injected init panic after dispatcher creation"),
        2 => return Err("loader harness injected init failure".into()),
        3 => {
            LOADER_TEST_SHUTDOWN_FAULT.store(2, std::sync::atomic::Ordering::Release);
            return Err("loader harness injected init failure".into());
        }
        4 => {
            LOADER_TEST_SHUTDOWN_FAULT.store(1, std::sync::atomic::Ordering::Release);
            panic!("loader harness injected init panic after dispatcher creation");
        }
        _ => {}
    }

    Ok(())
}

fn initialize_with(
    build_runtime: impl FnOnce(&mut RuntimeResources) -> Result<(), String>,
) -> bool {
    match runtime().begin_init() {
        Ok(false) => return true,
        Err(()) => return false,
        Ok(true) => {}
    }
    // The IDE can immediately release its reference after a failed exit.
    // No runtime builder may install callbacks until we own a reference.
    catch_unwind(AssertUnwindSafe(|| {
        let lease = match xcmcp_host_win::acquire_plugin_module_lease() {
            Ok(lease) => lease,
            Err(error) => {
                runtime().fail_init(format_tool_error(error));
                return false;
            }
        };
        let mut guard = RuntimeBuildGuard::new(runtime(), RuntimeResources::partial(lease));
        if let Err(message) = build_runtime(guard.resources_mut()) {
            runtime().abort_init(guard.into_resources(), message);
            return false;
        }
        if let Some(resources) = runtime().complete_init(guard.into_resources()) {
            runtime().abort_init(resources, "plugin initialization state changed".into());
            return false;
        }
        true
    }))
    .unwrap_or_else(|_| {
        runtime().fail_init("plugin initialization panicked".into());
        false
    })
}

fn init(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    _reserved: i32,
) -> bool {
    initialize_with(|resources| build_production_runtime(resources, fun_set, main_frame, version))
}

fn shutdown() -> bool {
    runtime().shutdown()
}

/// Returns the composed live host context while the plugin is active.
pub fn active_host_context() -> Option<Arc<dyn HostContext>> {
    runtime().active_host_context()
}

/// Reports an asynchronous startup failure, including unavailable host health
/// metadata, without inventing a partial record or falling back to C++.
pub fn startup_error() -> Option<String> {
    runtime().startup_error()
}

fn abi_init(
    entry: &str,
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    reserved: i32,
) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        #[cfg(feature = "ide-acceptance")]
        xcmcp_host_win::trace_lifecycle("init.enter");
        let ok = init(fun_set, main_frame, version, reserved);
        best_effort_plugin_log(|| {
            format!("==== {entry} version={version} reserved={reserved} ====")
        });
        if ok {
            best_effort_plugin_log(|| format!("{entry}: plugin initialized"));
        } else {
            let detail = startup_error().unwrap_or_else(|| "initialization was refused".into());
            best_effort_plugin_log(|| format!("{entry}: plugin initialization failed: {detail}"));
        }
        #[cfg(feature = "ide-acceptance")]
        if ok {
            xcmcp_host_win::trace_lifecycle("init.ok");
        } else {
            xcmcp_host_win::trace_lifecycle(&format!("init.failed {:?}", startup_error()));
        }
        i32::from(ok)
    }))
    .unwrap_or(0)
}

#[cfg(xcmcp_loader_harness)]
#[no_mangle]
pub extern "system" fn xcmcp_loader_test_init(main_hwnd: *mut std::ffi::c_void, fault: u32) -> i32 {
    catch_unwind(AssertUnwindSafe(|| {
        if fault == 5 {
            xcmcp_host_win::fail_next_module_lease_acquisition_for_loader_harness();
        }
        i32::from(initialize_with(|resources| {
            build_loader_harness_runtime(resources, main_hwnd, fault)
        }))
    }))
    .unwrap_or(0)
}

#[cfg(xcmcp_loader_harness)]
#[no_mangle]
pub extern "system" fn xcmcp_loader_test_build_calls() -> usize {
    LOADER_TEST_BUILD_CALLS.load(std::sync::atomic::Ordering::Acquire)
}

#[cfg(xcmcp_loader_harness)]
#[no_mangle]
pub extern "system" fn xcmcp_loader_test_set_shutdown_fault(fault: u32) {
    LOADER_TEST_SHUTDOWN_FAULT.store(fault, std::sync::atomic::Ordering::Release);
}

#[cfg(xcmcp_loader_harness)]
#[no_mangle]
pub extern "system" fn xcmcp_loader_test_dispatch_owned_callback() -> i32 {
    i32::from(runtime().dispatch_loader_test_callback())
}

#[cfg(all(xcmcp_loader_harness, windows))]
#[no_mangle]
pub extern "system" fn xcmcp_loader_test_dispatcher_alive() -> i32 {
    i32::from(runtime().loader_harness_dispatcher_alive())
}

#[cfg(xcmcp_loader_harness)]
#[no_mangle]
pub extern "system" fn xcmcp_loader_test_callback_calls() -> usize {
    LOADER_TEST_CALLBACK_CALLS.load(std::sync::atomic::Ordering::Acquire)
}

fn abi_exit(entry: &str) -> i32 {
    #[cfg(feature = "ide-acceptance")]
    let _ = catch_unwind(|| xcmcp_host_win::trace_lifecycle("exit.enter"));
    let closed = catch_unwind(AssertUnwindSafe(|| {
        let closed = shutdown();
        if closed {
            best_effort_plugin_log(|| entry.to_owned());
        } else {
            let detail = runtime()
                .startup_error()
                .unwrap_or_else(|| "shutdown could not complete".into());
            best_effort_plugin_log(|| format!("{entry}: shutdown failed: {detail}"));
        }
        closed
    }))
    .unwrap_or_else(|_| {
        best_effort_plugin_log(|| format!("{entry}: shutdown panicked"));
        false
    });
    #[cfg(feature = "ide-acceptance")]
    let _ = catch_unwind(|| {
        xcmcp_host_win::trace_lifecycle(if closed { "exit.ok" } else { "exit.retained" })
    });
    i32::from(closed)
}

fn best_effort_plugin_log(message: impl FnOnce() -> String) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let message = message();
        let _ = xcmcp_host_win::append_plugin_log_line(&message);
    }));
}

/// IDE entrypoint; aliases are intentionally idempotent and share lifecycle.
///
/// # Safety
/// The IDE supplies the opaque function-set and XCGUI handles according to the
/// measured plugin ABI; the entrypoint does not dereference caller-owned data.
#[no_mangle]
pub unsafe extern "system" fn OnInitPlug(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    reserved: i32,
) -> i32 {
    abi_init("OnInitPlug", fun_set, main_frame, version, reserved)
}

#[no_mangle]
/// # Safety
/// The IDE supplies the opaque function-set and XCGUI handles according to the
/// measured plugin ABI; the entrypoint does not dereference caller-owned data.
pub unsafe extern "system" fn OnPlugInit(
    fun_set: *mut std::ffi::c_void,
    main_frame: *mut std::ffi::c_void,
    version: i32,
    reserved: i32,
) -> i32 {
    abi_init("OnPlugInit", fun_set, main_frame, version, reserved)
}

#[no_mangle]
/// # Safety
/// Called by the IDE after it has stopped issuing plugin callbacks.
pub unsafe extern "system" fn OnExitPlug() -> i32 {
    abi_exit("OnExitPlug")
}

#[no_mangle]
/// # Safety
/// Called by the IDE after it has stopped issuing plugin callbacks.
pub unsafe extern "system" fn OnPlugExit() -> i32 {
    abi_exit("OnPlugExit")
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Instant;
    use xcmcp_core::Cancellation;
    use xcmcp_host_win::UiDispatcher;

    unsafe extern "system" fn test_fun_set(_data: *mut xcmcp_host_win::Data) -> i32 {
        0
    }

    struct InlineDispatcher;

    impl UiDispatcher for InlineDispatcher {
        fn dispatch(
            &self,
            operation: &mut (dyn FnMut() -> Result<(), ToolError> + Send),
            context: &ToolContext<'_>,
        ) -> Result<(), ToolError> {
            context.check()?;
            operation()
        }

        fn dispatch_local(
            &self,
            operation: &mut dyn FnMut() -> Result<(), ToolError>,
            context: &ToolContext<'_>,
        ) -> Result<(), ToolError> {
            context.check()?;
            operation()
        }
    }

    fn test_host_owner(events: Option<Arc<Mutex<Vec<&'static str>>>>) -> HostOwner {
        // The fake function set is never invoked by these composition tests.
        let handles = unsafe {
            HostHandles::from_init(
                test_fun_set as *mut std::ffi::c_void,
                1usize as *mut std::ffi::c_void,
                3,
            )
        }
        .unwrap();
        let dispatcher: Arc<dyn UiDispatcher> = Arc::new(InlineDispatcher);
        let handle = Arc::new(HostContextHandle::new(handles, Some(dispatcher)));
        let context: Arc<dyn HostContext> = Arc::clone(&handle) as Arc<dyn HostContext>;
        HostOwner {
            context,
            invalidate: Box::new(move || {
                handle.invalidate();
                if let Some(events) = &events {
                    lock(events).push("host_invalidated");
                }
            }),
        }
    }

    struct FakeUiShutdown {
        events: Option<Arc<Mutex<Vec<&'static str>>>>,
        failures_remaining: Arc<AtomicUsize>,
    }

    impl UiShutdown for FakeUiShutdown {
        fn quiesce(&self) -> Result<(), String> {
            if let Some(events) = &self.events {
                lock(events).push("ui_quiesced");
            }
            if self
                .failures_remaining
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err("dispatcher shutdown is still inside its active callback".into());
            }
            Ok(())
        }

        fn destroy(&self) -> Result<(), String> {
            if let Some(events) = &self.events {
                lock(events).push("ui_destroyed");
            }
            Ok(())
        }
    }

    struct FakeWorkspaceShutdown {
        events: Arc<Mutex<Vec<&'static str>>>,
        failures_remaining: AtomicUsize,
    }

    impl WorkspaceShutdown for FakeWorkspaceShutdown {
        fn shutdown(&self) -> Result<(), String> {
            lock(&self.events).push("workspace_shutdown");
            if self
                .failures_remaining
                .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |remaining| {
                    remaining.checked_sub(1)
                })
                .is_ok()
            {
                return Err("workspace shutdown is still cleaning up owned processes".into());
            }
            Ok(())
        }
    }

    struct RecordingRegistry {
        catalog: String,
        owner: &'static str,
        calls: Arc<Mutex<Vec<(String, &'static str)>>>,
    }

    impl ToolRegistry for RecordingRegistry {
        fn list_json(&self) -> Result<String, ToolError> {
            Ok(self.catalog.clone())
        }

        fn call_json(&self, name: &str, _: &str, _: &ToolContext<'_>) -> Result<String, ToolError> {
            lock(&self.calls).push((name.to_owned(), self.owner));
            Ok(json!({"owner": self.owner, "name": name}).to_string())
        }
    }

    fn catalog_pair(
        calls: Arc<Mutex<Vec<(String, &'static str)>>>,
    ) -> (Arc<dyn ToolRegistry>, Arc<dyn ToolRegistry>) {
        let live = LiveTools::new().list_json().unwrap();
        let workspace = WorkspaceTools::default().list_json().unwrap();
        (
            Arc::new(RecordingRegistry {
                catalog: live,
                owner: "live",
                calls: Arc::clone(&calls),
            }),
            Arc::new(RecordingRegistry {
                catalog: workspace,
                owner: "workspace",
                calls,
            }),
        )
    }

    fn tool_names(json: &str) -> Vec<String> {
        serde_json::from_str::<Vec<Value>>(json)
            .unwrap()
            .into_iter()
            .map(|definition| definition["name"].as_str().unwrap().to_owned())
            .collect()
    }

    fn test_context(cancellation: &Cancellation) -> ToolContext<'_> {
        ToolContext {
            cancellation,
            deadline: None,
        }
    }

    struct FakeTransport {
        starts: AtomicUsize,
        stop_requested: AtomicBool,
        stop_events: Option<Arc<Mutex<Vec<&'static str>>>>,
        worker: Mutex<Option<JoinHandle<()>>>,
        worker_wakeup: Arc<(Mutex<bool>, Condvar)>,
        worker_joined: AtomicBool,
    }

    impl FakeTransport {
        fn new(events: Option<Arc<Mutex<Vec<&'static str>>>>) -> Self {
            Self {
                starts: AtomicUsize::new(0),
                stop_requested: AtomicBool::new(false),
                stop_events: events,
                worker: Mutex::new(None),
                worker_wakeup: Arc::new((Mutex::new(false), Condvar::new())),
                worker_joined: AtomicBool::new(false),
            }
        }
    }

    impl RuntimeTransport for FakeTransport {
        fn start(&self) -> Result<(), String> {
            self.starts.fetch_add(1, Ordering::SeqCst);
            let wakeup = Arc::clone(&self.worker_wakeup);
            let events = self.stop_events.clone();
            let worker = thread::spawn(move || {
                let (stopped, changed) = &*wakeup;
                let mut stopped = lock(stopped);
                while !*stopped {
                    stopped = changed
                        .wait(stopped)
                        .unwrap_or_else(std::sync::PoisonError::into_inner);
                }
                if let Some(events) = events {
                    lock(&events).push("transport_worker_joined");
                }
            });
            *lock(&self.worker) = Some(worker);
            Ok(())
        }

        fn request_stop(&self) {
            self.stop_requested.store(true, Ordering::SeqCst);
            if let Some(events) = &self.stop_events {
                lock(events).push("transport_request_stop");
            }
            let (stopped, changed) = &*self.worker_wakeup;
            *lock(stopped) = true;
            changed.notify_all();
        }

        fn stop(&self) {
            if let Some(worker) = lock(&self.worker).take() {
                let _ = worker.join();
                self.worker_joined.store(true, Ordering::SeqCst);
            }
            if let Some(events) = &self.stop_events {
                lock(events).push("transport_stopped");
            }
        }
    }

    struct StartupBlockedTransport {
        start_entered: Mutex<Option<std::sync::mpsc::Sender<()>>>,
        stop_requested: Arc<(Mutex<bool>, Condvar)>,
        start_timed_out: AtomicBool,
        events: Arc<Mutex<Vec<&'static str>>>,
    }

    impl RuntimeTransport for StartupBlockedTransport {
        fn start(&self) -> Result<(), String> {
            if let Some(entered) = lock(&self.start_entered).take() {
                let _ = entered.send(());
            }
            let (stopped, changed) = &*self.stop_requested;
            let stopped = lock(stopped);
            let (stopped, timeout) = changed
                .wait_timeout_while(stopped, Duration::from_secs(3), |stopped| !*stopped)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if timeout.timed_out() && !*stopped {
                self.start_timed_out.store(true, Ordering::SeqCst);
                return Err("startup stop request did not arrive".into());
            }
            lock(&self.events).push("transport_start_released");
            Ok(())
        }

        fn request_stop(&self) {
            lock(&self.events).push("transport_request_stop");
            let (stopped, changed) = &*self.stop_requested;
            *lock(stopped) = true;
            changed.notify_all();
        }

        fn stop(&self) {
            lock(&self.events).push("transport_stopped");
        }
    }

    fn test_runtime<T: RuntimeTransport + 'static>(
        transport: Arc<T>,
        delay: Duration,
        events: Option<Arc<Mutex<Vec<&'static str>>>>,
    ) -> RuntimeResources {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (live, workspace) = catalog_pair(calls);
        let tools = Arc::new(PluginToolRegistry::new(live, workspace).unwrap());
        let mcp = Arc::new(Mcp::new(Arc::clone(&tools)));
        let mut runtime = RuntimeResources::new(
            thread::current().id(),
            Box::new(FakeUiShutdown {
                events: events.clone(),
                failures_remaining: Arc::new(AtomicUsize::new(0)),
            }),
            test_host_owner(events),
            tools,
            mcp,
            transport,
        );
        runtime.start_worker(delay).unwrap();
        runtime
    }

    #[test]
    fn owner_shutdown_requests_stop_before_quiescing_when_startup_holds_gate() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let (entered_tx, entered_rx) = std::sync::mpsc::channel();
        let transport = Arc::new(StartupBlockedTransport {
            start_entered: Mutex::new(Some(entered_tx)),
            stop_requested: Arc::new((Mutex::new(false), Condvar::new())),
            start_timed_out: AtomicBool::new(false),
            events: Arc::clone(&events),
        });
        let mut runtime = test_runtime(
            Arc::clone(&transport),
            Duration::ZERO,
            Some(Arc::clone(&events)),
        );

        entered_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("transport startup entered its blocking phase");
        runtime
            .shutdown()
            .expect("owner shutdown should interrupt startup before UI quiescence");

        assert!(!transport.start_timed_out.load(Ordering::SeqCst));
        let events = lock(&events);
        let stop_index = events
            .iter()
            .position(|event| *event == "transport_request_stop")
            .expect("shutdown requested transport stop");
        let quiesce_index = events
            .iter()
            .position(|event| *event == "ui_quiesced")
            .expect("shutdown quiesced UI work");
        assert!(stop_index < quiesce_index, "events: {events:?}");
        assert!(events.contains(&"transport_start_released"));
        assert!(events.contains(&"transport_stopped"));
    }

    #[test]
    fn aliases_have_required_system_abi_signatures() {
        let _: unsafe extern "system" fn(
            *mut std::ffi::c_void,
            *mut std::ffi::c_void,
            i32,
            i32,
        ) -> i32 = OnInitPlug;
        let _: unsafe extern "system" fn() -> i32 = OnExitPlug;
    }

    #[test]
    fn composed_catalog_has_exact_names_order_and_owner_routing() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (live, workspace) = catalog_pair(Arc::clone(&calls));
        let live_names = tool_names(&live.list_json().unwrap());
        let workspace_names = tool_names(&workspace.list_json().unwrap());
        let registry = PluginToolRegistry::new(live, workspace).unwrap();
        let all_names = tool_names(&registry.list_json().unwrap());
        assert_eq!(live_names.len(), 30);
        assert_eq!(workspace_names.len(), 62);
        assert_eq!(all_names.len(), 92);
        assert!(live_names
            .iter()
            .all(|name| name.starts_with("xc_") && !name.starts_with("xcide_")));
        assert!(workspace_names
            .iter()
            .all(|name| name.starts_with("xcide_")));
        assert_eq!(
            all_names,
            live_names
                .iter()
                .chain(&workspace_names)
                .cloned()
                .collect::<Vec<_>>()
        );

        let cancellation = Cancellation::default();
        let context = test_context(&cancellation);
        for (index, name) in all_names.iter().enumerate() {
            let result: Value =
                serde_json::from_str(&registry.call_json(name, "{}", &context).unwrap()).unwrap();
            let expected = if index < 30 { "live" } else { "workspace" };
            assert_eq!(result["owner"], expected, "tool {name}");
        }
        let routed = lock(&calls);
        assert_eq!(routed.len(), 92);
        assert_eq!(
            routed
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            all_names.iter().map(String::as_str).collect::<Vec<_>>()
        );
        assert!(routed[..30].iter().all(|(_, owner)| *owner == "live"));
        assert!(routed[30..].iter().all(|(_, owner)| *owner == "workspace"));
        assert!(registry.call_json("unknown", "{}", &context).is_err());
    }

    #[test]
    fn mcp_initialize_and_tools_list_use_the_composed_registry() {
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (live, workspace) = catalog_pair(Arc::clone(&calls));
        let registry = Arc::new(PluginToolRegistry::new(live, workspace).unwrap());
        let mcp = Mcp::new(Arc::clone(&registry));
        let cancellation = Cancellation::default();
        let context = test_context(&cancellation);
        let initialize: Value = serde_json::from_str(&mcp.handle(
            r#"{"jsonrpc":"2.0","id":1,"method":"initialize"}"#,
            &context,
        ))
        .unwrap();
        assert_eq!(initialize["result"]["serverInfo"]["name"], "xcide-mcp");
        let listing: Value = serde_json::from_str(&mcp.handle(
            r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#,
            &context,
        ))
        .unwrap();
        let definitions = listing["result"]["tools"].as_array().unwrap();
        assert_eq!(definitions.len(), 92);
        let names = tool_names(&registry.list_json().unwrap());
        assert_eq!(definitions[0]["name"], names[0]);
        assert_eq!(definitions[30]["name"], names[30]);
    }

    #[test]
    fn startup_cancellation_prevents_listener_creation() {
        let transport = Arc::new(FakeTransport::new(None));
        let mut runtime = test_runtime(Arc::clone(&transport), Duration::from_secs(60), None);
        assert!(runtime.shutdown().is_ok());
        assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
        assert!(transport.stop_requested.load(Ordering::SeqCst));
    }

    #[test]
    fn init_exit_reinit_joins_owned_transport_workers() {
        let manager = LifecycleManager::new();
        for _ in 0..2 {
            assert!(manager.begin_init().unwrap());
            let transport = Arc::new(FakeTransport::new(None));
            let resources = test_runtime(Arc::clone(&transport), Duration::ZERO, None);
            assert!(manager.complete_init(resources).is_none());
            let deadline = Instant::now() + Duration::from_secs(2);
            while transport.starts.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
                thread::yield_now();
            }
            assert_eq!(transport.starts.load(Ordering::SeqCst), 1);
            assert!(manager.shutdown());
            assert!(transport.worker_joined.load(Ordering::SeqCst));
            assert_eq!(lock(&manager.state).phase, Phase::Closed);
        }
    }

    #[test]
    fn shutdown_joins_transport_before_dropping_host_references() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let transport = Arc::new(FakeTransport::new(Some(Arc::clone(&events))));
        let mut runtime = test_runtime(
            Arc::clone(&transport),
            Duration::ZERO,
            Some(Arc::clone(&events)),
        );
        runtime.test_workspace_shutdown = Some(Arc::new(FakeWorkspaceShutdown {
            events: Arc::clone(&events),
            failures_remaining: AtomicUsize::new(0),
        }));
        let manager = LifecycleManager::new();
        manager.begin_init().unwrap();
        assert!(manager.complete_init(runtime).is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while transport.starts.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(transport.starts.load(Ordering::SeqCst), 1);
        assert!(manager.shutdown());
        let events = lock(&events).clone();
        let worker_joined = events
            .iter()
            .position(|event| *event == "transport_worker_joined")
            .unwrap();
        let transport_stopped = events
            .iter()
            .position(|event| *event == "transport_stopped")
            .unwrap();
        let workspace_shutdown = events
            .iter()
            .position(|event| *event == "workspace_shutdown")
            .unwrap();
        let host_invalidated = events
            .iter()
            .position(|event| *event == "host_invalidated")
            .unwrap();
        assert!(worker_joined < transport_stopped);
        assert!(
            events
                .iter()
                .position(|event| *event == "transport_request_stop")
                .unwrap()
                < events
                    .iter()
                    .position(|event| *event == "ui_quiesced")
                    .unwrap()
        );
        assert!(
            events
                .iter()
                .position(|event| *event == "ui_quiesced")
                .unwrap()
                < worker_joined
        );
        assert!(transport_stopped < workspace_shutdown);
        let ui_destroyed = events
            .iter()
            .position(|event| *event == "ui_destroyed")
            .unwrap();
        assert!(workspace_shutdown < ui_destroyed);
        assert!(ui_destroyed < host_invalidated);
        assert!(transport.worker_joined.load(Ordering::SeqCst));
    }

    #[test]
    fn failed_workspace_shutdown_keeps_runtime_owners_until_retry() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let transport = Arc::new(FakeTransport::new(Some(Arc::clone(&events))));
        let mut runtime = test_runtime(
            Arc::clone(&transport),
            Duration::ZERO,
            Some(Arc::clone(&events)),
        );
        runtime.test_workspace_shutdown = Some(Arc::new(FakeWorkspaceShutdown {
            events: Arc::clone(&events),
            failures_remaining: AtomicUsize::new(1),
        }));
        let manager = LifecycleManager::new();
        manager.begin_init().unwrap();
        assert!(manager.complete_init(runtime).is_none());
        let deadline = Instant::now() + Duration::from_secs(2);
        while transport.starts.load(Ordering::SeqCst) == 0 && Instant::now() < deadline {
            thread::yield_now();
        }
        assert_eq!(transport.starts.load(Ordering::SeqCst), 1);

        assert!(!manager.shutdown());
        {
            let state = lock(&manager.state);
            assert_eq!(state.phase, Phase::Closing);
            let resources = state.resources.as_ref().unwrap();
            assert!(resources.test_workspace_shutdown.is_some());
            assert!(resources.host.is_some());
            assert!(resources.tools.is_some());
            assert!(resources.transport.is_some());
        }
        assert!(!lock(&events).contains(&"host_invalidated"));

        assert!(manager.shutdown());
        assert_eq!(lock(&manager.state).phase, Phase::Closed);
        let events = lock(&events).clone();
        let last_workspace_shutdown = events
            .iter()
            .rposition(|event| *event == "workspace_shutdown")
            .unwrap();
        let host_invalidated = events
            .iter()
            .position(|event| *event == "host_invalidated")
            .unwrap();
        assert!(last_workspace_shutdown < host_invalidated);
        assert!(events
            .iter()
            .position(|event| *event == "ui_destroyed")
            .is_some_and(|destroyed| destroyed < host_invalidated));
        assert!(transport.worker_joined.load(Ordering::SeqCst));
    }

    #[test]
    fn exit_during_init_keeps_the_lease_for_this_generation_only() {
        let manager = LifecycleManager::new();
        assert!(manager.begin_init().unwrap());
        assert!(!manager.shutdown());
        let resources = test_runtime(
            Arc::new(FakeTransport::new(None)),
            Duration::from_secs(60),
            None,
        );
        let resources = manager.complete_init(resources).unwrap();
        manager.abort_init(resources, "failed init".into());
        assert!(lock(&manager.state).host_may_have_unloaded);
        assert!(manager.begin_init().unwrap());
        assert!(!lock(&manager.state).host_may_have_unloaded);
    }

    #[test]
    fn nested_exit_during_cleanup_is_refused_without_waiting_for_the_owner() {
        struct NestedExit(Arc<LifecycleManager>);
        impl UiShutdown for NestedExit {
            fn quiesce(&self) -> Result<(), String> {
                assert!(!self.0.shutdown());
                Ok(())
            }

            fn destroy(&self) -> Result<(), String> {
                Ok(())
            }
        }
        let manager = Arc::new(LifecycleManager::new());
        assert!(manager.begin_init().unwrap());
        let mut resources = test_runtime(
            Arc::new(FakeTransport::new(None)),
            Duration::from_secs(60),
            None,
        );
        resources.ui_shutdown = Some(Box::new(NestedExit(Arc::clone(&manager))));
        assert!(manager.complete_init(resources).is_none());
        assert!(manager.shutdown());
        let state = lock(&manager.state);
        assert!(state.host_may_have_unloaded);
        assert_eq!(state.phase, Phase::Closed);
    }

    #[test]
    fn shutdown_from_a_non_owner_thread_is_fail_closed() {
        let manager = Arc::new(LifecycleManager::new());
        manager.begin_init().unwrap();
        let transport = Arc::new(FakeTransport::new(None));
        let runtime = test_runtime(transport.clone(), Duration::from_secs(60), None);
        assert!(manager.complete_init(runtime).is_none());
        let other = Arc::clone(&manager);
        assert!(!thread::spawn(move || other.shutdown()).join().unwrap());
        assert_eq!(lock(&manager.state).phase, Phase::Active);
        assert!(transport.stop_requested.load(Ordering::SeqCst));
        assert!(!transport.worker_joined.load(Ordering::SeqCst));
        assert!(manager.shutdown());
        assert_eq!(transport.starts.load(Ordering::SeqCst), 0);
        assert!(!transport.worker_joined.load(Ordering::SeqCst));
    }

    #[test]
    fn failed_dispatcher_shutdown_retains_runtime_until_owner_thread_retry() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let transport = Arc::new(FakeTransport::new(Some(Arc::clone(&events))));
        let failures_remaining = Arc::new(AtomicUsize::new(1));
        let calls = Arc::new(Mutex::new(Vec::new()));
        let (live, workspace) = catalog_pair(calls);
        let tools = Arc::new(PluginToolRegistry::new(live, workspace).unwrap());
        let mcp = Arc::new(Mcp::new(Arc::clone(&tools)));
        let mut resources = RuntimeResources::new(
            thread::current().id(),
            Box::new(FakeUiShutdown {
                events: Some(Arc::clone(&events)),
                failures_remaining,
            }),
            test_host_owner(Some(Arc::clone(&events))),
            tools,
            mcp,
            transport.clone(),
        );
        resources.start_worker(Duration::from_secs(60)).unwrap();

        let manager = LifecycleManager::new();
        manager.begin_init().unwrap();
        assert!(manager.complete_init(resources).is_none());

        assert!(!manager.shutdown());
        {
            let state = lock(&manager.state);
            assert_eq!(state.phase, Phase::Closing);
            let resources = state.resources.as_ref().unwrap();
            assert!(resources.ui_shutdown.is_some());
            assert!(resources.startup_worker.is_some());
            assert!(resources.transport.is_some());
            assert!(resources.host.is_some());
        }
        assert!(transport.stop_requested.load(Ordering::SeqCst));
        assert!(!lock(&events).contains(&"transport_stopped"));

        assert!(manager.shutdown());
        assert!(transport.stop_requested.load(Ordering::SeqCst));
        assert_eq!(lock(&manager.state).phase, Phase::Closed);
        let events = lock(&events).clone();
        let last_quiesce = events
            .iter()
            .rposition(|event| *event == "ui_quiesced")
            .unwrap();
        let dispatcher_destroyed = events
            .iter()
            .position(|event| *event == "ui_destroyed")
            .unwrap();
        let host_invalidated = events
            .iter()
            .position(|event| *event == "host_invalidated")
            .unwrap();
        assert!(last_quiesce < dispatcher_destroyed);
        assert!(dispatcher_destroyed < host_invalidated);
    }

    #[test]
    fn explicit_unavailable_workspace_host_keeps_session_tools_and_fails_operations_closed() {
        let workspace = WorkspaceTools::default();
        let cancellation = Cancellation::default();
        let context = test_context(&cancellation);
        let session = workspace
            .call_json("xcide_session_status", "{}", &context)
            .unwrap();
        assert_eq!(serde_json::from_str::<Value>(&session).unwrap()["ok"], true);
        let unavailable = workspace
            .call_json(
                "xcide_project_config_list",
                r#"{"workspace_project":"C:\\project.xcproj"}"#,
                &context,
            )
            .unwrap();
        let unavailable: Value = serde_json::from_str(&unavailable).unwrap();
        assert_eq!(unavailable["ok"], false);
        assert!(unavailable["error"]
            .as_str()
            .unwrap()
            .contains("without its host adapter"));
    }
}
