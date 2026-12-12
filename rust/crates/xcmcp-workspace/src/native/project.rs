use super::assets;
use super::xml::{parse_xml, XmlNode};
use super::{
    assert_not_install_write, bool_arg, canonical_path, copy_tree, files, generic_path, invalid,
    is_within, lower, number_arg, operation, path_from_text, path_text, read_bytes, read_text,
    same_path, sha256, str_arg, unique, valid_name, verify_file_unchanged, write_atomic, Call,
    MAX_FILE_BYTES,
};
use crate::encoding::TextDocument;
use serde_json::{json, Map, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError};

#[derive(Clone, Debug)]
pub(super) struct Project {
    pub file: PathBuf,
    pub original: Vec<u8>,
    pub root: XmlNode,
}

impl Project {
    pub fn load(file: &Path, context: &ToolContext<'_>) -> Result<Self, ToolError> {
        context.check()?;
        let file = canonical_path(file)?;
        if !file
            .extension()
            .and_then(|extension| extension.to_str())
            .is_some_and(|extension| extension.eq_ignore_ascii_case("xcproj"))
        {
            return Err(invalid("Invalid native project file extension"));
        }
        let original = read_bytes(&file, MAX_FILE_BYTES)?;
        let root = parse_xml(&original, false)?;
        if root.tag != "project" {
            return Err(invalid(format!(
                "Invalid native project: {}",
                path_text(&file)
            )));
        }
        context.check()?;
        Ok(Self {
            file,
            original,
            root,
        })
    }

    pub fn info(&self, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let directory = self
            .file
            .parent()
            .ok_or_else(|| operation("Project has no directory"))?;
        let mut result = json!({
            "project_file": path_text(&self.file),
            "directory": path_text(directory),
            "name": self.root.attr_or("name", self.file.file_stem().and_then(|name| name.to_str()).unwrap_or("")),
        });
        let vc = self.root.find("vc");
        result["configuration"] = vc
            .map(|node| Value::String(node.attr("config").to_owned()))
            .unwrap_or(Value::Null);
        result["platform"] = vc
            .map(|node| Value::String(node.attr("platform").to_owned()))
            .unwrap_or(Value::Null);
        result["module_library"] = vc
            .map(|node| Value::String(node.attr("moduleLib").to_owned()))
            .unwrap_or(Value::Null);

        for (field, tags) in [
            ("modules", &["modules"][..]),
            ("files", &["codeExpand", "files"][..]),
        ] {
            let mut entries = Vec::new();
            if let Some(block) = tags.iter().find_map(|tag| self.root.find(tag)) {
                for child in &block.children {
                    context.check()?;
                    if child.tag == "item" {
                        entries.push(child.attributes());
                    }
                }
            }
            result[field] = Value::Array(entries);
        }

        let entries = files(directory, false, false, context)?
            .into_iter()
            .filter(|path| {
                path.extension()
                    .and_then(|extension| extension.to_str())
                    .is_some_and(|extension| extension.eq_ignore_ascii_case("xc"))
            })
            .map(|path| {
                Value::String(
                    path.file_name()
                        .map(|name| name.to_string_lossy().into_owned())
                        .unwrap_or_else(|| path_text(&path)),
                )
            })
            .collect();
        result["entrypoints"] = Value::Array(entries);
        Ok(result)
    }

    pub fn serialized(&self, bom: bool) -> Result<Vec<u8>, ToolError> {
        let mut bytes = if bom {
            vec![0xef, 0xbb, 0xbf]
        } else {
            Vec::new()
        };
        bytes.extend_from_slice(b"<?xml version=\"1.0\" encoding=\"utf-8\"?>\r\n");
        bytes.extend_from_slice(self.root.dump().as_bytes());
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(operation("Project exceeds size limit"));
        }
        let _ = parse_xml(&bytes, false)?;
        Ok(bytes)
    }

    pub fn save(&mut self, dry_run: bool, ide: &Path) -> Result<(), ToolError> {
        assert_not_install_write(&self.file, ide)?;
        let bytes = self.serialized(true)?;
        if dry_run {
            return Ok(());
        }
        let lock = project_lock(&self.file)?;
        let _guard = lock
            .lock()
            .map_err(|_| operation("Project write lock is unavailable"))?;
        verify_file_unchanged(&self.file, &self.original)?;
        write_atomic(&self.file, &bytes, true)?;
        if read_bytes(&self.file, MAX_FILE_BYTES)? != bytes {
            return Err(ToolError::new(
                ErrorKind::OperationFailed,
                "Project write verification failed",
                RetrySafety::OutcomeUnknown,
            ));
        }
        self.original = bytes;
        Ok(())
    }
}

fn project_lock(path: &Path) -> Result<Arc<Mutex<()>>, ToolError> {
    static LOCKS: OnceLock<Mutex<BTreeMap<String, Arc<Mutex<()>>>>> = OnceLock::new();
    let key = if cfg!(windows) {
        path_text(path).to_lowercase()
    } else {
        path_text(path)
    };
    let locks = LOCKS.get_or_init(|| Mutex::new(BTreeMap::new()));
    let mut locks = locks
        .lock()
        .map_err(|_| operation("Project lock table is unavailable"))?;
    Ok(locks
        .entry(key)
        .or_insert_with(|| Arc::new(Mutex::new(())))
        .clone())
}

pub(super) fn handle(tool: &str, call: Call<'_>) -> Result<Value, ToolError> {
    match tool {
        "xcide_project_template_list" => project_template_list(&call),
        "xcide_project_new" => project_new(&call),
        "xcide_project_list" => project_list(&call),
        "xcide_editor_read" => editor(&call, false),
        "xcide_editor_write" => editor(&call, true),
        "xcide_project_info" | "xcide_project_open" => project_open(&call, tool),
        "xcide_project_config_list" => config_list(&call),
        "xcide_project_config_set" => config_set(&call),
        "xcide_project_sources_list" => source_list(&call),
        "xcide_project_sources_add" => source_mutation(&call, false),
        "xcide_project_sources_remove" => source_mutation(&call, true),
        "xcide_project_breakpoints_list" => breakpoint_list(&call),
        "xcide_project_debug_list" => debug_list(&call),
        "xcide_project_breakpoints_add" => debug_mutation(&call, "breakpoints", false),
        "xcide_project_breakpoints_remove" => debug_mutation(&call, "breakpoints", true),
        "xcide_project_debug_watch_add" => debug_mutation(&call, "watches", false),
        "xcide_project_debug_watch_remove" => debug_mutation(&call, "watches", true),
        "xcide_project_debug_bookmark_add" => debug_mutation(&call, "bookmarks", false),
        "xcide_project_debug_bookmark_remove" => debug_mutation(&call, "bookmarks", true),
        "xcide_project_doctor" => doctor(&call),
        _ => Err(invalid(format!("Unknown project operation: {tool}"))),
    }
}

fn project_template_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let root = call.ide.join("data/template/项目模板/炫语言");
    let mut templates = Vec::new();
    for file in files(&root, true, false, call.context)? {
        call.check()?;
        if !extension_is(&file, "xcproj") {
            continue;
        }
        if let Ok(project) = Project::load(&file, call.context) {
            let mut item = project.info(call.context)?;
            let mut id = file
                .strip_prefix(&root)
                .map_err(|_| operation("Template escaped catalog"))?
                .to_path_buf();
            id.set_extension("");
            item["id"] = Value::String(generic_path(&id));
            templates.push(item);
        }
    }
    Ok(super::page(&templates, call.arguments, "templates"))
}

fn project_new(call: &Call<'_>) -> Result<Value, ToolError> {
    let name = str_arg(call.arguments, "name")?;
    valid_name(name)?;
    let directory = canonical_path(&path_from_text(str_arg(call.arguments, "directory")?)?)?;
    let destination = canonical_path(&directory.join(name))?;
    if destination.exists() {
        return Err(operation("Project destination exists"));
    }
    assert_not_install_write(&destination, call.ide)?;
    let root = call.ide.join("data/template/项目模板/炫语言");
    let mut template_file = root.join("空白窗口程序/空白窗口程序/project/template.xcproj");
    if let Some(template_id) = call.arguments.get("template_id").and_then(Value::as_str) {
        let mut found = None;
        for file in files(&root, true, false, call.context)? {
            if !extension_is(&file, "xcproj") {
                continue;
            }
            let mut relative = file
                .strip_prefix(&root)
                .map_err(|_| operation("Template escaped catalog"))?
                .to_path_buf();
            relative.set_extension("");
            if generic_path(&relative).eq_ignore_ascii_case(template_id) {
                if found.is_some() {
                    return Err(operation("Ambiguous template ID"));
                }
                found = Some(file);
            }
        }
        template_file = found.ok_or_else(|| operation("Template ID not found"))?;
    }
    if !template_file.is_file() {
        return Err(operation("Project template not found"));
    }
    let template_dir = template_file
        .parent()
        .ok_or_else(|| operation("Template has no directory"))?;
    if is_within(&destination, template_dir) {
        return Err(invalid("Project destination is inside template"));
    }

    let mut project = Project::load(&template_file, call.context)?;
    project.root.attrs.insert("name".into(), name.to_owned());
    let mut selected = call.arguments.clone();
    if call.arguments.get("template_id").is_none() {
        selected
            .entry("configuration")
            .or_insert_with(|| Value::String("发布版".into()));
        selected
            .entry("platform")
            .or_insert_with(|| Value::String("x64".into()));
    }
    configure(&mut project, &selected)?;
    if call.arguments.get("template_id").is_none() {
        apply_default_toolset(call, &mut project)?;
        let block = source_block(&mut project.root);
        if !block
            .children
            .iter()
            .any(|item| lower(item.attr("file")) == "main.xc")
        {
            let mut entry = XmlNode::new("item");
            entry.attrs.insert("file".into(), "main.xc".into());
            entry.attrs.insert("state".into(), "1,".into());
            block.children.push(entry);
        }
    }
    let project_file = destination.join(format!("{name}.xcproj"));
    let mut result = project.info(call.context)?;
    result["project_file"] = Value::String(path_text(&project_file));
    if call.dry_run {
        return Ok(result);
    }

    let staging = directory.join(format!(".xcmcp-{}", unique()));
    let staged = (|| {
        copy_tree(template_dir, &staging, call.context)?;
        let copied = staging.join(
            template_file
                .file_name()
                .ok_or_else(|| operation("Template has no filename"))?,
        );
        let bytes = project.serialized(false)?;
        write_atomic(&copied, &bytes, true)?;
        let target = staging.join(format!("{name}.xcproj"));
        if !same_path(&copied, &target) {
            fs::rename(&copied, &target).map_err(|_| operation("Project file rename failed"))?;
        }
        fs::rename(&staging, &destination)
            .map_err(|_| operation("Project directory commit failed"))?;
        Ok(())
    })();
    if let Err(error) = staged {
        return Err(super::cleanup_staging_failure(
            &staging,
            error,
            "Project creation",
        ));
    }
    Project::load(&project_file, call.context)?.info(call.context)
}

fn apply_default_toolset(call: &Call<'_>, project: &mut Project) -> Result<(), ToolError> {
    let config_file = call.ide.join("data/config/config.config");
    if !config_file.exists() {
        return Ok(());
    }
    let config = parse_xml(&read_bytes(&config_file, MAX_FILE_BYTES)?, false)?;
    let sdk = config
        .find("vcDefaultSdk")
        .map(|node| node.attr("value").to_owned());
    let toolset = config
        .find("vcDefaultPlatformToolset")
        .map(|node| node.attr("value").to_owned());
    let Some(vc) = project.root.find_mut("vc") else {
        return Ok(());
    };
    let active_configuration = vc.attr("config").to_owned();
    if let Some(settings) = vc.find_mut("setting") {
        for configuration in &mut settings.children {
            if configuration.attr("name") != active_configuration {
                continue;
            }
            for arch in ["x86", "x64"] {
                if let Some(platform) = configuration.find_mut(arch) {
                    let common = platform.ensure("common");
                    if let Some(sdk) = &sdk {
                        common.attrs.insert("sdk".into(), sdk.clone());
                    }
                    if let Some(toolset) = &toolset {
                        common
                            .attrs
                            .insert("platformToolset".into(), toolset.clone());
                    }
                }
            }
        }
    }
    Ok(())
}

fn project_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let directory = canonical_path(&path_from_text(str_arg(call.arguments, "directory")?)?)?;
    let mut projects = Vec::new();
    for file in files(
        &directory,
        bool_arg(call.arguments, "recursive"),
        false,
        call.context,
    )? {
        call.check()?;
        if extension_is(&file, "xcproj") {
            projects.push(Project::load(&file, call.context)?.info(call.context)?);
        }
    }
    Ok(json!({"projects": projects, "count": projects.len()}))
}

fn editor(call: &Call<'_>, write: bool) -> Result<Value, ToolError> {
    let path = call.resolve(
        str_arg(call.arguments, "path")?,
        bool_arg(call.arguments, "allow_outside_project"),
    )?;
    let existed = path.exists();
    if write {
        assert_not_install_write(&path, call.ide)?;
    }
    let mut format = if existed {
        read_text(&read_bytes(&path, MAX_FILE_BYTES)?)?
    } else {
        let extension = path
            .extension()
            .and_then(|ext| ext.to_str())
            .unwrap_or("")
            .to_lowercase();
        let source = matches!(
            extension.as_str(),
            "xc" | "xh" | "xcs" | "h" | "hpp" | "cpp" | "cc"
        );
        TextDocument {
            text: String::new(),
            encoding: crate::encoding::TextEncoding::Utf8,
            bom: source,
            newline: if source {
                crate::encoding::Newline::CrLf
            } else {
                crate::encoding::Newline::Lf
            },
        }
    };
    let mut result = json!({"path": path_text(&path)});
    if !write {
        if !existed {
            return Err(operation("Text file not found"));
        }
        let raw = read_bytes(&path, MAX_FILE_BYTES)?;
        result["content"] = Value::String(format.text);
        result["bytes"] = Value::from(raw.len());
        result["sha256"] = Value::String(sha256(&raw));
    } else {
        let mut input = path_from_text(str_arg(call.arguments, "input_file")?)?;
        if !input.is_absolute() {
            input = call
                .project
                .and_then(Path::parent)
                .unwrap_or(call.ide)
                .join(input);
        }
        let input = canonical_path(&input)?;
        let text = read_text(&read_bytes(&input, MAX_FILE_BYTES)?)?.text;
        if bool_arg(call.arguments, "no_bom") {
            format.encoding = crate::encoding::TextEncoding::Utf8;
            format.bom = false;
        }
        format.text = text;
        let bytes = super::write_text(&format)?;
        if bytes.len() as u64 > MAX_FILE_BYTES {
            return Err(operation(format!(
                "Encoded file exceeds size limit: {}",
                path_text(&path)
            )));
        }
        if !call.dry_run {
            write_atomic(&path, &bytes, true)?;
            if read_bytes(&path, MAX_FILE_BYTES)? != bytes {
                return Err(ToolError::new(
                    ErrorKind::OperationFailed,
                    "Write verification failed",
                    RetrySafety::OutcomeUnknown,
                ));
            }
        }
        result["bytes"] = Value::from(bytes.len());
        result["sha256"] = Value::String(sha256(&bytes));
        result["created"] = Value::Bool(!existed);
        result["verified"] = Value::Bool(!call.dry_run);
    }
    result["encoding"] = Value::String(format.encoding.name().to_owned());
    result["bom"] = Value::Bool(format.bom);
    result["crlf"] = Value::Bool(format.newline == crate::encoding::Newline::CrLf);
    Ok(result)
}

fn project_open(call: &Call<'_>, tool: &str) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    let result = project.info(call.context)?;
    if tool == "xcide_project_open" && call.dry_run {
        // Opening is a selection action only; the registry commits the selection after success.
    }
    Ok(result)
}

fn config_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    config_result(&project)
}

fn config_result(project: &Project) -> Result<Value, ToolError> {
    let vc = project
        .root
        .find("vc")
        .ok_or_else(|| operation("Project has no compiler settings"))?;
    let settings = vc
        .find("setting")
        .ok_or_else(|| operation("Project has no compiler settings"))?;
    let mut configurations = Vec::new();
    for config in settings.children.iter().filter(|node| node.tag == "config") {
        let name = config.attr("name");
        let mut platforms = Vec::new();
        for architecture in ["x86", "x64"] {
            if let Some(platform) = config.find(architecture) {
                platforms.push(json!({
                    "platform": architecture,
                    "active": vc.attr("platform") == architecture && name == vc.attr("config"),
                    "common": platform.find("common").map(XmlNode::attributes).unwrap_or_else(|| json!({})),
                    "output": platform.find("out").map(XmlNode::attributes).unwrap_or_else(|| json!({})),
                }));
            }
        }
        configurations.push(json!({
            "name": name,
            "active": name == vc.attr("config"),
            "platforms": platforms,
        }));
    }
    Ok(json!({
        "project_file": path_text(&project.file),
        "active_configuration": vc.attr("config"),
        "active_platform": vc.attr("platform"),
        "configurations": configurations,
    }))
}

fn config_set(call: &Call<'_>) -> Result<Value, ToolError> {
    if !call.arguments.contains_key("configuration") && !call.arguments.contains_key("platform") {
        return Err(invalid("Specify configuration or platform"));
    }
    let mut project = super::with_project(call)?;
    configure(&mut project, call.arguments)?;
    if !call.dry_run {
        project.save(false, call.ide)?;
    }
    config_result(&project)
}

fn configure(project: &mut Project, arguments: &Map<String, Value>) -> Result<(), ToolError> {
    let vc = project
        .root
        .find_mut("vc")
        .ok_or_else(|| operation("Project has no compiler settings"))?;
    if vc.find("setting").is_none() {
        return Err(operation("Project has no compiler settings"));
    }
    let configuration = arguments
        .get("configuration")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| vc.attr("config").to_owned());
    let platform = arguments
        .get("platform")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .unwrap_or_else(|| vc.attr("platform").to_owned());
    let settings = vc.find("setting").expect("checked above");
    let matches = settings
        .children
        .iter()
        .filter(|child| child.tag == "config" && child.attr("name") == configuration)
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(operation(format!(
            "Configuration must exist uniquely: {configuration}"
        )));
    }
    if matches[0].find(&platform).is_none() {
        return Err(operation("Configuration has no requested platform"));
    }
    vc.attrs.insert("config".into(), configuration);
    vc.attrs.insert("platform".into(), platform);
    Ok(())
}

fn source_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    let source_block = get_source_block(&project.root);
    let registered = source_block
        .into_iter()
        .flat_map(|block| block.children.iter())
        .map(|item| normalize_source(item.attr("file")))
        .collect::<HashSet<_>>();
    let root = project
        .file
        .parent()
        .ok_or_else(|| operation("Project has no directory"))?;
    let mut sources = Vec::new();
    let mut registered_count = 0usize;
    for path in files(root, true, false, call.context)? {
        if !matches_extension(&path, &["xc", "xcs"]) {
            continue;
        }
        let relative = generic_path(
            path.strip_prefix(root)
                .map_err(|_| operation("Source escaped project"))?,
        );
        let is_registered = registered.contains(&normalize_source(&relative));
        registered_count += usize::from(is_registered);
        sources.push(json!({
            "file": relative,
            "bytes": fs::metadata(&path).map_err(|_| operation("Source metadata is unavailable"))?.len(),
            "registered": is_registered,
        }));
    }
    Ok(json!({
        "project_file": path_text(&project.file),
        "sources": sources,
        "registered_count": registered_count,
        "source_count": sources.len(),
        "registered_entries": source_block.into_iter()
            .flat_map(|block| block.children.iter())
            .filter(|item| item.tag == "item").map(XmlNode::attributes).collect::<Vec<_>>(),
    }))
}

fn source_mutation(call: &Call<'_>, remove: bool) -> Result<Value, ToolError> {
    let mut project = super::with_project(call)?;
    let input = str_arg(call.arguments, "source_path")?;
    let relative = super::validate_source_path(input)?;
    let root = project
        .file
        .parent()
        .ok_or_else(|| operation("Project has no directory"))?;
    let source = canonical_path(&root.join(relative))?;
    if !is_within(&source, root) {
        return Err(invalid("Source escapes project"));
    }
    if !remove && !source.is_file() {
        return Err(operation(format!("Source not found: {input}")));
    }
    let relative = generic_path(
        source
            .strip_prefix(root)
            .map_err(|_| operation("Source escaped project"))?,
    );
    let block = source_block(&mut project.root);
    let existed = block.children.iter().any(|item| {
        item.tag == "item" && normalize_source(item.attr("file")) == normalize_source(&relative)
    });
    if remove {
        block.children.retain(|item| {
            item.tag != "item" || normalize_source(item.attr("file")) != normalize_source(&relative)
        });
    } else if !existed {
        let mut entry = XmlNode::new("item");
        entry.attrs.insert("file".into(), relative.clone());
        entry.attrs.insert("state".into(), "1,".into());
        block.children.push(entry);
    }
    let changed = if remove { existed } else { !existed };
    let current_files = block
        .children
        .iter()
        .filter(|item| item.tag == "item")
        .map(XmlNode::attributes)
        .collect::<Vec<_>>();
    if changed && !call.dry_run {
        project.save(false, call.ide)?;
    }
    Ok(json!({
        (if remove {"removed"} else {"added"}): changed,
        "source_deleted": false,
        "file": relative,
        "files": current_files,
    }))
}

fn breakpoint_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    Ok(breakpoints_json(&project))
}

fn breakpoints_json(project: &Project) -> Value {
    let mut files_json = Vec::new();
    let mut count = 0usize;
    if let Some(block) = project.root.find("breakpoints") {
        for file in &block.children {
            let points = file
                .children
                .iter()
                .filter(|child| child.tag == "item")
                .map(|item| {
                    count += 1;
                    json!({"line": item.attr("lineno").parse::<i64>().unwrap_or(0)})
                })
                .collect::<Vec<_>>();
            files_json.push(json!({"file": file.attr("value"), "breakpoints": points}));
        }
    }
    json!({"files": files_json, "breakpoint_count": count, "project_file": path_text(&project.file)})
}

fn debug_list(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    let watches = attrs(project.root.find("watches"));
    let mut bookmarks = Vec::new();
    if let Some(block) = project.root.find("bookmarks") {
        for file in &block.children {
            for item in &file.children {
                let mut value = item.attributes();
                value["file"] = Value::String(file.attr("value").to_owned());
                bookmarks.push(value);
            }
        }
    }
    Ok(json!({
        "project_file": path_text(&project.file),
        "watches": watches,
        "bookmarks": bookmarks,
        "breakpoints": breakpoints_json(&project),
    }))
}

fn debug_mutation(call: &Call<'_>, kind: &str, remove: bool) -> Result<Value, ToolError> {
    let mut project = super::with_project(call)?;
    let watch = kind == "watches";
    let mut value = str_arg(
        call.arguments,
        if watch { "expression" } else { "source_path" },
    )?
    .to_owned();
    let line = number_arg(call.arguments, "line", 0);
    if watch {
        if value.is_empty() || value.contains(['\r', '\n']) {
            return Err(invalid("Watch expression must be single-line"));
        }
        if !xml_text_valid(&value) {
            return Err(invalid("Invalid XML character in watch expression"));
        }
    } else {
        let relative = super::validate_source_path(&value)?;
        let root = project
            .file
            .parent()
            .ok_or_else(|| operation("Project has no directory"))?;
        let source = canonical_path(&root.join(relative))?;
        if !is_within(&source, root) {
            return Err(invalid("Source escapes project"));
        }
        if !remove {
            let bytes = read_bytes(&source, MAX_FILE_BYTES)?;
            let text = read_text(&bytes)?.text;
            let line_count = text.bytes().filter(|byte| *byte == b'\n').count()
                + usize::from(!text.is_empty() && !text.ends_with('\n'));
            if line < 1 || line as usize > line_count {
                return Err(invalid("Source line out of range"));
            }
        }
        value = generic_path(
            source
                .strip_prefix(root)
                .map_err(|_| operation("Source escaped project"))?,
        );
    }

    let block = project.root.ensure(kind);
    let mut target_index = None;
    if !watch {
        target_index = block.children.iter().position(|file| {
            file.tag == "file" && normalize_source(file.attr("value")) == normalize_source(&value)
        });
        if target_index.is_none() && !remove {
            let mut file = XmlNode::new("file");
            file.attrs.insert("value".into(), value.clone());
            block.children.push(file);
            target_index = Some(block.children.len() - 1);
        }
    }
    let attribute = if watch { "name" } else { "lineno" };
    let wanted = if watch { value } else { line.to_string() };
    let existed =
        if let Some(index) = target_index {
            block.children[index].children.iter().any(|item| {
                item.tag == "item" && item.attr(attribute).eq_ignore_ascii_case(&wanted)
            })
        } else if watch {
            block.children.iter().any(|item| {
                item.tag == "item" && item.attr(attribute).eq_ignore_ascii_case(&wanted)
            })
        } else {
            false
        };
    if let Some(index) = target_index {
        let target = &mut block.children[index];
        if remove {
            target.children.retain(|item| {
                item.tag != "item" || !item.attr(attribute).eq_ignore_ascii_case(&wanted)
            });
        } else if !existed {
            let mut item = XmlNode::new("item");
            item.attrs.insert(attribute.into(), wanted);
            target.children.push(item);
        }
    } else if watch {
        if remove {
            block.children.retain(|item| {
                item.tag != "item" || !item.attr(attribute).eq_ignore_ascii_case(&wanted)
            });
        } else if !existed {
            let mut item = XmlNode::new("item");
            item.attrs.insert(attribute.into(), wanted);
            block.children.push(item);
        }
    }
    if !watch && remove {
        block
            .children
            .retain(|file| file.tag != "file" || !file.children.is_empty());
    }
    let changed = if remove { existed } else { !existed };
    if changed && !call.dry_run {
        project.save(false, call.ide)?;
    }
    Ok(json!({
        "changed": changed,
        "added": !remove && changed,
        "removed": remove && changed,
    }))
}

fn doctor(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    let mut result = assets::handle(
        "xcide_interface_check",
        Call {
            project: Some(&project.file),
            ..*call
        },
    )?;
    let mut diagnostics = result["diagnostics"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let info = project.info(call.context)?;
    if let Some(modules) = info.get("modules").and_then(Value::as_array) {
        if !modules.is_empty() {
            match super::library::module_catalog(call.ide, true, call.context) {
                Ok(catalog) => {
                    let mut installed = BTreeMap::<String, usize>::new();
                    for module in catalog {
                        *installed.entry(lower(super::string_field(&module, "file"))).or_default() += 1;
                    }
                    for entry in modules {
                        let reference = super::string_field(entry, "path");
                        let file = Path::new(reference).file_name().and_then(|name| name.to_str()).unwrap_or(reference);
                        let count = installed.get(&lower(file)).copied().unwrap_or(0);
                        if count != 1 {
                            diagnostics.push(if count == 0 {
                                json!({"severity": "error", "code": "missing-module", "file": path_text(&project.file), "module": reference})
                            } else {
                                json!({"severity": "warning", "code": "ambiguous-module", "file": path_text(&project.file), "module": reference})
                            });
                        }
                    }
                }
                Err(error) => diagnostics.push(json!({"severity": "error", "code": "module-catalog-unavailable", "message": error.message})),
            }
        }
    }
    if let Some(files) = info.get("files").and_then(Value::as_array) {
        for entry in files {
            let file = super::string_field(entry, "file");
            let path = canonical_path(&project.file.parent().unwrap_or(Path::new(".")).join(file))?;
            if !is_within(&path, project.file.parent().unwrap_or(Path::new("."))) || !path.is_file()
            {
                diagnostics
                    .push(json!({"severity": "error", "code": "missing-source", "file": file}));
            }
        }
    }
    let errors = diagnostics
        .iter()
        .filter(|diagnostic| super::string_field(diagnostic, "severity") == "error")
        .count();
    result["diagnostics"] = Value::Array(diagnostics);
    result["errorCount"] = Value::from(errors);
    result["ok"] = Value::Bool(errors == 0);
    Ok(result)
}

fn get_source_block(root: &XmlNode) -> Option<&XmlNode> {
    root.find("codeExpand").or_else(|| root.find("files"))
}

fn source_block(root: &mut XmlNode) -> &mut XmlNode {
    if root.find("codeExpand").is_some() {
        root.find_mut("codeExpand").expect("found")
    } else if root.find("files").is_some() {
        root.find_mut("files").expect("found")
    } else {
        root.ensure("codeExpand")
    }
}

fn attrs(node: Option<&XmlNode>) -> Vec<Value> {
    node.into_iter()
        .flat_map(|node| node.children.iter())
        .filter(|child| child.tag == "item")
        .map(XmlNode::attributes)
        .collect()
}

fn normalize_source(path: &str) -> String {
    path.replace('/', "\\").to_lowercase()
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|candidate| candidate.eq_ignore_ascii_case(extension))
}

fn matches_extension(path: &Path, extensions: &[&str]) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|candidate| {
            extensions
                .iter()
                .any(|extension| candidate.eq_ignore_ascii_case(extension))
        })
}

fn xml_text_valid(value: &str) -> bool {
    value.chars().all(|ch| matches!(ch, '\t' | '\n' | '\r' | '\u{20}'..='\u{d7ff}' | '\u{e000}'..='\u{fffd}' | '\u{10000}'..='\u{10ffff}'))
}
