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

fn sha256_hex(bytes: &[u8]) -> String {
    ring::digest::digest(&ring::digest::SHA256, bytes)
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn empty_stored_zip(name: &str) -> Vec<u8> {
    let name = name.as_bytes();
    let mut archive = Vec::new();

    archive.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
    archive.extend_from_slice(&20u16.to_le_bytes());
    archive.extend_from_slice(&(1u16 << 11).to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&[0; 4]);
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&(name.len() as u16).to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(name);

    let central_offset = archive.len();
    archive.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
    archive.extend_from_slice(&20u16.to_le_bytes());
    archive.extend_from_slice(&20u16.to_le_bytes());
    archive.extend_from_slice(&(1u16 << 11).to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&[0; 4]);
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&(name.len() as u16).to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(&0u32.to_le_bytes());
    archive.extend_from_slice(name);

    let central_size = archive.len() - central_offset;
    archive.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive.extend_from_slice(&1u16.to_le_bytes());
    archive.extend_from_slice(&1u16.to_le_bytes());
    archive.extend_from_slice(&(central_size as u32).to_le_bytes());
    archive.extend_from_slice(&(central_offset as u32).to_le_bytes());
    archive.extend_from_slice(&0u16.to_le_bytes());
    archive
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
    assert!(captured.get("exe").is_none());
    assert!(captured.get("created").is_none());
    assert!(latest.get("exe").is_none());
    assert!(latest.get("created").is_none());
}

#[test]
fn explicitly_permitted_fixture_installation_write_matches_cpp_path_rules() {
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
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(std::fs::read(protected).unwrap(), b"replacement");
}

#[test]
fn editor_and_archive_writes_fail_without_existing_output_parents() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "missing-output-parents");
    let input = temporary.path().join("replacement.txt");
    std::fs::write(&input, "replacement").unwrap();
    let archive = project.parent().unwrap().join("empty.zip");
    std::fs::write(&archive, empty_stored_zip("member.txt")).unwrap();
    let tools = registry(&project, &install);

    let editor_parent = project.parent().unwrap().join("missing-editor-parent");
    let editor = call(
        &tools,
        "xcide_editor_write",
        json!({
            "path": editor_parent.join("notes.txt"),
            "input_file": input,
            "workspace_ide": install,
        }),
    );
    assert_eq!(editor["ok"], false, "{editor}");
    assert!(!editor_parent.exists());

    let archive_parent = project.parent().unwrap().join("missing-archive-parent");
    let exported = call(
        &tools,
        "xcide_archive_export",
        json!({
            "path": archive,
            "member": "member.txt",
            "output": archive_parent.join("member.txt"),
            "workspace_ide": install,
        }),
    );
    assert_eq!(exported["ok"], false, "{exported}");
    assert!(!archive_parent.exists());
}

#[test]
fn project_load_and_save_use_xml_line_normalization_and_attribute_values() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "xml-roundtrip");
    std::fs::write(
        &project,
        concat!(
            "<project name=\"xml-roundtrip\" marker=\"a\r\nb\rc&#13;d\tq\">",
            "<note>one\r\ntwo\rthree&#13;end<![CDATA[raw\r\nline\rlast]]></note>",
            "<vc config=\"Debug\" platform=\"x64\"><setting>",
            "<config name=\"Debug\"><x64><common type=\"exe\" debug=\"1\"/>",
            "<out name=\"xml-roundtrip\"/></x64></config></setting></vc>",
            "<codeExpand><item file=\"main.xc\" state=\"1,\"/></codeExpand></project>"
        ),
    )
    .unwrap();
    let tools = registry(&project, &install);

    let saved = call(
        &tools,
        "xcide_project_config_set",
        json!({"configuration": "Debug", "platform": "x64", "workspace_ide": install}),
    );
    assert_eq!(saved["ok"], true, "{saved}");
    let bytes = std::fs::read(&project).unwrap();
    let serialized = String::from_utf8(bytes).unwrap();
    assert!(
        serialized.contains("marker=\"a b c&#13;d q\""),
        "{serialized}"
    );
    assert!(
        serialized.contains("<note>one&#10;two&#10;three&#13;endraw&#10;line&#10;last</note>"),
        "{serialized}"
    );

    let reloaded = call(
        &tools,
        "xcide_project_open",
        json!({"project_file": project, "workspace_ide": install}),
    );
    assert_eq!(reloaded["ok"], true, "{reloaded}");
}

#[test]
fn native_project_new_and_example_copy_commit_history_and_undo() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    let template_dir =
        install.join("data/template/项目模板/炫语言/空白窗口程序/空白窗口程序/project");
    let example_dir = install.join("data/示例/Example");
    std::fs::create_dir_all(&template_dir).unwrap();
    std::fs::create_dir_all(&example_dir).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    fixture_project(&template_dir, "template");
    fixture_project(&example_dir, "Example");
    let active_project = fixture_project(temporary.path(), "history-host-project");

    let host = Arc::new(NativeWorkspaceHost::new(Arc::new(TestHost {
        project: active_project.to_string_lossy().into_owned(),
    })));
    let tools = WorkspaceTools::new(host.clone());
    let project_parent = temporary.path().join("new-projects");
    let created = call(
        &tools,
        "xcide_project_new",
        json!({
            "name": "Created",
            "directory": project_parent,
            "configuration": "Debug",
            "platform": "x64",
            "workspace_ide": install,
        }),
    );
    assert_eq!(created["ok"], true, "{created}");
    let created_project = std::path::PathBuf::from(created["project_file"].as_str().unwrap());
    assert!(created_project.is_file());
    assert!(
        project_parent.is_dir(),
        "project_new creates its destination tree"
    );

    let example_parent = temporary.path().join("copied-examples");
    let copied = call(
        &tools,
        "xcide_example_copy",
        json!({
            "example_id": "Example/Example.xcproj",
            "name": "Copied",
            "directory": example_parent,
            "workspace_ide": install,
        }),
    );
    assert_eq!(copied["ok"], true, "{copied}");
    let copied_project = std::path::PathBuf::from(copied["project_file"].as_str().unwrap());
    assert!(copied_project.is_file());
    assert!(
        example_parent.is_dir(),
        "example_copy creates its destination tree"
    );

    let status = call(&tools, "xcide_session_status", json!({}));
    assert_eq!(status["ok"], true, "{status}");
    assert_eq!(status["project"], copied_project.to_string_lossy().as_ref());
    assert_eq!(status["cursor"], 2);
    let history = call(&tools, "xcide_session_history", json!({}));
    assert_eq!(history["ok"], true, "{history}");
    let entries = history["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(
        entries[0]["project"],
        created_project.to_string_lossy().as_ref()
    );
    assert_eq!(
        entries[1]["project"],
        copied_project.to_string_lossy().as_ref()
    );
    assert_eq!(entries[1]["current"], true);

    let isolated = call(
        &tools,
        "xcide_session_status",
        json!({"workspace_session": "isolated"}),
    );
    assert_eq!(isolated["ok"], true, "{isolated}");
    assert_eq!(isolated["project"], Value::Null);
    assert_eq!(isolated["cursor"], 0);

    let dry_run_parent = temporary.path().join("dry-run-projects");
    let dry_run = call(
        &tools,
        "xcide_project_new",
        json!({
            "name": "Planned",
            "directory": dry_run_parent,
            "configuration": "Debug",
            "platform": "x64",
            "dry_run": true,
            "workspace_ide": install,
        }),
    );
    assert_eq!(dry_run["ok"], true, "{dry_run}");
    assert!(!dry_run_parent.exists());
    let duplicate = call(
        &tools,
        "xcide_project_new",
        json!({
            "name": "Created",
            "directory": project_parent,
            "configuration": "Debug",
            "platform": "x64",
            "workspace_ide": install,
        }),
    );
    assert_eq!(duplicate["ok"], false, "{duplicate}");
    let missing_example = call(
        &tools,
        "xcide_example_copy",
        json!({
            "example_id": "Missing/Missing.xcproj",
            "name": "NotCopied",
            "directory": example_parent,
            "workspace_ide": install,
        }),
    );
    assert_eq!(missing_example["ok"], false, "{missing_example}");
    let unchanged = call(&tools, "xcide_session_history", json!({}));
    assert_eq!(unchanged["entries"], history["entries"]);

    let undone = call(&tools, "xcide_session_undo", json!({}));
    assert_eq!(undone["ok"], true, "{undone}");
    assert_eq!(
        undone["project"],
        created_project.to_string_lossy().as_ref()
    );
    assert_eq!(undone["cursor"], 1);
    host.shutdown().unwrap();
}

#[test]
fn default_session_uses_the_active_project_for_module_and_relative_editor_calls() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir_all(install.join("data/XC-Module")).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    std::fs::write(
        install.join("data/XC-Module/module_fixture.h"),
        "//@模块名称 示例模块\n//@模块信息结束\n",
    )
    .unwrap();
    let project = fixture_project(temporary.path(), "default-active-project");
    std::fs::write(
        &project,
        concat!(
            "<project name=\"default-active-project\"><modules>",
            "<item path=\"module_fixture.h\" name=\"Fixture\"/>",
            "</modules><vc config=\"Debug\" platform=\"x64\"><setting>",
            "<config name=\"Debug\"><x64><common type=\"exe\" debug=\"1\"/>",
            "<out name=\"default-active-project\"/></x64></config></setting></vc>",
            "<codeExpand><item file=\"main.xc\" state=\"1,\"/></codeExpand></project>"
        ),
    )
    .unwrap();
    let input = temporary.path().join("replacement.txt");
    std::fs::write(&input, "updated").unwrap();
    let tools = registry(&project, &install);

    let modules = call(
        &tools,
        "xcide_module_list",
        json!({"project_only": true, "workspace_ide": install}),
    );
    assert_eq!(modules["ok"], true, "{modules}");
    assert_eq!(modules["modules"][0]["in_project"], true);

    let relative = call(
        &tools,
        "xcide_editor_write",
        json!({
            "path": "nested/../written.txt",
            "input_file": input,
            "workspace_ide": install,
        }),
    );
    assert_eq!(relative["ok"], true, "{relative}");
    assert_eq!(
        std::fs::read(project.parent().unwrap().join("written.txt")).unwrap(),
        b"updated"
    );

    let removed = call(
        &tools,
        "xcide_module_remove",
        json!({"module_file": "module_fixture.h", "workspace_ide": install}),
    );
    assert_eq!(removed["ok"], true, "{removed}");
    assert_eq!(removed["removed"], true);
    let project_bytes = std::fs::read(&project).unwrap();
    assert!(!String::from_utf8_lossy(&project_bytes).contains("module_fixture.h"));
}

#[test]
fn process_dry_runs_return_cpp_operation_plans_before_filesystem_or_owner_checks() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let host = NativeWorkspaceHost::new(Arc::new(TestHost {
        project: String::new(),
    }));
    let project = fixture_project(temporary.path(), "dry-run-selected-project");
    let absent_exe = temporary.path().join("not-created.exe");
    let absent_scenario = temporary.path().join("not-created.json");
    let output = temporary.path().join("must-not-exist");
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };

    for (tool, operation, extra) in [
        ("xcide_build", "build", json!({})),
        (
            "xcide_runtime_run",
            "runtime_run",
            json!({"exe": absent_exe, "output": output}),
        ),
        (
            "xcide_runtime_test",
            "runtime_test",
            json!({"exe": absent_exe, "scenario": absent_scenario, "output": output}),
        ),
        (
            "xcide_ide_call",
            "ide_call",
            json!({"instance": temporary.path().join("unowned"), "tool": "xc_status"}),
        ),
    ] {
        let mut arguments = extra.as_object().unwrap().clone();
        arguments.insert("dry_run".into(), Value::Bool(true));
        let arguments = Value::Object(arguments);
        let result = host
            .execute(
                xcmcp_workspace::WorkspaceRequest {
                    tool,
                    arguments: &arguments,
                    session: "default",
                    project: Some(project.to_str().unwrap()),
                    workspace_ide: Some(install.to_str().unwrap()),
                    dry_run: true,
                },
                &context,
            )
            .unwrap();
        assert_eq!(result["operation"], operation, "{tool}: {result}");
        assert_eq!(result["project"], project.to_string_lossy().as_ref());
        assert_eq!(result["dry_run"], true);
    }
    assert!(!output.exists());

    let invalid_project = temporary.path().join("invalid-selected-project.xcproj");
    std::fs::write(&invalid_project, b"<project>broken</missing>").unwrap();
    let arguments = json!({"dry_run": true});
    let error = host
        .execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_build",
                arguments: &arguments,
                session: "default",
                project: Some(invalid_project.to_str().unwrap()),
                workspace_ide: Some(install.to_str().unwrap()),
                dry_run: true,
            },
            &context,
        )
        .unwrap_err();
    assert_eq!(error.kind, ErrorKind::InvalidInput);
    host.shutdown().unwrap();
}

#[test]
fn preview_fingerprint_includes_ambiguous_executable_candidates() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project_root = temporary.path().join("project-root");
    std::fs::create_dir(&project_root).unwrap();
    let project = fixture_project(&project_root, "preview-candidates");
    let root = temporary.path().join("preview-output");
    std::fs::write(project_root.join("first.exe"), b"not a PE").unwrap();
    std::fs::write(project_root.join("second.exe"), b"not a PE").unwrap();
    let tools = registry(&project, &install);

    let two = call(
        &tools,
        "xcide_preview_capture",
        json!({
            "recipe": "executable",
            "root_dir": root,
            "workspace_ide": install,
        }),
    );
    assert_eq!(two["ok"], true, "{two}");
    assert_eq!(
        two["warnings"][0],
        "Expected one unambiguous executable; found 2"
    );

    std::fs::write(project_root.join("third.exe"), b"not a PE").unwrap();
    let three = call(
        &tools,
        "xcide_preview_capture",
        json!({
            "recipe": "executable",
            "root_dir": root,
            "workspace_ide": install,
        }),
    );
    assert_eq!(three["ok"], true, "{three}");
    assert_eq!(
        three["warnings"][0],
        "Expected one unambiguous executable; found 3"
    );
    assert_ne!(two["fingerprint"], three["fingerprint"]);
    assert_eq!(three["cached"], false);
}

#[test]
fn preview_latest_discovers_a_cpp_index_keyed_by_lowercased_project_path() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "preview-existing-index");
    let root = temporary.path().join("existing-preview");
    std::fs::create_dir(&root).unwrap();
    let resolved_project = std::fs::canonicalize(&project)
        .unwrap()
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_owned();
    let key = format!("{}|project", resolved_project.to_lowercase());
    let index_name = ring::digest::digest(&ring::digest::SHA256, key.as_bytes())
        .as_ref()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    std::fs::write(
        root.join(format!("{index_name}.json")),
        r#"{"status":"ok","source":"cpp-index"}"#,
    )
    .unwrap();
    let latest = call(
        &registry(&project, &install),
        "xcide_preview_latest",
        json!({
            "target_project": project,
            "root_dir": root,
            "workspace_ide": install,
        }),
    );
    assert_eq!(latest["ok"], true, "{latest}");
    assert_eq!(latest["source"], "cpp-index");
}

#[test]
fn preview_capture_reuses_and_invalidates_a_cpp_fingerprint_with_entrypoints() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let project = fixture_project(temporary.path(), "preview-compatible-entrypoint");
    let root = temporary.path().join("cpp-preview-index");
    std::fs::create_dir(&root).unwrap();

    let project_bytes = std::fs::read(&project).unwrap();
    let entrypoint = std::fs::read(project.parent().unwrap().join("main.xc")).unwrap();
    assert!(!entrypoint.is_empty());
    let mut fingerprint_input = project_bytes;
    fingerprint_input.extend_from_slice(b"|project");
    fingerprint_input.extend_from_slice(sha256_hex(&entrypoint).as_bytes());
    let cpp_fingerprint = sha256_hex(&fingerprint_input);

    let resolved_project = std::fs::canonicalize(&project)
        .unwrap()
        .to_string_lossy()
        .trim_start_matches("\\\\?\\")
        .to_owned();
    let index_key = format!("{}|project", resolved_project.to_lowercase());
    let index_name = sha256_hex(index_key.as_bytes());
    std::fs::write(
        root.join(format!("{index_name}.json")),
        json!({
            "status": "ok",
            "source": "cpp-compatible-index",
            "fingerprint": cpp_fingerprint,
        })
        .to_string(),
    )
    .unwrap();

    let tools = registry(&project, &install);
    let latest = call(
        &tools,
        "xcide_preview_latest",
        json!({"target_project": project, "root_dir": root, "workspace_ide": install}),
    );
    assert_eq!(latest["ok"], true, "{latest}");
    assert_eq!(latest["source"], "cpp-compatible-index");
    assert_eq!(latest["fingerprint"], cpp_fingerprint);

    let reused = call(
        &tools,
        "xcide_preview_capture",
        json!({"target_project": project, "root_dir": root, "workspace_ide": install}),
    );
    assert_eq!(reused["ok"], true, "{reused}");
    assert_eq!(reused["cached"], true);
    assert_eq!(reused["source"], "cpp-compatible-index");

    std::fs::write(
        project.parent().unwrap().join("main.xc"),
        "main()\nchanged\n",
    )
    .unwrap();
    let refreshed = call(
        &tools,
        "xcide_preview_capture",
        json!({"target_project": project, "root_dir": root, "workspace_ide": install}),
    );
    assert_eq!(refreshed["ok"], true, "{refreshed}");
    assert_eq!(refreshed["cached"], false);
    assert_ne!(refreshed["fingerprint"], cpp_fingerprint);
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
fn private_ide_dry_run_plans_do_not_write_installation_paths() {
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
    assert_eq!(
        plan["directory"],
        install
            .join("data/private-instance")
            .to_string_lossy()
            .replace('/', "\\")
    );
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
#[allow(clippy::zombie_processes)] // This fixture must exit while its child keeps the inherited pipes open.
fn native_pipe_holding_descendant_fixture() {
    if std::env::args().any(|argument| argument == "native_pipe_holding_descendant_fixture") {
        let descendant = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "native_pipe_grandchild_fixture", "--nocapture"])
            .env("XCMCP_PIPE_HOLDER_FIXTURE", "1")
            .spawn()
            .unwrap();
        drop(descendant);
    }
}

#[cfg(windows)]
#[test]
fn native_pipe_grandchild_fixture() {
    if std::env::var_os("XCMCP_PIPE_HOLDER_FIXTURE").is_some() {
        std::thread::sleep(std::time::Duration::from_secs(15));
    }
}

#[cfg(windows)]
#[test]
fn runtime_terminates_pipe_holding_descendants_after_the_root_exits() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let command = std::env::current_exe().unwrap();
    let concrete = NativeWorkspaceHost::new(Arc::new(TestHost {
        project: String::new(),
    }));
    let cancellation = Cancellation::default();
    let context = ToolContext {
        cancellation: &cancellation,
        deadline: None,
    };
    let args = json!({
        "exe": command,
        "arguments": ["--exact", "native_pipe_holding_descendant_fixture", "--nocapture"],
        "output": temporary.path().join("descendant-output"),
        "timeout": 10,
        "expected_exit_code": 0,
    });
    let started = std::time::Instant::now();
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
    assert!(
        started.elapsed() < std::time::Duration::from_secs(3),
        "runtime readers waited for a descendant: {:?}",
        started.elapsed()
    );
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
fn native_runtime_cancel_fixture() {
    if let Some(directory) = std::env::var_os("CLI_ANYTHING_XCIDE_TEST_DIR") {
        let directory = Path::new(&directory);
        std::fs::write(directory.join("started"), b"ready").unwrap();
        std::thread::sleep(std::time::Duration::from_secs(30));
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

#[cfg(windows)]
#[test]
fn cancelled_runtime_scenario_joins_its_output_readers() {
    let temporary = tempdir().unwrap();
    let install = temporary.path().join("ide");
    std::fs::create_dir(&install).unwrap();
    std::fs::write(install.join("炫彩IDE.exe"), b"fixture").unwrap();
    let command = std::env::current_exe().unwrap();
    let scenario = temporary.path().join("cancel-scenario.json");
    std::fs::write(
        &scenario,
        r#"{"version":1,"steps":[{"action":"assert_debug","contains":"never emitted","timeout":30},{"action":"wait_exit","timeout":30}]}"#,
    )
    .unwrap();
    let output = temporary.path().join("cancel-output");
    let host = Arc::new(NativeWorkspaceHost::new(Arc::new(TestHost {
        project: String::new(),
    })));
    let cancellation = Arc::new(Cancellation::default());
    let running_host = host.clone();
    let running_cancellation = cancellation.clone();
    let install_text = install.to_string_lossy().into_owned();
    let scenario_text = scenario.to_string_lossy().into_owned();
    let command_text = command.to_string_lossy().into_owned();
    let output_text = output.to_string_lossy().into_owned();
    let (completed_tx, completed_rx) = std::sync::mpsc::channel();
    let runner = std::thread::spawn(move || {
        let args = json!({
            "scenario": scenario_text,
            "exe": command_text,
            "arguments": ["--exact", "native_runtime_cancel_fixture", "--nocapture"],
            "output": output_text,
            "timeout": 60,
        });
        let context = ToolContext {
            cancellation: &running_cancellation,
            deadline: None,
        };
        let result = running_host.execute(
            xcmcp_workspace::WorkspaceRequest {
                tool: "xcide_runtime_test",
                arguments: &args,
                session: "default",
                project: None,
                workspace_ide: Some(&install_text),
                dry_run: false,
            },
            &context,
        );
        completed_tx.send(result).unwrap();
    });

    let started = std::time::Instant::now();
    let mut marker_found = false;
    while !marker_found && started.elapsed() < std::time::Duration::from_secs(10) {
        marker_found = std::fs::read_dir(&output)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(Result::ok)
            .any(|entry| entry.path().join("started").is_file());
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    if marker_found {
        cancellation.cancel();
    }
    let result = completed_rx.recv_timeout(std::time::Duration::from_secs(5));
    if result.is_err() {
        let _ = host.shutdown();
    }
    let result = result.expect("cancelled runtime scenario did not join its readers");
    runner.join().unwrap();
    let error = result.unwrap_err();
    assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
    host.shutdown().unwrap();
}
