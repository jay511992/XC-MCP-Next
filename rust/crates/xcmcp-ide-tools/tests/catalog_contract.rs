use serde_json::{json, Value};
use std::sync::Arc;
use std::time::{Duration, Instant};
use xcmcp_core::{Cancellation, ErrorKind, RetrySafety, ToolContext, ToolRegistry};
use xcmcp_ide_tools::LiveTools;
use xcmcp_mcp::Mcp;

const INVENTORY_GOLDEN: &str = include_str!("fixtures/live_tool_inventory.json");
const CPP_MANIFEST: &str = include_str!("../../../../doc/rust-migration/manifest.json");
const CPP_TOOL_GOLDEN: &str = include_str!("../../../../test/rust-migration/golden/cases.jsonl");

fn make_context(cancellation: &Cancellation) -> ToolContext<'_> {
    ToolContext {
        cancellation,
        deadline: Some(Instant::now() + Duration::from_secs(1)),
    }
}

#[test]
fn live_names_descriptions_and_schemas_match_the_cpp_inventory() {
    let expected: Vec<Value> = serde_json::from_str(INVENTORY_GOLDEN).unwrap();
    let current: Vec<Value> = serde_json::from_str(&LiveTools::new().list_json().unwrap()).unwrap();
    assert_eq!(current.len(), 30);
    assert_eq!(current, expected);

    let manifest: Value = serde_json::from_str(CPP_MANIFEST).unwrap();
    let baseline: Vec<Value> = manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|tool| tool["name"].as_str().unwrap().starts_with("xc_"))
        .map(|tool| {
            let mut definition = json!({
                "name": tool["name"],
                "inputSchema": tool["inputSchema"]
            });
            if !tool["description"].is_null() {
                definition["description"] = tool["description"].clone();
            }
            definition
        })
        .collect();
    assert_eq!(current, baseline);

    let mut names: Vec<&str> = current
        .iter()
        .map(|tool| tool["name"].as_str().unwrap())
        .collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), 30);
}

#[test]
fn cpp_golden_protocol_and_live_tool_error_envelopes_match() {
    let cancellation = Cancellation::default();
    let mcp = Mcp::new(Arc::new(LiveTools::new()));
    let context = make_context(&cancellation);
    let cases: Vec<Value> = CPP_TOOL_GOLDEN
        .lines()
        .filter(|line| !line.trim().is_empty())
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();

    for case in cases {
        let actual: Value =
            serde_json::from_str(&mcp.handle(&case["request"].to_string(), &context)).unwrap();
        assert_eq!(actual, case["response"], "fixture: {}", case["fixture"]);
    }
}

#[test]
fn completed_host_calls_fail_truthfully_until_the_safe_host_api_is_wired() {
    let cancellation = Cancellation::default();
    let context = make_context(&cancellation);
    let error = LiveTools::new()
        .call_json("xc_status", "{}", &context)
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::HostUnavailable);
    assert_eq!(error.retry_safety, RetrySafety::SafeToRetry);
    assert!(error.message.contains("xc_status"));

    let cancellation = Cancellation::default();
    let mcp = Mcp::new(Arc::new(LiveTools::new()));
    let response: Value = serde_json::from_str(&mcp.handle(
        r#"{"jsonrpc":"2.0","id":9,"method":"tools/call","params":{"name":"xc_status","arguments":{}}}"#,
        &make_context(&cancellation),
    ))
    .unwrap();
    assert_eq!(response["result"]["isError"], true);
    assert_eq!(
        serde_json::from_str::<Value>(response["result"]["content"][0]["text"].as_str().unwrap())
            .unwrap()["ok"],
        false
    );
}

#[test]
fn offline_preflight_refusals_keep_the_business_error_envelope() {
    let cancellation = Cancellation::default();
    let registry = LiveTools::new();
    let context = make_context(&cancellation);

    let missing_name = registry
        .call_json("xc_goto_function", "{}", &context)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&missing_name).unwrap(),
        json!({"ok": false, "error": "缺少参数 name"})
    );

    let invalid_command = registry
        .call_json("xc_menu_cmd", r#"{"command":"delete"}"#, &context)
        .unwrap();
    assert_eq!(
        serde_json::from_str::<Value>(&invalid_command).unwrap(),
        json!({
            "ok": false,
            "error": "未知命令: delete（可选 compile / recompile / compile_all）"
        })
    );

    let cancellation = Cancellation::default();
    let mcp = Mcp::new(Arc::new(LiveTools::new()));
    let response: Value = serde_json::from_str(&mcp.handle(
        r#"{"jsonrpc":"2.0","id":10,"method":"tools/call","params":{"name":"xc_get_dialogs","arguments":{"clear":true}}}"#,
        &make_context(&cancellation),
    ))
    .unwrap();
    assert_eq!(response["result"]["isError"], true);
    let body: Value =
        serde_json::from_str(response["result"]["content"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(body["ok"], false);
    assert_eq!(body["errors"][0]["code"], "invalid_arguments");
    assert_eq!(body["dialogs"], json!([]));
}

#[test]
fn unknown_and_malformed_calls_are_invalid_input() {
    let cancellation = Cancellation::default();
    let context = make_context(&cancellation);

    let unknown = LiveTools::new()
        .call_json("xcide_status", "{}", &context)
        .unwrap_err();
    assert_eq!(unknown.kind, ErrorKind::InvalidInput);

    let malformed = LiveTools::new()
        .call_json("xc_status", "[]", &context)
        .unwrap_err();
    assert_eq!(malformed.kind, ErrorKind::InvalidInput);
}

#[test]
fn cancellation_and_deadlines_stop_dispatch_before_argument_preflight() {
    let cancellation = Cancellation::default();
    let expired = ToolContext {
        cancellation: &cancellation,
        deadline: Some(Instant::now() - Duration::from_millis(1)),
    };
    let error = LiveTools::new()
        .call_json("xc_goto_function", "{}", &expired)
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::TimedOut);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);

    cancellation.cancel();
    let error = LiveTools::new()
        .call_json("xc_goto_function", "{}", &make_context(&cancellation))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
}
