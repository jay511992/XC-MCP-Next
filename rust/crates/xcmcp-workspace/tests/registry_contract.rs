use serde_json::{json, Value};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use xcmcp_core::{
    Cancellation, ErrorKind, RetrySafety, SessionStore, ToolContext, ToolError, ToolRegistry,
};
use xcmcp_workspace::{WorkspaceHost, WorkspaceRequest, WorkspaceTools};

const CATALOG: &str = include_str!("../src/catalog.json");
const MANIFEST: &str = include_str!("../../../../doc/rust-migration/manifest.json");

struct RecordedCall {
    tool: String,
    arguments: Value,
    project: Option<String>,
    session: String,
}

#[derive(Default)]
struct RecordingHost {
    current_project: Option<String>,
    calls: Mutex<Vec<RecordedCall>>,
    failure: Mutex<Option<ErrorKind>>,
    project_open_result: Mutex<Option<Value>>,
}

impl WorkspaceHost for RecordingHost {
    fn current_project(&self, _context: &ToolContext<'_>) -> Result<Option<String>, ToolError> {
        Ok(self.current_project.clone())
    }

    fn execute(
        &self,
        request: WorkspaceRequest<'_>,
        _context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        if let Some(kind) = *self.failure.lock().unwrap() {
            return Err(ToolError::new(
                kind,
                "Injected adapter result",
                if kind == ErrorKind::TimedOut {
                    RetrySafety::OutcomeUnknown
                } else {
                    RetrySafety::NotRetryable
                },
            ));
        }
        self.calls.lock().unwrap().push(RecordedCall {
            tool: request.tool.to_owned(),
            arguments: request.arguments.clone(),
            project: request.project.map(str::to_owned),
            session: request.session.to_owned(),
        });
        if request.tool == "xcide_project_open" {
            if let Some(result) = self.project_open_result.lock().unwrap().clone() {
                return Ok(result);
            }
            let project_file = request
                .arguments
                .get("project_file")
                .and_then(Value::as_str)
                .unwrap_or("C:/work/opened.xcproj");
            return Ok(json!({"project_file": project_file}));
        }
        if matches!(request.tool, "xcide_project_new" | "xcide_example_copy") {
            let project_file = request
                .arguments
                .get("project_file")
                .and_then(Value::as_str)
                .or_else(|| {
                    request
                        .arguments
                        .get("fixture_project_file")
                        .and_then(Value::as_str)
                })
                .unwrap_or("C:/work/created.xcproj");
            Ok(json!({"project_file": project_file}))
        } else {
            Ok(json!({"dispatched": request.tool, "project": request.project}))
        }
    }
}

fn context(cancellation: &Cancellation) -> ToolContext<'_> {
    ToolContext {
        cancellation,
        deadline: Some(Instant::now() + Duration::from_secs(2)),
    }
}

fn call(registry: &WorkspaceTools, name: &str, args: Value) -> Value {
    let cancellation = Cancellation::default();
    let context = context(&cancellation);
    let text = registry
        .call_json(name, &args.to_string(), &context)
        .unwrap();
    serde_json::from_str(&text).unwrap()
}

#[test]
fn catalog_is_the_exact_62_workspace_manifest_slice() {
    let catalog: Vec<Value> = serde_json::from_str(CATALOG).unwrap();
    let manifest: Value = serde_json::from_str(MANIFEST).unwrap();
    let rows: Vec<_> = manifest["tools"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|row| row["name"].as_str().unwrap().starts_with("xcide_"))
        .collect();
    assert_eq!(catalog.len(), 62);
    assert_eq!(rows.len(), 62);

    for (actual, expected) in catalog.iter().zip(rows) {
        assert_eq!(actual["name"], expected["name"]);
        assert_eq!(actual["description"], expected["description"]);
        assert_eq!(actual["inputSchema"], expected["inputSchema"]);
    }
    assert_eq!(
        catalog
            .iter()
            .map(|row| row["name"].as_str().unwrap())
            .collect::<std::collections::HashSet<_>>()
            .len(),
        62
    );
}

#[test]
fn selection_commits_only_after_success_and_explicit_scope_does_not_select() {
    let host = std::sync::Arc::new(RecordingHost {
        current_project: Some("C:/ide/active.xcproj".into()),
        ..RecordingHost::default()
    });
    let registry = WorkspaceTools::new(host.clone());
    let opened = call(
        &registry,
        "xcide_project_open",
        json!({"project_file": "C:/work/first.xcproj"}),
    );
    assert_eq!(opened["ok"], true);
    let opened_call = host.calls.lock().unwrap();
    assert_eq!(opened_call[0].session, "default");
    assert_eq!(
        opened_call[0].arguments["project_file"],
        "C:/work/first.xcproj"
    );
    drop(opened_call);
    assert_eq!(
        registry
            .sessions()
            .snapshot("default")
            .unwrap()
            .project_file
            .as_deref(),
        Some("C:/work/first.xcproj")
    );

    let scoped = call(
        &registry,
        "xcide_project_config_list",
        json!({"workspace_project": "C:/work/other.xcproj"}),
    );
    assert_eq!(scoped["ok"], true);
    let calls = host.calls.lock().unwrap();
    assert_eq!(calls[1].tool, "xcide_project_config_list");
    assert_eq!(calls[1].project.as_deref(), Some("C:/work/other.xcproj"));
    assert_eq!(
        registry
            .sessions()
            .snapshot("default")
            .unwrap()
            .project_file
            .as_deref(),
        Some("C:/work/first.xcproj")
    );
}

#[test]
fn project_open_without_canonical_result_does_not_select_raw_request_path() {
    let host = std::sync::Arc::new(RecordingHost {
        project_open_result: Mutex::new(Some(json!({}))),
        ..RecordingHost::default()
    });
    let registry = WorkspaceTools::new(host);
    let result = call(
        &registry,
        "xcide_project_open",
        json!({"project_file": "C:/requested/unverified.xcproj"}),
    );

    assert_eq!(result["ok"], false);
    assert_eq!(result["error_code"], "operation_failed");
    assert_eq!(result["retry_safety"], "outcome_unknown");
    assert_eq!(
        registry
            .sessions()
            .snapshot("default")
            .unwrap()
            .project_file,
        None
    );
}

#[test]
fn validation_identity_timeout_and_compile_failures_are_distinguishable() {
    let host = RecordingHost::default();
    let registry = WorkspaceTools::new(std::sync::Arc::new(host));

    let invalid = call(&registry, "xcide_build", json!({"timeout": 2}));
    assert_eq!(invalid["error_code"], "invalid_arguments");

    let mismatch = call(
        &registry,
        "xcide_project_sources_list",
        json!({
            "workspace_project": "C:/work/one.xcproj",
            "target_project": "C:/work/two.xcproj"
        }),
    );
    assert_eq!(mismatch["error_code"], "identity_mismatch");

    let timeout_host = RecordingHost {
        failure: Mutex::new(Some(ErrorKind::TimedOut)),
        ..RecordingHost::default()
    };
    let timeout_registry = WorkspaceTools::new(std::sync::Arc::new(timeout_host));
    let timeout = call(
        &timeout_registry,
        "xcide_build",
        json!({"workspace_project": "C:/work/project.xcproj"}),
    );
    assert_eq!(timeout["error_code"], "timeout");
    assert_eq!(timeout["retry_safety"], "outcome_unknown");

    let failed_host = RecordingHost {
        failure: Mutex::new(Some(ErrorKind::OperationFailed)),
        ..RecordingHost::default()
    };
    let failed_registry = WorkspaceTools::new(std::sync::Arc::new(failed_host));
    let failed = call(
        &failed_registry,
        "xcide_build",
        json!({"workspace_project": "C:/work/project.xcproj"}),
    );
    assert_eq!(failed["error_code"], "compile_failed");
}

#[test]
fn named_sessions_do_not_fall_back_to_the_active_ide_project() {
    let host = std::sync::Arc::new(RecordingHost {
        current_project: Some("C:/ide/active.xcproj".into()),
        ..RecordingHost::default()
    });
    let registry = WorkspaceTools::new(host.clone());
    let result = call(
        &registry,
        "xcide_project_sources_list",
        json!({"workspace_session": "client_b"}),
    );
    assert_eq!(result["ok"], false);
    assert_eq!(result["error_code"], "missing_selection");
    assert!(host.calls.lock().unwrap().is_empty());
    assert_eq!(
        registry
            .sessions()
            .snapshot("client_b")
            .unwrap()
            .project_file,
        None
    );
}

#[test]
fn every_default_tool_gets_the_active_project_but_named_sessions_do_not() {
    let active = "C:/ide/active.xcproj";
    let host = std::sync::Arc::new(RecordingHost {
        current_project: Some(active.to_owned()),
        ..RecordingHost::default()
    });
    let registry = WorkspaceTools::new(host.clone());

    for (tool, arguments) in [
        ("xcide_module_remove", json!({"module_file": "module_x.h"})),
        ("xcide_editor_read", json!({"path": "relative.xc"})),
        ("xcide_module_list", json!({"project_only": true})),
    ] {
        assert_eq!(call(&registry, tool, arguments)["ok"], true);
    }
    let calls = host.calls.lock().unwrap();
    assert!(calls
        .iter()
        .all(|call| call.project.as_deref() == Some(active)));
    drop(calls);

    let named = call(
        &registry,
        "xcide_editor_read",
        json!({"path": "relative.xc", "workspace_session": "client_a"}),
    );
    assert_eq!(named["ok"], true);
    assert_eq!(host.calls.lock().unwrap().last().unwrap().project, None);
}

struct BlockingSelectionHost {
    active_project: String,
    open_started: std::sync::mpsc::Sender<()>,
    release_open: Mutex<std::sync::mpsc::Receiver<()>>,
    fallback_project: std::sync::mpsc::Sender<()>,
    observed: Mutex<Vec<Option<String>>>,
}

impl WorkspaceHost for BlockingSelectionHost {
    fn current_project(&self, _context: &ToolContext<'_>) -> Result<Option<String>, ToolError> {
        self.fallback_project.send(()).unwrap();
        Ok(Some(self.active_project.clone()))
    }

    fn execute(
        &self,
        request: WorkspaceRequest<'_>,
        _context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        if request.tool == "xcide_project_open" {
            self.open_started.send(()).unwrap();
            self.release_open.lock().unwrap().recv().unwrap();
            return Ok(json!({
                "project_file": request.arguments["project_file"],
            }));
        }
        self.observed
            .lock()
            .unwrap()
            .push(request.project.map(str::to_owned));
        Ok(json!({"ok": true}))
    }
}

#[test]
fn one_session_serializes_snapshot_operation_and_selection_commit() {
    let (open_started_tx, open_started_rx) = std::sync::mpsc::channel();
    let (release_open_tx, release_open_rx) = std::sync::mpsc::channel();
    let (fallback_tx, fallback_rx) = std::sync::mpsc::channel();
    let host = std::sync::Arc::new(BlockingSelectionHost {
        active_project: "C:/ide/active.xcproj".into(),
        open_started: open_started_tx,
        release_open: Mutex::new(release_open_rx),
        fallback_project: fallback_tx,
        observed: Mutex::new(Vec::new()),
    });
    let sessions = std::sync::Arc::new(xcmcp_workspace::domain::MemorySessionStore::default());
    let registry = std::sync::Arc::new(WorkspaceTools::with_sessions(
        host.clone(),
        sessions.clone(),
    ));
    let opened_registry = registry.clone();
    let opened = std::thread::spawn(move || {
        call(
            &opened_registry,
            "xcide_project_open",
            json!({"project_file": "C:/work/opened.xcproj"}),
        )
    });
    open_started_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();

    let independent_registry = WorkspaceTools::with_sessions(host.clone(), sessions.clone());
    let (independent_done_tx, independent_done_rx) = std::sync::mpsc::channel();
    let independent = std::thread::spawn(move || {
        let result = call(
            &independent_registry,
            "xcide_module_list",
            json!({"workspace_session": "client_b"}),
        );
        independent_done_tx.send(result).unwrap();
    });
    let independent_result = independent_done_rx
        .recv_timeout(Duration::from_millis(150))
        .expect("a different session must not wait on the default session lock");

    let second_registry = WorkspaceTools::with_sessions(host.clone(), sessions);
    let (second_started_tx, second_started_rx) = std::sync::mpsc::channel();
    let following = std::thread::spawn(move || {
        second_started_tx.send(()).unwrap();
        call(&second_registry, "xcide_module_list", json!({}))
    });
    second_started_rx
        .recv_timeout(Duration::from_secs(2))
        .unwrap();
    let used_stale_fallback = fallback_rx.recv_timeout(Duration::from_millis(150)).is_ok();
    release_open_tx.send(()).unwrap();

    assert_eq!(opened.join().unwrap()["ok"], true);
    assert_eq!(independent_result["ok"], true);
    independent.join().unwrap();
    assert_eq!(following.join().unwrap()["ok"], true);
    assert!(!used_stale_fallback);
    let observed = host.observed.lock().unwrap();
    assert!(observed.contains(&Some("C:/work/opened.xcproj".to_owned())));
    assert!(observed.contains(&None));
}
