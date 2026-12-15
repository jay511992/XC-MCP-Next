//! MCP and JSON-RPC boundary, separate from HTTP transport.

use serde_json::{json, Value};
use std::sync::Arc;
use xcmcp_core::{ToolContext, ToolRegistry};

pub const PROTOCOL_VERSION: &str = "2024-11-05";
pub const SERVER_NAME: &str = "xcide-mcp";
pub const SERVER_VERSION: &str = "1.4.0";

/// Checks whether a byte string is well-formed UTF-8.
pub fn valid_utf8(bytes: &[u8]) -> bool {
    std::str::from_utf8(bytes).is_ok()
}

/// Replaces malformed UTF-8 with U+FFFD, matching the native response boundary.
pub fn sanitize_utf8(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

pub struct Mcp<R: ?Sized> {
    registry: Arc<R>,
}

impl<R: ToolRegistry + ?Sized> Mcp<R> {
    pub fn new(registry: Arc<R>) -> Self {
        Self { registry }
    }

    /// Handles one HTTP request body. Empty output means every request was a notification.
    pub fn handle(&self, body: &str, context: &ToolContext<'_>) -> String {
        let request: Value = match serde_json::from_str(body) {
            Ok(value) => value,
            Err(error) => {
                return error_envelope(Value::Null, -32700, &format!("Parse error: {error}"))
            }
        };
        match request {
            Value::Array(requests) => {
                if requests.is_empty() {
                    return error_envelope(Value::Null, -32600, "Invalid Request: empty batch");
                }
                let responses: Vec<Value> = requests
                    .iter()
                    .filter_map(|request| self.handle_one(request, context))
                    .collect();
                if responses.is_empty() {
                    String::new()
                } else {
                    encode(&Value::Array(responses))
                }
            }
            request => self
                .handle_one(&request, context)
                .map_or_else(String::new, |value| encode(&value)),
        }
    }

    fn handle_one(&self, request: &Value, context: &ToolContext<'_>) -> Option<Value> {
        let Some(object) = request.as_object() else {
            return Some(error_value(Value::Null, -32600, "Invalid Request"));
        };
        let id = object.get("id").cloned();
        let Some(method) = object.get("method").and_then(Value::as_str) else {
            return Some(error_value(
                id.unwrap_or(Value::Null),
                -32600,
                "Invalid Request: missing method",
            ));
        };
        let id = id.unwrap_or(Value::Null);
        let params = object
            .get("params")
            .and_then(Value::as_object)
            .cloned()
            .unwrap_or_default();

        let result = match method {
            "initialize" => Some(initialize_result()),
            "notifications/initialized"
            | "notifications/cancelled"
            | "notifications/roots/list_changed" => None,
            "ping" => Some(json!({})),
            "tools/list" => match self.registry.list_json() {
                Ok(tools) => match serde_json::from_str::<Value>(&tools) {
                    Ok(tools) => Some(json!({"tools": tools})),
                    Err(_) => return Some(error_value(id, -32603, "Internal error")),
                },
                Err(_) => return Some(error_value(id, -32603, "Internal error")),
            },
            "tools/call" => {
                let Some(name) = params.get("name").and_then(Value::as_str) else {
                    return Some(error_value(id, -32602, "Invalid params: missing tool name"));
                };
                let arguments = params
                    .get("arguments")
                    .filter(|value| value.is_object())
                    .cloned()
                    .unwrap_or_else(|| json!({}));
                let arguments = encode(&arguments);
                let result = match self.registry.call_json(name, &arguments, context) {
                    Ok(text) => {
                        let is_error = serde_json::from_str::<Value>(&text)
                            .ok()
                            .and_then(|value| value.get("ok").and_then(Value::as_bool))
                            == Some(false);
                        let mut result = json!({"content": [{"type": "text", "text": text}]});
                        if is_error {
                            result["isError"] = Value::Bool(true);
                        }
                        result
                    }
                    Err(error) => json!({
                        "content": [{
                            "type": "text",
                            "text": encode(&json!({
                                "ok": false,
                                "error": sanitize_utf8(error.message.as_bytes())
                            }))
                        }],
                        "isError": true
                    }),
                };
                Some(result)
            }
            "resources/list" => Some(json!({"resources": []})),
            "prompts/list" => Some(json!({"prompts": []})),
            _ if object.contains_key("id") => {
                return Some(error_value(
                    id,
                    -32601,
                    &format!("Method not found: {method}"),
                ));
            }
            _ => None,
        };
        result.map(|result| json!({"jsonrpc": "2.0", "id": id, "result": result}))
    }
}

fn initialize_result() -> Value {
    json!({
        "protocolVersion": PROTOCOL_VERSION,
        "capabilities": {"tools": {"listChanged": false}},
        "serverInfo": {"name": SERVER_NAME, "version": SERVER_VERSION},
        "instructions": concat!(
            "xc_* 操作当前 IDE；xcide_* 操作磁盘工程或私有后台 IDE。",
            "工作区工具默认使用 workspace_session=default；首次选择前沿用当前 IDE 工程，随后保留选择。",
            "多客户端请使用不同 workspace_session，每次调用携带同一名称，或显式传 workspace_project。",
            "具名会话需先选择工程；关闭 IDE 后会话重置。编译验收使用 xcide_build diagnostics=true。"
        )
    })
}

fn error_value(id: Value, code: i32, message: &str) -> Value {
    json!({"jsonrpc": "2.0", "id": id, "error": {"code": code, "message": message}})
}

fn error_envelope(id: Value, code: i32, message: &str) -> String {
    encode(&error_value(id, code, message))
}

fn encode(value: &Value) -> String {
    serde_json::to_string(value).expect("serializing a JSON value cannot fail")
}

/// Helper registry for applications that construct a dynamic registry map.
pub type SharedRegistry = Arc<dyn ToolRegistry>;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};
    use xcmcp_core::Cancellation;
    use xcmcp_core::{ErrorKind, RetrySafety, ToolError};

    struct Registry;

    impl ToolRegistry for Registry {
        fn list_json(&self) -> Result<String, ToolError> {
            Ok(r#"[{"name":"example","inputSchema":{"type":"object"}}]"#.into())
        }

        fn call_json(
            &self,
            name: &str,
            arguments: &str,
            _: &ToolContext<'_>,
        ) -> Result<String, ToolError> {
            if name == "bad" {
                Err(ToolError::new(
                    ErrorKind::OperationFailed,
                    "failed",
                    RetrySafety::NotRetryable,
                ))
            } else if name == "business_error" {
                Ok(r#"{"ok":false,"error":"business failure","detail":{"code":17}}"#.into())
            } else {
                Ok(format!("{{\"name\":\"{name}\",\"arguments\":{arguments}}}"))
            }
        }
    }

    fn mcp() -> (Mcp<Registry>, Cancellation) {
        (Mcp::new(Arc::new(Registry)), Cancellation::default())
    }

    fn handle<R: ToolRegistry>(mcp: &Mcp<R>, cancellation: &Cancellation, body: &str) -> Value {
        let context = ToolContext {
            cancellation,
            deadline: Some(Instant::now() + Duration::from_secs(1)),
        };
        serde_json::from_str(&mcp.handle(body, &context)).unwrap()
    }

    struct BrokenListRegistry {
        invalid_json: bool,
    }

    impl ToolRegistry for BrokenListRegistry {
        fn list_json(&self) -> Result<String, ToolError> {
            if self.invalid_json {
                Ok("not JSON".into())
            } else {
                Err(ToolError::new(
                    ErrorKind::OperationFailed,
                    "list failed",
                    RetrySafety::NotRetryable,
                ))
            }
        }

        fn call_json(&self, _: &str, _: &str, _: &ToolContext<'_>) -> Result<String, ToolError> {
            unreachable!("tools/list tests do not call tools")
        }
    }

    #[test]
    fn utf8_is_validated_and_replaced() {
        assert!(valid_utf8("工具".as_bytes()));
        assert!(!valid_utf8(&[0xF0, 0x28, 0x8C, 0x28]));
        assert_eq!(sanitize_utf8(&[b'a', 0xff, b'b']), "a�b");
    }

    #[test]
    fn initialize_and_empty_methods_match_contract() {
        let (mcp, cancellation) = mcp();
        let init = handle(
            &mcp,
            &cancellation,
            r#"{"jsonrpc":"2.0","id":"init","method":"initialize"}"#,
        );
        assert_eq!(init["id"], "init");
        let instructions = init["result"]["instructions"].as_str().unwrap();
        assert!(instructions.contains("workspace_session=default"));
        assert!(instructions.contains("workspace_project"));
        assert!(instructions.contains("xcide_build diagnostics=true"));
        assert_eq!(init["result"]["protocolVersion"], PROTOCOL_VERSION);
        assert_eq!(
            init["result"]["capabilities"]["tools"]["listChanged"],
            false
        );
        assert_eq!(
            handle(
                &mcp,
                &cancellation,
                r#"{"jsonrpc":"2.0","id":7,"method":"ping"}"#
            )["result"],
            json!({})
        );
        assert_eq!(
            handle(
                &mcp,
                &cancellation,
                r#"{"jsonrpc":"2.0","id":null,"method":"resources/list"}"#
            )["result"]["resources"],
            json!([])
        );
        assert_eq!(
            handle(
                &mcp,
                &cancellation,
                r#"{"jsonrpc":"2.0","id":null,"method":"prompts/list"}"#
            )["result"]["prompts"],
            json!([])
        );
    }

    #[test]
    fn tool_listing_calls_and_errors_keep_envelopes() {
        let (mcp, cancellation) = mcp();
        assert_eq!(
            handle(&mcp, &cancellation, r#"{"id":1,"method":"tools/list"}"#)["result"]["tools"][0]
                ["name"],
            "example"
        );
        let call = handle(
            &mcp,
            &cancellation,
            r#"{"id":2,"method":"tools/call","params":{"name":"example","arguments":{"x":1}}}"#,
        );
        assert_eq!(call["result"]["content"][0]["type"], "text");
        assert_eq!(
            serde_json::from_str::<Value>(call["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()["arguments"]["x"],
            1
        );
        assert_eq!(
            handle(&mcp, &cancellation, r#"{"id":3,"method":"tools/call"}"#)["error"]["code"],
            -32602
        );
        assert_eq!(
            handle(
                &mcp,
                &cancellation,
                r#"{"id":4,"method":"tools/call","params":{"name":"bad"}}"#
            )["result"]["isError"],
            true
        );
    }

    #[test]
    fn invalid_tool_lists_return_top_level_json_rpc_errors() {
        let cancellation = Cancellation::default();
        for invalid_json in [false, true] {
            let mcp = Mcp::new(Arc::new(BrokenListRegistry { invalid_json }));
            let response = handle(
                &mcp,
                &cancellation,
                r#"{"id":"list","method":"tools/list"}"#,
            );
            assert_eq!(response["jsonrpc"], "2.0");
            assert_eq!(response["id"], "list");
            assert_eq!(response["error"]["code"], -32603);
            assert!(response.get("result").is_none());
        }
    }

    #[test]
    fn tool_business_errors_preserve_json_and_mark_mcp_error() {
        let (mcp, cancellation) = mcp();
        let call = handle(
            &mcp,
            &cancellation,
            r#"{"id":5,"method":"tools/call","params":{"name":"business_error"}}"#,
        );
        assert_eq!(call["result"]["isError"], true);
        assert_eq!(
            call["result"]["content"][0]["text"],
            r#"{"ok":false,"error":"business failure","detail":{"code":17}}"#
        );
        assert_eq!(
            serde_json::from_str::<Value>(call["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap()["detail"]["code"],
            17
        );
    }

    #[test]
    fn registry_errors_use_the_established_tool_json_envelope() {
        let (mcp, cancellation) = mcp();
        let call = handle(
            &mcp,
            &cancellation,
            r#"{"id":6,"method":"tools/call","params":{"name":"bad"}}"#,
        );
        assert_eq!(call["result"]["isError"], true);
        assert_eq!(
            serde_json::from_str::<Value>(call["result"]["content"][0]["text"].as_str().unwrap())
                .unwrap(),
            json!({"ok": false, "error": "failed"})
        );
    }

    #[test]
    fn batches_omit_notifications_and_preserve_ids_and_error_codes() {
        let (mcp, cancellation) = mcp();
        let result = handle(
            &mcp,
            &cancellation,
            r#"[{"id":"s","method":"ping"},{"method":"notifications/initialized"},{"id":9,"method":"absent"}]"#,
        );
        assert_eq!(result[0]["id"], "s");
        assert_eq!(result[1]["id"], 9);
        assert_eq!(result[1]["error"]["code"], -32601);
        assert_eq!(
            mcp.handle(
                r#"[{"method":"notifications/initialized"}]"#,
                &ToolContext {
                    cancellation: &cancellation,
                    deadline: Some(Instant::now() + Duration::from_secs(1))
                }
            ),
            ""
        );
        assert_eq!(handle(&mcp, &cancellation, "[]")["error"]["code"], -32600);
    }

    #[test]
    fn parse_and_invalid_request_errors_match_codes() {
        let (mcp, cancellation) = mcp();
        assert_eq!(handle(&mcp, &cancellation, "{")["error"]["code"], -32700);
        assert_eq!(
            handle(&mcp, &cancellation, "false")["error"]["code"],
            -32600
        );
        assert_eq!(
            handle(&mcp, &cancellation, r#"{"id":1}"#)["error"]["code"],
            -32600
        );
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: Some(Instant::now() + Duration::from_secs(1)),
        };
        assert_eq!(mcp.handle(r#"{"method":"absent"}"#, &context), "");
    }
}
