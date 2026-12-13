# xcmcp-transport

`xcmcp-transport` owns the loopback HTTP listener and process-instance record. It
accepts an MCP request callback and a live host-metadata callback; it does not
depend on MCP JSON-RPC, XCGUI, or the IDE ABI.

```rust
let config = TransportConfig::new(host_metadata_provider);
let handler = request_handler(move |body, context| mcp.handle(body, context));
let transport = Transport::new(config, handler);
let server = transport.start()?;

// Plugin unload: cancel requests, stop accepting, then join every worker.
transport.stop();
```

Call `request_stop` from a request callback when the service should stop after
the current response. It stops accepting and unpublishes the instance but lets
active responses finish. The lifecycle owner still calls `stop` to cancel and
join workers before releasing the host adapter; do not call `stop` from a
request handler or metadata provider. Repeated `start` on a running object
returns the existing port and instance ID. Restart joins the previous accept
thread before binding again, including for an explicit port. Completed retired
workers are reaped during status/start calls, and final `stop` joins any
remaining generations. A process-wide guard rejects a second listener,
including one configured with port 0.

## Connect an output pane

Pass a nonblocking sink when constructing the transport. Connection workers
can call the sink concurrently across listener restarts.

```rust
let transport = Transport::new(config, handler)
    .with_exchange_logger(move |request, response| pane.record_exchange(request, response));
```

Each exchange yields two lines with the same local timestamp and sequence
number. `transcript_stats().exchanges` counts responses handed to the HTTP
writer, including framing errors. The pane owner reports actual UI counters.
A sink panic leaves the response and counter intact.

The lines show HTTP labels, lengths, status and elapsed time. For accepted
MCP calls, the logger inspects up to 64 KiB per JSON document. Larger
documents retain HTTP metadata only. It summarizes at most eight batch
entries, 180 UTF-8 bytes per call and 360 bytes total. Treat RPC method,
scalar ID and tool name as public identifiers. The sink never receives raw
URLs, headers, arguments, nested IDs or response text. Only numeric error
codes and fixed tool outcome labels come from the response.

## HTTP and identity behavior

- Binds `127.0.0.1`; an unset `XC_MCP_PORT` prefers `18766` and falls back to an
  OS-assigned port only when that port is occupied or denied. `XC_MCP_PORT=0`
  requests a free port. An explicit nonzero port fails on conflict.
- On Windows, initializes Winsock 2.2 and sets `SO_EXCLUSIVEADDRUSE` before
  binding; accepted sockets are then owned by Rust's standard TCP types. The
  Winsock reference stays live until listener and connection workers are joined.
- Serves `POST /mcp` and `GET /health`. The HTTP layer forwards the UTF-8 body
  unchanged to the supplied callback and maps an empty notification response
  to HTTP 202. Unsupported methods return 405, unknown paths 404, and non-JSON
  MCP content types 415.
- Rejects any `Origin`, mismatched `Host`, stale `X-XC-Instance`, and an
  `X-XC-Project` value that does not match the current absolute Windows project
  path. Token headers are ignored: `.token`, `tokenFile`, `XC_MCP_TOKEN`,
  `X-XC-Token`, and `Authorization` remain compatibility metadata, not auth.
- Limits headers to 64 KiB and `Content-Length` bodies to 4 MiB. For an
  unframed POST, only bytes already buffered when header parsing completes are
  consumed; one response is sent and the connection closes. Socket reads and
  writes time out after 15 seconds; handlers receive a cancellation context
  without a transport-wide deadline.
- The metadata provider receives a `ToolContext`: startup uses a lifecycle
  cancellation token, and each request uses the same token as its health,
  project-guard, MCP, and post-call metadata work. Unload and client disconnect
  cancel that context; the adapter remains responsible for routing host access
  through its approved UI-thread path.
- Publishes a complete schema-version-1 record only after bind succeeds, then
  removes the `.json` and `.token` records when stopping. `GET /health` obtains
  project fields through the provider on each request. Windows instance IDs use
  `GetProcessTimes` creation FILETIME plus the process ID; CNG provides random
  compatibility-token bytes.

## Checks and real IDE dependencies

Run the transport's offline suite from `rust/`:

```powershell
cargo test --offline -p xcmcp-transport
```

The tests use real `127.0.0.1` TCP sockets for HTTP, health, guards, keep-alive,
port conflicts, cancellation, and metadata publication; the host metadata and
MCP callback are supplied in-process so no IDE is needed.

The current plugin composition owns the listener and MCP callback, starts after
the host-ready delay, reads metadata through the host's UI-thread adapter, and
joins transport workers during shutdown. Product use still requires:

1. `xcmcp-plugin` needs a successful owner-thread shutdown before host
   references are released. The inspected IDE build ignores a failed exit
   result and immediately calls `FreeLibrary`; the plugin takes a module
   reference only on this failure path so its remaining workers stay resident.
2. `xcmcp-host-win` supplies `hwnd` and current project metadata through its
   safe UI-thread adapter; calling `funSet` directly from transport worker
   threads is not supported.
3. Acceptance requires the actual x64 Windows IDE process and its supported
   host adapter. This crate test cannot establish IDE startup timing, runtime
   exit-thread affinity, or unload behavior.

The native C++ transport and bridge tests remain the behavior baseline until
the Rust plugin is composed and exercised inside that real IDE.
