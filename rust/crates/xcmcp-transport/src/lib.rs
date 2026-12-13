//! Loopback-only HTTP and instance transport for the Rust MCP server.
//!
//! The caller owns one `Transport` for the IDE process and supplies an MCP
//! handler plus a host metadata closure. The transport does not own JSON-RPC,
//! IDE APIs, or a process-global handler fallback.

mod instance;
mod logging;
mod server;

use std::fmt;
use std::sync::Arc;
use xcmcp_core::ToolContext;

use server::TransportInner;
pub use server::{McpLogStats, ServerInfo};

/// MCP request callback supplied by plugin composition; the transport owns the
/// per-request cancellation token. The transport does not add a deadline;
/// `ToolContext::deadline` is `None` unless an operation owner supplies one.
pub type RequestHandler = Arc<dyn for<'a> Fn(&str, &ToolContext<'a>) -> String + Send + Sync>;

/// Live fields supplied by the host adapter. The closure must read project
/// state through the adapter's approved thread/UI-dispatch path.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct HostMetadata {
    pub hwnd: u64,
    pub project_file: String,
    pub project_dir: String,
    pub project_name: String,
}

/// A closure rather than a new public host trait keeps the transport interface
/// small and lets composition provide the already-owned host adapter. It is
/// called with a cancellable startup or request context; composition remains
/// responsible for the host adapter's approved UI-thread dispatch path.
pub type HostMetadataProvider =
    Arc<dyn for<'a> Fn(&ToolContext<'a>) -> Result<HostMetadata, String> + Send + Sync>;

/// Bind configuration. An unset `XC_MCP_PORT` uses `preferred_port`, then an
/// OS-assigned port if that preferred port is occupied. Explicit nonzero ports
/// never fall back; `XC_MCP_PORT=0` requests an OS-assigned port directly.
#[derive(Clone)]
pub struct TransportConfig {
    pub preferred_port: u16,
    pub host_metadata: HostMetadataProvider,
}

impl TransportConfig {
    pub fn new(host_metadata: HostMetadataProvider) -> Self {
        Self {
            preferred_port: 18766,
            host_metadata,
        }
    }

    pub fn with_preferred_port(mut self, port: u16) -> Self {
        self.preferred_port = port;
        self
    }
}

/// A startup, bind, metadata, or lifecycle error safe to report to the caller.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct TransportError(String);

impl TransportError {
    pub(crate) fn new(message: impl Into<String>) -> Self {
        Self(message.into())
    }
}

impl fmt::Display for TransportError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for TransportError {}

/// Owns one listener generation. `request_stop` is nonblocking and suitable for
/// a handler to request shutdown; call `stop` from the lifecycle owner to join
/// the accept and connection workers before unloading the plugin.
pub struct Transport {
    inner: TransportInner,
}

impl Transport {
    pub fn new(config: TransportConfig, handler: RequestHandler) -> Self {
        Self {
            inner: TransportInner::new(config, handler),
        }
    }

    /// Send two metadata-only lines to a nonblocking sink on the connection
    /// worker before each HTTP response is handed to the writer. The sink
    /// may run concurrently and persists across listener restarts.
    pub fn with_exchange_logger(self, logger: impl Fn(&str, &str) + Send + Sync + 'static) -> Self {
        self.inner.set_exchange_logger(Arc::new(logger));
        self
    }

    /// Starts once or returns the current instance for a repeated start.
    pub fn start(&self) -> Result<ServerInfo, TransportError> {
        let result = self.inner.start();
        if let Err(error) = &result {
            crate::logging::log(format_args!("xcmcp-transport: start failed: {error}"));
        }
        result
    }

    /// Stops accepting immediately and cancels an in-progress startup metadata
    /// read. Active responses may finish; the owner must still call `stop` to
    /// cancel and join every worker.
    pub fn request_stop(&self) {
        self.inner.request_stop();
    }

    /// Stops and joins every worker. This must not be called from a request
    /// handler or metadata provider; use `request_stop` and let the owner join.
    pub fn stop(&self) {
        self.inner.stop();
    }

    pub fn is_running(&self) -> bool {
        self.inner.is_running()
    }

    pub fn server_info(&self) -> Option<ServerInfo> {
        self.inner.server_info()
    }

    pub fn transcript_stats(&self) -> McpLogStats {
        self.inner.transcript_stats()
    }

    /// Preferred port reported before the first listener generation starts.
    pub fn preferred_port(&self) -> u16 {
        self.inner.preferred_port()
    }
}

impl Drop for Transport {
    fn drop(&mut self) {
        self.inner.stop();
    }
}

/// Construct a callback compatible with [`RequestHandler`] from a protocol
/// handler that consumes the standard cancellation/deadline context.
pub fn request_handler<F>(handler: F) -> RequestHandler
where
    F: for<'a> Fn(&str, &ToolContext<'a>) -> String + Send + Sync + 'static,
{
    Arc::new(handler)
}
