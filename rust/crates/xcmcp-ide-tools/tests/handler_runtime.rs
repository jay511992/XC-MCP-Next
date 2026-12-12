use serde_json::{json, Value};
use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;
use xcmcp_core::{Cancellation, ErrorKind, RetrySafety, ToolContext, ToolError, ToolRegistry};
use xcmcp_host_win::{
    CodeEditor, EditorSnapshot, EditorText, HostContext, HostElement, KeyCommand, MainWindow,
    MenuCommand, ModuleInfo, ModuleLookup, ProjectInfo,
};
use xcmcp_ide_tools::LiveTools;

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
    dispatches: AtomicUsize,
    calls: Mutex<Vec<String>>,
    menu_commands: Mutex<Vec<MenuCommand>>,
    key_commands: Mutex<Vec<KeyCommand>>,
    import_error: Option<ToolError>,
    cancel_after_menu: bool,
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
            dispatches: AtomicUsize::new(0),
            calls: Mutex::new(Vec::new()),
            menu_commands: Mutex::new(Vec::new()),
            key_commands: Mutex::new(Vec::new()),
            import_error: None,
            cancel_after_menu: false,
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

    fn editor_text(
        &self,
        _pane_id: i32,
        _max_chars: usize,
        context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError> {
        self.route("editor_text", context, || {
            Ok(EditorText {
                text: "first\nsecond\nthird\n".into(),
                length: 19,
                rows: 4,
                truncated: false,
            })
        })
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

fn context(cancellation: &Cancellation) -> ToolContext<'_> {
    ToolContext {
        cancellation,
        deadline: Some(Instant::now() + std::time::Duration::from_secs(2)),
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
            "note": "已投递，编译异步进行；用 xc_get_output 读结果"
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
    assert_eq!(result["cleared"], false);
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
fn symbol_requests_without_a_name_remain_host_unavailable() {
    let project = TempDirectory::new();
    let host = Arc::new(FakeHost::new(&project.0.to_string_lossy()));
    let tools = LiveTools::with_host(host.clone());
    let cancellation = Cancellation::default();

    for arguments in ["{}", r#"{"name":""}"#] {
        let error = tools
            .call_json("xc_symbol", arguments, &context(&cancellation))
            .unwrap_err();
        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert!(error.message.contains("hEle"));
    }
    assert_eq!(host.dispatches.load(Ordering::Relaxed), 0);
    assert!(host.calls.lock().unwrap().is_empty());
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
