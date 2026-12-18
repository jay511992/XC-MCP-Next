use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use xcmcp_core::{Cancellation, ErrorKind, RetrySafety, ToolContext, ToolError, ToolRegistry};
use xcmcp_host_win::{
    BuildResult, CodeEditor, DialogDiagnostic, DialogReadResult, DialogRow, EditorIdentity,
    EditorSnapshot, EditorText, GotoFunctionResult, HostContext, HostDiagnostics, HostElement,
    KeyCommand, MainWindow, MenuCommand, ModuleInfo, ModuleLookup, ParseCountReset,
    ParseCountStatus, ProjectInfo,
};
use xcmcp_ide_tools::{
    LiveRuntime, LiveTools, RuntimeLogStats, RuntimeStatus, ServerAction, ServerActionResult,
};

static NEXT_TEMP: AtomicU64 = AtomicU64::new(0);

type SymbolQuery = (String, Option<(String, i32)>);

struct TempDirectory(PathBuf);

impl TempDirectory {
    fn new() -> Self {
        let id = NEXT_TEMP.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("xcmcp-ide-tools-{}-{id}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDirectory {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

struct FakeHost {
    project: ProjectInfo,
    project_error: Option<ToolError>,
    symbol_result: Result<xcmcp_host_win::SymbolInfo, ToolError>,
    symbol_queries: Mutex<Vec<SymbolQuery>>,
    parse_status: ParseCountStatus,
    reset_result: ParseCountReset,
    diagnostics: HostDiagnostics,
    dialog_result: Result<DialogReadResult, ToolError>,
    build_result: BuildResult,
    editor_identity: Option<EditorIdentity>,
    output_text: Mutex<String>,
    dispatches: AtomicUsize,
    calls: Mutex<Vec<String>>,
    menu_commands: Mutex<Vec<MenuCommand>>,
    key_commands: Mutex<Vec<KeyCommand>>,
    import_error: Option<ToolError>,
    cancel_after_menu: bool,
    cancel_after_output: bool,
}

impl FakeHost {
    fn new(project_dir: &str) -> Self {
        Self {
            project: ProjectInfo {
                name: "demo".into(),
                file: format!("{project_dir}\\demo.xcproj"),
                directory: project_dir.into(),
            },
            project_error: None,
            symbol_result: Ok(xcmcp_host_win::SymbolInfo {
                kind: 7,
                line: 23,
                column: 4,
                end_column: 19,
                extra1: -2,
                extra2: 11,
                name: "Widget".into(),
                alias: "widget_alias".into(),
                file: "src/widget.xc".into(),
            }),
            symbol_queries: Mutex::new(Vec::new()),
            parse_status: ParseCountStatus {
                count: Some(2),
                image_tag: "ts=69DB26DC,image=597000".into(),
                writable: true,
                block_reason: None,
            },
            reset_result: ParseCountReset {
                wrote: true,
                before: Some(2),
                after: Some(0),
                image_tag: "ts=69DB26DC,image=597000".into(),
                block_reason: None,
            },
            diagnostics: HostDiagnostics {
                version: 3,
                fun_set: 0x1111,
                main_frame: 0x2222,
                ide_image: "ts=69DB26DC,image=597000".into(),
                parse_count_writable: true,
                parse_count_block_reason: None,
            },
            dialog_result: Ok(DialogReadResult {
                ok: true,
                complete: true,
                pid: 1234,
                count: 1,
                truncated: false,
                dialogs: vec![DialogRow {
                    hwnd: "0x123".into(),
                    pid: 1234,
                    class_name: "#32770".into(),
                    source: "win32".into(),
                    title: "Build failed".into(),
                    text: "Missing file".into(),
                    readable: true,
                    truncated: false,
                    candidate: None,
                    error: None,
                }],
                errors: Vec::new(),
            }),
            build_result: BuildResult {
                sent: true,
                main_frame_identity: 0x2222,
                hwnd_identity: 0x3333,
                main_frame_is_window: true,
            },
            editor_identity: Some(EditorIdentity {
                file: format!("{project_dir}\\main.xc"),
                handle_identity: Some(0x4444),
            }),
            output_text: Mutex::new("first\nsecond\nthird\n".into()),
            dispatches: AtomicUsize::new(0),
            calls: Mutex::new(Vec::new()),
            menu_commands: Mutex::new(Vec::new()),
            key_commands: Mutex::new(Vec::new()),
            import_error: None,
            cancel_after_menu: false,
            cancel_after_output: false,
        }
    }

    fn route<T>(
        &self,
        label: &'static str,
        context: &ToolContext<'_>,
        callback: impl FnOnce() -> Result<T, ToolError>,
    ) -> Result<T, ToolError> {
        let mut callback = Some(callback);
        let mut result = None;
        let mut operation = || {
            self.calls.lock().unwrap().push(label.into());
            result = Some(callback.take().expect("UI operation runs once")());
            match result.as_ref().expect("operation result") {
                Ok(_) => Ok(()),
                Err(error) => Err(error.clone()),
            }
        };
        self.dispatch_ui(&mut operation, context)?;
        result.expect("dispatcher ran the UI operation")
    }
}

impl HostContext for FakeHost {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        self.dispatches.fetch_add(1, Ordering::Relaxed);
        operation()?;
        context.check()
    }

    fn diagnostics(&self, context: &ToolContext<'_>) -> Result<HostDiagnostics, ToolError> {
        self.route("diagnostics", context, || Ok(self.diagnostics.clone()))
    }

    fn dialogs(
        &self,
        _max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<DialogReadResult, ToolError> {
        self.route("dialogs", context, || self.dialog_result.clone())
    }

    fn parse_count_status(&self, context: &ToolContext<'_>) -> Result<ParseCountStatus, ToolError> {
        self.route("parse_count_status", context, || {
            Ok(self.parse_status.clone())
        })
    }

    fn reset_parse_count(&self, context: &ToolContext<'_>) -> Result<ParseCountReset, ToolError> {
        self.route("reset_parse_count", context, || {
            Ok(self.reset_result.clone())
        })
    }

    fn pane_diagnostic(
        &self,
        pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<(i32, String), ToolError> {
        assert_eq!(pane_id, 1101);
        self.route("pane_diagnostic", context, || {
            Ok((7, "test snapshot".into()))
        })
    }

    fn pane_handle(
        &self,
        _pane_id: i32,
        context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError> {
        self.route("pane_handle", context, || Ok(None))
    }

    fn log(&self, _message: &str, context: &ToolContext<'_>) -> Result<(), ToolError> {
        self.route("log", context, || Ok(()))
    }

    fn main_window(&self, context: &ToolContext<'_>) -> Result<MainWindow, ToolError> {
        self.route("main_window", context, || {
            Err(ToolError::new(
                ErrorKind::HostUnavailable,
                "no fake window",
                RetrySafety::SafeToRetry,
            ))
        })
    }

    fn project(&self, context: &ToolContext<'_>) -> Result<ProjectInfo, ToolError> {
        self.route("project", context, || match self.project_error.as_ref() {
            Some(error) => Err(error.clone()),
            None => Ok(self.project.clone()),
        })
    }

    fn symbol(
        &self,
        name: &str,
        location: Option<(&str, i32)>,
        context: &ToolContext<'_>,
    ) -> Result<xcmcp_host_win::SymbolInfo, ToolError> {
        let name = name.to_owned();
        let location = location.map(|(path, lineno)| (path.to_owned(), lineno));
        self.route("symbol", context, || {
            self.symbol_queries.lock().unwrap().push((name, location));
            self.symbol_result.clone()
        })
    }

    fn active_editor(&self, context: &ToolContext<'_>) -> Result<Option<CodeEditor>, ToolError> {
        self.route("active_editor", context, || {
            Ok(Some(CodeEditor {
                file: format!("{}\\main.xc", self.project.directory),
            }))
        })
    }

    fn active_editor_identity(
        &self,
        context: &ToolContext<'_>,
    ) -> Result<Option<EditorIdentity>, ToolError> {
        self.route("active_editor_identity", context, || {
            Ok(self.editor_identity.clone())
        })
    }

    fn goto_function(
        &self,
        _name: &str,
        context: &ToolContext<'_>,
    ) -> Result<GotoFunctionResult, ToolError> {
        self.route("goto_function", context, || {
            Ok(GotoFunctionResult {
                symbol: self.symbol_result.clone().unwrap(),
                moved: true,
            })
        })
    }

    fn build(&self, context: &ToolContext<'_>) -> Result<BuildResult, ToolError> {
        self.route("build", context, || Ok(self.build_result))
    }

    fn editor_text(
        &self,
        _pane_id: i32,
        max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError> {
        let result = self.route("editor_text", context, || {
            let full = self.output_text.lock().unwrap().clone();
            let units = full.encode_utf16().collect::<Vec<_>>();
            let copied = units.len().min(max_chars);
            let text = String::from_utf16(&units[..copied]).unwrap();
            Ok(EditorText {
                text,
                length: units.len() as i32,
                rows: full.lines().count() as i32 + 1,
                truncated: copied < units.len(),
            })
        });
        if self.cancel_after_output {
            context.cancellation.cancel();
        }
        result
    }

    fn active_editor_snapshot(
        &self,
        _max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<Option<EditorSnapshot>, ToolError> {
        self.route("active_editor_snapshot", context, || {
            Ok(Some(EditorSnapshot {
                file: format!("{}\\main.xc", self.project.directory),
                text: "source".into(),
                length: 6,
                rows: 1,
                truncated: false,
            }))
        })
    }

    fn module_info(
        &self,
        _lookup: ModuleLookup<'_>,
        context: &ToolContext<'_>,
    ) -> Result<ModuleInfo, ToolError> {
        self.route("module_info", context, || {
            Ok(ModuleInfo {
                path: "module_demo.h".into(),
                name: "module_demo.h".into(),
                module: "demo".into(),
                author: "tester".into(),
                version: "1.0".into(),
                date: "2026-12-12".into(),
                note: String::new(),
                md5: String::new(),
            })
        })
    }

    fn import_file(
        &self,
        _path: &str,
        _open: bool,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.route("import_file", context, || {
            match self.import_error.as_ref() {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            }
        })
    }

    fn send_menu_command(
        &self,
        command: MenuCommand,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.route("send_menu_command", context, || {
            self.menu_commands.lock().unwrap().push(command);
            if self.cancel_after_menu {
                context.cancellation.cancel();
            }
            Ok(())
        })
    }

    fn post_key_command(
        &self,
        command: KeyCommand,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        self.route("post_key_command", context, || {
            self.key_commands.lock().unwrap().push(command);
            Ok(())
        })
    }
}

struct FakeRuntime {
    status: RuntimeStatus,
    result: ServerActionResult,
    actions: Mutex<Vec<ServerAction>>,
    cancel_after_action: bool,
}

impl FakeRuntime {
    fn new() -> Self {
        Self {
            status: RuntimeStatus {
                running: true,
                port: 19001,
                instance_id: "1234-start".into(),
                pid: 1234,
                log: RuntimeLogStats {
                    pane: false,
                    visible: false,
                    rows: 0,
                    pending: 0,
                    exchanges: 1,
                    lines: 0,
                    dropped: 0,
                },
            },
            result: ServerActionResult {
                ok: true,
                running: true,
                port: 19001,
                instance_id: "1234-start".into(),
                pid: 1234,
            },
            actions: Mutex::new(Vec::new()),
            cancel_after_action: false,
        }
    }
}

impl LiveRuntime for FakeRuntime {
    fn status(&self, context: &ToolContext<'_>) -> Result<RuntimeStatus, ToolError> {
        context.check()?;
        Ok(self.status.clone())
    }

    fn server_action(
        &self,
        action: ServerAction,
        context: &ToolContext<'_>,
    ) -> Result<ServerActionResult, ToolError> {
        context.check()?;
        self.actions.lock().unwrap().push(action);
        if self.cancel_after_action {
            context.cancellation.cancel();
        }
        let mut result = self.result.clone();
        if action == ServerAction::Stop {
            result.running = false;
        }
        Ok(result)
    }
}

fn context(cancellation: &Cancellation) -> ToolContext<'_> {
    ToolContext {
        cancellation,
        deadline: None,
    }
}

fn call_json(
    registry: &LiveTools,
    name: &str,
    arguments: &str,
    cancellation: &Cancellation,
) -> Value {
    let output = registry
        .call_json(name, arguments, &context(cancellation))
        .unwrap();
    serde_json::from_str(&output).unwrap()
}

#[test]
fn typed_status_parse_reset_build_goto_and_runtime_responses_keep_cpp_fields() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let runtime = Arc::new(FakeRuntime::new());
    let tools = LiveTools::with_host_and_runtime(host.clone(), runtime);
    let cancellation = Cancellation::default();

    assert_eq!(
        call_json(&tools, "xc_parse_status", "{}", &cancellation),
        json!({
            "ok": true,
            "count": 2,
            "parsing": true,
            "message": "代码解析中,请稍后!"
        })
    );
    assert_eq!(
        call_json(&tools, "xc_reset_parse_count", "{}", &cancellation),
        json!({
            "ok": true,
            "wrote": true,
            "before": 2,
            "after": 0,
            "ideImage": "ts=69DB26DC,image=597000"
        })
    );
    assert_eq!(
        call_json(&tools, "xc_build", "{}", &cancellation),
        json!({
            "ok": true,
            "status": "dispatched",
            "action": "F7",
            "channel": "PostMessage WM_KEYDOWN/UP",
            "hMainFrame": 0x2222,
            "hwnd": 0x3333,
            "mainFrameIsWindow": true,
            "compiled": null,
            "note": "仅投递 F7，编译结果待确认。xc_get_output 的 checkFailed 为 true 时检查失败；需要验证编译结果请用 xcide_build。"
        })
    );
    assert_eq!(
        call_json(
            &tools,
            "xc_goto_function",
            r#"{"name":"Widget"}"#,
            &cancellation
        ),
        json!({
            "ok": true,
            "symbol_type": 7,
            "lineno": 23,
            "col1": 4,
            "col2": 19,
            "extra1": -2,
            "extra2": 11,
            "name": "Widget",
            "alias": "widget_alias",
            "file": "src/widget.xc",
            "moved": true
        })
    );
}

#[test]
fn dialog_tool_preserves_snapshot_fields_diagnostics_and_cancellation() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();

    assert_eq!(
        call_json(
            &tools,
            "xc_get_dialogs",
            r#"{"maxChars":512}"#,
            &cancellation
        ),
        json!({
            "ok": true,
            "complete": true,
            "pid": 1234,
            "count": 1,
            "truncated": false,
            "dialogs": [{
                "hwnd": "0x123",
                "pid": 1234,
                "className": "#32770",
                "source": "win32",
                "title": "Build failed",
                "text": "Missing file",
                "readable": true,
                "truncated": false
            }],
            "errors": []
        })
    );

    let mut failed_host = FakeHost::new(&project.0.to_string_lossy());
    failed_host.dialog_result = Ok(DialogReadResult {
        ok: false,
        complete: false,
        pid: 1234,
        count: 1,
        truncated: false,
        dialogs: vec![DialogRow {
            hwnd: "0x456".into(),
            pid: 1234,
            class_name: "#32770".into(),
            source: "win32".into(),
            title: String::new(),
            text: String::new(),
            readable: false,
            truncated: false,
            candidate: Some(true),
            error: Some("ui_thread_unavailable".into()),
        }],
        errors: vec![DialogDiagnostic {
            code: "ui_thread_unavailable".into(),
            message: "弹窗不属于已注册的 IDE UI 线程，未跨线程访问控件".into(),
            hwnd: Some("0x456".into()),
        }],
    });
    let failed = LiveTools::with_host(Arc::new(failed_host));
    assert_eq!(
        call_json(&failed, "xc_get_dialogs", "{}", &cancellation),
        json!({
            "ok": false,
            "complete": false,
            "pid": 1234,
            "count": 1,
            "truncated": false,
            "dialogs": [{
                "hwnd": "0x456",
                "pid": 1234,
                "className": "#32770",
                "source": "win32",
                "title": "",
                "text": "",
                "readable": false,
                "truncated": false,
                "candidate": true,
                "error": "ui_thread_unavailable"
            }],
            "errors": [{
                "code": "ui_thread_unavailable",
                "message": "弹窗不属于已注册的 IDE UI 线程，未跨线程访问控件",
                "hwnd": "0x456"
            }]
        })
    );

    let mut cancelled_host = FakeHost::new(&project.0.to_string_lossy());
    cancelled_host.dialog_result = Err(ToolError::new(
        ErrorKind::Cancelled,
        "dialog read cancelled after dispatch began",
        RetrySafety::OutcomeUnknown,
    ));
    let cancelled = LiveTools::with_host(Arc::new(cancelled_host));
    let error = cancelled
        .call_json("xc_get_dialogs", "{}", &context(&cancellation))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
}

#[test]
fn parse_and_build_failures_preserve_host_safety_results() {
    let project = TempDirectory::new();
    let mut fake = FakeHost::new(&project.0.to_string_lossy());
    fake.parse_status.count = None;
    fake.parse_status.writable = false;
    fake.parse_status.block_reason = Some("IDE image is not validated".into());
    fake.reset_result = ParseCountReset {
        wrote: false,
        before: None,
        after: None,
        image_tag: "ts=00000000,image=0".into(),
        block_reason: Some("IDE image is not validated".into()),
    };
    fake.build_result = BuildResult {
        sent: false,
        main_frame_identity: 0x2222,
        hwnd_identity: 0,
        main_frame_is_window: false,
    };
    let host = Arc::new(fake);
    let tools = LiveTools::with_host(host);
    let cancellation = Cancellation::default();

    assert_eq!(
        call_json(&tools, "xc_parse_status", "{}", &cancellation),
        json!({
            "ok": true,
            "count": -1,
            "parsing": false,
            "warning": "解析计数器为负值，异常漂移"
        })
    );
    assert_eq!(
        call_json(&tools, "xc_reset_parse_count", "{}", &cancellation),
        json!({
            "ok": false,
            "wrote": false,
            "error": "拒绝写入宿主内存: IDE image is not validated",
            "ideImage": "ts=00000000,image=0",
            "note": "该工具直接写 IDE 主模块偏移 0x4B83EC，已加映像边界 + VirtualQuery 可写门禁；不匹配时不做任何写入。"
        })
    );
    assert_eq!(
        call_json(&tools, "xc_build", "{}", &cancellation),
        json!({
            "ok": false,
            "status": "failed",
            "action": "F7",
            "channel": "PostMessage WM_KEYDOWN/UP",
            "hMainFrame": 0x2222,
            "hwnd": 0,
            "mainFrameIsWindow": false,
            "compiled": null,
            "error": "主窗口句柄无效，无法投递编译快捷键"
        })
    );
}

#[test]
fn server_actions_use_runtime_state_and_report_cancelled_mutations_as_unknown() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let runtime = Arc::new(FakeRuntime::new());
    let tools = LiveTools::with_host_and_runtime(host, runtime.clone());
    let cancellation = Cancellation::default();

    assert_eq!(
        call_json(&tools, "xc_server", r#"{"action":"status"}"#, &cancellation),
        json!({
            "ok": true,
            "running": true,
            "port": 19001,
            "instanceId": "1234-start",
            "pid": 1234
        })
    );
    assert_eq!(
        call_json(&tools, "xc_server", r#"{"action":"stop"}"#, &cancellation),
        json!({"ok":true,"running":false})
    );
    assert_eq!(
        call_json(&tools, "xc_server", r#"{"action":"start"}"#, &cancellation),
        json!({"ok":true,"running":true})
    );
    assert_eq!(
        runtime.actions.lock().unwrap().as_slice(),
        [
            ServerAction::Status,
            ServerAction::Stop,
            ServerAction::Start
        ]
    );

    let runtime = Arc::new(FakeRuntime {
        cancel_after_action: true,
        ..FakeRuntime::new()
    });
    let tools = LiveTools::with_host_and_runtime(
        Arc::new(FakeHost::new(&project.0.to_string_lossy())),
        runtime,
    );
    let error = tools
        .call_json("xc_server", r#"{"action":"stop"}"#, &context(&cancellation))
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
}

#[cfg(windows)]
#[test]
fn xc_status_composes_live_runtime_and_numeric_host_diagnostics() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host_and_runtime(host.clone(), Arc::new(FakeRuntime::new()));
    let cancellation = Cancellation::default();
    let result = call_json(&tools, "xc_status", "{}", &cancellation);
    let paths = xcmcp_host_win::host_paths().unwrap();

    assert_eq!(result["ver"], 3);
    assert_eq!(result["funSet"], 0x1111);
    assert_eq!(result["hMainFrame"], 0x2222);
    assert_eq!(result["port"], 19001);
    assert_eq!(result["instanceId"], "1234-start");
    assert_eq!(result["pid"], 1234);
    assert_eq!(result["httpRunning"], true);
    assert_eq!(result["toolCount"], 30);
    assert_eq!(result["mcpLogPane"], false);
    assert_eq!(result["mcpLogVisible"], false);
    assert_eq!(result["mcpLogRows"], 0);
    assert_eq!(result["mcpLogPending"], 0);
    assert_eq!(result["mcpLogExchanges"], 1);
    assert_eq!(result["mcpLogLines"], 0);
    assert_eq!(result["mcpLogDropped"], 0);
    assert_eq!(
        result["pluginDir"],
        paths
            .plugin_file
            .parent()
            .unwrap()
            .to_string_lossy()
            .as_ref()
    );
    assert_eq!(result["ideImage"], "ts=69DB26DC,image=597000");
    assert_eq!(host.calls.lock().unwrap().as_slice(), ["diagnostics"]);
}

#[test]
fn project_and_menu_tools_use_typed_dispatcher_calls() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();

    assert_eq!(
        call_json(&tools, "xc_get_project", "{}", &cancellation),
        json!({
            "ok": true,
            "name": "demo",
            "project_file": host.project.file,
            "dir": host.project.directory
        })
    );
    assert_eq!(
        call_json(
            &tools,
            "xc_menu_cmd",
            r#"{"command":"recompile"}"#,
            &cancellation
        ),
        json!({
            "ok": true,
            "command": "recompile",
            "key": "",
            "channel": "XE_MENU_SELECT",
            "menu_id": 0x174,
            "note": "仅投递编译命令。用 xc_get_output 查看检查错误；需要验证编译结果请用 xcide_build。"
        })
    );
    assert_eq!(
        *host.calls.lock().unwrap(),
        vec!["project", "send_menu_command"]
    );
    assert_eq!(
        *host.menu_commands.lock().unwrap(),
        vec![MenuCommand::Rebuild]
    );
    assert_eq!(host.dispatches.load(Ordering::Relaxed), 2);
}

#[test]
fn output_tail_keeps_the_cpp_tail_semantics() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host);
    let cancellation = Cancellation::default();

    let result = call_json(
        &tools,
        "xc_get_output",
        r#"{"tailLines":2,"maxChars":100}"#,
        &cancellation,
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["text"], "second\nthird\n");
    assert_eq!(result["length"], 19);
    assert_eq!(result["checkFailed"], false);
    assert_eq!(result["truncated"], true);
    assert_eq!(result["cleared"], false);
}

#[test]
fn output_keeps_check_failure_even_if_only_the_zero_summary_is_visible() {
    let host = Arc::new(FakeHost::new("demo"));
    *host.output_text.lock().unwrap() = format!(
        "🐞*检查代码失败\n{}编译完成, 耗时 12ms\n错误列表: 错误(0)",
        "progress\n".repeat(250)
    );
    let result = call_json(
        &LiveTools::with_host(host),
        "xc_get_output",
        r#"{"tailLines":1}"#,
        &Cancellation::default(),
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["text"], "错误列表: 错误(0)");
    assert_eq!(result["truncated"], true);
    assert_eq!(result["checkFailed"], true);
}

#[test]
fn output_reads_the_full_pane_before_applying_uncapped_tail_and_unicode_limits() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let full = format!("old\n{}尾😀\n", "line\n".repeat(20_000));
    let full_units = full.encode_utf16().count();
    *host.output_text.lock().unwrap() = full;
    let tools = LiveTools::with_host(host);
    let cancellation = Cancellation::default();

    let result = call_json(
        &tools,
        "xc_get_output",
        r#"{"tailLines":1,"maxChars":0}"#,
        &cancellation,
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["length"], full_units as i64);
    assert_eq!(result["text"], "尾😀\n");

    let result = call_json(
        &tools,
        "xc_get_output",
        r#"{"tailLines":1,"maxChars":-1}"#,
        &cancellation,
    );
    assert_eq!(result["text"], "尾😀\n");

    let unicode = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    *unicode.output_text.lock().unwrap() = "A😀B".into();
    let tools = LiveTools::with_host(unicode);
    let result = call_json(
        &tools,
        "xc_get_output",
        r#"{"tailLines":0,"maxChars":4}"#,
        &cancellation,
    );
    assert_eq!(result["text"], "B");
    assert_eq!(result["text"].as_str().unwrap().as_bytes(), b"B");
}

#[test]
fn output_propagates_cancellation_after_the_full_snapshot_before_tail_work() {
    let project = TempDirectory::new();
    let mut host = FakeHost::new(&project.0.to_string_lossy());
    host.cancel_after_output = true;
    let tools = LiveTools::with_host(Arc::new(host));
    let cancellation = Cancellation::default();

    let error = tools
        .call_json(
            "xc_get_output",
            r#"{"tailLines":1,"maxChars":0}"#,
            &context(&cancellation),
        )
        .unwrap_err();

    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
}

#[test]
fn probe_only_dispatches_confirmed_read_only_panes() {
    let host = Arc::new(FakeHost::new("demo"));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();
    let args =
        json!({"cmd_id":6,"arg0":1101,"allow_unsafe":true,"confirm":"I-UNDERSTAND-THE-RISK"});
    for (field, value) in [
        ("cmd_id", json!(1)),
        ("cmd_id", json!(6.5)),
        ("arg0", json!(1000)),
        ("arg0", json!(-1)),
        ("allow_unsafe", json!(false)),
        ("confirm", json!("")),
    ] {
        let mut bad = args.clone();
        bad[field] = value;
        assert_eq!(
            call_json(&tools, "xc_probe_cmd", &bad.to_string(), &cancellation)["ok"],
            false
        );
    }
    assert!(host.calls.lock().unwrap().is_empty());
    assert_eq!(
        call_json(&tools, "xc_probe_cmd", &args.to_string(), &cancellation),
        json!({"cmd_id":6,"arg0":1101,"ok":true,"unsafe":true,"rc":7,"dump":"test snapshot"})
    );
    assert_eq!(*host.calls.lock().unwrap(), ["pane_diagnostic"]);
}

#[test]
fn probe_types_twenty_and_twenty_one_report_the_measured_payload_and_plugin_event_risk() {
    let tools = LiveTools::new();
    let cancellation = Cancellation::default();
    for id in [20, 21] {
        let error = tools
            .call_json(
                "xc_probe_cmd",
                &format!(r#"{{"cmd_id":{id}}}"#),
                &context(&cancellation),
            )
            .unwrap_err();

        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert!(error.message.contains("enqueue plugin callbacks 13/14"));
        if id == 21 {
            assert!(error.message.contains("null UTF-16 payload"));
        }
    }
}

#[test]
fn symbol_handler_uses_both_lookup_slots_and_maps_complete_record() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();
    let expected = json!({
        "ok": true,
        "symbol_type": 7,
        "lineno": 23,
        "col1": 4,
        "col2": 19,
        "extra1": -2,
        "extra2": 11,
        "name": "Widget",
        "alias": "widget_alias",
        "file": "src/widget.xc"
    });

    assert_eq!(
        call_json(&tools, "xc_symbol", r#"{"name":"Widget"}"#, &cancellation),
        expected
    );
    assert_eq!(
        call_json(
            &tools,
            "xc_symbol",
            r#"{"name":"Widget","path":"src/widget.xc","lineno":37}"#,
            &cancellation
        ),
        expected
    );
    assert_eq!(
        call_json(
            &tools,
            "xc_symbol",
            r#"{"name":"Widget","path":"","lineno":51}"#,
            &cancellation
        ),
        expected
    );
    assert_eq!(
        *host.symbol_queries.lock().unwrap(),
        vec![
            ("Widget".into(), None),
            ("Widget".into(), Some(("src/widget.xc".into(), 37))),
            ("Widget".into(), None),
        ]
    );
}

#[test]
fn symbol_typed_not_found_errors_keep_cpp_lookup_messages() {
    let project = TempDirectory::new();
    let mut fake = FakeHost::new(&project.0.to_string_lossy());
    fake.symbol_result = Err(ToolError::new(
        ErrorKind::OperationFailed,
        "IDE symbol was not found",
        RetrySafety::SafeToRetry,
    ));
    let host = Arc::new(fake);
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();

    for (arguments, expected) in [
        (r#"{"name":"Widget"}"#, "getSymbol 未找到该符号"),
        (
            r#"{"name":"Widget","path":"src/widget.xc","lineno":37}"#,
            "getSymbolEx 未找到匹配符号",
        ),
    ] {
        assert_eq!(
            call_json(&tools, "xc_symbol", arguments, &cancellation),
            json!({"ok": false, "error": expected})
        );
    }
    assert_eq!(
        *host.symbol_queries.lock().unwrap(),
        vec![
            ("Widget".into(), None),
            ("Widget".into(), Some(("src/widget.xc".into(), 37))),
        ]
    );
}

#[test]
fn symbol_without_a_name_preserves_current_file_and_numeric_identity() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();

    for arguments in ["{}", r#"{"name":""}"#] {
        let result = call_json(&tools, "xc_symbol", arguments, &cancellation);
        assert_eq!(
            result,
            json!({
                "ok": true,
                "hint": "不传参数时返回当前编辑器文件；查符号请传 name（可加 path）",
                "current_file": format!("{}\\main.xc", project.0.display()),
                "hEle": 0x4444_u64
            })
        );
    }
    assert_eq!(host.dispatches.load(Ordering::Relaxed), 2);
    assert_eq!(
        host.calls.lock().unwrap().as_slice(),
        ["active_editor_identity", "active_editor_identity"]
    );
    assert!(host.symbol_queries.lock().unwrap().is_empty());
}

#[test]
fn unrelated_symbol_tool_errors_keep_their_kind_and_retry_safety() {
    let project = TempDirectory::new();
    let cancellation = Cancellation::default();

    for expected in [
        ToolError::new(
            ErrorKind::Cancelled,
            "symbol lookup cancelled",
            RetrySafety::OutcomeUnknown,
        ),
        ToolError::new(
            ErrorKind::OperationFailed,
            "a different operation failed",
            RetrySafety::NotRetryable,
        ),
    ] {
        let mut fake = FakeHost::new(&project.0.to_string_lossy());
        fake.symbol_result = Err(expected.clone());
        let tools = LiveTools::with_host(Arc::new(fake));

        assert_eq!(
            tools
                .call_json("xc_symbol", r#"{"name":"Widget"}"#, &context(&cancellation))
                .unwrap_err(),
            expected
        );
    }
}

#[test]
fn a_missing_import_dispatcher_does_not_erase_a_created_file() {
    let project = TempDirectory::new();
    let mut fake = FakeHost::new(&project.0.to_string_lossy());
    fake.import_error = Some(ToolError::new(
        ErrorKind::HostUnavailable,
        "IDE UI-thread dispatcher is not installed",
        RetrySafety::SafeToRetry,
    ));
    let host = Arc::new(fake);
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();

    let result = call_json(
        &tools,
        "xc_new_file",
        r#"{"name":"fresh","type":"xh"}"#,
        &cancellation,
    );
    assert_eq!(result["ok"], true);
    assert_eq!(result["imported"], false);
    let path = project.0.join("fresh.xh");
    assert!(path.is_file());
    assert_eq!(&std::fs::read(path).unwrap()[..3], &[0xef, 0xbb, 0xbf]);
    assert_eq!(
        host.calls.lock().unwrap().as_slice(),
        ["project", "import_file"]
    );
}

#[test]
fn editor_set_keeps_the_cpp_result_fields() {
    let project = TempDirectory::new();
    let path = project.0.join("main.xc");
    std::fs::write(&path, "old\n").unwrap();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host);
    let cancellation = Cancellation::default();

    let result = call_json(
        &tools,
        "xc_editor_set",
        &json!({"path":path.to_string_lossy(),"text":"new\n"}).to_string(),
        &cancellation,
    );
    assert_eq!(
        result,
        json!({
            "ok": true,
            "file": path.to_string_lossy(),
            "length": 4,
            "channel": "disk",
            "note": "已直接写盘并保持原编码；IDE 内需重新打开该文件或重启才读到新内容。不使用编辑器内存写，因为 XEdit_SetText 会多插入一个字符（已实测）。"
        })
    );
    assert_eq!(std::fs::read_to_string(path).unwrap(), "new\n");
}

#[test]
fn editor_set_applies_source_defaults_only_to_files_that_could_not_be_opened() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host);
    let cancellation = Cancellation::default();
    let mut with_bom_and_crlf = vec![0xef, 0xbb, 0xbf];
    with_bom_and_crlf.extend_from_slice(b"new\r\n");
    let mut with_bom = vec![0xef, 0xbb, 0xbf];
    with_bom.extend_from_slice(b"new\n");

    let cases = [
        ("existing-empty.xc", Some(&b""[..]), None, &b"new\n"[..]),
        ("missing.xc", None, None, &with_bom_and_crlf[..]),
        (
            "empty-override.xh",
            Some(&b""[..]),
            Some(true),
            &with_bom[..],
        ),
        ("missing-override.cpp", None, Some(false), &b"new\r\n"[..]),
        (
            "existing-encoded.cc",
            Some(&b"\xef\xbb\xbfold\r\n"[..]),
            None,
            &with_bom_and_crlf[..],
        ),
    ];

    for (name, initial, bom, expected) in cases {
        let path = project.0.join(name);
        if let Some(initial) = initial {
            std::fs::write(&path, initial).unwrap();
        }
        let mut arguments = json!({"path":path.to_string_lossy(),"text":"new\n"});
        if let Some(bom) = bom {
            arguments["bom"] = json!(bom);
        }

        let result = call_json(
            &tools,
            "xc_editor_set",
            &arguments.to_string(),
            &cancellation,
        );

        assert_eq!(result["ok"], true, "{name}");
        assert_eq!(std::fs::read(path).unwrap(), expected, "{name}");
    }
}

#[test]
fn list_functions_scans_utf8_source_and_accepts_cancellation_only_context() {
    let project = TempDirectory::new();
    let source = project.0.join("functions.xc");
    let mut bytes = vec![0xef, 0xbb, 0xbf];
    bytes.extend_from_slice("函数 foo()\r\n函数 bar()\r\n".as_bytes());
    std::fs::write(&source, bytes).unwrap();
    let tools = LiveTools::new();
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };

    let output = tools
        .call_json(
            "xc_list_functions",
            &json!({"root":project.0.to_string_lossy()}).to_string(),
            &context,
        )
        .unwrap();
    let result: Value = serde_json::from_str(&output).unwrap();

    assert_eq!(
        result,
        json!({
            "ok": true,
            "root": project.0.to_string_lossy(),
            "count": 2,
            "files_scanned": 1,
            "functions": [
                {"name":"foo","file":"functions.xc","line":1},
                {"name":"bar","file":"functions.xc","line":2}
            ]
        })
    );
}

#[test]
fn project_lookup_cancellation_is_not_rewritten_as_host_unavailable() {
    let project = TempDirectory::new();
    let mut fake = FakeHost::new(&project.0.to_string_lossy());
    fake.project_error = Some(ToolError::new(
        ErrorKind::Cancelled,
        "operation cancelled",
        RetrySafety::OutcomeUnknown,
    ));
    let host = Arc::new(fake);
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();
    let context = context(&cancellation);

    let error = tools
        .call_json(
            "xc_module_add",
            r#"{"file":"module_test.h","name":"test"}"#,
            &context,
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
    assert_eq!(host.calls.lock().unwrap().as_slice(), ["project"]);
}

#[test]
fn scoped_path_propagates_project_snapshot_errors_other_than_host_unavailable() {
    let project = TempDirectory::new();
    for kind in [
        ErrorKind::Cancelled,
        ErrorKind::TimedOut,
        ErrorKind::OperationFailed,
    ] {
        let mut fake = FakeHost::new(&project.0.to_string_lossy());
        fake.project_error = Some(ToolError::new(
            kind,
            "project snapshot failed",
            RetrySafety::OutcomeUnknown,
        ));
        let host = Arc::new(fake);
        let tools = LiveTools::with_host(host.clone());
        let cancellation = Cancellation::default();
        let path = project.0.join("scoped.xc");

        let error = tools
            .call_json(
                "xc_editor_set",
                &json!({"path":path.to_string_lossy(),"text":"new\n"}).to_string(),
                &context(&cancellation),
            )
            .unwrap_err();

        assert_eq!(error.kind, kind);
        assert_eq!(error.message, "project snapshot failed");
        assert_eq!(host.calls.lock().unwrap().as_slice(), ["project"]);
        assert!(!path.exists());
    }
}

#[test]
fn cancellation_after_a_queued_menu_command_is_outcome_unknown() {
    let project = TempDirectory::new();
    let mut fake = FakeHost::new(&project.0.to_string_lossy());
    fake.cancel_after_menu = true;
    let host = Arc::new(fake);
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };

    let error = tools.call_json("xc_save_all", "{}", &context).unwrap_err();
    assert_eq!(error.kind, ErrorKind::Cancelled);
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
    assert_eq!(
        *host.menu_commands.lock().unwrap(),
        vec![MenuCommand::SaveAll]
    );
}

#[test]
fn module_project_edits_preserve_existing_xml_and_decode_names() {
    let project = TempDirectory::new();
    let project_file = project.0.join("demo.xcproj");
    std::fs::write(
        &project_file,
        concat!(
            "<project><modules>\n",
            "<item path=\"module_base.h\" name=\"base\"><metadata keep=\"yes\"/></item>\n",
            "</modules></project>"
        ),
    )
    .unwrap();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host);
    let cancellation = Cancellation::default();

    let added = call_json(
        &tools,
        "xc_module_add",
        &json!({
            "file": "module_new.h",
            "name": "new",
            "project": project_file.to_string_lossy()
        })
        .to_string(),
        &cancellation,
    );
    assert_eq!(added["ok"], true);
    let xml = std::fs::read_to_string(&project_file).unwrap();
    assert!(xml.contains("<metadata keep=\"yes\"/>"));
    assert!(xml.contains("path=\"module_new.h\" name=\"new\""));

    let encoded_project = project.0.join("encoded.xcproj");
    std::fs::write(
        &encoded_project,
        "<project><modules><item path=\"nested/a&amp;b.h\" name=\"M&amp;N\" /></modules></project>",
    )
    .unwrap();
    let removed = call_json(
        &tools,
        "xc_module_remove",
        &json!({
            "name": "M&N",
            "project": encoded_project.to_string_lossy()
        })
        .to_string(),
        &cancellation,
    );
    assert_eq!(removed["ok"], true);
    assert_eq!(removed["removed"], true);
    assert_eq!(removed["file"], "a&b.h");
    assert!(!std::fs::read_to_string(encoded_project)
        .unwrap()
        .contains("<item"));
}

#[test]
fn explicit_non_xcproj_module_path_is_not_replaced_with_the_active_project() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();
    let error = tools
        .call_json(
            "xc_module_add",
            &json!({
                "file": "module_new.h",
                "project": project.0.to_string_lossy()
            })
            .to_string(),
            &context(&cancellation),
        )
        .unwrap_err();

    assert_eq!(error.kind, ErrorKind::OperationFailed);
    assert!(host.calls.lock().unwrap().is_empty());
}
