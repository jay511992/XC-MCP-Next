use crate::instance::{matches_project, Identity};
use crate::{HostMetadata, RequestHandler, TransportConfig, TransportError};
use serde_json::Value;
use std::collections::HashMap;
use std::io::{self, Read, Write};
#[cfg(not(windows))]
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::net::{Shutdown, TcpListener, TcpStream};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{mpsc, Arc, Mutex, MutexGuard, OnceLock, Weak};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use xcmcp_core::{Cancellation, ToolContext};

const HEADER_LIMIT: usize = 64 * 1024;
const CONTENT_LENGTH_LIMIT: usize = 4 * 1024 * 1024;
const UNFRAMED_BODY_LIMIT: usize = 8 * 1024 * 1024;
const READ_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(15);
const IO_POLL: Duration = Duration::from_millis(200);
const REQUEST_TIMEOUT: Duration = Duration::from_secs(120);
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

struct Running {
    runtime: Arc<Runtime>,
    accept_thread: Option<JoinHandle<()>>,
    info: ServerInfo,
}

pub(crate) struct TransportInner {
    config: TransportConfig,
    handler: RequestHandler,
    dispatch: Arc<Mutex<()>>,
    running: Mutex<Option<Running>>,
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

enum HandlerOutcome {
    Response(String),
    Timeout,
    Disconnected,
    Stopped,
    Panicked,
}

impl TransportInner {
    pub(crate) fn new(config: TransportConfig, handler: RequestHandler) -> Self {
        let dispatch = PROCESS_DISPATCH
            .get_or_init(|| Arc::new(Mutex::new(())))
            .clone();
        Self {
            config,
            handler,
            dispatch,
            running: Mutex::new(None),
        }
    }

    pub(crate) fn start(&self) -> Result<ServerInfo, TransportError> {
        let mut state = lock(&self.running);
        if let Some(running) = state.as_ref() {
            if !running.runtime.stopped.load(Ordering::Acquire) {
                return Ok(running.info.clone());
            }
            return Err(TransportError::new(
                "the stopped MCP server still has workers; call stop to join them before restarting",
            ));
        }

        let process_guard = PROCESS_LISTENER.get_or_init(|| Mutex::new(Weak::new()));
        let mut active_listener = lock(process_guard);
        if active_listener.upgrade().is_some() {
            return Err(TransportError::new(
                "an MCP HTTP server is already active in this IDE process",
            ));
        }

        let bound = bind_listener(self.config.preferred_port)?;
        let port = bound.port;
        let listener = bound.listener;
        let host = (self.config.host_metadata)().map_err(|error| {
            TransportError::new(format!(
                "cannot read host metadata for MCP instance: {error}"
            ))
        })?;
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
        *state = Some(Running {
            runtime,
            accept_thread: Some(accept_thread),
            info: info.clone(),
        });
        eprintln!(
            "xcmcp-transport: listening on {} (instance {})",
            info.url, info.instance_id
        );
        Ok(info)
    }

    pub(crate) fn request_stop(&self) {
        if let Some(running) = lock(&self.running).as_ref() {
            running.runtime.stop_accepting();
        }
    }

    pub(crate) fn stop(&self) {
        let Some(mut running) = lock(&self.running).take() else {
            return;
        };
        running.runtime.cancel_and_close();
        if let Some(thread) = running.accept_thread.take() {
            let _ = thread.join();
        }
        let workers = std::mem::take(&mut *lock(&running.runtime.workers));
        for worker in workers {
            let _ = worker.join();
        }
        eprintln!(
            "xcmcp-transport: stopped instance {}",
            running.info.instance_id
        );
    }

    pub(crate) fn is_running(&self) -> bool {
        lock(&self.running)
            .as_ref()
            .is_some_and(|running| !running.runtime.stopped.load(Ordering::Acquire))
    }

    pub(crate) fn server_info(&self) -> Option<ServerInfo> {
        lock(&self.running)
            .as_ref()
            .map(|running| running.info.clone())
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
                eprintln!("xcmcp-transport: accept failed: {error}");
                runtime.cancel_and_close();
                break;
            }
        }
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
                eprintln!("xcmcp-transport: connection worker panicked");
                let _ = stream.shutdown(Shutdown::Both);
            }
            worker_runtime.remove_connection(connection_id);
        }) {
        Ok(worker) => workers.push(worker),
        Err(error) => {
            if let Some(connection) = lock(&runtime.connections).remove(&connection_id) {
                let _ = connection.socket.shutdown(Shutdown::Both);
            }
            eprintln!("xcmcp-transport: cannot start connection worker: {error}");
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
        let keep_alive = request.keep_alive && !request.body_until_eof && !force_close;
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
        eprintln!(
            "xcmcp-transport: request {} {} body={}B",
            logged_method,
            logged_path,
            request.body.len()
        );
        let response = handle_request(stream, &request, path, runtime, connection_id);
        eprintln!(
            "xcmcp-transport: response status={} body={}B",
            response.status,
            response.body.len()
        );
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
    let mut body_until_eof = false;
    let mut unframed_eof = false;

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
                body_until_eof = parsed.content_length.is_none() && parsed.method == "POST";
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
            } else if unframed_eof {
                let length = buffer.len().saturating_sub(end);
                return Ok(Some(build_request(buffer, end, length, parsed, true)));
            } else if !body_until_eof {
                return Ok(Some(build_request(buffer, end, 0, parsed, false)));
            } else if buffer.len().saturating_sub(end) > UNFRAMED_BODY_LIMIT {
                return Err(Response::new(413, "payload too large (max 8MB)"));
            } else {
                head = Some(parsed);
            }
        }

        let mut chunk = [0u8; 8192];
        match stream.read(&mut chunk) {
            Ok(0) => {
                if body_until_eof && header_end.is_some() {
                    unframed_eof = true;
                    continue;
                }
                if buffer.is_empty() && header_end.is_none() {
                    return Ok(None);
                }
                return Err(Response::new(400, "incomplete HTTP request"));
            }
            Ok(read) => {
                buffer.extend_from_slice(&chunk[..read]);
                if body_until_eof
                    && header_end
                        .is_some_and(|end| buffer.len().saturating_sub(end) > UNFRAMED_BODY_LIMIT)
                {
                    return Err(Response::new(413, "payload too large (max 8MB)"));
                }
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

    let deadline = Instant::now() + REQUEST_TIMEOUT;
    let Some(_dispatch) = wait_for_dispatch(&runtime.dispatch, stream, runtime, deadline) else {
        if runtime.stopped.load(Ordering::Acquire) {
            return Response::new(503, "this IDE MCP instance has stopped");
        }
        if peer_closed(stream) {
            return Response::new(503, "client disconnected");
        }
        return Response::new(504, "request timed out");
    };
    if runtime.stopped.load(Ordering::Acquire) {
        return Response::new(503, "this IDE MCP instance has stopped");
    }

    let host = match host_metadata(runtime) {
        Ok(host) => host,
        Err(error) => {
            eprintln!("xcmcp-transport: host metadata failed: {error}");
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
        if project_header.is_some() && !project_still_matches(runtime, project_header.unwrap()) {
            return Response::new(
                409,
                "project changed while reading health; snapshot discarded",
            );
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

    let cancellation = Arc::new(Cancellation::default());
    runtime.set_cancellation(connection_id, Arc::clone(&cancellation));
    let outcome = invoke_handler(
        stream,
        runtime,
        Arc::clone(&cancellation),
        body.to_string(),
        deadline,
    );
    let output = match outcome {
        HandlerOutcome::Response(output) => output,
        HandlerOutcome::Timeout => return Response::new(504, "request timed out"),
        HandlerOutcome::Disconnected => return Response::new(499, "client disconnected"),
        HandlerOutcome::Stopped => return Response::new(503, "this IDE MCP instance has stopped"),
        HandlerOutcome::Panicked => return Response::new(500, "internal error"),
    };

    if project_header.is_some() && !project_still_matches(runtime, project_header.unwrap()) {
        return Response::new(
            409,
            "project changed during the request; result discarded, inspect IDE before retrying",
        );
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
    deadline: Instant,
) -> Option<MutexGuard<'a, ()>> {
    loop {
        if runtime.stopped.load(Ordering::Acquire) || peer_closed(stream) {
            return None;
        }
        match dispatch.try_lock() {
            Ok(guard) => return Some(guard),
            Err(std::sync::TryLockError::Poisoned(error)) => return Some(error.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => {}
        }
        if Instant::now() >= deadline {
            return None;
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn host_metadata(runtime: &Runtime) -> Result<HostMetadata, String> {
    catch_unwind(AssertUnwindSafe(|| (runtime.host_metadata)()))
        .map_err(|_| "host metadata provider panicked".to_string())?
}

fn project_still_matches(runtime: &Runtime, expected: &str) -> bool {
    host_metadata(runtime)
        .map(|current| matches_project(expected, &current.project_file))
        .unwrap_or(false)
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

fn invoke_handler(
    stream: &mut TcpStream,
    runtime: &Runtime,
    cancellation: Arc<Cancellation>,
    body: String,
    deadline: Instant,
) -> HandlerOutcome {
    let _ = stream.set_read_timeout(Some(IO_POLL));
    let outcome = thread::scope(|scope| {
        let (sender, receiver) = mpsc::sync_channel(1);
        let handler = Arc::clone(&runtime.handler);
        let worker_cancel = Arc::clone(&cancellation);
        let worker_body = body;
        let worker = scope.spawn(move || {
            let context = ToolContext {
                cancellation: &worker_cancel,
                deadline,
            };
            let result = catch_unwind(AssertUnwindSafe(|| handler(&worker_body, &context)));
            let _ = sender.send(result);
        });

        let mut timed_out = false;
        let mut disconnected = false;
        let mut stopped = false;
        let result = loop {
            match receiver.recv_timeout(Duration::from_millis(25)) {
                Ok(result) => break Some(result),
                Err(mpsc::RecvTimeoutError::Disconnected) => break None,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if runtime.cancelled.load(Ordering::Acquire) {
                stopped = true;
                cancellation.cancel();
            } else if Instant::now() >= deadline {
                timed_out = true;
                cancellation.cancel();
            } else if !disconnected && peer_closed(stream) {
                disconnected = true;
                cancellation.cancel();
            }
        };
        let joined = worker.join();
        match result {
            Some(Ok(_)) if joined.is_ok() && stopped => HandlerOutcome::Stopped,
            Some(Ok(_)) if joined.is_ok() && disconnected => HandlerOutcome::Disconnected,
            Some(Ok(_)) if joined.is_ok() && timed_out => HandlerOutcome::Timeout,
            Some(Ok(response)) if joined.is_ok() => HandlerOutcome::Response(response),
            Some(Err(_)) | None | Some(Ok(_)) => HandlerOutcome::Panicked,
        }
    });
    let _ = stream.set_read_timeout(Some(IO_POLL));
    outcome
}

fn peer_closed(stream: &TcpStream) -> bool {
    let mut byte = [0u8; 1];
    match stream.peek(&mut byte) {
        Ok(0) => true,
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
        504 => "Gateway Timeout",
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
        eprintln!("xcmcp-transport: response write failed: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{request_handler, HostMetadataProvider, Transport};
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{Ipv4Addr, TcpStream};
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicUsize, Ordering};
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
        static NEXT_DIRECTORY: AtomicUsize = AtomicUsize::new(1);
        let directory = std::env::temp_dir().join(format!(
            "xc-mcp-transport-test-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&directory).unwrap();
        std::env::set_var("XC_MCP_INSTANCE_DIR", &directory);
        std::env::set_var("XC_MCP_PORT", "0");
        let provider_file = Arc::clone(&project_file);
        let provider: HostMetadataProvider = Arc::new(move || {
            Ok(HostMetadata {
                hwnd: 0x121,
                project_file: lock(&provider_file).clone(),
                project_dir: "C:\\Projects".to_string(),
                project_name: "Demo".to_string(),
            })
        });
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

    #[test]
    fn loopback_http_mcp_health_guards_and_lifecycle_work() {
        let _environment = environment_lock();
        let project = if cfg!(windows) {
            r"C:\Projects\Demo.xcproj"
        } else {
            "/Projects/Demo.xcproj"
        };
        let project_file = Arc::new(Mutex::new(project.to_string()));
        let handler = request_handler(|body, _context| {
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
            TransportConfig::new(Arc::new(|| Ok(HostMetadata::default()))),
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
            TransportConfig::new(Arc::new(|| Ok(HostMetadata::default()))).preferred_port,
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
    fn explicit_port_conflict_fails_and_unset_preference_falls_back() {
        let _environment = environment_lock();
        let reserve = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let port = reserve.local_addr().unwrap().port();
        std::env::set_var("XC_MCP_PORT", port.to_string());
        let provider: HostMetadataProvider = Arc::new(|| Ok(HostMetadata::default()));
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
