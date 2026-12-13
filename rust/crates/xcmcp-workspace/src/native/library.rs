use super::project::Project;
use super::xml::{parse_xml, XmlNode};
use super::{
    bool_arg, canonical_path, copy_tree, files, generic_path, invalid, lower, operation, path_text,
    read_bytes, read_text, str_arg, trim, unique, valid_name, Call, MAX_FILE_BYTES,
};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use xcmcp_core::ToolError;

const REFERENCES: &[(&str, &str)] = &[
    ("build-options", "sys/vc-set.json"),
    ("completion-tokens", "sys/autoMatch_const.txt"),
    ("controls", "sys/objectName.config"),
    ("custom-objects", "customObject.config"),
    ("events", "sys/events.xml"),
    ("functions", "sys/autoMatch_function.txt"),
    ("language", "help.json"),
    ("properties", "sys/propertyList.json"),
    ("property-help", "sys/propertyList.json"),
    ("snippets", "codeSnippet.json"),
];

pub(super) fn handle(tool: &str, call: Call<'_>) -> Result<Value, ToolError> {
    if tool.starts_with("xcide_module_") {
        return module_tool(tool, &call);
    }
    if tool.starts_with("xcide_reference_") {
        return reference_tool(tool, &call);
    }
    if tool.starts_with("xcide_theme_") {
        return theme_tool(tool, &call);
    }
    example_template_tool(tool, &call)
}

fn module_catalog_entry(path: &Path, is_dir: bool) -> bool {
    if is_dir {
        // SDK development trees can contain scratch copies of installed modules.
        return !path
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(".scratch"));
    }
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| {
            name.get(..7)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("module_"))
                && (extension_is(path, "h") || extension_is(path, "xc"))
        })
}

pub(super) fn module_catalog(
    ide: &Path,
    names_only: bool,
    context: &xcmcp_core::ToolContext<'_>,
) -> Result<Vec<Value>, ToolError> {
    let mut output = Vec::new();
    for library in ["XC-Module", "XC-Module-dev"] {
        let root = ide.join("data").join(library);
        if !root.is_dir() {
            continue;
        }
        for file in super::matching_files(&root, true, false, context, module_catalog_entry)? {
            context.check()?;
            let filename = file
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("");
            if names_only {
                output.push(json!({"file": filename}));
                continue;
            }
            let content = read_text(&read_bytes(&file, MAX_FILE_BYTES)?)?.text;
            let mut item = json!({
                "file": filename,
                "path": path_text(&file),
                "name": filename,
                "library": library,
                "relative_path": generic_path(file.strip_prefix(ide).map_err(|_| operation("Module escaped IDE"))?),
            });
            let mut dependencies = Vec::new();
            for (index, line) in content.lines().take(320).enumerate() {
                context.check()?;
                let line = trim(line);
                if line.contains("//@模块信息结束") {
                    break;
                }
                for (marker, key) in [
                    ("//@模块名称", "name"),
                    ("//@版本", "version"),
                    ("//@作者", "author"),
                    ("//@模块备注", "remark"),
                ] {
                    if let Some(value) = line.strip_prefix(marker) {
                        item[key] = Value::String(trim(value).to_owned());
                    }
                }
                if let Some(values) = line.strip_prefix("//@依赖") {
                    dependencies.extend(
                        values
                            .split(|ch: char| {
                                ch == ',' || ch == ';' || ch.is_whitespace() || ch == '"'
                            })
                            .filter(|dependency| !dependency.is_empty() && *dependency != "无")
                            .map(str::to_owned),
                    );
                }
                let _ = index;
            }
            item["deps"] = Value::Array(dependencies.into_iter().map(Value::String).collect());
            output.push(item);
        }
    }
    Ok(output)
}

fn module_tool(tool: &str, call: &Call<'_>) -> Result<Value, ToolError> {
    let catalog = module_catalog(call.ide, false, call.context)?;
    match tool {
        "xcide_module_dependencies" => {
            let name = str_arg(call.arguments, "module_file")?;
            module_plan(&catalog, name)
        }
        "xcide_module_list" | "xcide_module_search" => {
            let used = if let Some(project) = call.project {
                Project::load(project, call.context)?.info(call.context)?["modules"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|entry| lower(super::string_field(entry, "path")))
                    .collect::<HashSet<_>>()
            } else {
                HashSet::new()
            };
            let mut selected = Vec::new();
            let project_only = bool_arg(call.arguments, "project_only");
            let dependency = call.arguments.get("depends_on").and_then(Value::as_str);
            for entry in &catalog {
                let in_project = used.contains(&lower(super::string_field(entry, "file")));
                if project_only && !in_project {
                    continue;
                }
                let has_dependency = entry["deps"].as_array().is_some_and(|items| {
                    items.iter().any(|dep| {
                        dep.as_str().is_some_and(|dep| {
                            dependency
                                .is_some_and(|dependency| dep.eq_ignore_ascii_case(dependency))
                        })
                    })
                });
                if dependency.is_some() && !has_dependency {
                    continue;
                }
                let mut entry = entry.clone();
                entry["in_project"] = Value::Bool(in_project);
                selected.push(entry);
            }
            Ok(super::page(&selected, call.arguments, "modules"))
        }
        "xcide_module_add" | "xcide_module_remove" => module_mutation(tool, call, &catalog),
        _ => Err(invalid(format!("Unknown module operation: {tool}"))),
    }
}

fn module_mutation(tool: &str, call: &Call<'_>, catalog: &[Value]) -> Result<Value, ToolError> {
    let name = str_arg(call.arguments, "module_file")?;
    valid_name(name)?;
    if !lower(name).starts_with("module_") {
        return Err(invalid("Expected module_*.h or module_*.xc filename"));
    }
    let mut project = super::with_project(call)?;
    let block = project.root.ensure("modules");
    if tool == "xcide_module_remove" {
        let old_len = block.children.len();
        block
            .children
            .retain(|node| node.tag != "item" || !node.attr("path").eq_ignore_ascii_case(name));
        let removed = old_len != block.children.len();
        if removed && !call.dry_run {
            project.save(false)?;
        }
        return Ok(json!({"removed": removed}));
    }

    let add = if bool_arg(call.arguments, "with_dependencies") {
        let plan = module_plan(catalog, name)?;
        if plan["ok"] != true {
            return Err(operation(plan.to_string()));
        }
        plan["modules"].as_array().cloned().unwrap_or_default()
    } else {
        vec![exact(catalog, name, "file")?]
    };
    let mut changes = Vec::new();
    for entry in &add {
        let filename = super::string_field(entry, "file");
        let exists = block
            .children
            .iter()
            .any(|node| node.tag == "item" && node.attr("path").eq_ignore_ascii_case(filename));
        if exists {
            continue;
        }
        let mut node = XmlNode::new("item");
        node.attrs.insert("path".into(), filename.to_owned());
        let display = if filename.eq_ignore_ascii_case(name) {
            call.arguments
                .get("module_name")
                .and_then(Value::as_str)
                .unwrap_or_else(|| super::string_field(entry, "name"))
        } else {
            super::string_field(entry, "name")
        };
        node.attrs.insert("name".into(), display.to_owned());
        block.children.push(node);
        changes.push(Value::String(filename.to_owned()));
    }
    if !changes.is_empty() && !call.dry_run {
        project.save(false)?;
    }
    Ok(json!({
        "added": changes,
        "project_file": path_text(&project.file),
        "modules": add,
    }))
}

fn module_plan(catalog: &[Value], name: &str) -> Result<Value, ToolError> {
    valid_name(name)?;
    if !lower(name).starts_with("module_") {
        return Err(invalid("Expected module_*.h or module_*.xc filename"));
    }
    let root = exact(catalog, name, "file")?;
    let mut plan = ModulePlan::new(catalog);
    plan.visit(&root);
    let module_count = plan.ordered.len();
    Ok(json!({
        "ok": plan.okay,
        "root": name,
        "modules": plan.ordered,
        "order": plan.order,
        "module_count": module_count,
        "diagnostics": plan.diagnostics,
        "cycles": plan.cycles,
        "externalDependencies": plan.external,
    }))
}

struct ModulePlan<'a> {
    catalog: &'a [Value],
    ordered: Vec<Value>,
    order: Vec<Value>,
    diagnostics: Vec<Value>,
    external: Vec<Value>,
    cycles: Vec<Value>,
    visited: HashSet<String>,
    active: HashSet<String>,
    okay: bool,
}

impl<'a> ModulePlan<'a> {
    fn new(catalog: &'a [Value]) -> Self {
        Self {
            catalog,
            ordered: Vec::new(),
            order: Vec::new(),
            diagnostics: Vec::new(),
            external: Vec::new(),
            cycles: Vec::new(),
            visited: HashSet::new(),
            active: HashSet::new(),
            okay: true,
        }
    }

    fn visit(&mut self, item: &Value) {
        let file = super::string_field(item, "file");
        let key = lower(file);
        if self.visited.contains(&key) {
            return;
        }
        if self.active.contains(&key) {
            self.okay = false;
            self.cycles.push(json!([file]));
            return;
        }
        self.active.insert(key.clone());
        for dependency in item["deps"].as_array().into_iter().flatten() {
            let dependency = dependency.as_str().unwrap_or("");
            let filename = Path::new(dependency)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(dependency);
            if lower(filename).starts_with("module_") {
                match exact(self.catalog, filename, "file") {
                    Ok(dependency) => self.visit(&dependency),
                    Err(error) => {
                        self.okay = false;
                        self.diagnostics
                            .push(json!({"severity": "error", "message": error.message}));
                    }
                }
            } else {
                self.external.push(json!({
                    "module": file,
                    "dependency": dependency,
                }));
            }
        }
        self.active.remove(&key);
        self.visited.insert(key);
        self.ordered.push(item.clone());
        self.order.push(Value::String(file.to_owned()));
    }
}

fn reference_tool(tool: &str, call: &Call<'_>) -> Result<Value, ToolError> {
    if tool == "xcide_reference_sources" {
        let mut sources = Vec::new();
        let mut available = 0usize;
        for (kind, _) in REFERENCES {
            call.check()?;
            match reference(call.ide, kind) {
                Ok(data) => {
                    available += 1;
                    sources.push(json!({
                        "catalog": kind,
                        "available": true,
                        "count": data["items"].as_array().map_or(0, Vec::len),
                        "source": data["source"],
                    }));
                }
                Err(error) => sources.push(json!({
                    "catalog": kind,
                    "available": false,
                    "error": error.message,
                })),
            }
        }
        return Ok(json!({"sources": sources, "available_count": available}));
    }
    let kind = str_arg(call.arguments, "kind")?;
    let data = reference(call.ide, kind)?;
    if tool == "xcide_reference_show" {
        return Ok(json!({
            "source": data["source"],
            "item": exact(data["items"].as_array().unwrap_or(&Vec::new()), str_arg(call.arguments, "identifier")?, "id")?,
        }));
    }
    let scope = call.arguments.get("scope").and_then(Value::as_str);
    if let Some(scope) = scope {
        exact(
            data["scopes"].as_array().unwrap_or(&Vec::new()),
            scope,
            "id",
        )?;
    }
    let items = data["items"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|item| scope.map_or(true, |scope| super::string_field(item, "scope") == scope))
        .cloned()
        .collect::<Vec<_>>();
    let mut result = super::page(&items, call.arguments, "items");
    result["source"] = data["source"].clone();
    result["scopes"] = data["scopes"].clone();
    Ok(result)
}

fn reference(ide: &Path, kind: &str) -> Result<Value, ToolError> {
    let relative = REFERENCES
        .iter()
        .find(|(candidate, _)| *candidate == kind)
        .map(|(_, path)| *path)
        .ok_or_else(|| invalid("Unknown reference kind"))?;
    let path = canonical_path(&ide.join("data/config").join(relative))?;
    if !super::is_within(&path, ide) {
        return Err(invalid("Reference escapes IDE"));
    }
    let bytes = read_bytes(&path, 4 * 1024 * 1024)?;
    let text = read_text(&bytes)?.text;
    let mut items = Vec::new();
    let mut scopes = Vec::new();
    match kind {
        "snippets" => {
            let data: Value =
                serde_json::from_str(&text).map_err(|_| invalid("Invalid snippet catalog"))?;
            let entries = data
                .as_array()
                .ok_or_else(|| invalid("Invalid snippet catalog"))?;
            for (index, entry) in entries.iter().enumerate() {
                items.push(json!({
                    "id": index.to_string(),
                    "name": entry.get("name").and_then(Value::as_str).unwrap_or(""),
                    "comment": entry.get("comment").and_then(Value::as_str).unwrap_or(""),
                    "code": entry.get("data").and_then(Value::as_str).unwrap_or(""),
                }));
            }
        }
        "language" | "property-help" | "build-options" | "properties" => {
            let mut data: Value =
                serde_json::from_str(&text).map_err(|_| invalid("Invalid reference catalog"))?;
            if kind == "property-help" {
                data = data.get("help").cloned().unwrap_or(Value::Null);
            }
            if kind == "properties" {
                let families = data
                    .as_object()
                    .ok_or_else(|| invalid("Invalid property catalog"))?;
                for (family, node) in families {
                    if family != "help" && family != "comment" {
                        property_scope(node, family, 0, &data, &mut scopes, &mut items)?;
                    }
                }
            } else {
                let fields = data
                    .as_object()
                    .ok_or_else(|| invalid("Invalid reference catalog"))?;
                for (key, value) in fields {
                    if kind == "build-options" {
                        items.push(
                            json!({"id": value.get("xml_label"), "name": key, "definition": value}),
                        );
                    } else {
                        items.push(json!({"id": key, "name": key, "text": value}));
                    }
                }
            }
        }
        "controls" | "custom-objects" | "events" => {
            let root = parse_xml(&bytes, kind == "controls")?;
            if kind == "events" {
                event_entries(&root, "", &mut scopes, &mut items);
            } else {
                for (index, child) in root.children.iter().enumerate() {
                    items.push(json!({
                        "id": if kind == "controls" { child.tag.clone() } else { index.to_string() },
                        "name": child.attr(if kind == "controls" {"name"} else {"customName"}),
                        "tag": child.tag,
                        "attributes": child.attributes(),
                        "xml": child.dump(),
                    }));
                }
            }
        }
        _ => {
            for (index, line) in text.lines().enumerate() {
                if trim(line).is_empty() {
                    continue;
                }
                items.push(json!({
                    "id": (index + 1).to_string(),
                    "name": trim(line),
                    "text": line,
                    "line_number": index + 1,
                }));
            }
        }
    }
    let mut ids = HashSet::new();
    for item in &items {
        let id = super::string_field(item, "id");
        if !ids.insert(id.to_owned()) {
            return Err(operation("Duplicate reference identifier"));
        }
    }
    Ok(json!({
        "source": {
            "path": path_text(&path),
            "sha256": super::sha256(&bytes),
            "size": bytes.len(),
        },
        "catalog": kind,
        "items": items,
        "scopes": scopes,
    }))
}

fn property_scope(
    node: &Value,
    scope: &str,
    depth: usize,
    data: &Value,
    scopes: &mut Vec<Value>,
    items: &mut Vec<Value>,
) -> Result<(), ToolError> {
    if depth >= 32 {
        return Err(invalid("Property nesting too deep"));
    }
    scopes.push(json!({"id": scope}));
    let fields = node
        .as_object()
        .ok_or_else(|| invalid("Invalid property group"))?;
    for (group, entries) in fields {
        if entries.is_object() {
            property_scope(
                entries,
                &format!("{scope}/{group}"),
                depth + 1,
                data,
                scopes,
                items,
            )?;
            continue;
        }
        let fields = entries
            .as_array()
            .ok_or_else(|| invalid("Invalid property group"))?;
        for field in fields {
            let values = field
                .as_array()
                .ok_or_else(|| invalid("Invalid property field"))?;
            if values.len() < 5 {
                return Err(invalid("Invalid property field"));
            }
            let attribute = values[2]
                .as_str()
                .ok_or_else(|| invalid("Invalid property attribute"))?;
            let id = format!("{scope}/{group}/{attribute}");
            items.push(json!({
                "id": id,
                "scope": scope,
                "group": group,
                "attribute": values[2],
                "name": values[3],
                "editor_type": values[0],
                "flags": values[1],
                "comment": values[4],
                "help": data.get("help").and_then(|help| help.get(attribute)),
                "choices": values.get(5).cloned().unwrap_or_else(|| json!([])),
            }));
        }
    }
    Ok(())
}

fn event_entries(node: &XmlNode, scope: &str, scopes: &mut Vec<Value>, items: &mut Vec<Value>) {
    if !scope.is_empty() {
        scopes.push(json!({"id": scope, "class_name": node.attr("className")}));
    }
    for child in &node.children {
        if child.tag != "item" {
            let child_scope = if scope.is_empty() {
                child.tag.clone()
            } else {
                format!("{scope}/{}", child.tag)
            };
            event_entries(child, &child_scope, scopes, items);
            continue;
        }
        items.push(json!({
            "id": format!("{scope}/{}", child.attr("event")),
            "name": child.attr("event"),
            "scope": scope,
            "class_name": node.attr("className"),
            "declaration": child.attr("declare"),
            "remark": child.attr("remark"),
        }));
    }
}

fn theme_tool(tool: &str, call: &Call<'_>) -> Result<Value, ToolError> {
    let root = canonical_path(&call.ide.join("data/theme"))?;
    let mut items = Vec::new();
    for file in files(&root, true, false, call.context)? {
        if !file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("xctheme.config"))
        {
            continue;
        }
        let node = parse_xml(&read_bytes(&file, MAX_FILE_BYTES)?, false)?;
        if node.tag != "xc_theme" {
            return Err(invalid("Invalid theme XML"));
        }
        let mut relative = file
            .strip_prefix(&root)
            .map_err(|_| operation("Theme escaped catalog"))?
            .to_path_buf();
        relative.set_extension("");
        let mut item = json!({
            "id": generic_path(&relative),
            "name": file.parent().and_then(Path::file_name).map(|name| name.to_string_lossy().into_owned()).unwrap_or_default(),
            "config_file": path_text(&file),
            "xml": node.dump(),
        });
        if let Some(font) = node.find("font") {
            item["general_font"] = Value::String(font.attr("name").to_owned());
            item["general_font_size"] = Value::String(font.attr("size").to_owned());
        }
        if let Some(editor) = node.find("editor") {
            if let Some(font) = editor.find("font") {
                item["editor_font"] =
                    Value::String(font.attr_or("nameZh", font.attr("name")).to_owned());
                item["editor_font_size"] = Value::String(font.attr("size").to_owned());
            }
            if let Some(tab) = editor.find("tabSize") {
                item["tab_size"] = Value::String(tab.attr("size").to_owned());
            }
        }
        items.push(item);
    }
    if tool == "xcide_theme_list" {
        Ok(super::page(&items, call.arguments, "themes"))
    } else {
        exact(&items, str_arg(call.arguments, "theme_id")?, "id")
    }
}

fn example_template_tool(tool: &str, call: &Call<'_>) -> Result<Value, ToolError> {
    let example = tool.starts_with("xcide_example_");
    let root = canonical_path(&call.ide.join(if example {
        "data/示例"
    } else {
        "data/template"
    }))?;
    let mut items = Vec::new();
    for file in files(&root, true, false, call.context)? {
        call.check()?;
        if example && extension_is(&file, "xcproj") {
            if let Ok(project) = Project::load(&file, call.context) {
                let mut item = project.info(call.context)?;
                item["id"] = Value::String(generic_path(
                    file.strip_prefix(&root)
                        .map_err(|_| operation("Example escaped catalog"))?,
                ));
                item["payload"] = Value::String(path_text(
                    file.parent()
                        .ok_or_else(|| operation("Example has no directory"))?,
                ));
                items.push(item);
            }
        } else if !example
            && file
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name == "template.config")
        {
            let Ok(node) = parse_xml(&read_bytes(&file, MAX_FILE_BYTES)?, false) else {
                continue;
            };
            if node.tag != "xc_template" {
                continue;
            }
            let mut fields = BTreeMap::new();
            for group in &node.children {
                for child in &group.children {
                    fields.insert(child.tag.as_str(), trim(&child.text).to_owned());
                }
            }
            let category = fields.get("type").map(String::as_str).unwrap_or("");
            if !["皮肤", "布局模板"].contains(&category) {
                continue;
            }
            if call
                .arguments
                .get("category")
                .and_then(Value::as_str)
                .is_some_and(|wanted| wanted != category)
            {
                continue;
            }
            let payload = canonical_path(
                &file
                    .parent()
                    .unwrap_or(Path::new("."))
                    .join(fields.get("path").map(String::as_str).unwrap_or("project")),
            )?;
            if !super::is_within(&payload, file.parent().unwrap_or(Path::new(".")))
                || !payload.is_dir()
            {
                continue;
            }
            let relative = file
                .parent()
                .ok_or_else(|| operation("Template has no directory"))?
                .strip_prefix(&root)
                .map_err(|_| operation("Template escaped catalog"))?;
            items.push(json!({
                "id": generic_path(relative),
                "name": fields.get("name").map(String::as_str).unwrap_or(""),
                "category": category,
                "payload": path_text(&payload),
                "config_file": path_text(&file),
                "explain": fields.get("explain").map(String::as_str).unwrap_or(""),
            }));
        }
    }

    if tool == "xcide_example_list" || tool == "xcide_ui_template_list" {
        return Ok(super::page(
            &items,
            call.arguments,
            if example { "examples" } else { "templates" },
        ));
    }
    let key = if example { "example_id" } else { "template_id" };
    let mut entry = exact(&items, str_arg(call.arguments, key)?, "id")?;
    let source = PathBuf::from(super::string_field(&entry, "payload"));
    let inventory = super::inventory(&source, call.context)?;
    entry["file_count"] = Value::from(inventory.len());
    entry["files"] = Value::Array(inventory);
    if tool == "xcide_example_info" || tool == "xcide_ui_template_info" {
        return Ok(entry);
    }

    let name = str_arg(call.arguments, "name")?;
    valid_name(name)?;
    let directory = canonical_path(&super::path_from_text(str_arg(
        call.arguments,
        "directory",
    )?)?)?;
    let destination = canonical_path(&directory.join(name))?;
    if destination.exists() || super::is_within(&destination, &root) {
        return Err(operation(
            "Copy destination exists or is inside installed catalog",
        ));
    }
    entry["destination"] = Value::String(path_text(&destination));
    let new_project = if example {
        Some(destination.join(format!("{name}.xcproj")))
    } else {
        None
    };
    if !call.dry_run {
        let staging = directory.join(format!(".xcmcp-{}", unique()));
        let copied = (|| {
            copy_tree(&source, &staging, call.context)?;
            if example {
                let original_project = PathBuf::from(super::string_field(&entry, "project_file"));
                let original = staging.join(
                    original_project
                        .file_name()
                        .ok_or_else(|| operation("Example project has no filename"))?,
                );
                let mut project = Project::load(&original, call.context)?;
                project.root.attrs.insert("name".into(), name.to_owned());
                project.save(false)?;
                let renamed = staging.join(format!("{name}.xcproj"));
                if !super::same_path(&original, &renamed) {
                    fs::rename(&original, &renamed)
                        .map_err(|_| operation("Example project rename failed"))?;
                }
            }
            fs::rename(&staging, &destination)
                .map_err(|_| operation("Catalog copy commit failed"))?;
            Ok::<_, ToolError>(())
        })();
        if let Err(error) = copied {
            return Err(super::cleanup_staging_failure(
                &staging,
                error,
                "Catalog copy",
            ));
        }
    }
    if let Some(project) = new_project {
        entry["project_file"] = Value::String(path_text(&project));
    }
    Ok(entry)
}

fn exact(items: &[Value], identifier: &str, key: &str) -> Result<Value, ToolError> {
    let matches = items
        .iter()
        .filter(|item| super::string_field(item, key).eq_ignore_ascii_case(identifier))
        .collect::<Vec<_>>();
    if matches.len() != 1 {
        return Err(operation(format!(
            "Identifier must exist uniquely: {identifier}"
        )));
    }
    Ok(matches[0].clone())
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}
