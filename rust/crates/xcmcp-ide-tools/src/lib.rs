//! Catalog and portable preflight behavior for the 30 live `xc_*` IDE tools.
//!
//! Host-backed operations remain unavailable until the audited `HostContext`
//! API is integrated. In particular, this crate never reports a host operation
//! as successful merely because its schema and arguments are valid.

use serde_json::{json, Map, Value};
use std::sync::OnceLock;
use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError, ToolRegistry};

const LIVE_TOOL_CATALOG: &str = include_str!("catalog.json");

/// MCP registry for the live IDE tool catalog.
#[derive(Clone, Copy, Debug, Default)]
pub struct LiveTools;

impl LiveTools {
    pub const fn new() -> Self {
        Self
    }
}

impl ToolRegistry for LiveTools {
    fn list_json(&self) -> Result<String, ToolError> {
        Ok(LIVE_TOOL_CATALOG.to_owned())
    }

    fn call_json(
        &self,
        name: &str,
        arguments_json: &str,
        context: &ToolContext<'_>,
    ) -> Result<String, ToolError> {
        context.check()?;

        if !is_live_tool(name) {
            return Err(ToolError::new(
                ErrorKind::InvalidInput,
                format!("未知实时 IDE 工具: {name}"),
                RetrySafety::NotRetryable,
            ));
        }

        let arguments: Value = serde_json::from_str(arguments_json).map_err(|_| {
            ToolError::new(
                ErrorKind::InvalidInput,
                "工具参数必须是 JSON 对象",
                RetrySafety::SafeToRetry,
            )
        })?;
        let Some(arguments) = arguments.as_object() else {
            return Err(ToolError::new(
                ErrorKind::InvalidInput,
                "工具参数必须是 JSON 对象",
                RetrySafety::SafeToRetry,
            ));
        };

        if let Some(error) = preflight_error(name, arguments) {
            return Ok(error.to_string());
        }

        Err(ToolError::new(
            ErrorKind::HostUnavailable,
            format!("实时工具执行接口尚未接入: {name}"),
            RetrySafety::SafeToRetry,
        ))
    }
}

fn is_live_tool(name: &str) -> bool {
    catalog()
        .iter()
        .any(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
}

fn catalog() -> &'static [Value] {
    static CATALOG: OnceLock<Vec<Value>> = OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(LIVE_TOOL_CATALOG)
            .expect("the checked-in live tool catalog must be valid JSON")
    })
}

fn preflight_error(name: &str, arguments: &Map<String, Value>) -> Option<Value> {
    match name {
        "xc_ide_log" => require_string(arguments, "text"),
        "xc_read_file" => require_string(arguments, "path"),
        "xc_list_projects" => require_string(arguments, "root"),
        "xc_editor_set" => {
            if let Some(error) = require_string(arguments, "text") {
                return Some(error);
            }
            match arguments.get("bom") {
                None => None,
                Some(Value::Bool(_)) => None,
                Some(Value::String(value))
                    if matches!(
                        value.to_ascii_lowercase().as_str(),
                        "1" | "true" | "yes" | "on" | "0" | "false" | "no" | "off"
                    ) =>
                {
                    None
                }
                Some(_) => Some(business_error("bom 只能是 true/false（或 1/0）")),
            }
        }
        "xc_goto_function" => require_string(arguments, "name"),
        "xc_add_file" => {
            let has_path = arguments
                .get("path")
                .and_then(Value::as_str)
                .is_some_and(|path| path.split(';').any(|part| !part.is_empty()));
            (!has_path).then(|| business_error("缺少参数 path（多个用分号分隔）"))
        }
        "xc_open_in_ide" => require_string(arguments, "path"),
        "xc_menu_cmd" => preflight_menu_command(arguments),
        "xc_get_dialogs" => preflight_dialog_arguments(arguments),
        "xc_module_info" => {
            let has_selector = ["path", "name", "module"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has_selector).then(|| {
                business_error("需要 path / name / module 之一（module 建议同时给 author）")
            })
        }
        "xc_module_search" => {
            let has_query = ["query", "dependsOn"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has_query).then(|| business_error("缺少参数 query 或 dependsOn"))
        }
        "xc_module_add" => {
            let has_selector = ["file", "name"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has_selector).then(|| business_error("需要 file（模块文件名）或 name（模块名）之一"))
        }
        "xc_module_remove" => {
            let has_selector = ["file", "name"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has_selector).then(|| business_error("需要 file 或 name 之一"))
        }
        "xc_module_create" => preflight_module_create(arguments),
        "xc_new_file" => preflight_new_file(arguments),
        "xc_probe_cmd" => preflight_probe(arguments),
        _ => None,
    }
}

fn require_string(arguments: &Map<String, Value>, field: &str) -> Option<Value> {
    arguments
        .get(field)
        .and_then(Value::as_str)
        .is_none()
        .then(|| business_error(&format!("缺少参数 {field}")))
}

fn preflight_menu_command(arguments: &Map<String, Value>) -> Option<Value> {
    let mut command = arguments
        .get("command")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned();
    let menu_id = cpp_int(arguments.get("menu_id"), 0);

    if command.is_empty() && menu_id != 0 {
        command = match menu_id {
            0x171 => "compile",
            0x174 => "recompile",
            0x172 => "compile_all",
            _ => "",
        }
        .to_owned();
    }
    if command.is_empty() {
        command = "compile".to_owned();
    }

    match command.as_str() {
        "compile" | "recompile" | "compile_all" => None,
        _ => Some(business_error(&format!(
            "未知命令: {command}（可选 compile / recompile / compile_all）"
        ))),
    }
}

fn preflight_dialog_arguments(arguments: &Map<String, Value>) -> Option<Value> {
    let invalid = arguments.keys().any(|key| key != "maxChars")
        || arguments
            .get("maxChars")
            .is_some_and(|value| !valid_dialog_limit(value));
    if !invalid {
        return None;
    }

    Some(json!({
        "ok": false,
        "complete": false,
        "pid": std::process::id(),
        "count": 0,
        "truncated": false,
        "dialogs": [],
        "errors": [{
            "code": "invalid_arguments",
            "message": "maxChars 必须是 128..65536 的整数；不接受其他参数"
        }]
    }))
}

fn valid_dialog_limit(value: &Value) -> bool {
    value.as_f64().is_some_and(|number| {
        number.is_finite() && (128.0..=65536.0).contains(&number) && number.fract() == 0.0
    })
}

fn preflight_module_create(arguments: &Map<String, Value>) -> Option<Value> {
    let Some(name) = arguments
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    else {
        return Some(business_error("缺少参数 name（模块英文标识，如 mytool）"));
    };
    if !name
        .bytes()
        .all(|character| character.is_ascii_alphanumeric() || character == b'_')
    {
        return Some(business_error("name 只能是字母/数字/下划线"));
    }

    arguments
        .get("location")
        .and_then(Value::as_str)
        .filter(|location| !location.is_empty())
        .filter(|location| !matches!(*location, "project" | "dev" | "main"))
        .map(|_| business_error("location 只能是 project / dev / main"))
}

fn preflight_new_file(arguments: &Map<String, Value>) -> Option<Value> {
    let Some(name) = arguments
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
    else {
        return Some(business_error("缺少参数 name（不含扩展名）"));
    };
    let extension = arguments
        .get("type")
        .and_then(Value::as_str)
        .filter(|extension| !extension.is_empty())
        .unwrap_or("xc");
    if extension != "xc" && extension != "xh" {
        return Some(business_error("type 只能是 xc 或 xh"));
    }
    if name.contains('\\') || name.contains('/') {
        return Some(business_error("name 不能包含路径分隔符"));
    }
    None
}

fn preflight_probe(arguments: &Map<String, Value>) -> Option<Value> {
    let Some(value) = arguments.get("cmd_id") else {
        return Some(business_error("缺少参数 cmd_id"));
    };
    let command_id = cpp_int(Some(value), 0);
    if !(1..=21).contains(&command_id) {
        return Some(business_error(
            "cmd_id 必须在 1..21 之间（对应 funSet 的 type 编号）",
        ));
    }

    let verified = matches!(command_id, 20 | 21);
    let allow_unsafe = arguments.get("allow_unsafe").is_some_and(cpp_bool);
    if !verified && !allow_unsafe {
        return Some(json!({
            "ok": false,
            "cmd_id": command_id,
            "error": "该 cmd_id 未经验证，可能使 IDE 崩溃",
            "hint": "确认风险后同时传 allow_unsafe=true 与 confirm=I-UNDERSTAND-THE-RISK",
            "verified_ids": "20, 21"
        }));
    }

    let confirmation = arguments
        .get("confirm")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if !verified && confirmation != "I-UNDERSTAND-THE-RISK" {
        return Some(json!({
            "ok": false,
            "cmd_id": command_id,
            "error": "allow_unsafe 已给但缺少二次确认",
            "hint": "请同时传 confirm=I-UNDERSTAND-THE-RISK"
        }));
    }
    None
}

fn cpp_int(value: Option<&Value>, default: i32) -> i32 {
    let number = match value {
        Some(Value::Bool(value)) => Some(if *value { 1.0 } else { 0.0 }),
        Some(Value::Number(value)) => value.as_f64(),
        Some(Value::String(value)) => value.parse::<f64>().ok(),
        _ => None,
    };
    let Some(number) = number.filter(|number| !number.is_nan()) else {
        return default;
    };
    if number >= i32::MAX as f64 {
        i32::MAX
    } else if number <= i32::MIN as f64 {
        i32::MIN
    } else {
        number.trunc() as i32
    }
}

fn cpp_bool(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        _ => false,
    }
}

fn business_error(message: &str) -> Value {
    json!({"ok": false, "error": message})
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catalog_is_json_and_has_the_expected_count() {
        let tools: Vec<Value> = serde_json::from_str(LIVE_TOOL_CATALOG).unwrap();
        assert_eq!(tools.len(), 30);
        assert!(tools.iter().all(|tool| tool
            .get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| name.starts_with("xc_"))));
    }

    #[test]
    fn dialog_limit_accepts_only_in_range_integers() {
        for value in [128.0, 16000.0, 65536.0] {
            assert!(valid_dialog_limit(&json!(value)));
        }
        for value in [127.0, 65537.0, 128.5] {
            assert!(!valid_dialog_limit(&json!(value)));
        }
        assert!(!valid_dialog_limit(&json!("16000")));
    }

    #[test]
    fn probe_preflight_blocks_unverified_calls_before_host_dispatch() {
        let arguments = serde_json::from_value(json!({"cmd_id": 4})).unwrap();
        let error = preflight_probe(&arguments).unwrap();
        assert_eq!(error["ok"], false);
        assert_eq!(error["cmd_id"], 4);
        assert_eq!(error["verified_ids"], "20, 21");

        let confirmed = serde_json::from_value(json!({
            "cmd_id": 4,
            "allow_unsafe": true,
            "confirm": "I-UNDERSTAND-THE-RISK"
        }))
        .unwrap();
        assert!(preflight_probe(&confirmed).is_none());
    }
}
