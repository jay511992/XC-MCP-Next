use serde_json::Value;
use std::fmt::Arguments;
use std::io::{self, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Instant;

pub(crate) type ExchangeLogger = Arc<dyn Fn(&str, &str) + Send + Sync>;

/// Bound the optional second JSON parse independently of the MCP handler.
const MAX_INSPECT_BYTES: usize = 64 * 1024;
const MAX_DETAIL_BYTES: usize = 360;

pub(crate) struct Exchange {
    logger: ExchangeLogger,
    id: u64,
    started: Instant,
    time: String,
}

impl Exchange {
    pub(crate) fn new(id: u64, logger: ExchangeLogger) -> Self {
        Self {
            id,
            logger,
            started: Instant::now(),
            time: timestamp(),
        }
    }

    /// `method` and `path` are the HTTP layer's allowlisted labels. Never
    /// format the request target, headers, arguments, or response text.
    pub(crate) fn respond(
        self,
        method: &str,
        path: &str,
        body: &[u8],
        status: u16,
        response: &str,
    ) {
        let _ = catch_unwind(AssertUnwindSafe(|| {
            let elapsed = self.started.elapsed().as_millis();
            let prefix = format!("[{}] #{}", self.time, self.id);
            let mut request_line = format!("{prefix} <- {method} {path}  body={}B", body.len());
            let mut response_line = format!(
                "{prefix} -> HTTP {status}  body={}B  {elapsed}ms",
                response.len()
            );
            if method == "POST" && path == "/mcp" && matches!(status, 200 | 202) {
                if let Some(request) = inspect(body) {
                    let detail = rpc_detail(&request);
                    if !detail.is_empty() {
                        request_line.push_str("  ");
                        request_line.push_str(&detail);
                    }
                }
                if let Some(outcome) = inspect(response.as_bytes()).as_ref().and_then(rpc_outcome) {
                    response_line.push_str("  ");
                    response_line.push_str(&outcome);
                }
            }
            (self.logger)(&request_line, &response_line);
        }));
    }
}

fn inspect(bytes: &[u8]) -> Option<Value> {
    if bytes.is_empty() || bytes.len() > MAX_INSPECT_BYTES {
        return None;
    }
    serde_json::from_slice(bytes).ok()
}

fn entries(value: &Value) -> &[Value] {
    match value {
        Value::Array(items) => items,
        _ => std::slice::from_ref(value),
    }
}

// These fields are identifiers, not free-form text. Refuse embedded URLs,
// paths, JSON and line breaks even when supplied in a scalar metadata slot.
fn identifier(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_alphanumeric() || matches!(c, '_' | '-' | '.'))
}

fn rpc_detail(request: &Value) -> String {
    let mut detail = String::new();
    for item in entries(request).iter().take(8) {
        let Some(method) = item.get("method").and_then(Value::as_str) else {
            continue;
        };
        let method = if method.split('/').all(identifier) {
            method
        } else {
            "other"
        };
        let id = match item.get("id") {
            None => "notification".to_owned(),
            Some(Value::Array(_) | Value::Object(_)) => "invalid-id".to_owned(),
            Some(Value::String(id)) if !identifier(id) => "string-id".to_owned(),
            Some(value) => value.to_string(),
        };
        let mut call = format!("{method} id={id}");
        if method == "tools/call" {
            if let Some(name) = item.pointer("/params/name").and_then(Value::as_str) {
                if !name.is_empty() {
                    call.push_str(" tool=");
                    call.push_str(if identifier(name) { name } else { "other" });
                }
            }
        }
        if !detail.is_empty() {
            detail.push_str(" | ");
        }
        let remaining = MAX_DETAIL_BYTES.saturating_sub(detail.len());
        let limit = remaining.min(180);
        if call.len() > limit {
            let mut end = limit.saturating_sub(3);
            while !call.is_char_boundary(end) {
                end -= 1;
            }
            detail.push_str(&call[..end]);
            detail.push_str(&"..."[..limit.min(3)]);
        } else {
            detail.push_str(&call);
        }
        if detail.len() + 3 >= MAX_DETAIL_BYTES {
            break;
        }
    }
    detail
}

fn rpc_outcome(response: &Value) -> Option<String> {
    entries(response).iter().rev().find_map(|item| {
        if let Some(code) = item.pointer("/error/code").and_then(Value::as_i64) {
            return Some(format!("JSON-RPC error {code}"));
        }
        let result = item.get("result")?;
        result.get("content")?;
        Some(
            if result.get("isError").and_then(Value::as_bool) == Some(true) {
                "tool error"
            } else {
                "tool result"
            }
            .to_owned(),
        )
    })
}

#[cfg(windows)]
fn timestamp() -> String {
    use windows_sys::Win32::Foundation::SYSTEMTIME;
    #[link(name = "kernel32")]
    extern "system" {
        fn GetLocalTime(time: *mut SYSTEMTIME);
    }
    let mut time = SYSTEMTIME::default();
    // SAFETY: GetLocalTime writes one caller-owned SYSTEMTIME synchronously.
    unsafe { GetLocalTime(&mut time) };
    format!(
        "{:02}:{:02}:{:02}.{:03}",
        time.wHour, time.wMinute, time.wSecond, time.wMilliseconds
    )
}

#[cfg(not(windows))]
fn timestamp() -> String {
    use std::time::{SystemTime, UNIX_EPOCH};
    let elapsed = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default();
    let secs = elapsed.as_secs();
    format!(
        "{:02}:{:02}:{:02}.{:03}Z",
        secs / 3600 % 24,
        secs / 60 % 60,
        secs % 60,
        elapsed.subsec_millis()
    )
}

pub(crate) fn log(message: Arguments<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let stderr = io::stderr();
        let mut output = stderr.lock();
        write_best_effort(&mut output, message);
    }));
}

fn write_best_effort(output: &mut impl Write, message: Arguments<'_>) {
    let _ = catch_unwind(AssertUnwindSafe(|| {
        let _ = output.write_fmt(message);
        let _ = output.write_all(b"\n");
    }));
}

#[cfg(test)]
mod tests {
    use super::{
        inspect, rpc_detail, rpc_outcome, write_best_effort, MAX_DETAIL_BYTES, MAX_INSPECT_BYTES,
    };
    use serde_json::{json, Value};
    use std::io::{self, Write};

    struct FailingWriter;

    impl Write for FailingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }

        fn flush(&mut self) -> io::Result<()> {
            Err(io::Error::new(io::ErrorKind::BrokenPipe, "closed"))
        }
    }

    struct PanickingWriter;

    impl Write for PanickingWriter {
        fn write(&mut self, _buffer: &[u8]) -> io::Result<usize> {
            panic!("writer panicked")
        }

        fn flush(&mut self) -> io::Result<()> {
            panic!("writer panicked")
        }
    }

    #[test]
    fn rpc_summary_limits_batch_detail_and_ignores_free_form_fields() {
        let calls: Vec<_> = (0..9).map(|id| json!({"method":"ping","id":id})).collect();
        let detail = rpc_detail(&Value::Array(calls));
        assert_eq!(detail.matches("ping").count(), 8);
        assert!(!detail.contains("id=8"));
        let long = json!({"method":"tools/call","id":"id-1","params":{"name":"中文".repeat(60)}});
        let detail = rpc_detail(&json!([long, long, long]));
        assert!(detail.len() <= MAX_DETAIL_BYTES);
        assert!(detail.contains("tool=中文"));
        assert!(detail.ends_with("..."));
        let unsafe_fields = json!({"method":"tools/call", "id":"https://example.invalid/private", "params":{"name":"xc_status\r\nprivate"}});
        assert_eq!(
            rpc_detail(&unsafe_fields),
            "tools/call id=string-id tool=other"
        );
        let oversized =
            json!({"id":1,"method":"ping","params":"x".repeat(MAX_INSPECT_BYTES)}).to_string();
        assert!(inspect(oversized.as_bytes()).is_none());
        let response =
            json!([{"result":{"content":[]}}, {"error":{"code":-32700,"message":"private"}}]);
        assert_eq!(
            rpc_outcome(&response).as_deref(),
            Some("JSON-RPC error -32700")
        );
    }

    #[test]
    fn best_effort_logging_contains_writer_errors_and_panics() {
        write_best_effort(&mut FailingWriter, format_args!("test log"));
        write_best_effort(&mut PanickingWriter, format_args!("test log"));
    }
}
