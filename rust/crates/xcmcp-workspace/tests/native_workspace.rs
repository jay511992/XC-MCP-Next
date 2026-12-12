use serde_json::{json, Value};
use std::path::Path;
use std::sync::Arc;
use tempfile::tempdir;
use xcmcp_core::{
    Cancellation, ErrorKind, RetrySafety, SessionStore, ToolContext, ToolError, ToolRegistry,
};
use xcmcp_host_win::{
    CodeEditor, EditorSnapshot, EditorText, HostContext, HostElement, KeyCommand, MainWindow,
    MenuCommand, ModuleInfo, ModuleLookup, ProjectInfo, SymbolInfo,
};
use xcmcp_workspace::{NativeWorkspaceHost, WorkspaceHost, WorkspaceTools};

struct TestHost {
    project: String,
}

impl HostContext for TestHost {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        operation()
    }

    fn pane_handle(
        &self,
        _pane_id: i32,
        _context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError> {
        Ok(None)
    }

    fn log(&self, _message: &str, _context: &ToolContext<'_>) -> Result<(), ToolError> {
        Ok(())
    }

    fn main_window(&self, _context: &ToolContext<'_>) -> Result<MainWindow, ToolError> {
        Err(unavailable("No live IDE is needed by this fixture"))
    }

    fn project(&self, _context: &ToolContext<'_>) -> Result<ProjectInfo, ToolError> {
        Ok(ProjectInfo {
            name: "Fixture".into(),
            file: self.project.clone(),
            directory: Path::new(&self.project)
                .parent()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        })
    }

    fn symbol(
        &self,
        _name: &str,
        _location: Option<(&str, i32)>,
        _context: &ToolContext<'_>,
    ) -> Result<SymbolInfo, ToolError> {
        Err(unavailable("No symbols in this fixture"))
    }

    fn active_editor(&self, _context: &ToolContext<'_>) -> Result<Option<CodeEditor>, ToolError> {
        Ok(None)
    }

    fn editor_text(
        &self,
        _pane_id: i32,
        _max_chars: usize,
        _context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError> {
        Err(unavailable("No live editor is needed by this fixture"))
    }

    fn active_editor_snapshot(
        &self,
        _max_chars: usize,
        _context: &ToolContext<'_>,
    ) -> Result<Option<EditorSnapshot>, ToolError> {
        Ok(None)
    }

    fn module_info(
        &self,
        _lookup: ModuleLookup<'_>,
        _context: &ToolContext<'_>,
    ) -> Result<ModuleInfo, ToolError> {
        Err(unavailable(
            "No live module lookup is needed by this fixture",
        ))
    }

    fn import_file(
        &self,
        _path: &str,
        _open: bool,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Err(unavailable("No live import is needed by this fixture"))
    }

    fn send_menu_command(
        &self,
        _command: MenuCommand,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Err(unavailable(
            "No live menu command is needed by this fixture",
        ))
    }

    fn post_key_command(
        &self,
        _command: KeyCommand,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Err(unavailable("No live key command is needed by this fixture"))
    }
}

fn unavailable(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}

fn fixture_project(directory: &Path, name: &str) -> std::path::PathBuf {
    let path = directory.join(format!("{name}.xcproj"));
    std::fs::write(
        &path,
        format!(
            "<project name=\"{name}\"><vc config=\"Debug\" platform=\"x64\"><setting><config name=\"Debug\"><x64><common type=\"exe\" debug=\"1\"/><out name=\"{name}\"/></x64></config></setting></vc><codeExpand><item file=\"main.xc\" state=\"1,\"/></codeExpand></project>"
        ),
    )
    .unwrap();
    std::fs::write(directory.join("main.xc"), "main()\r\n").unwrap();
    path
}

fn registry(project: &Path, _install: &Path) -> WorkspaceTools {
    let host = Arc::new(TestHost {
        project: project.to_string_lossy().into_owned(),
    });
    let concrete = Arc::new(NativeWorkspaceHost::new(host));
    WorkspaceTools::new(concrete)
}

fn call(registry: &WorkspaceTools, tool: &str, args: Value) -> Value {
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let result = registry
        .call_json(tool, &args.to_string(), &context)
        .unwrap();
    serde_json::from_str(&result).unwrap()
}

#[test]
fn concrete_host_reads_and_writes_real_files_and_matches_session_history() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let first = fixture_project(temporary.path(), "first");
    let second = fixture_project(temporary.path(), "second");
    let input = temporary.path().join("replacement.txt");
    std::fs::write(&input, "updated\ntext\n").unwrap();
    let note = temporary.path().join("notes.txt");
    std::fs::write(&note, b"\xef\xbb\xbfold\r\ntext\r\n").unwrap();

    let registry = registry(&first, &install);
    let opened = call(
        &registry,
        "xcide_project_open",
        json!({"project_file": first, "workspace_ide": install}),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    let opened = call(
        &registry,
        "xcide_project_open",
        json!({"project_file": second, "workspace_ide": install}),
    );
    assert_eq!(opened["ok"], true, "{opened}");
    let undo = call(
        &registry,
        "xcide_session_undo",
        json!({"workspace_ide": install}),
    );
    assert_eq!(undo["project"], first.to_string_lossy().as_ref());
    let redo = call(
        &registry,
        "xcide_session_redo",
        json!({"workspace_ide": install}),
    );
    assert_eq!(redo["project"], second.to_string_lossy().as_ref());

    let read = call(
        &registry,
        "xcide_editor_read",
        json!({"path": "notes.txt", "workspace_ide": install}),
    );
    assert_eq!(read["ok"], true, "{read}");
    assert_eq!(read["content"], "old\r\ntext\r\n");
    assert_eq!(read["bom"], true);
    assert_eq!(read["crlf"], true);

    let write = call(
        &registry,
        "xcide_editor_write",
        json!({"path": "notes.txt", "input_file": input, "workspace_ide": install}),
    );
    assert_eq!(write["ok"], true, "{write}");
    assert_eq!(
        std::fs::read(&note).unwrap(),
        b"\xef\xbb\xbfupdated\r\ntext\r\n"
    );

    let add = call(
        &registry,
        "xcide_project_sources_add",
        json!({"source_path": "main.xc", "workspace_ide": install}),
    );
    assert_eq!(add["ok"], true, "{add}");
    assert_eq!(
        add["added"], false,
        "The existing project item is deduplicated"
    );
    assert!(std::fs::read_to_string(second).unwrap().contains("main.xc"));
}

#[test]
fn concrete_host_preview_cache_and_session_validation_use_real_files() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let first = fixture_project(temporary.path(), "preview-first");
    let second = fixture_project(temporary.path(), "preview-second");
    let registry = registry(&first, &install);

    for project in [&first, &second] {
        let opened = call(
            &registry,
            "xcide_project_open",
            json!({"project_file": project, "workspace_ide": install}),
        );
        assert_eq!(opened["ok"], true, "{opened}");
    }
    std::fs::remove_file(&first).unwrap();
    let rejected_undo = call(
        &registry,
        "xcide_session_undo",
        json!({"workspace_ide": install}),
    );
    assert_eq!(rejected_undo["ok"], false);
    assert_eq!(rejected_undo["error_code"], "operation_failed");
    let selection = registry.sessions().snapshot("default").unwrap();
    assert_eq!(selection.cursor, 2);
    assert_eq!(
        selection.project_file.as_deref(),
        Some(second.to_str().unwrap())
    );

    let root = temporary.path().join("preview-output");
    let dry_run = call(
        &registry,
        "xcide_preview_capture",
        json!({
            "target_project": second,
            "workspace_ide": install,
            "root_dir": root,
            "dry_run": true,
        }),
    );
    assert_eq!(dry_run["ok"], true, "{dry_run}");
    assert!(!root.exists(), "dry_run must not create the preview root");

    let captured = call(
        &registry,
        "xcide_preview_capture",
        json!({
            "target_project": second,
            "workspace_ide": install,
            "root_dir": root,
        }),
    );
    assert_eq!(captured["ok"], true, "{captured}");
    assert!(Path::new(captured["manifest_path"].as_str().unwrap()).is_file());
    assert!(Path::new(captured["bundle_dir"].as_str().unwrap())
        .join("artifacts/ide-state.json")
        .is_file());
    let latest = call(
        &registry,
        "xcide_preview_latest",
        json!({
            "target_project": second,
            "workspace_ide": install,
            "root_dir": root,
        }),
    );
    assert_eq!(latest["ok"], true, "{latest}");
    assert_eq!(latest["fingerprint"], captured["fingerprint"]);
}

#[test]
fn concrete_host_never_writes_to_the_ide_installation() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir_all(install.join("data")).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let protected = install.join("data/read-only.txt");
    std::fs::write(&protected, b"original").unwrap();
    let project = fixture_project(temporary.path(), "guard-project");
    let input = temporary.path().join("replacement.txt");
    std::fs::write(&input, "replacement").unwrap();
    let registry = registry(&project, &install);

    let result = call(
        &registry,
        "xcide_editor_write",
        json!({
            "path": protected,
            "input_file": input,
            "allow_outside_project": true,
            "workspace_ide": install,
        }),
    );
    assert_eq!(result["ok"], false);
    assert_eq!(result["error_code"], "policy_denied");
    assert_eq!(std::fs::read(protected).unwrap(), b"original");
}

#[test]
fn concrete_host_routes_every_non_session_catalog_operation() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "routing-project");
    let host = NativeWorkspaceHost::new(Arc::new(TestHost {
        project: project.to_string_lossy().into_owned(),
    }));
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let catalog: Value =
        serde_json::from_str(&WorkspaceTools::default().list_json().unwrap()).unwrap();
    let mut routed = 0;
    for definition in catalog.as_array().unwrap() {
        let tool = definition["name"].as_str().unwrap();
        if matches!(
            tool,
            "xcide_session_status"
                | "xcide_session_history"
                | "xcide_session_undo"
                | "xcide_session_redo"
        ) {
            continue;
        }
        routed += 1;
        let arguments = json!({"dry_run": true});
        let outcome = host.execute(
            xcmcp_workspace::WorkspaceRequest {
                tool,
                arguments: &arguments,
                session: "default",
                project: Some(project.to_str().unwrap()),
                workspace_ide: Some(install.to_str().unwrap()),
                dry_run: true,
            },
            &context,
        );
        if let Err(error) = outcome {
            assert!(
                !error.message.starts_with("Unknown workspace tool:")
                    && !error.message.starts_with("Unknown process operation:")
                    && !error.message.starts_with("Unknown project operation:")
                    && !error.message.starts_with("Unknown library operation:")
                    && !error.message.starts_with("Unknown asset operation:"),
                "{tool} did not reach an implementation: {}",
                error.message
            );
        }
    }
    assert_eq!(routed, 58);
    host.shutdown().unwrap();
}

#[test]
fn private_ide_plans_are_read_only_and_installation_paths_are_refused() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir_all(install.join("data")).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "private-plan-project");
    let host = NativeWorkspaceHost::new(Arc::new(TestHost {
        project: project.to_string_lossy().into_owned(),
    }));
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let directory = temporary.path().join("new-private-instance");
    let arguments = json!({"directory": directory, "dry_run": true});
    let plan = host
        .execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_ide_start",
                arguments: &arguments,
                session: "default",
                project: Some(project.to_str().unwrap()),
                workspace_ide: Some(install.to_str().unwrap()),
                dry_run: true,
            },
            &context,
        )
        .unwrap();
    assert_eq!(plan["directory"], directory.to_string_lossy().as_ref());
    assert!(
        !directory.exists(),
        "dry_run must not create a session directory"
    );

    let arguments = json!({
        "directory": install.join("data/private-instance"),
        "dry_run": true,
    });
    let error = host
        .execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_ide_start",
                arguments: &arguments,
                session: "default",
                project: Some(project.to_str().unwrap()),
                workspace_ide: Some(install.to_str().unwrap()),
                dry_run: true,
            },
            &context,
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::PolicyDenied);
    assert!(!install.join("data/private-instance").exists());
    host.shutdown().unwrap();
}

#[test]
fn public_native_workspace_lifecycle_composes_and_shuts_down() {
    fn compose(host: Arc<dyn HostContext>) -> (Arc<NativeWorkspaceHost>, WorkspaceTools) {
        let workspace = Arc::new(NativeWorkspaceHost::new(host));
        let registry = WorkspaceTools::new(workspace.clone());
        (workspace, registry)
    }

    let temporary = tempdir().unwrap();
    let project = fixture_project(temporary.path(), "lifecycle-project");
    let host: Arc<dyn HostContext> = Arc::new(TestHost {
        project: project.to_string_lossy().into_owned(),
    });
    let (workspace, registry) = compose(host);
    assert_eq!(
        serde_json::from_str::<Value>(&registry.list_json().unwrap())
            .unwrap()
            .as_array()
            .unwrap()
            .len(),
        62
    );
    workspace.shutdown().unwrap();
    workspace.shutdown().unwrap();
}

#[cfg(windows)]
#[test]
fn concrete_runtime_runner_reaps_an_owned_process_and_writes_its_report() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let host = Arc::new(TestHost {
        project: String::new(),
    });
    let concrete = NativeWorkspaceHost::new(host);
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let args = json!({
        "exe": std::env::current_exe().unwrap(),
        "arguments": ["--list"],
        "output": temporary.path().join("runtime-output"),
        "timeout": 10,
        "expected_exit_code": 0,
    });
    let result = concrete
        .execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_runtime_run",
                arguments: &args,
                session: "default",
                project: None,
                workspace_ide: Some(install.to_str().unwrap()),
                dry_run: false,
            },
            &context,
        )
        .unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(result["exit_code"], 0);
    assert!(Path::new(result["report"].as_str().unwrap()).is_file());
    concrete.shutdown().unwrap();
}

#[cfg(windows)]
#[test]
fn concrete_runtime_timeout_terminates_the_owned_process_tree() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let system_root = std::env::var_os("SystemRoot").unwrap();
    let cmd = Path::new(&system_root).join("System32/cmd.exe");
    let host = Arc::new(TestHost {
        project: String::new(),
    });
    let concrete = NativeWorkspaceHost::new(host);
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let args = json!({
        "exe": cmd,
        "arguments": ["/C", "ping", "-n", "30", "127.0.0.1"],
        "output": temporary.path().join("timeout-output"),
        "timeout": 0.2,
        "expected_exit_code": 0,
    });
    let result = concrete
        .execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_runtime_run",
                arguments: &args,
                session: "default",
                project: None,
                workspace_ide: Some(install.to_str().unwrap()),
                dry_run: false,
            },
            &context,
        )
        .unwrap();
    assert_eq!(result["ok"], false);
    assert_eq!(result["error_code"], "timeout");
    assert_eq!(result["retry_safety"], "outcome_unknown");
    assert_eq!(result["terminated"], true);
    assert!(Path::new(result["report"].as_str().unwrap()).is_file());
    concrete.shutdown().unwrap();
}

#[cfg(windows)]
#[test]
fn concrete_shutdown_terminates_an_active_owned_runtime_process() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let system_root = std::env::var_os("SystemRoot").unwrap();
    let command = Path::new(&system_root).join("System32/cmd.exe");
    let output = temporary.path().join("shutdown-output");
    let host = Arc::new(NativeWorkspaceHost::new(Arc::new(TestHost {
        project: String::new(),
    })));
    let running_host = Arc::clone(&host);
    let install_text = install.to_string_lossy().into_owned();
    let command_text = command.to_string_lossy().into_owned();
    let output_text = output.to_string_lossy().into_owned();
    let runner = std::thread::spawn(move || {
        let cancellation = Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        let args = json!({
            "exe": command_text,
            "arguments": ["/C", "ping", "-n", "30", "127.0.0.1"],
            "output": output_text,
            "timeout": 60,
        });
        running_host.execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_runtime_run",
                arguments: &args,
                session: "default",
                project: None,
                workspace_ide: Some(&install_text),
                dry_run: false,
            },
            &context,
        )
    });
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    while std::fs::read_dir(&output)
        .map(|mut entries| entries.next().is_none())
        .unwrap_or(true)
        && std::time::Instant::now() < deadline
    {
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    assert!(
        output.exists(),
        "runtime did not reach the owned-process stage"
    );
    std::thread::sleep(std::time::Duration::from_millis(250));
    let stopped = host.shutdown();
    let runner = runner.join().unwrap();
    assert!(stopped.is_ok(), "{stopped:?}");
    assert!(
        runner.is_err(),
        "shutdown must cancel the active workspace call"
    );
}

#[cfg(windows)]
#[test]
fn native_runtime_debug_fixture() {
    if std::env::var_os("CLI_ANYTHING_XCIDE_TEST_TOKEN").is_some() {
        xcmcp_host_win::workspace_native::output_debug_string("XCMCP runtime debug fixture ✓");
    }
}

#[cfg(windows)]
#[test]
fn concrete_runtime_scenario_runs_in_private_desktop_and_captures_debug_output() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "runtime-scenario-project");
    let scenario = temporary.path().join("debug-scenario.json");
    std::fs::write(
        &scenario,
        r#"{"version":1,"expected_exit_code":0,"steps":[{"action":"assert_debug","contains":"XCMCP runtime debug fixture ✓","timeout":5},{"action":"wait_exit","timeout":5}]}"#,
    )
    .unwrap();
    let tools = registry(&project, &install);
    let result = call(
        &tools,
        "xcide_runtime_test",
        json!({
            "scenario": scenario,
            "exe": std::env::current_exe().unwrap(),
            "arguments": ["--exact", "native_runtime_debug_fixture"],
            "output": temporary.path().join("runtime-test-output"),
            "timeout": 10,
            "workspace_ide": install,
        }),
    );
    assert_eq!(result["ok"], true, "{result}");
    assert!(result["debug_output"]
        .as_str()
        .unwrap()
        .contains("XCMCP runtime debug fixture ✓"));
    assert_eq!(result["steps"].as_array().unwrap().len(), 2);
    assert!(Path::new(result["report"].as_str().unwrap()).is_file());
}

#[cfg(windows)]
#[test]
fn concrete_runtime_scenario_failure_writes_a_report_and_keeps_its_error() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let scenario = temporary.path().join("failing-scenario.json");
    std::fs::write(
        &scenario,
        r#"{"version":1,"expected_exit_code":0,"steps":[{"action":"assert_debug","contains":"never emitted","timeout":5},{"action":"wait_exit","timeout":5}]}"#,
    )
    .unwrap();
    let project = fixture_project(temporary.path(), "scenario-failure-project");
    let tools = registry(&project, &install);
    let result = call(
        &tools,
        "xcide_runtime_test",
        json!({
            "scenario": scenario,
            "exe": std::env::current_exe().unwrap(),
            "arguments": ["--exact", "native_runtime_debug_fixture"],
            "output": temporary.path().join("failing-scenario-output"),
            "timeout": 10,
            "workspace_ide": install,
        }),
    );
    assert_eq!(result["ok"], false, "{result}");
    assert!(result["error"]
        .as_str()
        .unwrap()
        .contains("before requested state"));
    assert_eq!(result["steps"].as_array().unwrap().len(), 0);
    assert!(Path::new(result["report"].as_str().unwrap()).is_file());
}
