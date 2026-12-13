use super::xml::{parse_xml, XmlNode};
use super::{
    bool_arg, invalid, operation, path_text, read_bytes, sha256, str_arg, Call, MAX_XML_BYTES,
};
use crate::archive::{catalog_zip, read_zip_member, ZipCatalogEntry};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;
use xcmcp_core::ToolError;

const MAX_ZIP_BYTES: u64 = 64 * 1024 * 1024;
const UI_ZIP_BUDGET: u64 = 64 * 1024 * 1024;

pub(super) fn handle(tool: &str, call: Call<'_>) -> Result<Value, ToolError> {
    match tool {
        "xcide_archive_list" | "xcide_archive_read" | "xcide_archive_export" => {
            archive(tool, &call)
        }
        "xcide_interface_list" | "xcide_interface_check" => interface_check(&call),
        "xcide_interface_nodes"
        | "xcide_interface_node"
        | "xcide_resource_list"
        | "xcide_resource_show" => node_operation(tool, &call),
        _ => Err(invalid(format!("Unknown asset operation: {tool}"))),
    }
}

fn archive(tool: &str, call: &Call<'_>) -> Result<Value, ToolError> {
    let path = call.resolve(str_arg(call.arguments, "path")?, false)?;
    let bytes = read_bytes(&path, MAX_ZIP_BYTES)?;
    let entries = catalog_zip(&bytes)?;
    if tool == "xcide_archive_list" {
        let catalog = entries.iter().map(catalog_entry).collect::<Vec<_>>();
        let mut result = super::page(&catalog, call.arguments, "items");
        result["source"] = source_info(&path, &bytes);
        result["entry_count"] = Value::from(entries.len());
        return Ok(result);
    }
    let requested = str_arg(call.arguments, "member")?;
    let member = read_zip_member(&bytes, requested, 8 * 1024 * 1024)?;
    let mut source = source_info(&path, &member);
    source["member"] = Value::String(requested.to_owned());
    source["crc_verified"] = Value::Bool(true);
    let mut result = json!({"source": source});
    if tool == "xcide_archive_read" {
        let text = super::read_text(&member)?;
        if text
            .text
            .bytes()
            .any(|value| value < 32 && !matches!(value, b'\r' | b'\n' | b'\t'))
        {
            return Err(invalid("ZIP member contains binary controls"));
        }
        result["content"] = Value::String(text.text);
        result["encoding"] = Value::String(text.encoding.name().to_owned());
        result["bom"] = Value::Bool(text.bom);
        result["crlf"] = Value::Bool(text.newline == crate::encoding::Newline::CrLf);
    } else {
        let output =
            super::canonical_path(&super::path_from_text(str_arg(call.arguments, "output")?)?)?;
        if super::is_within(&output, call.ide) || output.exists() {
            return Err(invalid("Export destination exists or is inside IDE"));
        }
        if !call.dry_run {
            call.check()?;
            super::write_atomic_without_parent_creation(&output, &member, false)?;
            call.check()?;
        }
        result["destination"] = Value::String(path_text(&output));
        result["created"] = Value::Bool(!call.dry_run);
    }
    Ok(result)
}

fn catalog_entry(entry: &ZipCatalogEntry) -> Value {
    json!({
        "id": entry.name,
        "original_name": entry.name,
        "bytes": entry.uncompressed_size,
        "compressed_bytes": entry.compressed_size,
        "directory": entry.directory,
        "compression": entry.method,
        "problems": entry.problems,
        "readable": !entry.directory && entry.problems.is_empty(),
        "crc_verified": false,
    })
}

fn interface_check(call: &Call<'_>) -> Result<Value, ToolError> {
    let project = super::with_project(call)?;
    let root = project
        .file
        .parent()
        .ok_or_else(|| operation("Project has no directory"))?;
    let inventory = super::files(
        root,
        true,
        bool_arg(call.arguments, "include_generated"),
        call.context,
    )?;
    let mut layouts = Vec::new();
    let mut archives = Vec::new();
    let mut diagnostics = Vec::new();
    let mut resources = HashSet::new();
    let mut valid_archives = 0usize;

    for file in &inventory {
        call.check()?;
        if file
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("ui_zip.zip"))
        {
            let archive = inspect_ui_zip(file, &mut resources, &mut diagnostics)?;
            if archive["valid"].as_bool() == Some(true) {
                valid_archives += 1;
            }
            archives.push(archive);
        } else if extension_is(file, "res") {
            if let Err(error) = (|| {
                let xml = parse_xml(&read_bytes(file, MAX_XML_BYTES)?, false)?;
                if xml.tag == "resources" {
                    collect_resources(&xml, &mut resources);
                }
                Ok::<_, ToolError>(())
            })() {
                diagnostics.push(json!({
                    "severity": "error",
                    "file": path_text(file),
                    "message": error.message,
                }));
            }
        }
    }

    for file in &inventory {
        call.check()?;
        if !extension_is(file, "xml") {
            continue;
        }
        let relative = file
            .strip_prefix(root)
            .map_err(|_| operation("Layout escaped project"))?;
        match discover_layout(relative, &read_bytes(file, MAX_XML_BYTES)?) {
            Ok(None) => continue,
            Ok(Some(layout)) => {
                let entries = nodes(&layout)?;
                layouts.push(json!({
                    "path": path_text(file),
                    "root": layout.tag,
                    "nodeCount": entries.len(),
                }));
                let mut names = HashSet::new();
                for node in &entries {
                    let name = node["name"].as_str().unwrap_or("");
                    if !name.is_empty() && !names.insert(name.to_owned()) {
                        diagnostics.push(json!({
                            "severity": "warning",
                            "message": format!("Duplicate node name: {name}"),
                        }));
                    }
                    if let Some(attributes) = node["attributes"].as_object() {
                        for value in attributes.values().filter_map(Value::as_str) {
                            if let Some(resource) = value.strip_prefix('@') {
                                if !resource.is_empty() && !resources.contains(resource) {
                                    diagnostics.push(json!({
                                        "severity": "warning",
                                        "message": format!("Unresolved resource: {value}"),
                                    }));
                                }
                            }
                        }
                    }
                }
            }
            Err(error) => diagnostics.push(json!({
                "severity": "error",
                "file": path_text(file),
                "message": error.message,
            })),
        }
    }

    let errors = diagnostics
        .iter()
        .filter(|diagnostic| diagnostic["severity"] == "error")
        .count();
    Ok(json!({
        "ok": errors == 0,
        "layouts": layouts,
        "layoutCount": layouts.len(),
        "uiZipCount": archives.len(),
        "validUiZipCount": valid_archives,
        "uiArchives": archives,
        "diagnostics": diagnostics,
        "errorCount": errors,
    }))
}

fn inspect_ui_zip(
    path: &Path,
    resources: &mut HashSet<String>,
    diagnostics: &mut Vec<Value>,
) -> Result<Value, ToolError> {
    let bytes = read_bytes(path, MAX_ZIP_BYTES)?;
    let entries = match catalog_zip(&bytes) {
        Ok(entries) => entries,
        Err(error) => {
            let diagnostic = json!({
                "severity": "error",
                "code": "ui-zip",
                "file": path_text(path),
                "message": error.message,
            });
            diagnostics.push(diagnostic);
            return Ok(json!({
                "path": path_text(path),
                "entryCount": 0,
                "valid": false,
                "layoutCount": 0,
                "resourceCount": 0,
                "layoutMembers": [],
                "resourceMembers": [],
            }));
        }
    };
    let mut item = json!({
        "path": path_text(path),
        "entryCount": entries.len(),
    });
    let mut layout_members = Vec::new();
    let mut resource_members = Vec::new();
    let mut total = 0u64;
    let mut member = String::new();
    let mut failure = None;
    let mut budget_exceeded = false;

    for entry in &entries {
        member.clone_from(&entry.name);
        if !entry.problems.is_empty() {
            failure = Some(format!(
                "Unreadable ZIP entry: {}",
                serde_json::to_string(&entry.problems).unwrap_or_default()
            ));
            break;
        }
        if total > UI_ZIP_BUDGET.saturating_sub(entry.uncompressed_size as u64) {
            budget_exceeded = true;
            failure = Some("UI ZIP not verified: total uncompressed size exceeds the 64 MiB verification budget".to_owned());
            break;
        }
        total += entry.uncompressed_size as u64;
    }

    if failure.is_none() {
        for entry in &entries {
            if entry.directory {
                continue;
            }
            member.clone_from(&entry.name);
            match read_zip_member(&bytes, &entry.name, UI_ZIP_BUDGET) {
                Ok(payload) => {
                    let relative = Path::new(&entry.name);
                    if extension_is(relative, "xml") {
                        match discover_layout(relative, &payload) {
                            Ok(Some(_)) => layout_members.push(Value::String(entry.name.clone())),
                            Ok(None) => {}
                            Err(error) => {
                                failure = Some(error.message);
                                break;
                            }
                        }
                    } else if relative
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.eq_ignore_ascii_case("resource.res"))
                    {
                        match parse_xml(&payload, false) {
                            Ok(root) if root.tag == "resources" => {
                                collect_resources(&root, resources);
                                resource_members.push(Value::String(entry.name.clone()));
                            }
                            Ok(_) => {
                                failure = Some("Expected resources root".into());
                                break;
                            }
                            Err(error) => {
                                failure = Some(error.message);
                                break;
                            }
                        }
                    }
                }
                Err(error) => {
                    failure = Some(error.message);
                    break;
                }
            }
        }
    }

    if let Some(message) = failure {
        let mut diagnostic = json!({
            "severity": "error",
            "code": if budget_exceeded {"ui-zip-budget"} else {"ui-zip"},
            "file": path_text(path),
            "message": message,
        });
        if !member.is_empty() {
            diagnostic["member"] = Value::String(member);
        }
        if budget_exceeded {
            diagnostic["integrity_failure"] = Value::Bool(false);
        }
        diagnostics.push(diagnostic);
        item["valid"] = Value::Bool(false);
    } else {
        item["valid"] = Value::Bool(true);
    }
    item["layoutCount"] = Value::from(layout_members.len());
    item["resourceCount"] = Value::from(resource_members.len());
    item["layoutMembers"] = Value::Array(layout_members);
    item["resourceMembers"] = Value::Array(resource_members);
    Ok(item)
}

fn node_operation(tool: &str, call: &Call<'_>) -> Result<Value, ToolError> {
    let path = call.resolve(str_arg(call.arguments, "path")?, false)?;
    let bytes = if let Some(member) = call.arguments.get("member").and_then(Value::as_str) {
        let archive = read_bytes(&path, MAX_ZIP_BYTES)?;
        read_zip_member(&archive, member, MAX_XML_BYTES)?
    } else {
        read_bytes(&path, MAX_XML_BYTES)?
    };
    if bytes.len() as u64 > MAX_XML_BYTES {
        return Err(invalid("XML size limit exceeded"));
    }
    let mut source = source_info(&path, &bytes);
    if let Some(member) = call.arguments.get("member").and_then(Value::as_str) {
        source["member"] = Value::String(member.to_owned());
        source["crc_verified"] = Value::Bool(true);
    }
    let resource = tool.starts_with("xcide_resource_");
    let entries = if resource {
        let root = parse_xml(&bytes, false)?;
        if root.tag != "resources" {
            return Err(invalid("Expected resources root"));
        }
        let kind = call.arguments.get("kind").and_then(Value::as_str);
        let mut found = kind.is_none();
        let mut values = Vec::new();
        for (section_index, section) in root.children.iter().enumerate() {
            if Some(section.tag.as_str()) == kind {
                found = true;
            }
            for (node_index, node) in section.children.iter().enumerate() {
                resource_nodes(node, section, section_index, node_index, &mut values)?;
            }
        }
        if !found {
            return Err(invalid("Resource kind not found"));
        }
        values
    } else {
        let layout = layout(&bytes)?;
        nodes(&layout)?
    };

    if tool == "xcide_resource_show" || tool == "xcide_interface_node" {
        let identifier = str_arg(call.arguments, "identifier")?;
        let item = entries
            .iter()
            .find(|entry| entry["id"].as_str() == Some(identifier))
            .ok_or_else(|| operation("XML node identifier not found"))?;
        return Ok(json!({"source": source, "item": item, "xml": item["xml"]}));
    }
    if call.arguments.contains_key("value") && !call.arguments.contains_key("attribute") {
        return Err(invalid("value requires attribute"));
    }
    let kind = call.arguments.get("kind").and_then(Value::as_str);
    let tag = call.arguments.get("tag").and_then(Value::as_str);
    let attribute = call.arguments.get("attribute").and_then(Value::as_str);
    let value = call.arguments.get("value").and_then(Value::as_str);
    let filtered = entries
        .iter()
        .filter(|entry| kind.map_or(true, |kind| entry["kind"].as_str() == Some(kind)))
        .filter(|entry| tag.map_or(true, |tag| entry["tag"].as_str() == Some(tag)))
        .filter(|entry| attribute.map_or(true, |name| entry["attributes"].get(name).is_some()))
        .filter(|entry| {
            value.map_or(true, |value| {
                attribute.is_some_and(|name| entry["attributes"][name].as_str() == Some(value))
            })
        })
        .cloned()
        .collect::<Vec<_>>();
    let mut result = super::page(&filtered, call.arguments, "items");
    result["source"] = source;
    result["node_count"] = Value::from(entries.len());
    Ok(result)
}

fn layout(bytes: &[u8]) -> Result<XmlNode, ToolError> {
    let fragment = parse_xml(bytes, true)?;
    layout_root(&fragment)
}

fn layout_root(fragment: &XmlNode) -> Result<XmlNode, ToolError> {
    const TAGS: &[&str] = &[
        "windowUI",
        "layoutPanel",
        "xc_template_list",
        "xc_template_listBox",
        "xc_template_listView",
        "xc_template_tree",
        "xc_template_object",
    ];
    let mut root = None;
    for node in &fragment.children {
        if node.tag == "head" {
            continue;
        }
        if root.is_some() || !TAGS.contains(&node.tag.as_str()) {
            return Err(invalid("Expected one native layout root"));
        }
        root = Some(node.clone());
    }
    root.ok_or_else(|| invalid("No native layout root"))
}

fn discover_layout(relative: &Path, bytes: &[u8]) -> Result<Option<XmlNode>, ToolError> {
    let required = relative
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("main.xml"))
        || relative
            .parent()
            .into_iter()
            .flat_map(Path::components)
            .any(|component| component.as_os_str() == "布局文件");
    if required {
        return layout(bytes).map(Some);
    }
    let text = match super::read_text(bytes) {
        Ok(text) => text.text,
        Err(_) => return Ok(None),
    };
    if !["<head", "<windowUI", "<layoutPanel", "<xc_template_"]
        .iter()
        .any(|needle| text.contains(needle))
    {
        return Ok(None);
    }
    let fragment = parse_xml(text.as_bytes(), true)?;
    if fragment
        .children
        .iter()
        .any(|node| node.tag == "head" || is_layout_tag(&node.tag))
    {
        layout_root(&fragment).map(Some)
    } else {
        Ok(None)
    }
}

fn is_layout_tag(tag: &str) -> bool {
    matches!(
        tag,
        "windowUI"
            | "layoutPanel"
            | "xc_template_list"
            | "xc_template_listBox"
            | "xc_template_listView"
            | "xc_template_tree"
            | "xc_template_object"
    )
}

fn nodes(root: &XmlNode) -> Result<Vec<Value>, ToolError> {
    fn walk(
        node: &XmlNode,
        id: String,
        parent: Option<String>,
        depth: usize,
        output: &mut Vec<Value>,
    ) -> Result<(), ToolError> {
        if output.len() >= 20_000 {
            return Err(operation("Too many XML nodes"));
        }
        output.push(json!({
            "id": id,
            "parent": parent,
            "depth": depth,
            "tag": node.tag,
            "name": node.attr("name"),
            "attributes": node.attributes(),
            "child_count": node.children.len(),
            "text": node.text,
            "xml": node.dump(),
        }));
        for (index, child) in node.children.iter().enumerate() {
            walk(
                child,
                format!("{id}/{index}"),
                Some(id.clone()),
                depth + 1,
                output,
            )?;
        }
        Ok(())
    }
    let mut output = Vec::new();
    walk(root, "0".to_owned(), None, 0, &mut output)?;
    Ok(output)
}

fn resource_nodes(
    node: &XmlNode,
    section: &XmlNode,
    section_index: usize,
    node_index: usize,
    output: &mut Vec<Value>,
) -> Result<(), ToolError> {
    if node.tag == "folder" {
        for (index, child) in node.children.iter().enumerate() {
            let identifier = format!("{section_index}/{node_index}/{index}");
            resource_nodes(child, section, section_index, node_index, output)?;
            if let Some(entry) = output.last_mut() {
                // Folder children receive their direct zero-based resource id.
                if entry["id"] == format!("{section_index}/{node_index}") {
                    entry["id"] = Value::String(identifier);
                }
            }
        }
        return Ok(());
    }
    output.push(json!({
        "id": format!("{section_index}/{node_index}"),
        "kind": section.tag,
        "tag": node.tag,
        "name": node.attr("name"),
        "attributes": node.attributes(),
        "xml": node.dump(),
    }));
    Ok(())
}

fn collect_resources(node: &XmlNode, output: &mut HashSet<String>) {
    if !node.attr("name").is_empty() {
        output.insert(node.attr("name").to_owned());
    }
    for child in &node.children {
        collect_resources(child, output);
    }
}

fn source_info(path: &Path, bytes: &[u8]) -> Value {
    json!({
        "path": path_text(path),
        "bytes": bytes.len(),
        "sha256": sha256(bytes),
    })
}

fn extension_is(path: &Path, extension: &str) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case(extension))
}
