use crate::instance::{matches_project, Identity};
use crate::logging::{Exchange, ExchangeLogger};
use crate::{HostMetadata, RequestHandler, TransportConfig, TransportError};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, Read, Write};
#[cfg(not(windows))]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use xcmcp_core::{Cancellation, ToolContext};

const HEADER_LIMIT: usize = 64 * 1024;
const CONTENT_LENGTH_LIMIT: usize = 4 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const IO_POLL: Duration = Duration::from_millis(200);
const MAX_CONNECTIONS: usize = 128;
const KEEP_ALIVE_CONNECTION_LIMIT: usize = 64;
const MAX_REQUESTS_PER_CONNECTION: usize = 1000;
static PROCESS_DISPATCH: OnceLock<Arc<Mutex<()>>> = OnceLock::new();
static PROCESS_LISTENER: OnceLock<Mutex<Weak<Runtime>>> = OnceLock::new();

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerInfo {
    pub port: u16,
    pub instance_id: String,
    pub url: String,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct McpLogStats {
    pub exchanges: u64,
    /// UI counters are supplied separately by the pane owner.
    pub lines: u64,
    pub dropped: u64,
    pub pending: usize,
}

#[derive(Default)]
struct TranscriptState {
    stats: McpLogStats,
    logger: Option<ExchangeLogger>,
    next_id: u64,
}

#[derive(Default)]
struct Transcript(Mutex<TranscriptState>);

impl Transcript {
    fn begin(&self) -> Option<Exchange> {
        let mut state = lock(&self.0);
        let logger = state.logger.clone()?;
        state.next_id = state.next_id.saturating_add(1);
        Some(Exchange::new(state.next_id, logger))
    }

    fn record_response(&self) {
        let mut state = lock(&self.0);
        state.stats.exchanges = state.stats.exchanges.saturating_add(1);
    }

    fn stats(&self) -> McpLogStats {
        lock(&self.0).stats
    }
}

struct Running {
    runtime: Arc<Runtime>,
    accept_thread: Option<JoinHandle<()>>,
    info: ServerInfo,
}

struct Starting {
    cancellation: Arc<Cancellation>,
    metadata_thread: Option<JoinHandle<()>>,
}

enum Lifecycle {
    Starting(Starting),
    Running(Running),
    Stopping,
}

pub(crate) struct TransportInner {
    config: TransportConfig,
    handler: RequestHandler,
    dispatch: Arc<Mutex<()>>,
    running: Mutex<Option<Lifecycle>>,
    retired: Mutex<Vec<Running>>,
    lifecycle_changed: Condvar,
    transcript: Arc<Transcript>,
    #[cfg(test)]
    accept_exit_gate: Mutex<Option<Arc<AcceptExitGate>>>,
}

struct Runtime {
    stopped: AtomicBool,
    cancelled: AtomicBool,
    _winsock: Winsock,
    host_metadata: crate::HostMetadataProvider,
    handler: RequestHandler,
    identity: Mutex<Identity>,
    dispatch: Arc<Mutex<()>>,
    connections: Mutex<HashMap<u64, ConnectionControl>>,
    workers: Mutex<Vec<JoinHandle<()>>>,
    next_connection: AtomicU64,
    transcript: Arc<Transcript>,
    #[cfg(test)]
    accept_exit_gate: Option<Arc<AcceptExitGate>>,
}

#[cfg(test)]
#[derive(Default)]
struct AcceptExitGate {
    state: Mutex<AcceptExitState>,
    changed: Condvar,
}

#[cfg(test)]
#[derive(Default)]
struct AcceptExitState {
    accept_waiting: bool,
    join_started: bool,
    release: bool,
}

#[cfg(test)]
impl AcceptExitGate {
    fn pause_accept_exit(&self) {
        let mut state = lock(&self.state);
        state.accept_waiting = true;
        self.changed.notify_all();
        while !state.release {
            state = self
                .changed
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
    }

    fn mark_join_started(&self) {
        let mut state = lock(&self.state);
        state.join_started = true;
        self.changed.notify_all();
    }

    fn wait_for(&self, predicate: impl Fn(&AcceptExitState) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut state = lock(&self.state);
        while !predicate(&state) {
            let now = Instant::now();
            assert!(now < deadline, "controlled accept-exit ordering timed out");
            let (next, timeout) = self
                .changed
                .wait_timeout(state, deadline.saturating_duration_since(now))
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            state = next;
            assert!(!timeout.timed_out() || predicate(&state));
        }
    }

    fn release(&self) {
        let mut state = lock(&self.state);
        state.release = true;
        self.changed.notify_all();
    }
}

struct ConnectionControl {
    socket: TcpStream,
    cancellation: Arc<Cancellation>,
}

struct BoundListener {
    listener: TcpListener,
    port: u16,
    winsock: Winsock,
}

#[cfg(windows)]
struct Winsock;

#[cfg(not(windows))]
struct Winsock;

impl Winsock {
    fn start() -> io::Result<Self> {
        #[cfg(windows)]
        {
            use windows_sys::Win32::Networking::WinSock::{WSACleanup, WSAStartup, WSADATA};
            let mut data = WSADATA::default();
            // WSAStartup initializes this thread's process-level Winsock
            // reference and writes a complete version/result structure.
            let result = unsafe { WSAStartup((2 << 8) | 2, &mut data) };
            if result != 0 {
                return Err(io::Error::from_raw_os_error(result));
            }
            if data.wVersion != (2 << 8) | 2 {
                unsafe {
                    // Balance the successful startup when its version is not
                    // the required 2.2 interface.
                    WSACleanup();
                }
                return Err(io::Error::other("Winsock 2.2 is unavailable"));
            }
        }
        Ok(Self)
    }
}

impl Drop for Winsock {
    fn drop(&mut self) {
        #[cfg(windows)]
        unsafe {
            use windows_sys::Win32::Networking::WinSock::WSACleanup;
            // Each Winsock guard balances one successful WSAStartup call; the
            // guard is dropped only after its listener/workers are gone.
            WSACleanup();
        }
    }
}

struct Request {
    method: String,
    target: String,
    headers: Headers,
    body: Vec<u8>,
    keep_alive: bool,
    body_until_eof: bool,
}

struct RequestHead {
    method: String,
    target: String,
    version: String,
    headers: Headers,
    content_length: Option<usize>,
}

#[derive(Default)]
struct Headers(Vec<(String, String)>);

impl Headers {
    fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn contains(&self, name: &str) -> bool {
        self.0.iter().any(|(key, _)| key == name)
    }
}

#[derive(Debug)]
struct Response {
    status: u16,
    body: String,
    json: bool,
    allow: bool,
}

impl Response {
    fn new(status: u16, body: impl Into<String>) -> Self {
        Self {
            status,
            body: body.into(),
            json: false,
            allow: false,
        }
    }

    fn json(status: u16, body: String) -> Self {
        Self {
            status,
            body,
            json: true,
            allow: false,
        }
    }

    fn method_not_allowed() -> Self {
        Self {
            status: 405,
            body: "use POST /mcp or GET /health".to_string(),
            json: false,
            allow: true,
        }
    }
}

enum WorkOutcome<T> {
    Completed(T),
    Disconnected,
    Stopped,
    Panicked,
}

#[derive(Clone, Copy)]
enum TerminationReason {
    Disconnected,
    Stopped,
}

impl TransportInner {
    pub(crate) fn set_exchange_logger(&self, logger: ExchangeLogger) {
        lock(&self.transcript.0).logger = Some(logger);
    }

    pub(crate) fn new(config: TransportConfig, handler: RequestHandler) -> Self {
        let dispatch = PROCESS_DISPATCH
            .get_or_init(|| Arc::new(Mutex::new(())))
            .clone();
        Self {
            config,
            handler,
            dispatch,
            running: Mutex::new(None),
            retired: Mutex::new(Vec::new()),
            lifecycle_changed: Condvar::new(),
            transcript: Arc::new(Transcript::default()),
            #[cfg(test)]
            accept_exit_gate: Mutex::new(None),
        }
    }

    pub(crate) fn start(&self) -> Result<ServerInfo, TransportError> {
        self.reap_retired();
        let cancellation = Arc::new(Cancellation::default());
        let mut stopped_generation = None;
        {
            let mut state = lock(&self.running);
            match state.as_ref() {
                Some(Lifecycle::Running(running))
                    if !running.runtime.stopped.load(Ordering::Acquire) =>
                {
                    return Ok(running.info.clone());
                }
                Some(Lifecycle::Starting(_)) => {
                    return Err(TransportError::new(
                        "MCP server startup is already in progress",
                    ));
                }
                Some(Lifecycle::Stopping) => {
                    return Err(TransportError::new(
                        "MCP server is stopping; wait for stop to finish before restarting",
                    ));
                }
                Some(Lifecycle::Running(_)) => {
                    let Some(Lifecycle::Running(running)) = state.take() else {
                        unreachable!("the stopped running lifecycle remains installed")
                    };
                    running.runtime.stop_accepting();
                    *state = Some(Lifecycle::Starting(Starting {
                        cancellation: Arc::clone(&cancellation),
                        metadata_thread: None,
                    }));
                    stopped_generation = Some(running);
                }
                None => {
                    *state = Some(Lifecycle::Starting(Starting {
                        cancellation: Arc::clone(&cancellation),
                        metadata_thread: None,
                    }));
                }
            }
        }

        if let Some(mut running) = stopped_generation {
            #[cfg(test)]
            if let Some(gate) = lock(&self.accept_exit_gate).clone() {
                gate.mark_join_started();
            }
            if let Some(thread) = running.accept_thread.take() {
                let _ = thread.join();
            }
            lock(&self.retired).push(running);
            self.reap_retired();
        }

        let process_guard = PROCESS_LISTENER.get_or_init(|| Mutex::new(Weak::new()));
        let mut active_listener = lock(process_guard);
        if active_listener
            .upgrade()
            .is_some_and(|runtime| !runtime.stopped.load(Ordering::Acquire))
        {
            self.clear_startup(&cancellation);
            return Err(TransportError::new(
                "an MCP HTTP server is already active in this IDE process",
            ));
        }

        if cancellation.is_cancelled() {
            self.clear_startup(&cancellation);
            return Err(TransportError::new("MCP startup was cancelled by stop"));
        }
        let bound = match bind_listener(self.config.preferred_port) {
            Ok(bound) => bound,
            Err(error) => {
                self.clear_startup(&cancellation);
                return Err(error);
            }
        };
        let port = bound.port;
        let worker_cancellation = Arc::clone(&cancellation);
        let provider = Arc::clone(&self.config.host_metadata);
        let (sender, receiver) = mpsc::sync_channel(1);
        let mut state = lock(&self.running);
        let Some(Lifecycle::Starting(startup)) = state.as_mut() else {
            return Err(TransportError::new("MCP startup was cancelled by stop"));
        };
        if !Arc::ptr_eq(&startup.cancellation, &cancellation) {
            return Err(TransportError::new("MCP startup generation changed"));
        }
        if cancellation.is_cancelled() {
            drop(state);
            self.clear_startup(&cancellation);
            return Err(TransportError::new("MCP startup was cancelled by stop"));
        }
        let metadata_thread = thread::Builder::new()
            .name("xc-mcp-startup-metadata".to_string())
            .spawn(move || {
                let context = ToolContext {
                    cancellation: &worker_cancellation,
                    deadline: None,
                };
                let result = host_metadata_from_provider(&provider, &context);
                let _ = sender.send(result);
            })
            .map_err(|error| {
                TransportError::new(format!("cannot start MCP metadata worker: {error}"))
            });
        let metadata_thread = match metadata_thread {
            Ok(thread) => thread,
            Err(error) => {
                drop(state);
                self.clear_startup(&cancellation);
                return Err(error);
            }
        };
        startup.metadata_thread = Some(metadata_thread);
        drop(state);

        let host = match receiver.recv() {
            Ok(result) => result,
            Err(_) => Err("host metadata worker stopped unexpectedly".to_string()),
        };
        let mut state = lock(&self.running);
        let mut startup = match state.take() {
            Some(Lifecycle::Starting(startup))
                if Arc::ptr_eq(&startup.cancellation, &cancellation) =>
            {
                startup
            }
            other => {
                *state = other;
                return Err(TransportError::new("MCP startup was cancelled by stop"));
            }
        };
        if let Some(metadata_thread) = startup.metadata_thread.take() {
            let _ = metadata_thread.join();
        }
        if startup.cancellation.is_cancelled() {
            return Err(TransportError::new("MCP startup was cancelled by stop"));
        }
        let host = host.map_err(|error| {
            TransportError::new(format!(
                "cannot read host metadata for MCP instance: {error}"
            ))
        })?;

        let listener = bound.listener;
        let mut identity = Identity::new(port).map_err(TransportError::new)?;
        identity.publish(&host).map_err(TransportError::new)?;
        let info = ServerInfo {
            port,
            instance_id: identity.id.clone(),
            url: format!("http://127.0.0.1:{port}/mcp"),
        };
        let runtime = Arc::new(Runtime {
            stopped: AtomicBool::new(false),
            cancelled: AtomicBool::new(false),
            _winsock: bound.winsock,
            host_metadata: Arc::clone(&self.config.host_metadata),
            handler: Arc::clone(&self.handler),
            identity: Mutex::new(identity),
            dispatch: Arc::clone(&self.dispatch),
            connections: Mutex::new(HashMap::new()),
            workers: Mutex::new(Vec::new()),
            next_connection: AtomicU64::new(1),
            transcript: Arc::clone(&self.transcript),
            #[cfg(test)]
            accept_exit_gate: lock(&self.accept_exit_gate).clone(),
        });
        let accept_runtime = Arc::clone(&runtime);
        let accept_thread = match thread::Builder::new()
            .name("xc-mcp-accept".to_string())
            .spawn(move || accept_loop(listener, accept_runtime))
        {
            Ok(thread) => thread,
            Err(error) => {
                lock(&runtime.identity).unpublish();
                return Err(TransportError::new(format!(
                    "cannot start MCP listener thread: {error}"
                )));
            }
        };
        *active_listener = Arc::downgrade(&runtime);
        *state = Some(Lifecycle::Running(Running {
            runtime,
            accept_thread: Some(accept_thread),
            info: info.clone(),
        }));
        drop(state);
        drop(active_listener);
        crate::logging::log(format_args!(
            "xcmcp-transport: listening on {} (instance {})",
            info.url, info.instance_id
        ));
        Ok(info)
    }

    fn clear_startup(&self, cancellation: &Arc<Cancellation>) {
        let startup = {
            let mut state = lock(&self.running);
            match state.as_ref() {
                Some(Lifecycle::Starting(startup))
                    if Arc::ptr_eq(&startup.cancellation, cancellation) =>
                {
                    state.take()
                }
                _ => None,
            }
        };
        if let Some(Lifecycle::Starting(mut startup)) = startup {
            startup.cancellation.cancel();
            if let Some(metadata_thread) = startup.metadata_thread.take() {
                let _ = metadata_thread.join();
            }
        }
    }

    fn reap_retired(&self) {
        let mut retired = lock(&self.retired);
        let mut index = 0;
        while index < retired.len() {
            let running = &mut retired[index];
            if running
                .accept_thread
                .as_ref()
                .is_some_and(|thread| thread.is_finished())
            {
                if let Some(thread) = running.accept_thread.take() {
                    let _ = thread.join();
                }
            }
            let workers_finished = {
                let mut workers = lock(&running.runtime.workers);
                reap_workers(&mut workers);
                workers.is_empty()
            };
            if running.accept_thread.is_none() && workers_finished {
                retired.swap_remove(index);
            } else {
                index += 1;
            }
        }
    }

    pub(crate) fn request_stop(&self) {
        if let Some(lifecycle) = lock(&self.running).as_ref() {
            match lifecycle {
                Lifecycle::Starting(startup) => startup.cancellation.cancel(),
                Lifecycle::Running(running) => running.runtime.stop_accepting(),
                Lifecycle::Stopping => {}
            }
        }
    }

    pub(crate) fn stop(&self) {
        let lifecycle = {
            let mut state = lock(&self.running);
            loop {
                match state.take() {
                    Some(Lifecycle::Stopping) => {
                        *state = Some(Lifecycle::Stopping);
                        state = self
                            .lifecycle_changed
                            .wait(state)
                            .unwrap_or_else(std::sync::PoisonError::into_inner);
                    }
                    Some(lifecycle) => {
                        *state = Some(Lifecycle::Stopping);
                        break Some(lifecycle);
                    }
                    None => {
                        *state = Some(Lifecycle::Stopping);
                        break None;
                    }
                }
            }
        };
        let mut generations = std::mem::take(&mut *lock(&self.retired));
        match lifecycle {
            Some(Lifecycle::Starting(startup)) => {
                startup.cancellation.cancel();
                if let Some(metadata_thread) = startup.metadata_thread {
                    let _ = metadata_thread.join();
                }
            }
            Some(Lifecycle::Running(running)) => generations.push(running),
            Some(Lifecycle::Stopping) | None => {}
        }
        for mut running in generations {
            running.runtime.cancel_and_close();
            if let Some(thread) = running.accept_thread.take() {
                let _ = thread.join();
            }
            let workers = std::mem::take(&mut *lock(&running.runtime.workers));
            for worker in workers {
                let _ = worker.join();
            }
            crate::logging::log(format_args!(
                "xcmcp-transport: stopped instance {}",
                running.info.instance_id
            ));
        }
        let mut state = lock(&self.running);
        if matches!(state.as_ref(), Some(Lifecycle::Stopping)) {
            *state = None;
        }
        self.lifecycle_changed.notify_all();
    }

    pub(crate) fn is_running(&self) -> bool {
        self.reap_retired();
        lock(&self.running)
            .as_ref()
            .is_some_and(|lifecycle| match lifecycle {
                Lifecycle::Starting(_) => false,
                Lifecycle::Running(running) => !running.runtime.stopped.load(Ordering::Acquire),
                Lifecycle::Stopping => false,
            })
    }

    pub(crate) fn server_info(&self) -> Option<ServerInfo> {
        self.reap_retired();
        lock(&self.running)
            .as_ref()
            .and_then(|lifecycle| match lifecycle {
                Lifecycle::Starting(_) => None,
                Lifecycle::Running(running) => Some(running.info.clone()),
                Lifecycle::Stopping => None,
            })
    }

    pub(crate) fn transcript_stats(&self) -> McpLogStats {
        self.transcript.stats()
    }

    pub(crate) fn preferred_port(&self) -> u16 {
        self.config.preferred_port
    }
}

impl Runtime {
    fn stop_accepting(&self) {
        self.stopped.store(true, Ordering::Release);
        lock(&self.identity).unpublish();
    }

    fn cancel_and_close(&self) {
        self.stop_accepting();
        if self.cancelled.swap(true, Ordering::AcqRel) {
            return;
        }
        let connections = lock(&self.connections);
        for connection in connections.values() {
            connection.cancellation.cancel();
            let _ = connection.socket.shutdown(Shutdown::Both);
        }
    }

    fn set_cancellation(&self, connection_id: u64, cancellation: Arc<Cancellation>) {
        if let Some(connection) = lock(&self.connections).get_mut(&connection_id) {
            connection.cancellation = cancellation;
        }
    }

    fn remove_connection(&self, connection_id: u64) {
        lock(&self.connections).remove(&connection_id);
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn bind_listener(preferred_port: u16) -> Result<BoundListener, TransportError> {
    let configured = std::env::var_os("XC_MCP_PORT");
    let (requested, fallback) = match configured {
        Some(value) if !value.is_empty() => {
            let text = value.to_str().ok_or_else(|| {
                TransportError::new("XC_MCP_PORT must be an integer from 0 to 65535")
            })?;
            if text.is_empty() || !text.bytes().all(|byte| byte.is_ascii_digit()) {
                return Err(TransportError::new(
                    "XC_MCP_PORT must be an integer from 0 to 65535",
                ));
            }
            let value = text
                .parse::<u32>()
                .ok()
                .filter(|port| *port <= u16::MAX as u32)
                .ok_or_else(|| TransportError::new("XC_MCP_PORT must be from 0 to 65535"))?;
            (value as u16, false)
        }
        _ => (preferred_port, true),
    };

    let winsock = Winsock::start().map_err(|error| {
        TransportError::new(format!("cannot initialize TCP networking: {error}"))
    })?;
    let (listener, port) = match bind_ipv4_listener(requested) {
        Ok(bound) => bound,
        Err(error) if fallback && requested != 0 && can_fallback(&error) => {
            bind_ipv4_listener(0).map_err(|fallback_error| {
                TransportError::new(format!("cannot bind a free MCP port: {fallback_error}"))
            })?
        }
        Err(error) => {
            return Err(TransportError::new(format!(
                "cannot bind requested MCP port {requested}: {error}"
            )))
        }
    };
    listener
        .set_nonblocking(true)
        .map_err(|error| TransportError::new(format!("cannot configure MCP listener: {error}")))?;
    Ok(BoundListener {
        listener,
        port,
        winsock,
    })
}

#[cfg(not(windows))]
fn bind_ipv4_listener(port: u16) -> io::Result<(TcpListener, u16)> {
    let listener = TcpListener::bind(SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port))?;
    let port = listener.local_addr()?.port();
    Ok((listener, port))
}

#[cfg(windows)]
fn bind_ipv4_listener(port: u16) -> io::Result<(TcpListener, u16)> {
    use std::os::windows::io::{FromRawSocket, RawSocket};
    use windows_sys::Win32::Networking::WinSock::{
        bind, getsockname, htonl, htons, listen, setsockopt, socket, WSAGetLastError, AF_INET,
        INVALID_SOCKET, IN_ADDR, IN_ADDR_0, IPPROTO_TCP, SOCKADDR, SOCKADDR_IN, SOCK_STREAM,
        SOL_SOCKET, SO_EXCLUSIVEADDRUSE,
    };

    struct OwnedSocket(usize);

    impl Drop for OwnedSocket {
        fn drop(&mut self) {
            if self.0 != INVALID_SOCKET {
                unsafe {
                    use windows_sys::Win32::Networking::WinSock::closesocket;
                    // This guard exclusively owns the socket until conversion
                    // into TcpListener; every error path closes it here.
                    closesocket(self.0);
                }
            }
        }
    }

    fn wsa_error() -> io::Error {
        // WSAGetLastError reports the calling thread's last Winsock failure.
        let code = unsafe { WSAGetLastError() };
        io::Error::from_raw_os_error(code)
    }

    // A new IPv4 TCP socket is returned to the guard below before any later
    // operation can fail.
    let socket = unsafe { socket(AF_INET as i32, SOCK_STREAM, IPPROTO_TCP) };
    if socket == INVALID_SOCKET {
        return Err(wsa_error());
    }
    let owned = OwnedSocket(socket);
    let exclusive = 1i32;
    // The option value points to a live i32 for its full byte length.
    let option = unsafe {
        setsockopt(
            socket,
            SOL_SOCKET,
            SO_EXCLUSIVEADDRUSE,
            (&exclusive as *const i32).cast(),
            std::mem::size_of_val(&exclusive) as i32,
        )
    };
    if option == -1 {
        return Err(wsa_error());
    }
    let address = SOCKADDR_IN {
        sin_family: AF_INET,
        // These conversion routines take scalar values and return network order.
        sin_port: unsafe { htons(port) },
        sin_addr: IN_ADDR {
            S_un: IN_ADDR_0 {
                S_addr: unsafe { htonl(0x7f00_0001) },
            },
        },
        sin_zero: [0; 8],
    };
    // `address` is a fully initialized SOCKADDR_IN and its matching size is
    // passed to bind; the OS does not retain this stack pointer.
    let bound = unsafe {
        bind(
            socket,
            (&address as *const SOCKADDR_IN).cast::<SOCKADDR>(),
            std::mem::size_of_val(&address) as i32,
        )
    };
    if bound == -1 {
        return Err(wsa_error());
    }
    // The listener is owned by this function's guard until conversion below.
    if unsafe { listen(socket, 128) } == -1 {
        return Err(wsa_error());
    }
    let mut actual = SOCKADDR_IN::default();
    let mut actual_length = std::mem::size_of_val(&actual) as i32;
    // `actual` and its length are writable for the duration of getsockname.
    if unsafe {
        getsockname(
            socket,
            (&mut actual as *mut SOCKADDR_IN).cast::<SOCKADDR>(),
            &mut actual_length,
        )
    } == -1
    {
        return Err(wsa_error());
    }

    let raw_socket = owned.0 as RawSocket;
    std::mem::forget(owned);
    // SAFETY: `owned` relinquished the live Winsock socket exactly once above;
    // the standard listener now owns and closes that same socket.
    let listener = unsafe { TcpListener::from_raw_socket(raw_socket) };
    Ok((listener, u16::from_be(actual.sin_port)))
}

fn can_fallback(error: &io::Error) -> bool {
    #[cfg(windows)]
    {
        use windows_sys::Win32::Networking::WinSock::{WSAEACCES, WSAEADDRINUSE};
        error
            .raw_os_error()
            .is_some_and(|code| code == WSAEADDRINUSE || code == WSAEACCES)
    }
    #[cfg(not(windows))]
    {
        matches!(
            error.kind(),
            io::ErrorKind::AddrInUse | io::ErrorKind::PermissionDenied
        )
    }
}

fn accept_loop(listener: TcpListener, runtime: Arc<Runtime>) {
    while !runtime.stopped.load(Ordering::Acquire) {
        match listener.accept() {
            Ok((stream, _)) => accept_connection(stream, &runtime),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                thread::sleep(Duration::from_millis(20));
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => {
                crate::logging::log(format_args!("xcmcp-transport: accept failed: {error}"));
                runtime.cancel_and_close();
                break;
            }
        }
    }
    #[cfg(test)]
    if let Some(gate) = runtime.accept_exit_gate.as_ref() {
        gate.pause_accept_exit();
    }
}

fn accept_connection(mut stream: TcpStream, runtime: &Arc<Runtime>) {
    let connection_id = runtime.next_connection.fetch_add(1, Ordering::Relaxed);
    let mut workers = lock(&runtime.workers);
    reap_workers(&mut workers);
    if workers.len() >= MAX_CONNECTIONS || runtime.stopped.load(Ordering::Acquire) {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    if stream.set_read_timeout(Some(IO_POLL)).is_err()
        || stream.set_write_timeout(Some(WRITE_TIMEOUT)).is_err()
    {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    }
    let _ = stream.set_nodelay(true);
    let Ok(control_socket) = stream.try_clone() else {
        let _ = stream.shutdown(Shutdown::Both);
        return;
    };
    lock(&runtime.connections).insert(
        connection_id,
        ConnectionControl {
            socket: control_socket,
            cancellation: Arc::new(Cancellation::default()),
        },
    );

    let worker_runtime = Arc::clone(runtime);
    match thread::Builder::new()
        .name(format!("xc-mcp-http-{connection_id}"))
        .spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| {
                connection_loop(&mut stream, &worker_runtime, connection_id)
            }));
            if result.is_err() {
                crate::logging::log(format_args!("xcmcp-transport: connection worker panicked"));
                let _ = stream.shutdown(Shutdown::Both);
            }
            worker_runtime.remove_connection(connection_id);
        }) {
        Ok(worker) => workers.push(worker),
        Err(error) => {
            if let Some(connection) = lock(&runtime.connections).remove(&connection_id) {
                let _ = connection.socket.shutdown(Shutdown::Both);
            }
            crate::logging::log(format_args!(
                "xcmcp-transport: cannot start connection worker: {error}"
            ));
        }
    }
}

fn reap_workers(workers: &mut Vec<JoinHandle<()>>) {
    let mut index = 0;
    while index < workers.len() {
        if workers[index].is_finished() {
            let worker = workers.swap_remove(index);
            let _ = worker.join();
        } else {
            index += 1;
        }
    }
}

fn connection_loop(stream: &mut TcpStream, runtime: &Arc<Runtime>, connection_id: u64) {
    let mut input = Vec::with_capacity(8192);
    for request_number in 0..MAX_REQUESTS_PER_CONNECTION {
        if runtime.stopped.load(Ordering::Acquire) {
            break;
        }
        let request = match read_request(stream, &mut input, runtime) {
            Ok(Some(request)) => request,
            Ok(None) => break,
            Err(response) => {
                let exchange = runtime.transcript.begin();
                runtime.transcript.record_response();
                if let Some(exchange) = exchange {
                    exchange.respond(
                        "HTTP",
                        "(request not accepted)",
                        &[],
                        response.status,
                        &response.body,
                    );
                }
                send_response(stream, &response, false);
                break;
            }
        };
        if runtime.stopped.load(Ordering::Acquire) {
            break;
        }
        if request_number + 1 == MAX_REQUESTS_PER_CONNECTION
            || lock(&runtime.connections).len() > KEEP_ALIVE_CONNECTION_LIMIT
        {
            // Bound long-lived socket and thread use under sustained traffic.
        } else if request.keep_alive {
            // The original keep-alive choice is retained below.
        }
        let force_close = request_number + 1 == MAX_REQUESTS_PER_CONNECTION
            || lock(&runtime.connections).len() > KEEP_ALIVE_CONNECTION_LIMIT;
        let keep_alive = should_keep_alive(&request, force_close);
        let path = request.target.split('?').next().unwrap_or(&request.target);
        let logged_method = match request.method.as_str() {
            "GET" | "POST" | "OPTIONS" => request.method.as_str(),
            _ => "OTHER",
        };
        let logged_path = match path {
            "/mcp" => path,
            "/health" => path,
            _ => "other",
        };
        crate::logging::log(format_args!(
            "xcmcp-transport: request {} {} body={}B",
            logged_method,
            logged_path,
            request.body.len()
        ));
        let exchange = runtime.transcript.begin();
        let response = handle_request(stream, &request, path, runtime, connection_id);
        runtime.transcript.record_response();
        if let Some(exchange) = exchange {
            exchange.respond(
                logged_method,
                logged_path,
                &request.body,
                response.status,
                &response.body,
            );
        }
        crate::logging::log(format_args!(
            "xcmcp-transport: response status={} body={}B",
            response.status,
            response.body.len()
        ));
        send_response(
            stream,
            &response,
            keep_alive && !runtime.stopped.load(Ordering::Acquire),
        );
        if !keep_alive || runtime.stopped.load(Ordering::Acquire) {
            break;
        }
    }
}

fn read_request(
    stream: &mut TcpStream,
    buffer: &mut Vec<u8>,
    runtime: &Runtime,
) -> Result<Option<Request>, Response> {
    let deadline = Instant::now() + READ_TIMEOUT;
    let mut header_end = None;
    let mut head = None;

    loop {
        if runtime.stopped.load(Ordering::Acquire) {
            return Ok(None);
        }
        if header_end.is_none() {
            if let Some(end) = find_header_end(buffer) {
                if end > HEADER_LIMIT {
                    return Err(Response::new(431, "request header too large"));
                }
                let parsed = parse_header(&buffer[..end])?;
                if parsed
                    .content_length
                    .is_some_and(|length| length > CONTENT_LENGTH_LIMIT)
                {
                    return Err(Response::new(413, "payload too large (max 4MB)"));
                }
                head = Some(parsed);
                header_end = Some(end + 4);
            } else if buffer.len() > HEADER_LIMIT {
                return Err(Response::new(431, "request header too large"));
            }
        }

        if let Some(end) = header_end {
            let parsed = head
                .take()
                .expect("parsed HTTP head follows header delimiter");
            if let Some(length) = parsed.content_length {
                if buffer.len().saturating_sub(end) >= length {
                    return Ok(Some(build_request(buffer, end, length, parsed, false)));
                }
                head = Some(parsed);
            } else {
                return Ok(Some(build_unframed_request(buffer, end, parsed)));
            }
        }

        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => {
                if buffer.is_empty() && header_end.is_none() {
                    return Ok(None);
                }
                return Err(Response::new(400, "incomplete HTTP request"));
            }
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if Instant::now() >= deadline {
                    if buffer.is_empty() && header_end.is_none() {
                        return Ok(None);
                    }
                    return Err(Response::new(408, "request timed out"));
                }
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return Ok(None),
        }
    }
}

fn find_header_end(buffer: &[u8]) -> Option<usize> {
    buffer.windows(4).position(|window| window == b"\r\n\r\n")
}

fn parse_header(bytes: &[u8]) -> Result<RequestHead, Response> {
    let header = std::str::from_utf8(bytes)
        .map_err(|_| Response::new(400, "HTTP header must be valid UTF-8"))?;
    let mut lines = header.split("\r\n");
    let request_line = lines
        .next()
        .ok_or_else(|| Response::new(400, "invalid request line"))?;
    let mut request_parts = request_line.split_whitespace();
    let method = request_parts
        .next()
        .ok_or_else(|| Response::new(400, "invalid request line"))?;
    let target = request_parts
        .next()
        .ok_or_else(|| Response::new(400, "invalid request line"))?;
    let version = request_parts
        .next()
        .ok_or_else(|| Response::new(400, "invalid request line"))?;
    if request_parts.next().is_some() || target.is_empty() {
        return Err(Response::new(400, "invalid request line"));
    }
    if version != "HTTP/1.0" && version != "HTTP/1.1" {
        return Err(Response::new(400, "unsupported HTTP version"));
    }

    let mut headers = Headers::default();
    let mut content_length = None;
    let mut host_count = 0;
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let (name, value) = line
            .split_once(':')
            .ok_or_else(|| Response::new(400, "invalid HTTP header"))?;
        if name.is_empty()
            || !name
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || b"!#$%&'*+-.^_`|~".contains(&byte))
        {
            return Err(Response::new(400, "invalid HTTP header name"));
        }
        if value
            .bytes()
            .any(|byte| byte == 0 || (byte < b' ' && byte != b'\t') || byte == 0x7f)
        {
            return Err(Response::new(400, "invalid HTTP header value"));
        }
        let name = name.to_ascii_lowercase();
        let value = value.trim_matches([' ', '\t']).to_string();
        if name == "transfer-encoding" {
            return Err(Response::new(
                400,
                "Transfer-Encoding is not supported; use Content-Length",
            ));
        }
        if name == "content-length" {
            if content_length.is_some()
                || value.is_empty()
                || !value.bytes().all(|byte| byte.is_ascii_digit())
            {
                return Err(Response::new(400, "invalid Content-Length"));
            }
            let length = value
                .parse::<u64>()
                .ok()
                .filter(|length| *length <= usize::MAX as u64)
                .ok_or_else(|| Response::new(400, "invalid Content-Length"))?;
            content_length = Some(length as usize);
        }
        if name == "host" {
            host_count += 1;
        }
        headers.0.push((name, value));
    }
    if host_count > 1 {
        return Err(Response::new(400, "duplicate Host header"));
    }
    Ok(RequestHead {
        method: method.to_string(),
        target: target.to_string(),
        version: version.to_string(),
        headers,
        content_length,
    })
}

fn build_request(
    buffer: &mut Vec<u8>,
    body_start: usize,
    body_length: usize,
    head: RequestHead,
    body_until_eof: bool,
) -> Request {
    let body = buffer[body_start..body_start + body_length].to_vec();
    buffer.drain(..body_start + body_length);
    let connection = head
        .headers
        .get("connection")
        .unwrap_or_default()
        .to_ascii_lowercase();
    let keep_alive = if head.version == "HTTP/1.1" {
        connection != "close"
    } else {
        connection == "keep-alive"
    };
    Request {
        method: head.method,
        target: head.target,
        headers: head.headers,
        body,
        keep_alive,
        body_until_eof,
    }
}

fn build_unframed_request(buffer: &mut Vec<u8>, body_start: usize, head: RequestHead) -> Request {
    let body_until_eof = head.method == "POST";
    let body_length = if body_until_eof {
        buffer.len().saturating_sub(body_start)
    } else {
        0
    };
    build_request(buffer, body_start, body_length, head, body_until_eof)
}

fn should_keep_alive(request: &Request, force_close: bool) -> bool {
    request.keep_alive && !request.body_until_eof && !force_close
}

fn handle_request(
    stream: &mut TcpStream,
    request: &Request,
    path: &str,
    runtime: &Arc<Runtime>,
    connection_id: u64,
) -> Response {
    if request.headers.contains("origin") {
        return Response::new(403, "forbidden: request carries an Origin header");
    }
    let expected_host = format!("127.0.0.1:{}", lock(&runtime.identity).port);
    let host = request.headers.get("host").unwrap_or_default();
    if !host.eq_ignore_ascii_case(&expected_host)
        && !host.eq_ignore_ascii_case(&format!("localhost:{}", lock(&runtime.identity).port))
    {
        return Response::new(403, "forbidden: Host header not allowed");
    }
    let instance_id = lock(&runtime.identity).id.clone();
    if request
        .headers
        .get("x-xc-instance")
        .is_some_and(|value| value != instance_id)
    {
        return Response::new(
            409,
            "target IDE instance changed; explicitly reconnect to select a new instance",
        );
    }
    if path != "/mcp" && path != "/health" {
        return Response::new(404, "not found");
    }

    let cancellation = Arc::new(Cancellation::default());
    runtime.set_cancellation(connection_id, Arc::clone(&cancellation));
    if runtime.cancelled.load(Ordering::Acquire) {
        cancellation.cancel();
    }
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let Some(_dispatch) = wait_for_dispatch(&runtime.dispatch, stream, runtime, &context) else {
        cancellation.cancel();
        if runtime.stopped.load(Ordering::Acquire) || runtime.cancelled.load(Ordering::Acquire) {
            return Response::new(503, "this IDE MCP instance has stopped");
        }
        return Response::new(499, "client disconnected");
    };
    if runtime.stopped.load(Ordering::Acquire) {
        cancellation.cancel();
        return Response::new(503, "this IDE MCP instance has stopped");
    }

    let host = match host_metadata(stream, runtime, &context) {
        WorkOutcome::Completed(Ok(host)) => host,
        WorkOutcome::Completed(Err(error)) => {
            crate::logging::log(format_args!(
                "xcmcp-transport: host metadata failed: {error}"
            ));
            return Response::new(500, "host metadata unavailable");
        }
        WorkOutcome::Disconnected => return Response::new(499, "client disconnected"),
        WorkOutcome::Stopped => return Response::new(503, "this IDE MCP instance has stopped"),
        WorkOutcome::Panicked => {
            crate::logging::log(format_args!(
                "xcmcp-transport: host metadata provider panicked"
            ));
            return Response::new(500, "host metadata unavailable");
        }
    };
    let project_header = request.headers.get("x-xc-project");
    if project_header.is_some_and(|expected| !matches_project(expected, &host.project_file)) {
        return Response::new(
            409,
            "target project changed or is not loaded in this IDE; request was not executed",
        );
    }

    if request.method == "OPTIONS" {
        return Response::new(204, "");
    }
    if request.method == "GET" && path == "/health" {
        let info = lock(&runtime.identity).info(&host);
        if let Some(expected) = project_header {
            match project_still_matches(stream, runtime, expected, &context) {
                WorkOutcome::Completed(true) => {}
                WorkOutcome::Completed(false) => {
                    return Response::new(
                        409,
                        "project changed while reading health; snapshot discarded",
                    );
                }
                WorkOutcome::Disconnected => {
                    return Response::new(499, "client disconnected");
                }
                WorkOutcome::Stopped => {
                    return Response::new(503, "this IDE MCP instance has stopped");
                }
                WorkOutcome::Panicked => return Response::new(500, "host metadata unavailable"),
            }
        }
        return Response::json(200, encode_json(&info));
    }
    if request.method != "POST" || path != "/mcp" {
        return Response::method_not_allowed();
    }
    if !is_json_content_type(request.headers.get("content-type").unwrap_or_default()) {
        return Response::new(415, "content-type must be application/json");
    }
    if runtime.stopped.load(Ordering::Acquire) {
        return Response::new(503, "this IDE MCP instance has stopped");
    }
    let Ok(body) = std::str::from_utf8(&request.body) else {
        return Response::new(400, "request body must be valid UTF-8");
    };

    let outcome = invoke_handler(stream, runtime, &context, body.to_string());
    let output = match outcome {
        WorkOutcome::Completed(output) => output,
        WorkOutcome::Disconnected => return Response::new(499, "client disconnected"),
        WorkOutcome::Stopped => return Response::new(503, "this IDE MCP instance has stopped"),
        WorkOutcome::Panicked => return Response::new(500, "internal error"),
    };

    if let Some(expected) = project_header {
        match project_still_matches(stream, runtime, expected, &context) {
            WorkOutcome::Completed(true) => {}
            WorkOutcome::Completed(false) => {
                return Response::new(
                    409,
                    "project changed during the request; result discarded, inspect IDE before retrying",
                );
            }
            WorkOutcome::Disconnected => return Response::new(499, "client disconnected"),
            WorkOutcome::Stopped => {
                return Response::new(503, "this IDE MCP instance has stopped");
            }
            WorkOutcome::Panicked => return Response::new(500, "host metadata unavailable"),
        }
    }
    if output.is_empty() {
        Response::new(202, "")
    } else {
        Response::json(200, output)
    }
}

fn wait_for_dispatch<'a>(
    dispatch: &'a Mutex<()>,
    stream: &TcpStream,
    runtime: &Runtime,
    context: &ToolContext<'_>,
) -> Option<MutexGuard<'a, ()>> {
    loop {
        if runtime.stopped.load(Ordering::Acquire)
            || runtime.cancelled.load(Ordering::Acquire)
            || context.cancellation.is_cancelled()
            || peer_reset(stream)
        {
            return None;
        }
        match dispatch.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(error)) => return Some(error.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn host_metadata_from_provider(
    provider: &crate::HostMetadataProvider,
    context: &ToolContext<'_>,
) -> Result<HostMetadata, String> {
    catch_unwind(AssertUnwindSafe(|| provider(context)))
        .map_err(|_| "host metadata provider panicked".to_string())?
}

fn host_metadata(
    stream: &TcpStream,
    runtime: &Runtime,
    context: &ToolContext<'_>,
) -> WorkOutcome<Result<HostMetadata, String>> {
    let provider = Arc::clone(&runtime.host_metadata);
    invoke_cancelable(stream, runtime, context, move |context| {
        host_metadata_from_provider(&provider, context)
    })
}

fn project_still_matches(
    stream: &TcpStream,
    runtime: &Runtime,
    expected: &str,
    context: &ToolContext<'_>,
) -> WorkOutcome<bool> {
    match host_metadata(stream, runtime, context) {
        WorkOutcome::Completed(Ok(current)) => {
            WorkOutcome::Completed(matches_project(expected, &current.project_file))
        }
        WorkOutcome::Completed(Err(error)) => {
            crate::logging::log(format_args!(
                "xcmcp-transport: host metadata failed during project recheck: {error}"
            ));
            WorkOutcome::Completed(false)
        }
        WorkOutcome::Disconnected => WorkOutcome::Disconnected,
        WorkOutcome::Stopped => WorkOutcome::Stopped,
        WorkOutcome::Panicked => WorkOutcome::Panicked,
    }
}

fn is_json_content_type(content_type: &str) -> bool {
    content_type
        .split(';')
        .next()
        .is_some_and(|media| media.trim().eq_ignore_ascii_case("application/json"))
}

fn encode_json(value: &Value) -> String {
    serde_json::to_string(value).expect("serializing a JSON value cannot fail")
}

fn invoke_cancelable<T, F>(
    stream: &TcpStream,
    runtime: &Runtime,
    context: &ToolContext<'_>,
    operation: F,
) -> WorkOutcome<T>
where
    T: Send,
    F: FnOnce(&ToolContext<'_>) -> T + Send,
{
    thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(1);
        let worker = scope.spawn(move || {
            let result = catch_unwind(AssertUnwindSafe(|| operation(context)));
            let _ = sender.send(result);
        });

        let mut termination = None;
        loop {
            match receiver.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => {
                    let termination = if runtime.cancelled.load(Ordering::Acquire) {
                        context.cancellation.cancel();
                        Some(TerminationReason::Stopped)
                    } else if termination.is_some() {
                        termination
                    } else if context.cancellation.is_cancelled() {
                        Some(TerminationReason::Stopped)
                    } else if peer_reset(stream) {
                        context.cancellation.cancel();
                        Some(TerminationReason::Disconnected)
                    } else {
                        None
                    };
                    let joined = worker.join();
                    if joined.is_err() {
                        return WorkOutcome::Panicked;
                    }
                    return match termination {
                        Some(TerminationReason::Stopped) => WorkOutcome::Stopped,
                        Some(TerminationReason::Disconnected) => WorkOutcome::Disconnected,
                        None => match result {
                            Ok(value) => WorkOutcome::Completed(value),
                            Err(_) => WorkOutcome::Panicked,
                        },
                    };
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => {
                    let _ = worker.join();
                    return WorkOutcome::Panicked;
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if runtime.cancelled.load(Ordering::Acquire) {
                        context.cancellation.cancel();
                        termination = Some(TerminationReason::Stopped);
                    } else if termination.is_none() && context.cancellation.is_cancelled() {
                        termination = Some(TerminationReason::Stopped);
                    } else if termination.is_none() && peer_reset(stream) {
                        context.cancellation.cancel();
                        termination = Some(TerminationReason::Disconnected);
                    }
                }
            }
        }
    })
}

fn invoke_handler(
    stream: &TcpStream,
    runtime: &Runtime,
    context: &ToolContext<'_>,
    body: String,
) -> WorkOutcome<String> {
    let handler = Arc::clone(&runtime.handler);
    invoke_cancelable(stream, runtime, context, move |context| {
        handler(&body, context)
    })
}

fn peer_reset(stream: &TcpStream) -> bool {
    let mut byte = [0u8; 1];
    match stream.peek(&mut byte) {
        // A FIN closes only the peer's sending half. It is valid for an HTTP
        // client to half-close after a complete request while still waiting
        // for the response, so EOF from peek is not a cancellation signal.
        Ok(0) => false,
        Ok(_) => false,
        Err(error)
            if matches!(
                error.kind(),
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
            ) =>
        {
            false
        }
        Err(_) => true,
    }
}

fn send_response(stream: &mut TcpStream, response: &Response, keep_alive: bool) {
    let reason = match response.status {
        200 => "OK",
        202 => "Accepted",
        204 => "No Content",
        400 => "Bad Request",
        403 => "Forbidden",
        404 => "Not Found",
        405 => "Method Not Allowed",
        408 => "Request Timeout",
        409 => "Conflict",
        413 => "Payload Too Large",
        415 => "Unsupported Media Type",
        431 => "Request Header Fields Too Large",
        499 => "Client Closed Request",
        500 => "Internal Server Error",
        503 => "Service Unavailable",
        _ => "Internal Server Error",
    };
    let connection = if keep_alive { "keep-alive" } else { "close" };
    let content_type = if response.json {
        "application/json; charset=utf-8"
    } else {
        "text/plain; charset=utf-8"
    };
    let allow = if response.allow {
        "Allow: POST, OPTIONS\r\n"
    } else {
        ""
    };
    let header = format!(
        "HTTP/1.1 {} {}\r\nContent-Type: {}\r\nContent-Length: {}\r\nX-Content-Type-Options: nosniff\r\nCache-Control: no-store\r\nConnection: {}\r\n{}\r\n",
        response.status,
        reason,
        content_type,
        response.body.len(),
        connection,
        allow
    );
    let result = stream
        .write_all(header.as_bytes())
        .and_then(|()| stream.write_all(response.body.as_bytes()))
        .and_then(|()| stream.flush());
    if let Err(error) = result {
        crate::logging::log(format_args!(
            "xcmcp-transport: response write failed: {error}"
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{request_handler, HostMetadataProvider, Transport};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::mpsc;

    static ENVIRONMENT: OnceLock<Mutex<()>> = OnceLock::new();

    fn environment_lock() -> MutexGuard<'static, ()> {
        lock(ENVIRONMENT.get_or_init(|| Mutex::new(())))
    }

    fn test_transport(
        preferred_port: u16,
        project_file: Arc<Mutex<String>>,
        handler: RequestHandler,
    ) -> (Transport, PathBuf) {
        let provider_file = Arc::clone(&project_file);
        let provider: HostMetadataProvider = Arc::new(move |context| {
            assert!(context.deadline.is_none());
            Ok(HostMetadata {
                hwnd: 0x121,
                project_file: lock(&provider_file).clone(),
                project_dir: "C:\\Projects".to_string(),
                project_name: "Demo".to_string(),
            })
        });
        test_transport_with_provider(preferred_port, provider, handler)
    }

    fn test_transport_with_provider(
        preferred_port: u16,
        provider: HostMetadataProvider,
        handler: RequestHandler,
    ) -> (Transport, PathBuf) {
        static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(1);
        let directory = std::env::temp_dir().join(format!(
            "xc-mcp-transport-test-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        std::env::set_var("XC_MCP_INSTANCE_DIR", &directory);
        std::env::set_var("XC_MCP_PORT", "0");
        let config = TransportConfig::new(provider).with_preferred_port(preferred_port);
        (Transport::new(config, handler), directory)
    }

    fn host_header(port: u16) -> String {
        format!("127.0.0.1:{port}")
    }

    fn exchange(port: u16, request: &str) -> (u16, String, String) {
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        stream.write_all(request.as_bytes()).unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();
        let (headers, body) = response.split_once("\r\n\r\n").unwrap();
        let status = headers
            .lines()
            .next()
            .unwrap()
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        (status, headers.to_string(), body.to_string())
    }

    fn read_response(reader: &mut BufReader<TcpStream>) -> (u16, String) {
        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        let status = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();
        let mut length = 0usize;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':') {
                if name.eq_ignore_ascii_case("content-length") {
                    length = value.trim().parse().unwrap();
                }
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        (status, String::from_utf8(body).unwrap())
    }

    fn request(port: u16, method: &str, path: &str, extra: &str, body: &str) -> String {
        format!(
            "{method} {path} HTTP/1.1\r\nHost: {}\r\n{extra}Content-Length: {}\r\nConnection: close\r\n\r\n{body}",
            host_header(port),
            body.len()
        )
    }

    #[cfg(windows)]
    fn close_abortively(stream: TcpStream) {
        use std::os::windows::io::AsRawSocket;
        use windows_sys::Win32::Networking::WinSock::{setsockopt, LINGER, SOL_SOCKET, SO_LINGER};

        let linger = LINGER {
            l_onoff: 1,
            l_linger: 0,
        };
        let result = unsafe {
            setsockopt(
                stream.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_LINGER,
                (&linger as *const LINGER).cast(),
                std::mem::size_of::<LINGER>() as i32,
            )
        };
        assert_eq!(result, 0);
        drop(stream);
    }

    #[test]
    fn unframed_request_uses_buffered_post_bytes_and_forces_close() {
        let wire = b"POST /mcp HTTP/1.1\r\nHost: 127.0.0.1:18766\r\nConnection: keep-alive\r\n\r\n{\"jsonrpc\":\"2.0\"}";
        let header_end = find_header_end(wire).unwrap();
        let head = parse_header(&wire[..header_end]).expect("valid HTTP header");
        let mut buffer = wire.to_vec();

        let parsed = build_unframed_request(&mut buffer, header_end + 4, head);

        assert_eq!(parsed.body, b"{\"jsonrpc\":\"2.0\"}");
        assert!(parsed.body_until_eof);
        assert!(parsed.keep_alive);
        assert!(!should_keep_alive(&parsed, false));
        assert!(buffer.is_empty());
    }

    #[test]
    fn unframed_get_does_not_consume_buffered_bytes() {
        let wire = b"GET /health HTTP/1.1\r\nHost: 127.0.0.1:18766\r\n\r\nignored";
        let header_end = find_header_end(wire).unwrap();
        let head = parse_header(&wire[..header_end]).expect("valid HTTP header");
        let mut buffer = wire.to_vec();

        let parsed = build_unframed_request(&mut buffer, header_end + 4, head);

        assert!(parsed.body.is_empty());
        assert!(!parsed.body_until_eof);
        assert!(parsed.keep_alive);
        assert!(should_keep_alive(&parsed, false));
        assert_eq!(buffer, b"ignored");
    }

    #[test]
    fn unframed_post_closes_after_its_response() {
        let _environment = environment_lock();
        let (transport, directory) = test_transport(
            18766,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            request_handler(|body, _context| format!(r#"{{"length":{}}}"#, body.len())),
        );
        let info = transport.start().unwrap();
        let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, info.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        write!(
            stream,
            "POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Type: application/json\r\nConnection: keep-alive\r\n\r\n",
            host_header(info.port)
        )
        .unwrap();

        let mut response = String::new();
        stream.read_to_string(&mut response).unwrap();

        assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        assert_eq!(
            response.split_once("\r\n\r\n").unwrap().1,
            r#"{"length":0}"#
        );
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn get_and_content_length_post_survive_client_write_half_close() {
        let _environment = environment_lock();
        let (transport, directory) = test_transport(
            18766,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            request_handler(|body, _context| format!(r#"{{"forwarded":{body}}}"#)),
        );
        let info = transport.start().unwrap();

        for wire in [
            request(info.port, "GET", "/health", "", ""),
            request(
                info.port,
                "POST",
                "/mcp",
                "Content-Type: application/json\r\n",
                "{}",
            ),
        ] {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, info.port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream.write_all(wire.as_bytes()).unwrap();
            stream.shutdown(Shutdown::Write).unwrap();

            let mut response = String::new();
            stream.read_to_string(&mut response).unwrap();
            assert!(response.starts_with("HTTP/1.1 200 OK\r\n"));
        }

        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn transcript_counters_count_responses_without_fabricating_pane_work() {
        let transcript = Transcript::default();
        transcript.record_response();
        assert_eq!(
            transcript.stats(),
            McpLogStats {
                exchanges: 1,
                lines: 0,
                dropped: 0,
                pending: 0,
            }
        );

        let exchanges = 10_000;
        for _ in 1..exchanges {
            transcript.record_response();
        }
        let stats = transcript.stats();
        assert_eq!(stats.exchanges, exchanges as u64);
        assert_eq!(stats.pending, 0);
        assert_eq!(stats.dropped, 0);
        assert_eq!(stats.lines, 0);
    }

    #[test]
    fn exchange_logger_redacts_payloads_and_survives_framing_errors_and_sink_panics() {
        let _environment = environment_lock();
        let (transport, directory) = test_transport(
            0,
            Arc::new(Mutex::new(String::new())),
            request_handler(|_, _| {
                r#"{"result":{"content":[{"text":"SECRET_REPLY"}],"isError":true}}"#.into()
            }),
        );
        let records = Arc::new(Mutex::new(Vec::new()));
        let sink = records.clone();
        let transport = transport.with_exchange_logger(move |request, response| {
            lock(&sink).push((request.to_owned(), response.to_owned()));
            if request.contains("#1 ") {
                panic!("injected logger panic");
            }
        });
        let port = transport.start().unwrap().port;
        let body = r#"[{"method":"tools/call","id":7,"params":{"name":"xc_get_project","arguments":{"path":"SECRET_ARGUMENT"}}},{"method":"ping","id":{"value":"SECRET_ID"}},{"method":"notifications/initialized"}]"#;
        let req = request(
            port,
            "POST",
            "/mcp?SECRET_QUERY",
            "Content-Type: application/json\r\nAuthorization: SECRET_HEADER\r\n",
            body,
        );
        let (status, _, response) = exchange(port, &req);
        assert_eq!(status, 200);
        assert!(response.contains("SECRET_REPLY"));
        assert_eq!(exchange(port, "SECRET_MALFORMED\r\n\r\n").0, 400);
        assert_eq!(
            exchange(port, &request(port, "GET", "/SECRET_TARGET", "", "")).0,
            404
        );
        transport.stop();
        assert_eq!(transport.transcript_stats().exchanges, 3);
        let records = lock(&records);
        assert_eq!(records.len(), 3);
        assert!(records[0].0.contains("#1 <- POST /mcp"));
        assert!(records[0].0.contains("tools/call id=7 tool=xc_get_project | ping id=invalid-id | notifications/initialized id=notification"));
        assert!(records[0].1.contains("#1 -> HTTP 200"));
        assert!(records[0].1.ends_with("tool error"));
        assert!(records[1].0.contains("#2 <- HTTP (request not accepted)"));
        assert!(records[1].1.contains("#2 -> HTTP 400"));
        assert!(records[2].0.contains("#3 <- GET other"));
        assert!(!format!("{records:?}").contains("SECRET"));
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn loopback_http_mcp_health_guards_and_lifecycle_work() {
        let _environment = environment_lock();
        let project = if cfg!(windows) {
            r"C:\Projects\Demo.xcproj"
        } else {
            "/Projects/Demo.xcproj"
        };
        let project_file = Arc::new(Mutex::new(project.to_string()));
        let handler = request_handler(|body, context| {
            assert!(context.deadline.is_none());
            if body.contains("notification") {
                String::new()
            } else {
                format!("{{\"forwarded\":{body}}}")
            }
        });
        let (transport, directory) = test_transport(18766, project_file, handler);
        let info = transport.start().unwrap();
        assert_eq!(transport.start().unwrap(), info);
        assert!(transport.is_running());
        assert!(info.port > 0);

        let (status, headers, health_body) =
            exchange(info.port, &request(info.port, "GET", "/health", "", ""));
        assert_eq!(status, 200);
        assert!(headers.contains("application/json"));
        let health: Value = serde_json::from_str(&health_body).unwrap();
        assert_eq!(health["schemaVersion"], 1);
        assert_eq!(health["server"], "xc-mcp-next");
        assert_eq!(health["status"], "ok");
        assert_eq!(health["instanceId"], info.instance_id);
        assert_eq!(health["port"], info.port);
        assert_eq!(health["pid"], std::process::id());
        let started_at = health["startedAt"].as_str().unwrap();
        assert_eq!(started_at.len(), 16);
        assert!(started_at
            .bytes()
            .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte)));
        assert_eq!(health["hwnd"], 0x121);
        assert_eq!(health["projectFile"], project);
        assert!(
            health["ideExe"]
                .as_str()
                .unwrap()
                .starts_with(if cfg!(windows) { "\\\\" } else { "/" })
                || health["ideExe"].as_str().unwrap().as_bytes().get(1) == Some(&b':')
        );
        assert_eq!(health["url"], info.url);
        assert!(health["projectDir"].is_string());
        assert_eq!(health["projectName"], "Demo");
        assert!(health["tokenFile"].is_string());
        let record = directory.join(format!("{}.json", info.instance_id));
        let token = directory.join(format!("{}.token", info.instance_id));
        assert!(record.is_file());
        assert!(token.is_file());
        let published: Value = serde_json::from_slice(&std::fs::read(&record).unwrap()).unwrap();
        assert_eq!(published["instanceId"], info.instance_id);
        assert_eq!(published["port"], info.port);

        let duplicate = Transport::new(
            TransportConfig::new(Arc::new(|_context| Ok(HostMetadata::default()))),
            request_handler(|_, _| String::new()),
        );
        assert!(duplicate.start().is_err());
        duplicate.stop();

        let rpc = r#"{"jsonrpc":"2.0","id":1,"method":"ping"}"#;
        let rpc_request = request(
            info.port,
            "POST",
            "/mcp",
            "Content-Type: application/json\r\n",
            rpc,
        );
        let (status, _, body) = exchange(info.port, &rpc_request);
        assert_eq!(status, 200);
        assert!(body.contains(rpc));

        let notification = request(
            info.port,
            "POST",
            "/mcp",
            "Content-Type: application/json; charset=utf-8\r\n",
            "{\"notification\":true}",
        );
        assert_eq!(exchange(info.port, &notification).0, 202);
        assert_eq!(
            transport.transcript_stats(),
            McpLogStats {
                exchanges: 3,
                lines: 0,
                dropped: 0,
                pending: 0,
            }
        );
        assert_eq!(
            exchange(info.port, &request(info.port, "GET", "/mcp", "", "")).0,
            405
        );
        assert_eq!(
            exchange(info.port, &request(info.port, "GET", "/missing", "", "")).0,
            404
        );
        assert_eq!(
            exchange(
                info.port,
                "GET /health HTTP/1.1\r\nHost: example.test\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            )
            .0,
            403
        );
        assert_eq!(
            exchange(info.port, &request(info.port, "OPTIONS", "/mcp", "", "")).0,
            204
        );
        assert_eq!(
            exchange(
                info.port,
                &request(
                    info.port,
                    "POST",
                    "/mcp",
                    "Content-Type: text/plain\r\n",
                    "{}"
                )
            )
            .0,
            415
        );
        assert_eq!(
            exchange(
                info.port,
                &request(info.port, "GET", "/health", "Origin: null\r\n", "")
            )
            .0,
            403
        );
        assert_eq!(
            exchange(
                info.port,
                &request(info.port, "GET", "/health", "X-XC-Instance: wrong\r\n", "")
            )
            .0,
            409
        );
        let project_guard = if cfg!(windows) {
            "C%3A%5CProjects%5CDemo.xcproj"
        } else {
            "%2FProjects%2FDemo.xcproj"
        };
        assert_eq!(
            exchange(
                info.port,
                &request(
                    info.port,
                    "GET",
                    "/health",
                    &format!(
                        "X-XC-Project: {project_guard}\r\nX-XC-Token: ignored\r\nAuthorization: Bearer ignored\r\n"
                    ),
                    ""
                )
            )
            .0,
            200
        );
        assert_eq!(
            exchange(
                info.port,
                &request(
                    info.port,
                    "POST",
                    "/mcp",
                    "Content-Type: application/json\r\nX-XC-Project: C%3A%5CProjects%5COther.xcproj\r\n",
                    rpc
                )
            )
            .0,
            409
        );

        transport.stop();
        assert!(!transport.is_running());
        assert!(!record.exists());
        assert!(!token.exists());
        let (restart, restart_directory) = test_transport(
            18766,
            Arc::new(Mutex::new(project.into())),
            request_handler(|_, _| String::new()),
        );
        let restarted = restart.start().unwrap();
        restart.stop();
        assert_ne!(restarted.instance_id, "");
        let _ = std::fs::remove_dir_all(directory);
        let _ = std::fs::remove_dir_all(restart_directory);
    }

    #[test]
    fn limits_reject_transfer_encoding_oversized_and_duplicate_lengths() {
        let _environment = environment_lock();
        let project = Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string()));
        let (transport, directory) =
            test_transport(18766, project, request_handler(|_, _| String::new()));
        let info = transport.start().unwrap();
        assert_eq!(
            exchange(
                info.port,
                &format!(
                    "POST /mcp HTTP/1.1\r\nHost: {}\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n0\r\n\r\n",
                    host_header(info.port)
                )
            )
            .0,
            400
        );
        assert_eq!(
            exchange(
                info.port,
                &format!(
                    "POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    host_header(info.port),
                    CONTENT_LENGTH_LIMIT + 1
                )
            )
            .0,
            413
        );
        assert_eq!(
            exchange(
                info.port,
                &format!(
                    "POST /mcp HTTP/1.1\r\nHost: {}\r\nContent-Length: 2\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}",
                    host_header(info.port)
                )
            )
            .0,
            400
        );
        let oversized_header = format!(
            "GET /health HTTP/1.1\r\nHost: {}\r\nX-Padding: {}\r\nConnection: close\r\n\r\n",
            host_header(info.port),
            "x".repeat(HEADER_LIMIT)
        );
        assert_eq!(exchange(info.port, &oversized_header).0, 431);
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn http_11_keep_alive_serves_multiple_health_requests() {
        let _environment = environment_lock();
        let (transport, directory) = test_transport(
            18766,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            request_handler(|_, _| String::new()),
        );
        assert_eq!(
            TransportConfig::new(Arc::new(|_context| Ok(HostMetadata::default()))).preferred_port,
            18766
        );
        let info = transport.start().unwrap();
        let stream = TcpStream::connect((Ipv4Addr::LOCALHOST, info.port)).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(2)))
            .unwrap();
        let mut reader = BufReader::new(stream);
        write!(
            reader.get_mut(),
            "GET /health HTTP/1.1\r\nHost: {}\r\n\r\n",
            host_header(info.port)
        )
        .unwrap();
        assert_eq!(read_response(&mut reader).0, 200);
        write!(
            reader.get_mut(),
            "GET /health HTTP/1.1\r\nHost: {}\r\nConnection: close\r\n\r\n",
            host_header(info.port)
        )
        .unwrap();
        assert_eq!(read_response(&mut reader).0, 200);
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn project_health_is_live_and_rechecked_after_request() {
        let _environment = environment_lock();
        let project = Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string()));
        let (transport, directory) = test_transport(
            18766,
            Arc::clone(&project),
            request_handler(|_, _| String::new()),
        );
        let info = transport.start().unwrap();
        *lock(&project) = "C:\\Projects\\Changed.xcproj".to_string();
        let guard = "C%3A%5CProjects%5CDemo.xcproj";
        assert_eq!(
            exchange(
                info.port,
                &request(
                    info.port,
                    "GET",
                    "/health",
                    &format!("X-XC-Project: {guard}\r\n"),
                    ""
                )
            )
            .0,
            409
        );
        let (_, _, body) = exchange(info.port, &request(info.port, "GET", "/health", "", ""));
        let health: Value = serde_json::from_str(&body).unwrap();
        assert_eq!(health["projectFile"], "C:\\Projects\\Changed.xcproj");
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn health_guards_handler_and_readback_share_request_context() {
        let _environment = environment_lock();
        let project = if cfg!(windows) {
            r"C:\Projects\Demo.xcproj"
        } else {
            "/Projects/Demo.xcproj"
        };
        let provider_contexts = Arc::new(Mutex::new(Vec::new()));
        let provider_context_log = Arc::clone(&provider_contexts);
        let project_file = project.to_string();
        let provider: HostMetadataProvider = Arc::new(move |context| {
            assert!(context.deadline.is_none());
            lock(&provider_context_log).push(context.cancellation as *const Cancellation as usize);
            Ok(HostMetadata {
                project_file: project_file.clone(),
                ..HostMetadata::default()
            })
        });
        let handler_context = Arc::new(AtomicUsize::new(0));
        let handler_context_log = Arc::clone(&handler_context);
        let handler = request_handler(move |_, context| {
            assert!(context.deadline.is_none());
            handler_context_log.store(
                context.cancellation as *const Cancellation as usize,
                Ordering::SeqCst,
            );
            r#"{"ok":true}"#.to_string()
        });
        let (transport, directory) = test_transport_with_provider(18766, provider, handler);
        let info = transport.start().unwrap();
        let guard = if cfg!(windows) {
            "C%3A%5CProjects%5CDemo.xcproj"
        } else {
            "%2FProjects%2FDemo.xcproj"
        };

        assert_eq!(
            exchange(
                info.port,
                &request(
                    info.port,
                    "GET",
                    "/health",
                    &format!("X-XC-Project: {guard}\r\n"),
                    ""
                )
            )
            .0,
            200
        );
        let get_contexts = lock(&provider_contexts).clone();
        assert_eq!(get_contexts.len(), 3);
        assert_eq!(get_contexts[1], get_contexts[2]);

        assert_eq!(
            exchange(
                info.port,
                &request(
                    info.port,
                    "POST",
                    "/mcp",
                    &format!("Content-Type: application/json\r\nX-XC-Project: {guard}\r\n"),
                    "{}"
                )
            )
            .0,
            200
        );
        let contexts = lock(&provider_contexts).clone();
        assert_eq!(contexts.len(), 5);
        assert_eq!(contexts[3], handler_context.load(Ordering::SeqCst));
        assert_eq!(contexts[3], contexts[4]);
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn cancellation_is_signalled_and_workers_are_joined() {
        let _environment = environment_lock();
        let project = Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string()));
        let (cancel_tx, cancel_rx) = mpsc::channel();
        let finished = Arc::new(AtomicUsize::new(0));
        let handler_finished = Arc::clone(&finished);
        let handler = request_handler(move |_, context| {
            cancel_tx.send(()).unwrap();
            while !context.cancellation.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            handler_finished.fetch_add(1, Ordering::SeqCst);
            String::new()
        });
        let (transport, directory) = test_transport(18766, project, handler);
        let info = transport.start().unwrap();
        let port = info.port;
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let _ = stream.write_all(
                request(
                    port,
                    "POST",
                    "/mcp",
                    "Content-Type: application/json\r\n",
                    "{}",
                )
                .as_bytes(),
            );
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response);
        });
        cancel_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        transport.stop();
        client.join().unwrap();
        assert_eq!(finished.load(Ordering::SeqCst), 1);
        assert!(!transport.is_running());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn concurrent_stops_wait_until_workers_have_been_joined() {
        let _environment = environment_lock();
        let (entered_tx, entered_rx) = mpsc::channel();
        let (cancelled_tx, cancelled_rx) = mpsc::channel();
        let (release_tx, release_rx) = mpsc::channel();
        let release_rx = Arc::new(Mutex::new(release_rx));
        let handler_release = Arc::clone(&release_rx);
        let handler = request_handler(move |_, context| {
            entered_tx.send(()).unwrap();
            while !context.cancellation.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            cancelled_tx.send(()).unwrap();
            lock(&handler_release).recv().unwrap();
            String::new()
        });
        let (transport, directory) = test_transport(
            18766,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            handler,
        );
        let transport = Arc::new(transport);
        let info = transport.start().unwrap();
        let port = info.port;
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let _ = stream.write_all(
                request(
                    port,
                    "POST",
                    "/mcp",
                    "Content-Type: application/json\r\n",
                    "{}",
                )
                .as_bytes(),
            );
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response);
        });
        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let first_transport = Arc::clone(&transport);
        let (first_done_tx, first_done_rx) = mpsc::channel();
        let first_stop = thread::spawn(move || {
            first_transport.stop();
            first_done_tx.send(()).unwrap();
        });
        cancelled_rx.recv_timeout(Duration::from_secs(2)).unwrap();

        let second_transport = Arc::clone(&transport);
        let (second_entered_tx, second_entered_rx) = mpsc::channel();
        let (second_done_tx, second_done_rx) = mpsc::channel();
        let second_stop = thread::spawn(move || {
            second_entered_tx.send(()).unwrap();
            second_transport.stop();
            second_done_tx.send(()).unwrap();
        });
        second_entered_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert!(second_done_rx
            .recv_timeout(Duration::from_millis(100))
            .is_err());

        release_tx.send(()).unwrap();
        first_done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        second_done_rx.recv_timeout(Duration::from_secs(3)).unwrap();
        first_stop.join().unwrap();
        second_stop.join().unwrap();
        client.join().unwrap();
        assert!(!transport.is_running());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn stop_cancels_blocked_host_metadata_and_joins_its_worker() {
        let _environment = environment_lock();
        let provider_calls = Arc::new(AtomicUsize::new(0));
        let provider_call_count = Arc::clone(&provider_calls);
        let metadata_observed_cancel = Arc::new(AtomicBool::new(false));
        let observed_cancel = Arc::clone(&metadata_observed_cancel);
        let metadata_finished = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&metadata_finished);
        let (entered_tx, entered_rx) = mpsc::channel();
        let provider: HostMetadataProvider = Arc::new(move |context| {
            if provider_call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(HostMetadata::default());
            }
            entered_tx.send(()).unwrap();
            while !context.cancellation.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            observed_cancel.store(true, Ordering::SeqCst);
            finished.store(true, Ordering::SeqCst);
            Err("metadata request cancelled".to_string())
        });
        let (transport, directory) =
            test_transport_with_provider(18766, provider, request_handler(|_, _| String::new()));
        let info = transport.start().unwrap();
        let port = info.port;
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .write_all(request(port, "GET", "/health", "", "").as_bytes())
                .unwrap();
            let mut response = Vec::new();
            let _ = stream.read_to_end(&mut response);
        });

        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        transport.stop();
        client.join().unwrap();
        assert!(metadata_observed_cancel.load(Ordering::SeqCst));
        assert!(metadata_finished.load(Ordering::SeqCst));
        assert!(!transport.is_running());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[cfg(windows)]
    #[test]
    fn client_disconnect_cancels_blocked_host_metadata() {
        let _environment = environment_lock();
        let provider_calls = Arc::new(AtomicUsize::new(0));
        let provider_call_count = Arc::clone(&provider_calls);
        let metadata_observed_cancel = Arc::new(AtomicBool::new(false));
        let observed_cancel = Arc::clone(&metadata_observed_cancel);
        let (entered_tx, entered_rx) = mpsc::channel();
        let (cancelled_tx, cancelled_rx) = mpsc::channel();
        let provider: HostMetadataProvider = Arc::new(move |context| {
            if provider_call_count.fetch_add(1, Ordering::SeqCst) == 0 {
                return Ok(HostMetadata::default());
            }
            entered_tx.send(()).unwrap();
            while !context.cancellation.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            observed_cancel.store(true, Ordering::SeqCst);
            cancelled_tx.send(()).unwrap();
            Err("metadata request cancelled".to_string())
        });
        let (transport, directory) =
            test_transport_with_provider(18766, provider, request_handler(|_, _| String::new()));
        let info = transport.start().unwrap();
        let (close_tx, close_rx) = mpsc::channel();
        let port = info.port;
        let client = thread::spawn(move || {
            let mut stream = TcpStream::connect((Ipv4Addr::LOCALHOST, port)).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .write_all(request(port, "GET", "/health", "", "").as_bytes())
                .unwrap();
            close_rx.recv_timeout(Duration::from_secs(3)).unwrap();
            close_abortively(stream);
        });

        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        close_tx.send(()).unwrap();
        cancelled_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        client.join().unwrap();
        transport.stop();
        assert!(metadata_observed_cancel.load(Ordering::SeqCst));
        assert!(!transport.is_running());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn stop_cancels_blocked_startup_metadata_before_publication() {
        let _environment = environment_lock();
        let metadata_observed_cancel = Arc::new(AtomicBool::new(false));
        let observed_cancel = Arc::clone(&metadata_observed_cancel);
        let metadata_finished = Arc::new(AtomicBool::new(false));
        let finished = Arc::clone(&metadata_finished);
        let (entered_tx, entered_rx) = mpsc::channel();
        let provider: HostMetadataProvider = Arc::new(move |context| {
            entered_tx.send(()).unwrap();
            while !context.cancellation.is_cancelled() {
                thread::sleep(Duration::from_millis(5));
            }
            observed_cancel.store(true, Ordering::SeqCst);
            finished.store(true, Ordering::SeqCst);
            Err("startup metadata cancelled".to_string())
        });
        let (transport, directory) =
            test_transport_with_provider(18766, provider, request_handler(|_, _| String::new()));
        let transport = Arc::new(transport);
        let starter = Arc::clone(&transport);
        let start_thread = thread::spawn(move || starter.start());

        entered_rx.recv_timeout(Duration::from_secs(2)).unwrap();
        transport.stop();
        assert!(metadata_observed_cancel.load(Ordering::SeqCst));
        assert!(metadata_finished.load(Ordering::SeqCst));
        assert!(start_thread.join().unwrap().is_err());
        assert!(transport.server_info().is_none());
        assert!(!transport.is_running());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn handler_stop_preserves_its_response_until_owner_joins() {
        let _environment = environment_lock();
        let transport_ref = Arc::new(Mutex::new(Weak::<Transport>::new()));
        let handler_ref = Arc::clone(&transport_ref);
        let handler = request_handler(move |_, _| {
            if let Some(transport) = lock(&handler_ref).upgrade() {
                transport.request_stop();
            }
            "{\"ok\":true}".to_string()
        });
        let (transport, directory) = test_transport(
            18766,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            handler,
        );
        let transport = Arc::new(transport);
        *lock(&transport_ref) = Arc::downgrade(&transport);
        let info = transport.start().unwrap();
        let (_, _, body) = exchange(
            info.port,
            &request(
                info.port,
                "POST",
                "/mcp",
                "Content-Type: application/json\r\n",
                "{}",
            ),
        );
        assert_eq!(body, "{\"ok\":true}");
        assert!(!transport.is_running());
        let record = directory.join(format!("{}.json", info.instance_id));
        assert!(!record.exists());
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn handler_can_restart_while_its_stopped_generation_is_still_on_stack() {
        let _environment = environment_lock();
        let transport_ref = Arc::new(Mutex::new(Weak::<Transport>::new()));
        let handler_ref = Arc::clone(&transport_ref);
        let restarted = Arc::new(Mutex::new(None));
        let handler_restarted = Arc::clone(&restarted);
        let handler = request_handler(move |_, _| {
            let transport = lock(&handler_ref).upgrade().unwrap();
            transport.request_stop();
            let next = transport.start().unwrap();
            *lock(&handler_restarted) = Some(next);
            "{\"ok\":true}".to_string()
        });
        let (transport, directory) = test_transport(
            18766,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            handler,
        );
        let transport = Arc::new(transport);
        *lock(&transport_ref) = Arc::downgrade(&transport);
        let original = transport.start().unwrap();

        let (_, _, body) = exchange(
            original.port,
            &request(
                original.port,
                "POST",
                "/mcp",
                "Content-Type: application/json\r\n",
                "{}",
            ),
        );

        assert_eq!(body, "{\"ok\":true}");
        assert!(lock(&restarted).is_some());
        assert!(transport.is_running());
        assert!(transport.server_info().unwrap().port > 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while !lock(&transport.inner.retired).is_empty() && Instant::now() < deadline {
            let _ = transport.is_running();
            thread::yield_now();
        }
        assert!(lock(&transport.inner.retired).is_empty());
        transport.stop();
        assert!(!transport.is_running());
        assert!(transport.server_info().is_none());
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn explicit_port_restart_waits_for_the_old_accept_thread_to_release_its_listener() {
        let _environment = environment_lock();
        let probe = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = probe.local_addr().unwrap().port();
        drop(probe);
        let (transport, directory) = test_transport(
            port,
            Arc::new(Mutex::new("C:\\Projects\\Demo.xcproj".to_string())),
            request_handler(|_, _| "{}".to_string()),
        );
        std::env::set_var("XC_MCP_PORT", port.to_string());
        let gate = Arc::new(AcceptExitGate::default());
        *lock(&transport.inner.accept_exit_gate) = Some(Arc::clone(&gate));
        let transport = Arc::new(transport);
        assert_eq!(transport.start().unwrap().port, port);

        transport.request_stop();
        gate.wait_for(|state| state.accept_waiting);
        assert!(TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_err());

        let starter = Arc::clone(&transport);
        let (sender, receiver) = mpsc::channel();
        let restart = thread::spawn(move || sender.send(starter.start()).unwrap());
        gate.wait_for(|state| state.join_started);
        gate.release();

        let restarted = receiver
            .recv_timeout(Duration::from_secs(3))
            .expect("restart did not complete after the accept thread exited")
            .unwrap();
        restart.join().unwrap();
        assert_eq!(restarted.port, port);
        assert!(transport.is_running());
        transport.stop();
        let _ = std::fs::remove_dir_all(directory);
    }

    #[test]
    fn explicit_port_conflict_fails_and_unset_preference_falls_back() {
        let _environment = environment_lock();
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = reserve.local_addr().unwrap().port();
        std::env::set_var("XC_MCP_PORT", port.to_string());
        let provider: HostMetadataProvider = Arc::new(|_context| Ok(HostMetadata::default()));
        let explicit = Transport::new(
            TransportConfig::new(Arc::clone(&provider)).with_preferred_port(port),
            request_handler(|_, _| String::new()),
        );
        assert!(explicit.start().is_err());
        drop(reserve);

        let preferred = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let preferred_port = preferred.local_addr().unwrap().port();
        std::env::remove_var("XC_MCP_PORT");
        let fallback = Transport::new(
            TransportConfig::new(provider).with_preferred_port(preferred_port),
            request_handler(|_, _| String::new()),
        );
        std::env::set_var("XC_MCP_INSTANCE_DIR", std::env::temp_dir());
        let info = fallback.start().unwrap();
        assert_ne!(info.port, preferred_port);
        fallback.stop();
        drop(preferred);
    }
}
