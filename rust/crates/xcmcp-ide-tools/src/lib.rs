//! The thirty live `xc_*` handlers.
//!
//! Filesystem-only behavior is implemented in this crate.  Calls into the
//! running IDE are made only through the safe typed `HostContext` boundary;
//! when that boundary is not composed, the result is `HostUnavailable` rather
//! than a simulated success.

use serde_json::{json, Map, Value};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;
use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError, ToolRegistry};
use xcmcp_host_win::{HostContext, KeyCommand, MenuCommand, ModuleLookup};

mod runtime;
pub use runtime::{LiveRuntime, RuntimeLogStats, RuntimeStatus, ServerAction, ServerActionResult};

use xcmcp_core::LIVE_TOOL_CATALOG_JSON as LIVE_TOOL_CATALOG;
const MAX_FILE_BYTES: u64 = 64 * 1024 * 1024;
const FILE_READ_CHUNK_BYTES: usize = 64 * 1024;
const DEFAULT_OUTPUT_CHARS: usize = 60_000;
const DEFAULT_OUTPUT_LINES: usize = 200;
const FUNCTION_SCAN_CHECK_BYTES: usize = 16 * 1024;
const FUNCTION_MATCH_CHECK_STEPS: usize = 16 * 1024;
const MODULE_HEADER_CACHE_CAPACITY: usize = 4096;
const MODULE_DIRECTORY_CACHE_CAPACITY: usize = 8192;

/// Registry for the canonical 30 live tools.
pub struct LiveTools {
    host: Option<Arc<dyn HostContext>>,
    runtime: Option<Arc<dyn LiveRuntime>>,
    additional_tools: usize,
}

impl Clone for LiveTools {
    fn clone(&self) -> Self {
        Self {
            host: self.host.as_ref().map(Arc::clone),
            runtime: self.runtime.as_ref().map(Arc::clone),
            additional_tools: self.additional_tools,
        }
    }
}

impl std::fmt::Debug for LiveTools {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveTools")
            .field("host_installed", &self.host.is_some())
            .field("runtime_installed", &self.runtime.is_some())
            .finish()
    }
}

impl Default for LiveTools {
    fn default() -> Self {
        Self::new()
    }
}

impl LiveTools {
    /// Offline/catalog constructor. Host-backed calls remain unavailable.
    pub const fn new() -> Self {
        Self {
            host: None,
            runtime: None,
            additional_tools: 0,
        }
    }

    /// Compose the live registry with the audited Windows host adapter.
    pub fn with_host(host: Arc<dyn HostContext>) -> Self {
        Self {
            host: Some(host),
            runtime: None,
            additional_tools: 0,
        }
    }

    /// Compose the live registry with both the audited host adapter and its
    /// process-owned runtime/transport services.
    pub fn with_host_and_runtime(
        host: Arc<dyn HostContext>,
        runtime: Arc<dyn LiveRuntime>,
    ) -> Self {
        Self {
            host: Some(host),
            runtime: Some(runtime),
            additional_tools: 0,
        }
    }

    /// Include tools published alongside this registry in the server status.
    pub fn with_additional_tools(mut self, count: usize) -> Self {
        self.additional_tools = count;
        self
    }

    fn host(&self, operation: &str) -> Result<&dyn HostContext, ToolError> {
        self.host.as_deref().ok_or_else(|| {
            host_unavailable(format!(
                "{operation} requires the running IDE and its UI dispatcher"
            ))
        })
    }

    fn runtime(&self, operation: &str) -> Result<&dyn LiveRuntime, ToolError> {
        self.runtime.as_deref().ok_or_else(|| {
            host_unavailable(format!(
                "{operation} requires the plugin's live runtime/transport service"
            ))
        })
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
        serde_json::to_string(&self.dispatch(name, arguments, context)?).map_err(|error| {
            ToolError::new(
                ErrorKind::OperationFailed,
                format!("工具结果序列化失败: {error}"),
                RetrySafety::NotRetryable,
            )
        })
    }
}

impl LiveTools {
    fn dispatch(
        &self,
        name: &str,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        match name {
            "xc_status" => self.status(context),
            "xc_parse_status" => self.parse_status(context),
            "xc_reset_parse_count" => self.reset_parse_count(context),
            "xc_get_dialogs" => self.dialogs(arguments, context),
            "xc_probe_cmd" => self.probe_pane(arguments, context),
            "xc_server" => self.server_action(arguments, context),
            "xc_get_project" => {
                let project = self.host("xc_get_project")?.project(context)?;
                Ok(json!({
                    "ok": true,
                    "name": project.name,
                    "project_file": project.file,
                    "dir": project.directory
                }))
            }
            "xc_ide_log" => {
                self.host("xc_ide_log")?
                    .log(string_arg(arguments, "text")?, context)?;
                Ok(json!({"ok": true}))
            }
            "xc_get_output" => self.output(arguments, context),
            "xc_save_all" => {
                self.host("xc_save_all")?
                    .send_menu_command(MenuCommand::SaveAll, context)?;
                Ok(json!({
                    "ok": true,
                    "channel": "XE_MENU_SELECT",
                    "menu_id": 0x16e,
                    "note": "已在 IDE 主线程执行保存全部菜单事件；请回读目标文件确认保存结果"
                }))
            }
            "xc_build" => self.build(context),
            "xc_menu_cmd" => self.menu_command(arguments, context),
            "xc_editor_get" => {
                let snapshot = self
                    .host("xc_editor_get")?
                    .active_editor_snapshot(MAX_FILE_BYTES as usize, context)?;
                let Some(snapshot) = snapshot else {
                    return Ok(business_error("取不到代码编辑器句柄（可能没有打开的文件）"));
                };
                if snapshot.truncated {
                    return Err(host_unavailable(
                        "xc_editor_get cannot return a full editor buffer larger than the safe read limit",
                    ));
                }
                Ok(json!({
                    "ok": true,
                    "file": snapshot.file,
                    "length": snapshot.length,
                    "rows": snapshot.rows,
                    "text": snapshot.text
                }))
            }
            "xc_editor_set" => self.editor_set(arguments, context),
            "xc_symbol" => self.symbol(arguments, context),
            "xc_goto_function" => self.goto_function(arguments, context),
            "xc_tree_probe" => self.tree_probe(arguments, context),
            "xc_list_functions" => self.list_functions(arguments, context),
            "xc_read_file" => self.read_file(arguments, context),
            "xc_list_projects" => self.list_projects(arguments, context),
            "xc_add_file" => self.add_file(arguments, context),
            "xc_add_dir_files" => self.add_dir_files(arguments, context),
            "xc_open_in_ide" => self.open_in_ide(arguments, context),
            "xc_new_file" => self.new_file(arguments, context),
            "xc_module_info" => self.module_info(arguments, context),
            "xc_module_list" => self.module_list(arguments, context),
            "xc_module_search" => self.module_search(arguments, context),
            "xc_module_add" => self.module_add(arguments, context),
            "xc_module_remove" => self.module_remove(arguments, context),
            "xc_module_create" => self.module_create(arguments, context),
            _ => Err(ToolError::new(
                ErrorKind::InvalidInput,
                format!("未知实时 IDE 工具: {name}"),
                RetrySafety::NotRetryable,
            )),
        }
    }

    fn status(&self, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let runtime = self.runtime("xc_status")?.status(context)?;
        let host = self.host("xc_status")?.diagnostics(context)?;
        let paths = xcmcp_host_win::host_paths()?;
        context.check()?;
        let plugin_dir = paths
            .plugin_file
            .parent()
            .map(|path| path.to_string_lossy().into_owned())
            .unwrap_or_default();
        let (module_cache_hits, module_cache_misses) = module_scan_cache().stats();
        let mut result = json!({
            "ok": true,
            "server": "xc-mcp-next",
            "version": "1.4.0",
            "workspaceBackend": "native Rust",
            "ver": host.version,
            "funSet": host.fun_set,
            "hMainFrame": host.main_frame,
            "port": runtime.port,
            "instanceId": runtime.instance_id,
            "pid": runtime.pid,
            "httpRunning": runtime.running,
            "toolCount": catalog().len() + self.additional_tools,
            "mcpLogPane": runtime.log.pane,
            "mcpLogVisible": runtime.log.visible,
            "mcpLogRows": runtime.log.rows,
            "mcpLogPending": runtime.log.pending,
            "mcpLogExchanges": runtime.log.exchanges,
            "mcpLogLines": runtime.log.lines,
            "mcpLogDropped": runtime.log.dropped,
            "abi": "3.3.9",
            "pluginDir": plugin_dir,
            "ideImage": host.ide_image,
            "modCacheHits": module_cache_hits,
            "modCacheMisses": module_cache_misses,
            "parseCountWritable": host.parse_count_writable
        });
        if let Some(reason) = host.parse_count_block_reason {
            if !reason.is_empty() {
                result["parseCountBlockReason"] = Value::String(reason);
            }
        }
        Ok(result)
    }

    fn probe_pane(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        use xcmcp_host_win::{
            PANE_FILEVIEW, PANE_OUTPUT_DEBUG, PANE_OUTPUT_DEBUG_EDIT, SET_GET_HELE,
        };
        match arguments["cmd_id"].as_i64() {
            Some(20 | 21) => return Err(host_unavailable(
                "Task execution is disabled; allow_unsafe and confirm do not enable it. Types 20/21 enqueue plugin callbacks 13/14; type 21 dereferences the C++ tool's null UTF-16 payload when the IDE queue is active, and type 20 also forwards null.",
            )),
            Some(id) if id == i64::from(SET_GET_HELE) => {}
            _ => return Ok(business_error("仅支持只读窗格查询 cmd_id=6")),
        }
        let pane = arguments
            .get("arg0")
            .and_then(Value::as_i64)
            .and_then(|v| i32::try_from(v).ok());
        let Some(id @ (PANE_FILEVIEW | PANE_OUTPUT_DEBUG | PANE_OUTPUT_DEBUG_EDIT)) = pane else {
            return Ok(business_error(
                "arg0 必须是已验证的窗格 ID 1001、1012 或 1101",
            ));
        };
        if arguments.get("allow_unsafe") != Some(&Value::Bool(true))
            || arguments.get("confirm").and_then(Value::as_str) != Some("I-UNDERSTAND-THE-RISK")
        {
            return Ok(
                json!({"ok": false, "cmd_id": SET_GET_HELE, "error": "只读窗格查询需要 allow_unsafe=true 和二次确认", "hint": "请同时传 confirm=I-UNDERSTAND-THE-RISK"}),
            );
        }
        let (rc, dump) = self.host("xc_probe_cmd")?.pane_diagnostic(id, context)?;
        Ok(
            json!({"ok": true, "cmd_id": SET_GET_HELE, "arg0": id, "rc": rc, "unsafe": true, "dump": dump}),
        )
    }

    fn parse_status(&self, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let status = self.host("xc_parse_status")?.parse_count_status(context)?;
        let count = status.count.unwrap_or(-1);
        let mut result = json!({
            "ok": true,
            "count": count,
            "parsing": count > 0
        });
        if count > 0 {
            result["message"] = json!("代码解析中,请稍后!");
        } else if count < 0 {
            result["warning"] = json!("解析计数器为负值，异常漂移");
        }
        Ok(result)
    }

    fn reset_parse_count(&self, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let reset = self
            .host("xc_reset_parse_count")?
            .reset_parse_count(context)?;
        if !reset.wrote {
            let reason = reset
                .block_reason
                .as_deref()
                .unwrap_or("parse-count access was not performed");
            return Ok(json!({
                "ok": false,
                "wrote": false,
                "error": format!("拒绝写入宿主内存: {reason}"),
                "ideImage": reset.image_tag,
                "note": "该工具直接写 IDE 主模块偏移 0x4B83EC，已加映像边界 + VirtualQuery 可写门禁；不匹配时不做任何写入。"
            }));
        }
        Ok(json!({
            "ok": true,
            "wrote": true,
            "before": reset.before,
            "after": reset.after,
            "ideImage": reset.image_tag
        }))
    }

    fn dialogs(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let max_chars = arguments
            .get("maxChars")
            .and_then(Value::as_f64)
            .map(|value| value as usize)
            .unwrap_or(16000);
        let result = self.host("xc_get_dialogs")?.dialogs(max_chars, context)?;
        let dialogs = result
            .dialogs
            .into_iter()
            .map(|dialog| {
                let mut row = json!({
                    "hwnd": dialog.hwnd,
                    "pid": dialog.pid,
                    "className": dialog.class_name,
                    "source": dialog.source,
                    "title": dialog.title,
                    "text": dialog.text,
                    "readable": dialog.readable,
                    "truncated": dialog.truncated
                });
                if let Some(candidate) = dialog.candidate {
                    row["candidate"] = json!(candidate);
                }
                if let Some(error) = dialog.error {
                    row["error"] = json!(error);
                }
                row
            })
            .collect::<Vec<_>>();
        let errors = result
            .errors
            .into_iter()
            .map(|error| {
                let mut diagnostic = json!({
                    "code": error.code,
                    "message": error.message
                });
                if let Some(hwnd) = error.hwnd {
                    diagnostic["hwnd"] = json!(hwnd);
                }
                diagnostic
            })
            .collect::<Vec<_>>();
        Ok(json!({
            "ok": result.ok,
            "complete": result.complete,
            "pid": result.pid,
            "count": result.count,
            "truncated": result.truncated,
            "dialogs": dialogs,
            "errors": errors
        }))
    }

    fn server_action(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        context.check()?;
        let action = match arguments.get("action").and_then(Value::as_str) {
            Some("start") => ServerAction::Start,
            Some("stop") => ServerAction::Stop,
            _ => ServerAction::Status,
        };
        let result = self.runtime("xc_server")?.server_action(action, context)?;
        context.check()?;
        match action {
            ServerAction::Status => Ok(json!({
                "ok": result.ok,
                "running": result.running,
                "port": result.port,
                "instanceId": result.instance_id,
                "pid": result.pid
            })),
            ServerAction::Start | ServerAction::Stop => Ok(json!({
                "ok": result.ok,
                "running": result.running
            })),
        }
    }

    fn build(&self, context: &ToolContext<'_>) -> Result<Value, ToolError> {
        let result = self.host("xc_build")?.build(context)?;
        let mut value = json!({
            "ok": result.sent,
            "status": if result.sent { "dispatched" } else { "failed" },
            "action": "F7",
            "channel": "PostMessage WM_KEYDOWN/UP",
            "hMainFrame": result.main_frame_identity,
            "hwnd": result.hwnd_identity,
            "mainFrameIsWindow": result.main_frame_is_window,
            "compiled": Value::Null
        });
        if result.sent {
            value["note"] = Value::String(
                "仅投递 F7，编译结果待确认。xc_get_output 的 checkFailed 为 true 时检查失败；需要验证编译结果请用 xcide_build。".into(),
            );
        } else {
            value["error"] = Value::String("主窗口句柄无效，无法投递编译快捷键".into());
        }
        Ok(value)
    }

    fn goto_function(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let name = string_arg(arguments, "name")?;
        let result = match self.host("xc_goto_function")?.goto_function(name, context) {
            Ok(result) => result,
            Err(error)
                if error.kind == ErrorKind::OperationFailed
                    && error.message == "IDE symbol was not found" =>
            {
                return Ok(business_error("未找到函数定义"));
            }
            Err(error) => return Err(error),
        };
        let symbol = result.symbol;
        let mut value = json!({
            "ok": true,
            "symbol_type": symbol.kind,
            "lineno": symbol.line,
            "col1": symbol.column,
            "col2": symbol.end_column,
            "extra1": symbol.extra1,
            "extra2": symbol.extra2,
            "name": symbol.name,
            "alias": symbol.alias,
            "file": symbol.file,
            "moved": result.moved
        });
        if !result.moved {
            value["note"] = Value::String("定位到行失败，仅返回定义位置".into());
        }
        Ok(value)
    }

    fn output(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let max_chars = match int_arg(arguments.get("maxChars"), DEFAULT_OUTPUT_CHARS as i32) {
            value if value <= 0 => usize::MAX,
            value => value as usize,
        };
        let tail_lines =
            int_arg(arguments.get("tailLines"), DEFAULT_OUTPUT_LINES as i32).max(0) as usize;
        let host = self.host("xc_get_output")?;
        let text = match host.editor_text_full(1101, context) {
            Ok(text) => text,
            Err(first) if first.kind == ErrorKind::HostUnavailable => {
                match host.editor_text_full(1012, context) {
                    Ok(text) => text,
                    Err(second) if second.kind == ErrorKind::HostUnavailable => {
                        if first.message == "IDE pane is unavailable"
                            && second.message == "IDE pane is unavailable"
                        {
                            return Ok(business_error("取不到调试输出窗格句柄"));
                        }
                        return Err(first);
                    }
                    Err(second) => return Err(second),
                }
            }
            Err(error) => return Err(error),
        };
        context.check()?;
        if text.truncated {
            return Err(host_unavailable(
                "host adapter could not provide the complete output snapshot needed for tail semantics",
            ));
        }
        let body = tail_text(&text.text, tail_lines, max_chars);
        let mut result = json!({
            "ok": true,
            "length": text.length,
            "rows": text.rows,
            "checkFailed": xcmcp_core::code_check_failed(&text.text),
            "truncated": body.len() != text.text.len(),
            "text": body,
            "cleared": false
        });
        if arguments.get("clear").is_some_and(cpp_bool) {
            result["clearNote"] =
                Value::String("已禁用输出窗格清空：XEdit_SetText 会脏写磁盘".into());
        }
        Ok(result)
    }

    fn menu_command(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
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
            .into();
        }
        if command.is_empty() {
            command = "compile".into();
        }
        let host = self.host("xc_menu_cmd")?;
        match command.as_str() {
            "compile" => {
                host.post_key_command(KeyCommand::Build, context)?;
                Ok(
                    json!({"ok":true,"command":"compile","key":"F7","channel":"PostMessage WM_KEYDOWN/UP","note":"仅投递编译命令。用 xc_get_output 查看检查错误；需要验证编译结果请用 xcide_build。"}),
                )
            }
            "recompile" | "compile_all" => {
                let (id, menu) = if command == "recompile" {
                    (0x174, MenuCommand::Rebuild)
                } else {
                    (0x172, MenuCommand::BuildAll)
                };
                host.send_menu_command(menu, context)?;
                Ok(
                    json!({"ok":true,"command":command,"key":"","channel":"XE_MENU_SELECT","menu_id":id,"note":"仅投递编译命令。用 xc_get_output 查看检查错误；需要验证编译结果请用 xcide_build。"}),
                )
            }
            _ => Ok(business_error(&format!(
                "未知命令: {command}（可选 compile / recompile / compile_all）"
            ))),
        }
    }

    fn symbol(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let name = arguments.get("name").and_then(Value::as_str).unwrap_or("");
        let location = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|path| !path.is_empty())
            .map(|path| (path, cpp_int(arguments.get("lineno"), 0)));
        if name.is_empty() {
            let identity = self.host("xc_symbol")?.active_editor_identity(context)?;
            let mut result = json!({
                "ok": true,
                "hint": "不传参数时返回当前编辑器文件；查符号请传 name（可加 path）"
            });
            if let Some(identity) = identity {
                result["current_file"] = json!(identity.file);
                if let Some(handle) = identity.handle_identity {
                    result["hEle"] = json!(handle);
                }
            }
            return Ok(result);
        }
        let symbol = match self.host("xc_symbol")?.symbol(name, location, context) {
            Ok(symbol) => symbol,
            Err(error)
                if error.kind == ErrorKind::OperationFailed
                    && error.message == "IDE symbol was not found" =>
            {
                let message = if location.is_some() {
                    "getSymbolEx 未找到匹配符号"
                } else {
                    "getSymbol 未找到该符号"
                };
                return Ok(business_error(message));
            }
            Err(error) => return Err(error),
        };
        Ok(json!({
            "ok": true,
            "symbol_type": symbol.kind,
            "lineno": symbol.line,
            "col1": symbol.column,
            "col2": symbol.end_column,
            "extra1": symbol.extra1,
            "extra2": symbol.extra2,
            "name": symbol.name,
            "alias": symbol.alias,
            "file": symbol.file
        }))
    }

    fn editor_set(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let text = string_arg(arguments, "text")?;
        let display_path = match arguments.get("path").and_then(Value::as_str) {
            Some(path) if !path.is_empty() => path.to_owned(),
            _ => match self.host("xc_editor_set")?.active_editor(context)? {
                Some(editor) => editor.file,
                None => return Ok(business_error("未传 path 且取不到当前编辑器文件")),
            },
        };
        let path = self.scoped_path(
            &display_path,
            arguments
                .get("allowOutsideProject")
                .map(cpp_bool)
                .unwrap_or(false),
            context,
        )?;
        let bom_override = arguments.get("bom").map(parse_bool).transpose()?;
        let (bytes, _, _) = encode_for_existing(&path, text, bom_override)?;
        context.check()?;
        atomic_write(&path, &bytes)?;
        context.check()?;
        Ok(
            json!({"ok":true,"file":display_path,"length":text.len(),"channel":"disk","note":"已直接写盘并保持原编码；IDE 内需重新打开该文件或重启才读到新内容。不使用编辑器内存写，因为 XEdit_SetText 会多插入一个字符（已实测）。"}),
        )
    }

    fn read_file(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let raw_path = string_arg(arguments, "path")?;
        let path = self.scoped_path(
            raw_path,
            arguments
                .get("allowOutsideProject")
                .map(cpp_bool)
                .unwrap_or(false),
            context,
        )?;
        let raw = read_bounded(&path)?;
        context.check()?;
        let bom = raw.starts_with(&[0xef, 0xbb, 0xbf]);
        let content = String::from_utf8(if bom { raw[3..].to_vec() } else { raw.clone() })
            .map_err(|_| operation("文件不是有效的 UTF-8 文本"))?;
        Ok(
            json!({"ok":true,"path":raw_path,"size":content.len(),"rawSize":raw.len(),"bom":bom,"crlf":content.match_indices("\r\n").count(),"content":content}),
        )
    }

    fn list_projects(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let root_text = string_arg(arguments, "root")?;
        let root = PathBuf::from(root_text);
        let max_depth = numeric_arg(arguments.get("depth"), 6).clamp(0, 12) as usize;
        let mut projects = Vec::new();
        let mut scanned = 0;
        scan_projects(&root, 0, max_depth, &mut scanned, &mut projects, context)?;
        Ok(
            json!({"ok":true,"root":root_text,"count":projects.len(),"dirsScanned":scanned,"maxDepth":max_depth,"projects":projects}),
        )
    }

    fn tree_probe(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let root = self.project_root(context)?;
        let action = arguments
            .get("action")
            .and_then(Value::as_str)
            .unwrap_or("dump");
        let filter = arguments.get("name").and_then(Value::as_str).unwrap_or("");
        let (entries, loops, win32_err) = match fs::read_dir(&root) {
            Ok(directory) => {
                let mut entries = Vec::new();
                let mut loops = 2; // FindFirstFile includes `.` and `..` on Windows.
                for entry in directory {
                    context.check()?;
                    let entry = entry.map_err(io_error)?;
                    loops += 1;
                    let name = entry.file_name().to_string_lossy().to_string();
                    if filter.is_empty() || name.contains(filter) {
                        let metadata = entry.metadata().map_err(io_error)?;
                        let size = if metadata.is_file() {
                            metadata.len() as u32 as u64
                        } else {
                            0
                        };
                        entries.push(json!({"text":name,"dir":metadata.is_dir(),"size":size}));
                    }
                    if loops > 10000 {
                        break;
                    }
                }
                let no_more_files = if cfg!(windows) && loops <= 10000 {
                    18
                } else {
                    0
                };
                (entries, loops, no_more_files)
            }
            Err(error) => (Vec::new(), 0, error.raw_os_error().unwrap_or(0)),
        };
        context.check()?;
        let mut result = json!({"ok":true,"root":root.to_string_lossy(),"action":action,"count":entries.len(),"loops":loops,"win32_err":win32_err,"pattern":format!("{}\\*",root.to_string_lossy()),"entries":entries});
        if action == "select" {
            result["selected"] = Value::Bool(false);
            result["note"] = Value::String("本实现不支持项目树交互选择；IDE 内 XTree 遍历接口会导致访问违例，已改为文件系统视图".into());
        }
        Ok(result)
    }

    fn list_functions(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let root = match arguments
            .get("root")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            Some(root) => PathBuf::from(root),
            None => self.project_root(context)?,
        };
        let filter = arguments
            .get("filter")
            .and_then(Value::as_str)
            .unwrap_or("");
        let mut functions = Vec::new();
        let mut files_scanned = 0;
        let mut first_error = None;
        let directory = match fs::read_dir(&root) {
            Ok(directory) => directory,
            Err(_) => {
                context.check()?;
                return Ok(
                    json!({"ok":true,"root":root.to_string_lossy(),"count":0,"files_scanned":0,"functions":[]}),
                );
            }
        };
        for entry in directory {
            context.check()?;
            let entry = entry.map_err(io_error)?;
            let path = entry.path();
            if !path
                .extension()
                .and_then(|ext| ext.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("xc"))
            {
                continue;
            }
            context.check()?;
            let read_result = read_bounded_with_check(&path, || context.check());
            context.check()?;
            let raw = match read_result {
                Ok(raw) => raw,
                Err(error) if matches!(error.kind, ErrorKind::Cancelled | ErrorKind::TimedOut) => {
                    return Err(error);
                }
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error.message);
                    }
                    continue;
                }
            };
            let content = String::from_utf8(if raw.starts_with(&[0xef, 0xbb, 0xbf]) {
                raw[3..].to_vec()
            } else {
                raw
            })
            .map_err(|_| operation("文件不是有效的 UTF-8 文本"));
            let content = match content {
                Ok(content) => content,
                Err(error) => {
                    if first_error.is_none() {
                        first_error = Some(error.message);
                    }
                    continue;
                }
            };
            files_scanned += 1;
            let file_name = path
                .file_name()
                .unwrap_or_default()
                .to_string_lossy()
                .into_owned();
            append_function_matches(
                &mut functions,
                scan_function_lines(&content, filter, || context.check())?,
                &file_name,
                context,
            )?;
        }
        let mut result = json!({"ok":true,"root":root.to_string_lossy(),"count":functions.len(),"files_scanned":files_scanned,"functions":functions});
        if let Some(error) = first_error {
            result["first_error"] = Value::String(error);
        }
        context.check()?;
        Ok(result)
    }

    fn add_file(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let paths: Vec<&str> = string_arg(arguments, "path")?
            .split(';')
            .filter(|path| !path.is_empty())
            .collect();
        let open = arguments.get("open").map(cpp_bool).unwrap_or(true);
        let host = self.host("xc_add_file")?;
        let mut results = Vec::new();
        let mut imported = 0;
        for path in paths {
            context.check()?;
            let ok = match host.import_file(path, open, context) {
                Ok(()) => true,
                Err(error) if outcome_is_unknown(&error) => return Err(error),
                Err(error) if error.kind == ErrorKind::OperationFailed => false,
                Err(error) => return Err(error),
            };
            context.check()?;
            if ok {
                imported += 1;
            }
            results.push(json!({"path":path,"ok":ok}));
        }
        Ok(
            json!({"ok":imported == results.len(),"total":results.len(),"imported":imported,"results":results}),
        )
    }

    fn add_dir_files(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let dir = match arguments
            .get("dir")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            Some(dir) => PathBuf::from(dir),
            None => self.project_root(context)?,
        };
        let ext = arguments.get("ext").and_then(Value::as_str).unwrap_or("xc");
        let open = arguments.get("open").map(cpp_bool).unwrap_or(false);
        let entries = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(_) => {
                return Ok(
                    json!({"ok":false,"dir":dir.to_string_lossy(),"ext":ext,"total":0,"imported":0,"results":[]}),
                );
            }
        };
        let mut files = Vec::new();
        for entry in entries {
            let entry = entry.map_err(io_error)?;
            if entry.file_type().map_err(io_error)?.is_file()
                && entry
                    .file_name()
                    .to_string_lossy()
                    .to_ascii_lowercase()
                    .ends_with(&ext.to_ascii_lowercase())
            {
                files.push((
                    entry.file_name().to_string_lossy().to_string(),
                    entry.path(),
                ));
                if files.len() >= 2001 {
                    break;
                }
            }
        }
        if files.is_empty() {
            return Ok(
                json!({"ok":false,"dir":dir.to_string_lossy(),"ext":ext,"total":0,"imported":0,"results":[]}),
            );
        }
        let host = self.host("xc_add_dir_files")?;
        let mut results = Vec::new();
        for (name, file_path) in files {
            context.check()?;
            let path = file_path.to_string_lossy().to_string();
            let ok = match host.import_file(&path, open, context) {
                Ok(()) => true,
                Err(error) if outcome_is_unknown(&error) => return Err(error),
                Err(error) if error.kind == ErrorKind::OperationFailed => false,
                Err(error) => return Err(error),
            };
            context.check()?;
            results.push(json!({"file":name,"ok":ok}));
        }
        let imported = results.iter().filter(|row| row["ok"] == true).count();
        Ok(
            json!({"ok":!results.is_empty() && imported == results.len(),"dir":dir.to_string_lossy(),"ext":ext,"total":results.len(),"imported":imported,"results":results}),
        )
    }

    fn open_in_ide(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let path = string_arg(arguments, "path")?;
        match self
            .host("xc_open_in_ide")?
            .import_file(path, true, context)
        {
            Ok(()) => {}
            Err(error) if outcome_is_unknown(&error) => return Err(error),
            Err(error) if error.kind == ErrorKind::OperationFailed => {
                return Ok(json!({
                    "ok": false,
                    "path": path,
                    "channel": "importFile-failed",
                    "note": "IDE 可能尚未加载工程，或该文件已在项目内"
                }));
            }
            Err(error) => return Err(error),
        }
        context.check()?;
        Ok(json!({"ok":true,"path":path,"channel":"importFile+open"}))
    }

    fn new_file(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let name = string_arg(arguments, "name")?;
        let extension = arguments
            .get("type")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or("xc");
        let path = self
            .project_root(context)?
            .join(format!("{name}.{extension}"));
        if path.exists() {
            return Ok(business_error(&format!(
                "文件已存在: {}",
                path.to_string_lossy()
            )));
        }
        let body = if extension == "xh" {
            "//预编译头文件\r\n"
        } else {
            "\r\n"
        };
        let (body, _, _) = encode_for_existing(&path, body, None)?;
        context.check()?;
        atomic_write(&path, &body)?;
        context.check()?;
        let imported = match self.host("xc_new_file") {
            Ok(host) => match host.import_file(&path.to_string_lossy(), true, context) {
                Ok(()) => true,
                Err(error) if outcome_is_unknown(&error) => return Err(error),
                Err(error)
                    if matches!(
                        error.kind,
                        ErrorKind::OperationFailed | ErrorKind::HostUnavailable
                    ) =>
                {
                    false
                }
                Err(error) => return Err(error),
            },
            Err(error) if error.kind == ErrorKind::HostUnavailable => false,
            Err(error) => return Err(error),
        };
        context.check()?;
        let mut result = json!({"ok":true,"file":path.to_string_lossy(),"imported":imported,"channel":"disk+importFile"});
        if !imported {
            result["note"] = Value::String("文件已创建但未加入项目树，可再调 xc_add_file".into());
        }
        Ok(result)
    }

    fn module_info(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let lookup = if let Some(path) = arguments
            .get("path")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            ModuleLookup::Path(path)
        } else if let Some(name) = arguments
            .get("name")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            ModuleLookup::FileName(name)
        } else if let Some(module) = arguments
            .get("module")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
        {
            ModuleLookup::ModuleAuthor {
                module,
                author: arguments
                    .get("author")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            }
        } else {
            return Ok(business_error(
                "需要 path / name / module 之一（module 建议同时给 author）",
            ));
        };
        let info = match self.host("xc_module_info")?.module_info(lookup, context) {
            Ok(info) => info,
            Err(error) if error.message == "IDE module was not found" => {
                return Ok(business_error("未找到该模块"));
            }
            Err(error) => return Err(error),
        };
        let mut result = json!({"ok":true});
        for (field, value) in [
            ("path", info.path),
            ("file", info.name),
            ("module", info.module),
            ("author", info.author),
            ("version", info.version),
            ("date", info.date),
            ("remark", info.note),
            ("extra", info.md5),
        ] {
            if !value.is_empty() {
                let value = if value.len() > 2000 {
                    let mut end = 2000;
                    while !value.is_char_boundary(end) {
                        end -= 1;
                    }
                    format!("{}...", &value[..end])
                } else {
                    value
                };
                result[field] = json!(value);
            }
        }
        Ok(result)
    }

    fn module_list(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let include_dev = arguments.get("all").map(cpp_bool).unwrap_or(false);
        let limit = module_limit(arguments.get("limit"), 100);
        let (modules, roots) = self.scan_modules(include_dev, limit.saturating_mul(4), context)?;
        let project_info = match self.host("xc_module_list")?.project(context) {
            Ok(project) => Some(project),
            Err(error)
                if error.kind == ErrorKind::HostUnavailable
                    && error.message == "IDE getProject returned no active project" =>
            {
                None
            }
            Err(error) => return Err(error),
        };
        let project = project_info
            .as_ref()
            .map(|info| PathBuf::from(&info.file))
            .filter(|path| !path.as_os_str().is_empty());
        context.check()?;
        let (has_project, project_items) = match project.as_ref() {
            Some(path) => match read_project_modules(path) {
                Ok(items) => (true, items),
                Err(_) => (false, Vec::new()),
            },
            None => (false, Vec::new()),
        };
        let project_files: HashSet<String> = project_items
            .iter()
            .map(|(path, _)| file_name(path))
            .collect();
        let project_only = arguments.get("projectOnly").map(cpp_bool).unwrap_or(false);
        let with_deps = arguments.get("withDeps").map(cpp_bool).unwrap_or(false);
        let mut rows = Vec::new();
        for module in modules.iter() {
            context.check()?;
            let in_project = project_files.contains(&module.file);
            if project_only && !in_project {
                continue;
            }
            if rows.len() >= limit {
                break;
            }
            let mut row = json!({"file":module.file,"name":module.name,"version":module.version,"author":module.author,"path":module.path,"inProject":in_project});
            if !module.remark.is_empty() {
                row["remark"] = json!(module.remark);
            }
            if with_deps && !module.deps.is_empty() {
                row["deps"] = json!(module.deps);
            }
            rows.push(row);
        }
        let mut result = json!({"ok":true,"totalScanned":modules.len(),"count":rows.len(),"hasProject":has_project,"projectModules":project_items.iter().map(|(path,name)| json!({"path":path,"name":name})).collect::<Vec<_>>(),"modules":rows});
        if let Some(root) = roots.first() {
            if let Some(ide_root) = root.parent().and_then(Path::parent) {
                result["ideRoot"] = json!(ide_root.to_string_lossy());
            }
            result["rootDir"] = json!(root);
        }
        if let Some(root) = roots.get(1) {
            result["devDir"] = json!(root);
        }
        if let Some(path) = project {
            result["projectFile"] = json!(path);
        }
        Ok(result)
    }

    fn module_search(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let query = arguments.get("query").and_then(Value::as_str).unwrap_or("");
        let dependency = arguments
            .get("dependsOn")
            .and_then(Value::as_str)
            .unwrap_or("");
        let limit = module_limit(arguments.get("limit"), 30);
        let include_dev = arguments.get("all").map(cpp_bool).unwrap_or(true);
        let (modules, _) = self.scan_modules(include_dev, 1200, context)?;
        let scanned = modules.len();
        let mut hits = Vec::new();
        for module in modules {
            context.check()?;
            let mut score = 0;
            let mut matched = String::new();
            if !query.is_empty() {
                if module.name.contains(query) {
                    score += 100;
                    matched.push_str("name;");
                }
                if module.file.contains(query) {
                    score += 80;
                    matched.push_str("file;");
                }
                if module.remark.contains(query) {
                    score += 40;
                    matched.push_str("remark;");
                }
                if module.author.contains(query) {
                    score += 10;
                    matched.push_str("author;");
                }
                if module.deps.iter().any(|dep| dep.contains(query)) {
                    score += 60;
                    matched.push_str("deps;");
                }
            }
            if !dependency.is_empty() {
                if !module
                    .deps
                    .iter()
                    .any(|dep| dep == dependency || dep.contains(dependency))
                {
                    continue;
                }
                score += 200;
                matched.push_str("dependsOn;");
            }
            if score == 0 || hits.len() >= limit {
                continue;
            }
            let mut row = json!({"file":module.file,"name":module.name,"version":module.version,"author":module.author,"path":module.path,"score":score,"match":matched});
            if !module.remark.is_empty() {
                row["remark"] = json!(module.remark);
            }
            if !module.deps.is_empty() {
                row["deps"] = json!(module.deps);
            }
            hits.push(row);
        }
        let mut result =
            json!({"ok":true,"query":query,"scanned":scanned,"count":hits.len(),"hits":hits});
        if !dependency.is_empty() {
            result["dependsOn"] = json!(dependency);
        }
        Ok(result)
    }

    fn module_add(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let file = if let Some(file) = arguments
            .get("file")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            file_name(file)
        } else if let Some(name) = arguments
            .get("name")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            self.scan_modules(true, 1200, context)?
                .0
                .into_iter()
                .find(|module| module.name == name || module.file == name)
                .map(|module| module.file)
                .ok_or_else(|| operation(format!("找不到该模块: {name}")))?
        } else {
            return Ok(business_error(
                "需要 file（模块文件名）或 name（模块名）之一",
            ));
        };
        let project_argument = arguments
            .get("project")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .map(PathBuf::from);
        let (mut project, project_directory) = match project_argument {
            Some(project) => (project, None),
            None => {
                let info = match self.host("project")?.project(context) {
                    Ok(info) => info,
                    Err(error)
                        if error.kind == ErrorKind::HostUnavailable
                            && error.message == "IDE getProject returned no active project" =>
                    {
                        return Ok(business_error(
                            "取不到工程文件（IDE 未打开工程，或未传 project 参数）",
                        ));
                    }
                    Err(error) => return Err(error),
                };
                if info.file.is_empty() {
                    return Ok(business_error(
                        "取不到工程文件（IDE 未打开工程，或未传 project 参数）",
                    ));
                }
                (
                    PathBuf::from(info.file),
                    Some(PathBuf::from(info.directory)),
                )
            }
        };
        if !project.to_string_lossy().ends_with(".xcproj") {
            if let Some(directory) = project_directory.filter(|path| !path.as_os_str().is_empty()) {
                let name = directory.file_name().unwrap_or_default();
                project = directory.join(format!("{}.xcproj", name.to_string_lossy()));
            }
        }
        context.check()?;
        let mut items = read_project_modules(&project)?;
        context.check()?;
        if items.iter().any(|(path, _)| file_name(path) == file) {
            return Ok(
                json!({"ok":true,"added":false,"reason":"工程已引用该模块","file":file,"projectFile":project.to_string_lossy()}),
            );
        }
        let name = if let Some(name) = arguments
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            name.to_owned()
        } else {
            match self.scan_modules(true, 1200, context) {
                Ok((modules, _)) => modules
                    .into_iter()
                    .find(|module| module.file == file)
                    .map(|module| module.name)
                    .unwrap_or_else(|| file.clone()),
                Err(error)
                    if error.kind == ErrorKind::HostUnavailable
                        && error.message.starts_with("IDE module root") =>
                {
                    file.clone()
                }
                Err(error) => return Err(error),
            }
        };
        context.check()?;
        items.push((file.clone(), name.clone()));
        context.check()?;
        write_project_modules(&project, &items)?;
        context.check()?;
        Ok(
            json!({"ok":true,"added":true,"file":file,"name":name,"projectFile":project.to_string_lossy(),"moduleCount":items.len(),"note":"改动已写入 .xcproj；需重启 IDE 或在 IDE 内重新加载工程才会生效"}),
        )
    }

    fn module_remove(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let target = if let Some(file) = arguments
            .get("file")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            file_name(file)
        } else if let Some(name) = arguments
            .get("name")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            name.to_owned()
        } else {
            return Ok(business_error("需要 file 或 name 之一"));
        };
        let project = if let Some(project) = arguments
            .get("project")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
        {
            PathBuf::from(project)
        } else {
            match self.project_file(context) {
                Ok(project) => project,
                Err(error)
                    if error.kind == ErrorKind::HostUnavailable
                        && matches!(
                            error.message.as_str(),
                            "IDE getProject returned no active project"
                                | "IDE did not provide the active project file"
                        ) =>
                {
                    return Ok(business_error(
                        "取不到工程文件（IDE 未打开工程，且未传 project）",
                    ));
                }
                Err(error) => return Err(error),
            }
        };
        context.check()?;
        let items = read_project_modules(&project)?;
        context.check()?;
        let mut removed = None;
        let keep: Vec<_> = items
            .into_iter()
            .filter_map(|(path, name)| {
                let path = xml_unescape(&path);
                let name = xml_unescape(&name);
                if removed.is_none() && (file_name(&path) == target || name == target) {
                    removed = Some(file_name(&path));
                    None
                } else {
                    Some((path, name))
                }
            })
            .collect();
        let Some(file) = removed else {
            return Ok(json!({"ok":true,"removed":false,"reason":"工程未引用该模块"}));
        };
        context.check()?;
        write_project_modules(&project, &keep)?;
        context.check()?;
        Ok(
            json!({"ok":true,"removed":true,"file":file,"projectFile":project.to_string_lossy(),"moduleCount":keep.len()}),
        )
    }

    fn module_create(
        &self,
        arguments: &Map<String, Value>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let name = string_arg(arguments, "name")?;
        let location = arguments
            .get("location")
            .and_then(Value::as_str)
            .unwrap_or("project");
        let module_root = if location == "project" {
            None
        } else {
            Some(module_library_root(location)?)
        };
        let root = if location == "project" {
            if let Some(dir) = arguments
                .get("dir")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                PathBuf::from(dir)
            } else if let Some(subdir) = arguments
                .get("subdir")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
            {
                PathBuf::from(subdir)
            } else {
                self.project_root(context)?
            }
        } else {
            let base = module_root.as_ref().expect("library location");
            let subdir = arguments
                .get("dir")
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .or_else(|| {
                    arguments
                        .get("subdir")
                        .and_then(Value::as_str)
                        .filter(|v| !v.is_empty())
                });
            if let Some(subdir) = subdir {
                base.join(safe_module_subdir(subdir)?)
            } else {
                base.clone()
            }
        };
        if location != "project" {
            context.check()?;
            fs::create_dir_all(&root).map_err(io_error)?;
        }
        let header = root.join(format!("module_{name}.h"));
        let source = root.join(format!("module_{name}.cpp"));
        let force = arguments.get("force").map(cpp_bool).unwrap_or(false);
        let header_existed = header.exists();
        let source_existed = source.exists();
        if !force && (header_existed || source_existed) {
            return Ok(
                json!({"ok":false,"error":"目标模块文件已存在，未覆盖（加 force=true 可强制）","header":header.to_string_lossy(),"source":source.to_string_lossy(),"headerExisted":header_existed,"needForce":true}),
            );
        }
        let alias = arguments
            .get("alias")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or(name);
        let author = arguments
            .get("author")
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
            .unwrap_or("XC-MCP-Next");
        let remark = arguments
            .get("remark")
            .and_then(Value::as_str)
            .unwrap_or("");
        let libs = arguments.get("libs").and_then(Value::as_str).unwrap_or("");
        let libs86 = arguments
            .get("libs86")
            .and_then(Value::as_str)
            .unwrap_or("");
        let dlls = arguments.get("dlls").and_then(Value::as_str).unwrap_or("");
        let dlls86 = arguments
            .get("dlls86")
            .and_then(Value::as_str)
            .unwrap_or("");
        let includes = split_list(
            arguments
                .get("includes")
                .and_then(Value::as_str)
                .unwrap_or(""),
        );
        let (libs_x64, libs_x86) = expand_platform_list(libs, libs86);
        let (dlls_x64, dlls_x86) = expand_platform_list(dlls, dlls86);
        let has_86 = !libs_x86.is_empty() || !dlls_x86.is_empty();
        let mut header_text = format!(
            "#pragma once\n//@模块名称  {alias}\n//@版本  1.0.0\n//@日期  {}\n//@作者  {author}\n",
            local_date_text()
        );
        if !remark.is_empty() {
            header_text.push_str(&format!("//@模块备注  {remark}\n"));
        }
        header_text.push_str("//@依赖  module_base.h\n");
        if !libs_x64.is_empty() || !dlls_x64.is_empty() || has_86 {
            header_text.push_str("#ifdef _WIN64\n");
            for library in &libs_x64 {
                header_text.push_str(&format!("//@lib  \"{library}\"\n"));
            }
            for library in &dlls_x64 {
                header_text.push_str(&format!("//@复制文件 @当前模块路径 \"{library}\"\n"));
            }
            if has_86 {
                header_text.push_str("#else\n");
                for library in &libs_x86 {
                    header_text.push_str(&format!("//@lib  \"{library}\"\n"));
                }
                for library in &dlls_x86 {
                    header_text.push_str(&format!("//@复制文件 @当前模块路径 \"{library}\"\n"));
                }
            }
            header_text.push_str("#endif\n");
        }
        for include in &includes {
            header_text.push_str(&format!("//@包含目录 @当前模块路径 \"{include}\"\n"));
        }
        header_text.push_str(&format!("//@src \"module_{name}.cpp\"\n//@模块信息结束\n#if defined(XC_MOUDLE) || defined(XC_MODULE)\n#include \"module_base.h\"\n#endif\n\n//@分组{{ {alias}\n//@别名  {alias}_初始化()\n//@备注  模块初始化占位函数\n//@返回  成功返回真\nint xcl_{name}_init();\n//@分组}}\n"));
        let source_text = format!(
            "#include \"module_{name}.h\"\n\nint xcl_{name}_init() {{\n    return 1;\n}}\n"
        );
        let (header_bytes, _, _) = encode_for_existing(&header, &header_text, None)?;
        let (source_bytes, _, _) = encode_for_existing(&source, &source_text, None)?;
        context.check()?;
        atomic_write(&header, &header_bytes)?;
        context.check()?;
        atomic_write(&source, &source_bytes)?;
        context.check()?;
        let mut result = json!({"ok":true,"header":header.to_string_lossy(),"source":source.to_string_lossy(),"module":alias,"headerExisted":header_existed,"location":location,"moduleDir":root.to_string_lossy(),"addedToProject":false});
        if let Some(module_root) = module_root {
            result["moduleRoot"] = json!(module_root.to_string_lossy());
        }
        if !libs_x64.is_empty() || !dlls_x64.is_empty() || has_86 {
            result["libsX64"] = json!(libs_x64);
            result["dllsX64"] = json!(dlls_x64);
            if has_86 {
                result["libsX86"] = json!(libs_x86);
                result["dllsX86"] = json!(dlls_x86);
            }
        }
        if !includes.is_empty() {
            result["includes"] = json!(includes);
        }
        let mut missing = Vec::new();
        for relative in libs_x64
            .iter()
            .chain(&libs_x86)
            .chain(&dlls_x64)
            .chain(&dlls_x86)
        {
            context.check()?;
            if !root.join(relative).is_file() {
                missing.push(relative.clone());
            }
        }
        if !missing.is_empty() {
            result["missing"] = json!(missing);
            result["warnings"] = json!(["以下库文件在模块目录下不存在，编译会 LNK1104"]);
        }
        if has_86 {
            let mut warnings = result["warnings"].as_array().cloned().unwrap_or_default();
            if !root.join("x64").is_dir() {
                warnings.push(json!("模块目录下没有 x64\\ 子目录"));
            }
            if !root.join("x86").is_dir() {
                warnings.push(json!(
                    "模块目录下没有 x86\\ 子目录，生成的 32 位分支会链接失败"
                ));
            }
            result["warnings"] = json!(warnings);
        }
        if arguments.get("addToProject").map(cpp_bool).unwrap_or(true) {
            let add = self.module_add(&json_map(json!({"file":header.file_name().unwrap_or_default().to_string_lossy(),"name":alias})), context);
            match add {
                Ok(add) if add["ok"] == true => {
                    result["addedToProject"] = Value::Bool(true);
                    result["addResult"] = json!(serde_json::to_string(&add)
                        .unwrap_or_default()
                        .chars()
                        .take(900)
                        .collect::<String>());
                }
                Ok(add) => {
                    result["addedToProject"] = Value::Bool(false);
                    result["addError"] = json!(serde_json::to_string(&add)
                        .unwrap_or_default()
                        .chars()
                        .take(900)
                        .collect::<String>());
                }
                Err(error) if error.kind == ErrorKind::HostUnavailable => {
                    result["addedToProject"] = Value::Bool(false);
                    result["addError"] =
                        json!(serde_json::to_string(&business_error(&error.message))
                            .unwrap_or_default()
                            .chars()
                            .take(900)
                            .collect::<String>());
                }
                Err(error) if outcome_is_unknown(&error) => return Err(error),
                Err(error) => {
                    result["addedToProject"] = Value::Bool(false);
                    result["addError"] =
                        json!(serde_json::to_string(&business_error(&error.message))
                            .unwrap_or_default()
                            .chars()
                            .take(900)
                            .collect::<String>());
                }
            }
        }
        Ok(result)
    }

    fn project_root(&self, context: &ToolContext<'_>) -> Result<PathBuf, ToolError> {
        let directory = self.host("project root")?.project(context)?.directory;
        if directory.is_empty() {
            return Err(host_unavailable(
                "IDE did not provide the active project directory",
            ));
        }
        Ok(PathBuf::from(directory))
    }
    fn project_file(&self, context: &ToolContext<'_>) -> Result<PathBuf, ToolError> {
        let file = self.host("project file")?.project(context)?.file;
        if file.is_empty() {
            return Err(host_unavailable(
                "IDE did not provide the active project file",
            ));
        }
        Ok(PathBuf::from(file))
    }

    fn scoped_path(
        &self,
        path: &str,
        allow_outside: bool,
        context: &ToolContext<'_>,
    ) -> Result<PathBuf, ToolError> {
        if allow_outside {
            let path = PathBuf::from(path);
            if path.as_os_str().is_empty() {
                return Err(invalid_input("路径为空"));
            }
            return Ok(path);
        }
        let mut project_root = None;
        match self
            .host("project root")
            .and_then(|host| host.project(context))
        {
            Ok(project) if !project.directory.is_empty() => {
                project_root = Some(PathBuf::from(project.directory));
            }
            Ok(_) => {}
            Err(error) if error.kind == ErrorKind::HostUnavailable => {}
            Err(error) => return Err(error),
        }
        let paths = xcmcp_host_win::host_paths().ok();
        let ide_root = ide_root_from_paths(
            paths.as_ref(),
            std::env::var_os("XC_IDE_ROOT").map(PathBuf::from),
        )
        .ok();
        let roots = scoped_roots(project_root, ide_root.as_deref(), paths.as_ref());
        checked_path(path, false, &roots)
    }

    fn scan_modules(
        &self,
        include_dev: bool,
        limit: usize,
        context: &ToolContext<'_>,
    ) -> Result<(Vec<ModuleEntry>, Vec<PathBuf>), ToolError> {
        let ide_root = ide_root_path()?;
        let data = ide_root.join("data");
        if !data.is_dir() {
            return Err(host_unavailable(
                "IDE module root does not contain a data directory",
            ));
        }
        let mut roots = vec![data.join("XC-Module")];
        if include_dev {
            roots.push(data.join("XC-Module-dev"));
        }
        let mut modules = Vec::new();
        for root in &roots {
            context.check()?;
            match scan_module_dir(root, 0, &mut modules, limit, module_scan_cache(), context) {
                Ok(()) => {}
                Err(error) if error.kind == ErrorKind::OperationFailed && !root.exists() => {}
                Err(error) => return Err(error),
            }
        }
        Ok((modules, roots))
    }
}

#[derive(Clone, Debug)]
struct ModuleEntry {
    file: String,
    name: String,
    version: String,
    author: String,
    remark: String,
    deps: Vec<String>,
    path: String,
}

#[derive(Clone)]
struct CachedModuleHeader {
    modified: SystemTime,
    size: u64,
    entry: ModuleEntry,
}

#[derive(Clone)]
struct CachedModuleDirectory {
    modified: Option<SystemTime>,
    subdirs: Vec<std::ffi::OsString>,
    module_files: Vec<std::ffi::OsString>,
}

#[derive(Default)]
struct ModuleScanCache {
    headers: Mutex<HashMap<PathBuf, CachedModuleHeader>>,
    directories: Mutex<HashMap<PathBuf, CachedModuleDirectory>>,
    hits: AtomicU64,
    misses: AtomicU64,
}

impl ModuleScanCache {
    fn stats(&self) -> (u64, u64) {
        (
            self.hits.load(Ordering::Relaxed),
            self.misses.load(Ordering::Relaxed),
        )
    }

    fn get_header(
        &self,
        path: &Path,
        modified: Option<SystemTime>,
        size: u64,
    ) -> Option<ModuleEntry> {
        let entry = self
            .headers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(path)
            .filter(|cached| Some(cached.modified) == modified && cached.size == size)
            .map(|cached| cached.entry.clone());
        if entry.is_some() {
            self.hits.fetch_add(1, Ordering::Relaxed);
        } else {
            self.misses.fetch_add(1, Ordering::Relaxed);
        }
        entry
    }

    fn store_header(
        &self,
        path: PathBuf,
        modified: Option<SystemTime>,
        size: u64,
        entry: ModuleEntry,
    ) {
        let Some(modified) = modified else {
            return;
        };
        let mut headers = self
            .headers
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if headers.len() >= MODULE_HEADER_CACHE_CAPACITY {
            headers.clear();
        }
        headers.insert(
            path,
            CachedModuleHeader {
                modified,
                size,
                entry,
            },
        );
    }

    fn directory_listing(
        &self,
        path: &Path,
        context: &ToolContext<'_>,
    ) -> Result<Option<CachedModuleDirectory>, ToolError> {
        context.check()?;
        let Ok(metadata) = fs::metadata(path) else {
            return Ok(None);
        };
        if !metadata.is_dir() {
            return Ok(None);
        }
        let modified = metadata.modified().ok();
        if let Some(modified) = modified {
            let cached = self
                .directories
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner)
                .get(path)
                .filter(|cached| cached.modified == Some(modified))
                .cloned();
            if cached.is_some() {
                return Ok(cached);
            }
        }

        context.check()?;
        let Ok(directory) = fs::read_dir(path) else {
            return Ok(None);
        };
        const SKIPPED_DIRS: &[&str] = &["obj", ".git", "doc", "lib", "x64", "x86", "vendor"];
        let mut listing = CachedModuleDirectory {
            modified,
            subdirs: Vec::new(),
            module_files: Vec::new(),
        };
        for entry in directory {
            context.check()?;
            let Ok(entry) = entry else {
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                continue;
            };
            let name = entry.file_name();
            if file_type.is_dir() {
                let name_text = name.to_string_lossy();
                if !SKIPPED_DIRS.iter().any(|skipped| name_text == *skipped) {
                    listing.subdirs.push(name);
                }
            } else {
                let name_text = name.to_string_lossy();
                if name_text.len() >= 10
                    && name_text.starts_with("module_")
                    && matches!(
                        Path::new(&name).extension().and_then(|ext| ext.to_str()),
                        Some("h" | "xc")
                    )
                {
                    listing.module_files.push(name);
                }
            }
        }

        context.check()?;
        if modified.is_some() {
            let mut directories = self
                .directories
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            if directories.len() >= MODULE_DIRECTORY_CACHE_CAPACITY {
                directories.clear();
            }
            directories.insert(path.to_path_buf(), listing.clone());
        }
        Ok(Some(listing))
    }
}

fn module_scan_cache() -> &'static ModuleScanCache {
    static CACHE: OnceLock<ModuleScanCache> = OnceLock::new();
    CACHE.get_or_init(ModuleScanCache::default)
}

fn is_live_tool(name: &str) -> bool {
    catalog()
        .iter()
        .any(|tool| tool.get("name").and_then(Value::as_str) == Some(name))
}
fn catalog() -> &'static [Value] {
    static CATALOG: OnceLock<Vec<Value>> = OnceLock::new();
    CATALOG.get_or_init(|| serde_json::from_str(LIVE_TOOL_CATALOG).expect("catalog JSON"))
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
                None | Some(Value::Bool(_)) => None,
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
            let has = ["path", "name", "module"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has).then(|| {
                business_error("需要 path / name / module 之一（module 建议同时给 author）")
            })
        }
        "xc_module_search" => {
            let has = ["query", "dependsOn"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has).then(|| business_error("缺少参数 query 或 dependsOn"))
        }
        "xc_module_add" | "xc_module_remove" => {
            let has = ["file", "name"].iter().any(|field| {
                arguments
                    .get(*field)
                    .and_then(Value::as_str)
                    .is_some_and(|value| !value.is_empty())
            });
            (!has).then(|| {
                business_error(if name == "xc_module_add" {
                    "需要 file（模块文件名）或 name（模块名）之一"
                } else {
                    "需要 file 或 name 之一"
                })
            })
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
    let id = cpp_int(arguments.get("menu_id"), 0);
    if command.is_empty() && id != 0 {
        command = match id {
            0x171 => "compile",
            0x174 => "recompile",
            0x172 => "compile_all",
            _ => "",
        }
        .into();
    }
    if command.is_empty() {
        command = "compile".into();
    }
    (!matches!(command.as_str(), "compile" | "recompile" | "compile_all")).then(|| {
        business_error(&format!(
            "未知命令: {command}（可选 compile / recompile / compile_all）"
        ))
    })
}
fn preflight_dialog_arguments(arguments: &Map<String, Value>) -> Option<Value> {
    let invalid = arguments.keys().any(|key| key != "maxChars")
        || arguments
            .get("maxChars")
            .is_some_and(|value| !valid_dialog_limit(value));
    invalid.then(|| json!({"ok":false,"complete":false,"pid":std::process::id(),"count":0,"truncated":false,"dialogs":[],"errors":[{"code":"invalid_arguments","message":"maxChars 必须是 128..65536 的整数；不接受其他参数"}]}))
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
        .filter(|value| !value.is_empty())
    else {
        return Some(business_error("缺少参数 name（模块英文标识，如 mytool）"));
    };
    if !name
        .bytes()
        .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_')
    {
        return Some(business_error("name 只能是字母/数字/下划线"));
    }
    arguments
        .get("location")
        .and_then(Value::as_str)
        .filter(|value| !matches!(*value, "project" | "dev" | "main"))
        .map(|_| business_error("location 只能是 project / dev / main"))
}
fn preflight_new_file(arguments: &Map<String, Value>) -> Option<Value> {
    let Some(name) = arguments
        .get("name")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
    else {
        return Some(business_error("缺少参数 name（不含扩展名）"));
    };
    let extension = arguments
        .get("type")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .unwrap_or("xc");
    if extension != "xc" && extension != "xh" {
        return Some(business_error("type 只能是 xc 或 xh"));
    }
    if name.contains(['\\', '/']) {
        return Some(business_error("name 不能包含路径分隔符"));
    }
    None
}
fn preflight_probe(arguments: &Map<String, Value>) -> Option<Value> {
    let Some(value) = arguments.get("cmd_id") else {
        return Some(business_error("缺少参数 cmd_id"));
    };
    let id = cpp_int(Some(value), 0);
    if !(1..=21).contains(&id) {
        return Some(business_error(
            "cmd_id 必须在 1..21 之间（对应 funSet 的 type 编号）",
        ));
    }
    None
}

fn cpp_int(value: Option<&Value>, default: i32) -> i32 {
    let number = match value {
        Some(Value::Bool(v)) => Some(if *v { 1.0 } else { 0.0 }),
        Some(Value::Number(v)) => v.as_f64(),
        Some(Value::String(v)) => v.parse::<f64>().ok(),
        _ => None,
    };
    let Some(number) = number.filter(|number| !number.is_nan()) else {
        return default;
    };
    number.clamp(-2_147_483_647.0, i32::MAX as f64).trunc() as i32
}
fn cpp_bool(value: &Value) -> bool {
    match value {
        Value::Bool(value) => *value,
        Value::Number(value) => value.as_f64().is_some_and(|number| number != 0.0),
        _ => false,
    }
}
fn numeric_arg(value: Option<&Value>, default: i32) -> i32 {
    match value {
        Some(Value::Number(_)) => cpp_int(value, default),
        _ => default,
    }
}
fn int_arg(value: Option<&Value>, default: i32) -> i32 {
    value
        .map(|value| cpp_int(Some(value), default))
        .unwrap_or(default)
}
fn module_limit(value: Option<&Value>, default: i32) -> usize {
    let limit = int_arg(value, default);
    if limit <= 0 || limit > 500 {
        default as usize
    } else {
        limit as usize
    }
}
fn string_arg<'a>(arguments: &'a Map<String, Value>, field: &str) -> Result<&'a str, ToolError> {
    arguments
        .get(field)
        .and_then(Value::as_str)
        .ok_or_else(|| invalid_input(format!("缺少参数 {field}")))
}
fn parse_bool(value: &Value) -> Result<bool, ToolError> {
    match value {
        Value::Bool(value) => Ok(*value),
        Value::String(value)
            if matches!(
                value.to_ascii_lowercase().as_str(),
                "1" | "true" | "yes" | "on"
            ) =>
        {
            Ok(true)
        }
        Value::String(value)
            if matches!(
                value.to_ascii_lowercase().as_str(),
                "0" | "false" | "no" | "off"
            ) =>
        {
            Ok(false)
        }
        _ => Err(invalid_input("参数必须是 true/false")),
    }
}
fn business_error(message: &str) -> Value {
    json!({"ok":false,"error":message})
}
fn invalid_input(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorKind::InvalidInput, message, RetrySafety::SafeToRetry)
}
fn operation(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        message,
        RetrySafety::NotRetryable,
    )
}
fn host_unavailable(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}
fn outcome_is_unknown(error: &ToolError) -> bool {
    error.retry_safety == RetrySafety::OutcomeUnknown
        || matches!(error.kind, ErrorKind::TimedOut | ErrorKind::Cancelled)
}
fn io_error(error: io::Error) -> ToolError {
    operation(format!("文件操作失败: {error}"))
}

fn checked_path(
    path: &str,
    allow_outside: bool,
    allowed_roots: &[PathBuf],
) -> Result<PathBuf, ToolError> {
    let path = PathBuf::from(path);
    if path.as_os_str().is_empty() {
        return Err(invalid_input("路径为空"));
    }
    if allow_outside {
        return Ok(path);
    }
    if allowed_roots.is_empty() {
        return Err(host_unavailable(
            "无法验证工程或模块库目录；请传 allowOutsideProject=true",
        ));
    }
    let candidate = if path.exists() {
        fs::canonicalize(&path).map_err(io_error)?
    } else {
        let parent = path
            .parent()
            .ok_or_else(|| invalid_input("路径无法规范化"))?;
        fs::canonicalize(parent).map_err(io_error)?.join(
            path.file_name()
                .ok_or_else(|| invalid_input("路径无法规范化"))?,
        )
    };
    if allowed_roots.iter().any(|root| {
        fs::canonicalize(root)
            .ok()
            .is_some_and(|root| path_starts_with(&candidate, &root))
    }) {
        Ok(candidate)
    } else {
        Err(invalid_input(
            "路径不在允许范围内（工程目录）；确需访问请传 allowOutsideProject=true",
        ))
    }
}
fn path_starts_with(candidate: &Path, root: &Path) -> bool {
    #[cfg(windows)]
    {
        let mut candidate = candidate.components();
        let mut root = root.components();
        loop {
            match (candidate.next(), root.next()) {
                (_, None) => return true,
                (Some(candidate), Some(root))
                    if candidate
                        .as_os_str()
                        .to_string_lossy()
                        .eq_ignore_ascii_case(&root.as_os_str().to_string_lossy()) => {}
                _ => return false,
            }
        }
    }
    #[cfg(not(windows))]
    {
        candidate.starts_with(root)
    }
}
fn read_bounded(path: &Path) -> Result<Vec<u8>, ToolError> {
    let metadata = fs::metadata(path).map_err(io_error)?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(operation("文件超过 64MB，拒绝读取"));
    }
    fs::read(path).map_err(io_error)
}
fn read_bounded_with_check(
    path: &Path,
    mut check: impl FnMut() -> Result<(), ToolError>,
) -> Result<Vec<u8>, ToolError> {
    check()?;
    let metadata = fs::metadata(path).map_err(io_error)?;
    check()?;
    if metadata.len() > MAX_FILE_BYTES {
        return Err(operation("文件超过 64MB，拒绝读取"));
    }

    check()?;
    let file = fs::File::open(path).map_err(io_error)?;
    check()?;
    read_bounded_reader(file, check)
}

fn read_bounded_reader(
    mut reader: impl Read,
    mut check: impl FnMut() -> Result<(), ToolError>,
) -> Result<Vec<u8>, ToolError> {
    let mut bytes = Vec::new();
    let mut chunk = [0; FILE_READ_CHUNK_BYTES];

    loop {
        check()?;
        let read_result = reader.read(&mut chunk);
        check()?;
        let read = read_result.map_err(io_error)?;
        if read == 0 {
            return Ok(bytes);
        }
        if bytes.len() as u64 + read as u64 > MAX_FILE_BYTES {
            return Err(operation("文件超过 64MB，拒绝读取"));
        }
        bytes.extend_from_slice(&chunk[..read]);
    }
}

fn scan_function_lines(
    content: &str,
    filter: &str,
    mut check: impl FnMut() -> Result<(), ToolError>,
) -> Result<Vec<(String, usize)>, ToolError> {
    const FUNCTION_MARKER: &str = "函数";
    let mut functions = Vec::new();
    let mut line_start = 0;
    let mut line_number = 1;
    let mut marker_start = None;
    let mut chunk_start = 0;

    while chunk_start < content.len() {
        check()?;
        let mut chunk_end = (chunk_start + FUNCTION_SCAN_CHECK_BYTES).min(content.len());
        while !content.is_char_boundary(chunk_end) {
            chunk_end -= 1;
        }

        let mut segment_start = chunk_start;
        while segment_start < chunk_end {
            let newline = content[segment_start..chunk_end]
                .find('\n')
                .map(|offset| segment_start + offset);
            let segment_end = newline.unwrap_or(chunk_end);

            if marker_start.is_none() {
                let mut search_start = segment_start
                    .saturating_sub(FUNCTION_MARKER.len().saturating_sub(1))
                    .max(line_start);
                while !content.is_char_boundary(search_start) {
                    search_start -= 1;
                }
                if let Some(offset) = content[search_start..segment_end].find(FUNCTION_MARKER) {
                    marker_start = Some(search_start + offset);
                }
            }

            if let Some(newline) = newline {
                let mut line_end = newline;
                if line_end > line_start && content.as_bytes()[line_end - 1] == b'\r' {
                    line_end -= 1;
                }
                push_function_line(
                    &content[line_start..line_end],
                    line_number,
                    marker_start.map(|marker_start| marker_start - line_start),
                    filter,
                    &mut functions,
                    &mut check,
                )?;
                line_start = newline + 1;
                line_number += 1;
                marker_start = None;
                segment_start = line_start;
            } else {
                break;
            }
        }
        chunk_start = chunk_end;
    }

    if line_start < content.len() {
        push_function_line(
            &content[line_start..],
            line_number,
            marker_start.map(|marker_start| marker_start - line_start),
            filter,
            &mut functions,
            &mut check,
        )?;
    }
    check()?;
    Ok(functions)
}

fn append_function_matches(
    output: &mut Vec<Value>,
    matches: impl IntoIterator<Item = (String, usize)>,
    file_name: &str,
    context: &ToolContext<'_>,
) -> Result<(), ToolError> {
    for (name, line_no) in matches {
        context.check()?;
        output.push(json!({"name":name,"file":file_name,"line":line_no}));
    }
    Ok(())
}

fn push_function_line(
    line: &str,
    line_number: usize,
    marker_start: Option<usize>,
    filter: &str,
    functions: &mut Vec<(String, usize)>,
    check: &mut impl FnMut() -> Result<(), ToolError>,
) -> Result<(), ToolError> {
    let Some(marker_start) = marker_start else {
        return Ok(());
    };
    let candidate = function_name(line, marker_start, check)?;
    if let Some(candidate) = candidate {
        if filter.is_empty() || contains_with_check(candidate, filter, check)? {
            functions.push((candidate.to_owned(), line_number));
        }
    }
    Ok(())
}

fn function_name<'a>(
    line: &'a str,
    marker_start: usize,
    check: &mut impl FnMut() -> Result<(), ToolError>,
) -> Result<Option<&'a str>, ToolError> {
    let bytes = line.as_bytes();
    let start = advance_while(
        bytes,
        marker_start + "函数".len(),
        |byte| matches!(byte, b' ' | b'\t'),
        check,
    )?;
    let end = advance_while(
        bytes,
        start,
        |byte| !matches!(byte, b'(' | b' ' | b'\t'),
        check,
    )?;
    let name_start = advance_while(bytes, end, |byte| matches!(byte, b' ' | b'\t'), check)?;
    let candidate = if name_start < bytes.len() && bytes[name_start] != b'(' {
        let name_end = advance_while(
            bytes,
            name_start,
            |byte| !matches!(byte, b'(' | b' ' | b'\t'),
            check,
        )?;
        &line[name_start..name_end]
    } else {
        &line[start..end]
    };
    Ok((!candidate.is_empty()).then_some(candidate))
}

fn advance_while(
    bytes: &[u8],
    mut index: usize,
    mut matches: impl FnMut(u8) -> bool,
    check: &mut impl FnMut() -> Result<(), ToolError>,
) -> Result<usize, ToolError> {
    let mut checked_at = index;
    while index < bytes.len() && matches(bytes[index]) {
        if index - checked_at >= FUNCTION_SCAN_CHECK_BYTES {
            check()?;
            checked_at = index;
        }
        index += 1;
    }
    Ok(index)
}

fn contains_with_check(
    haystack: &str,
    needle: &str,
    check: &mut impl FnMut() -> Result<(), ToolError>,
) -> Result<bool, ToolError> {
    let haystack = haystack.as_bytes();
    let needle = needle.as_bytes();
    check()?;
    if needle.is_empty() {
        return Ok(true);
    }
    if haystack.len() < needle.len() {
        return Ok(false);
    }

    let mut prefix_lengths = Vec::with_capacity(needle.len());
    prefix_lengths.push(0);
    let mut prefix_length = 0;
    let mut steps_since_check = 0;
    for index in 1..needle.len() {
        while prefix_length > 0 && needle[index] != needle[prefix_length] {
            prefix_length = prefix_lengths[prefix_length - 1];
            steps_since_check += 1;
            if steps_since_check >= FUNCTION_MATCH_CHECK_STEPS {
                check()?;
                steps_since_check = 0;
            }
        }
        if needle[index] == needle[prefix_length] {
            prefix_length += 1;
        }
        prefix_lengths.push(prefix_length);
        steps_since_check += 1;
        if steps_since_check >= FUNCTION_MATCH_CHECK_STEPS {
            check()?;
            steps_since_check = 0;
        }
    }

    let mut matched = 0;
    steps_since_check = 0;
    for &byte in haystack {
        while matched > 0 && byte != needle[matched] {
            matched = prefix_lengths[matched - 1];
            steps_since_check += 1;
            if steps_since_check >= FUNCTION_MATCH_CHECK_STEPS {
                check()?;
                steps_since_check = 0;
            }
        }
        if byte == needle[matched] {
            matched += 1;
            if matched == needle.len() {
                check()?;
                return Ok(true);
            }
        }
        steps_since_check += 1;
        if steps_since_check >= FUNCTION_MATCH_CHECK_STEPS {
            check()?;
            steps_since_check = 0;
        }
    }
    check()?;
    Ok(false)
}

fn encode_for_existing(
    path: &Path,
    text: &str,
    bom_override: Option<bool>,
) -> Result<(Vec<u8>, bool, bool), ToolError> {
    let mut existing = Vec::with_capacity(8191);
    let opened = match fs::File::open(path) {
        Ok(file) => {
            file.take(8191)
                .read_to_end(&mut existing)
                .map_err(io_error)?;
            true
        }
        Err(_) => false,
    };
    let mut bom = existing.starts_with(&[0xef, 0xbb, 0xbf]);
    let mut crlf = existing.windows(2).any(|window| window == b"\r\n");
    if !opened
        && matches!(
            path.extension().and_then(|e| e.to_str()),
            Some("xc" | "xh" | "xcs" | "h" | "hpp" | "cpp" | "cc")
        )
    {
        bom = true;
        crlf = true;
    }
    if let Some(value) = bom_override {
        bom = value;
    }
    let normalized = if crlf {
        text.replace("\r\n", "\n").replace('\n', "\r\n")
    } else {
        text.to_owned()
    };
    let mut bytes = Vec::with_capacity(normalized.len() + usize::from(bom) * 3);
    if bom {
        bytes.extend_from_slice(&[0xef, 0xbb, 0xbf]);
    }
    bytes.extend_from_slice(normalized.as_bytes());
    Ok((bytes, bom, crlf))
}
fn atomic_write(path: &Path, bytes: &[u8]) -> Result<(), ToolError> {
    let temp = PathBuf::from(format!("{}.xcmcp_tmp", path.to_string_lossy()));
    let write_result = (|| {
        let mut file = fs::File::create(&temp).map_err(io_error)?;
        file.write_all(bytes).map_err(io_error)?;
        file.sync_all().map_err(io_error)
    })();
    if let Err(error) = write_result {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if let Err(error) = fs::rename(&temp, path) {
        let _ = fs::remove_file(&temp);
        return Err(io_error(error));
    }
    Ok(())
}
fn tail_text(text: &str, lines: usize, chars: usize) -> String {
    let mut output = text.to_owned();
    if lines > 0 && !output.is_empty() {
        let mut line_count = 1;
        let mut cut = 0;
        for (index, byte) in output.as_bytes().iter().enumerate().rev() {
            if *byte == b'\n' && index + 1 < output.len() {
                line_count += 1;
                if line_count > lines {
                    cut = index + 1;
                    break;
                }
            }
        }
        if cut > 0 {
            output.drain(..cut);
        }
    }
    if output.len() > chars {
        let mut start = output.len() - chars;
        while !output.is_char_boundary(start) {
            start += 1;
        }
        output.drain(..start);
    }
    output
}

fn ide_root_path() -> Result<PathBuf, ToolError> {
    let paths = xcmcp_host_win::host_paths().ok();
    ide_root_from_paths(
        paths.as_ref(),
        std::env::var_os("XC_IDE_ROOT").map(PathBuf::from),
    )
}

fn ide_root_from_paths(
    paths: Option<&xcmcp_host_win::HostPaths>,
    override_root: Option<PathBuf>,
) -> Result<PathBuf, ToolError> {
    let root_for_data = |candidate: &Path| {
        if candidate.join("data").is_dir() {
            Some(candidate.to_path_buf())
        } else if candidate
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| name.eq_ignore_ascii_case("data"))
        {
            candidate.parent().map(Path::to_path_buf)
        } else {
            None
        }
    };

    if let Some(paths) = paths {
        if let Some(root) = root_for_data(&paths.ide_root) {
            return Ok(root);
        }
        for ancestor in paths.plugin_file.ancestors() {
            if ancestor
                .file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case("data"))
            {
                if let Some(root) = ancestor.parent() {
                    return Ok(root.to_path_buf());
                }
            }
        }
    }
    if let Some(override_root) = override_root.as_deref() {
        if let Some(root) = root_for_data(override_root) {
            return Ok(root);
        }
    }
    Err(host_unavailable(
        "IDE module root could not be found from the running IDE or XC_IDE_ROOT",
    ))
}

fn scoped_roots(
    project_root: Option<PathBuf>,
    ide_root: Option<&Path>,
    host_paths: Option<&xcmcp_host_win::HostPaths>,
) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    if let Some(project_root) = project_root {
        roots.push(project_root);
    }
    if let Some(ide_root) = ide_root {
        let data = ide_root.join("data");
        if data.is_dir() {
            roots.push(data.join("XC-Module"));
            roots.push(data.join("XC-Module-dev"));
        }
    }
    if let Some(plugin_dir) = host_paths.and_then(|paths| paths.plugin_file.parent()) {
        roots.push(plugin_dir.to_path_buf());
    }
    roots
}

fn module_library_root(location: &str) -> Result<PathBuf, ToolError> {
    let root = ide_root_path()?;
    let data = root.join("data");
    if !data.is_dir() {
        return Err(host_unavailable(
            "IDE module root does not contain a data directory",
        ));
    }
    match location {
        "main" => Ok(data.join("XC-Module")),
        "dev" => Ok(data.join("XC-Module-dev")),
        _ => Err(invalid_input("location 只能是 project / dev / main")),
    }
}

fn safe_module_subdir(value: &str) -> Result<PathBuf, ToolError> {
    let normalized = value.replace('/', "\\");
    let mut result = PathBuf::new();
    for segment in normalized.split('\\').filter(|segment| !segment.is_empty()) {
        if segment == ".." || segment.contains(':') {
            return Err(invalid_input("dir 不允许包含 .. 段或冒号"));
        }
        result.push(segment);
    }
    Ok(result)
}

fn split_list(value: &str) -> Vec<String> {
    value
        .split([';', ',', ' ', '\t', '\r', '\n'])
        .filter(|item| !item.is_empty())
        .map(str::to_owned)
        .collect()
}

fn expand_platform_list(base: &str, extra_86: &str) -> (Vec<String>, Vec<String>) {
    let base_items = split_list(base);
    let x64 = base_items
        .iter()
        .map(|item| {
            if has_dir_prefix(item) {
                item.clone()
            } else {
                format!("x64\\{item}")
            }
        })
        .collect();
    let mut x86 = base_items
        .iter()
        .map(|item| {
            if has_dir_prefix(item) {
                swap_platform_dir(item, "x86")
            } else {
                format!("x86\\{item}")
            }
        })
        .collect::<Vec<_>>();
    let extra_items = split_list(extra_86);
    if !extra_items.is_empty() {
        x86.clear();
        x86.extend(extra_items.into_iter().map(|item| {
            if has_dir_prefix(&item) {
                item
            } else {
                format!("x86\\{item}")
            }
        }));
    }
    (x64, x86)
}

fn has_dir_prefix(value: &str) -> bool {
    value.contains(['\\', '/'])
}

fn swap_platform_dir(value: &str, platform: &str) -> String {
    match value.find(['\\', '/']) {
        Some(index) => format!("{platform}\\{}", &value[index + 1..]),
        None => format!("{platform}\\{value}"),
    }
}

fn local_date_text() -> String {
    chrono::Local::now().format("%Y-%m-%d").to_string()
}
fn scan_projects(
    root: &Path,
    depth: usize,
    max_depth: usize,
    scanned: &mut usize,
    projects: &mut Vec<Value>,
    context: &ToolContext<'_>,
) -> Result<(), ToolError> {
    context.check()?;
    if depth > max_depth || projects.len() >= 500 {
        return Ok(());
    }
    *scanned += 1;
    const SKIPPED_DIRS: &[&str] = &[
        "obj",
        "bin",
        "node_modules",
        ".git",
        ".vs",
        ".idea",
        "x64",
        "x86",
        "packages",
        "vendor",
        "Debug",
        "Release",
        "Debug64",
        "Release64",
    ];
    let Ok(directory) = fs::read_dir(root) else {
        return Ok(());
    };
    let mut child_dirs = Vec::new();
    let mut project_file = None;
    for entry in directory {
        context.check()?;
        let Ok(entry) = entry else {
            continue;
        };
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            let name = entry.file_name().to_string_lossy().to_string();
            if !SKIPPED_DIRS
                .iter()
                .any(|skipped| name.eq_ignore_ascii_case(skipped))
            {
                child_dirs.push(entry.path());
            }
        } else if entry.path().extension().and_then(|e| e.to_str()) == Some("xcproj")
            && entry.file_name().to_string_lossy().len() > 7
            && project_file.is_none()
        {
            project_file = Some(entry.file_name().to_string_lossy().to_string());
        }
    }
    if let Some(project_file) = project_file {
        projects.push(json!({"dir":root.to_string_lossy(),"project_file":project_file}));
    }
    for child in child_dirs {
        context.check()?;
        scan_projects(&child, depth + 1, max_depth, scanned, projects, context)?;
    }
    Ok(())
}
fn scan_module_dir(
    root: &Path,
    depth: usize,
    output: &mut Vec<ModuleEntry>,
    limit: usize,
    cache: &ModuleScanCache,
    context: &ToolContext<'_>,
) -> Result<(), ToolError> {
    context.check()?;
    if depth > 4 || output.len() >= limit {
        return Ok(());
    }
    let Some(listing) = cache.directory_listing(root, context)? else {
        return Ok(());
    };
    for name in listing.module_files {
        context.check()?;
        if output.len() >= limit {
            break;
        }
        let path = root.join(&name);
        let Ok(metadata) = fs::metadata(&path) else {
            continue;
        };
        if !metadata.is_file() {
            continue;
        }
        let modified = metadata.modified().ok();
        let size = metadata.len();
        if let Some(entry) = cache.get_header(&path, modified, size) {
            output.push(entry);
            continue;
        }
        let file = name.to_string_lossy().into_owned();
        let mut module = ModuleEntry {
            file,
            name: String::new(),
            version: String::new(),
            author: String::new(),
            remark: String::new(),
            deps: Vec::new(),
            path: path.to_string_lossy().into_owned(),
        };
        // Keep unreadable modules in the listing, but retry them on the next scan.
        let parsed = match read_bounded_with_check(&path, || context.check()) {
            Ok(raw) => match std::str::from_utf8(&raw) {
                Ok(text) => {
                    parse_module_header(
                        text.strip_prefix('\u{feff}').unwrap_or(text),
                        &mut module,
                        context,
                    )?;
                    true
                }
                Err(_) => false,
            },
            Err(error) if error.kind == ErrorKind::OperationFailed => false,
            Err(error) => return Err(error),
        };
        if module.name.is_empty() {
            module.name.clone_from(&module.file);
        }
        if parsed {
            cache.store_header(path, modified, size, module.clone());
        }
        output.push(module);
    }
    for name in listing.subdirs {
        if output.len() >= limit {
            break;
        }
        scan_module_dir(&root.join(name), depth + 1, output, limit, cache, context)?;
    }
    context.check()
}

fn parse_module_header(
    text: &str,
    module: &mut ModuleEntry,
    context: &ToolContext<'_>,
) -> Result<(), ToolError> {
    let mut got_remark = false;
    for line in text.lines().take(320) {
        context.check()?;
        let line = line.trim();
        if line.contains("//@模块信息结束") {
            break;
        }
        for (tag, field) in [
            ("//@模块名称", 0),
            ("//@版本", 1),
            ("//@作者", 2),
            ("//@模块备注", 3),
        ] {
            if let Some(value) = line.strip_prefix(tag) {
                if field == 1 && line.starts_with("//@版本信息") {
                    continue;
                }
                let value = value.trim();
                match field {
                    0 => module.name = value.into(),
                    1 => module.version = value.into(),
                    2 => module.author = value.into(),
                    3 => {
                        module.remark = value.into();
                        got_remark = !value.is_empty();
                    }
                    _ => {}
                }
            }
        }
        if let Some(value) = line.strip_prefix("//@依赖") {
            module.deps.extend(
                value
                    .split(|c: char| c == ',' || c == ';' || c.is_whitespace() || c == '"')
                    .filter(|v| !v.is_empty() && *v != "无")
                    .map(str::to_owned),
            );
            continue;
        }
        if !got_remark
            && !module.name.is_empty()
            && line.len() > 2
            && !line.starts_with('/')
            && module.remark.is_empty()
            && !line.starts_with("//@")
        {
            module.remark = line.to_owned();
        }
    }
    Ok(())
}

fn file_name(path: &str) -> String {
    Path::new(path)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into()
}
fn read_project_modules(path: &Path) -> Result<Vec<(String, String)>, ToolError> {
    let raw = read_bounded(path)?;
    let text = String::from_utf8(raw).map_err(|_| operation("工程文件不是有效的 UTF-8 文本"))?;
    let start = text
        .find("<modules>")
        .ok_or_else(|| operation("xcproj 里没有 <modules> 节点"))?
        + 9;
    let end = text[start..]
        .find("</modules>")
        .map(|v| start + v)
        .ok_or_else(|| operation("xcproj 里没有 </modules> 节点"))?;
    let mut result = Vec::new();
    let mut cursor = start;
    while let Some(offset) = text[cursor..end].find("<item") {
        let begin = cursor + offset;
        let close = text[begin..end]
            .find('>')
            .ok_or_else(|| operation("xcproj item 无效"))?
            + begin;
        let tag = &text[begin..=close];
        result.push((xml_attr_raw(tag, "path"), xml_attr_raw(tag, "name")));
        cursor = close + 1;
    }
    Ok(result)
}
fn write_project_modules(path: &Path, items: &[(String, String)]) -> Result<(), ToolError> {
    let raw = read_bounded(path)?;
    let text = String::from_utf8(raw).map_err(|_| operation("工程文件不是有效的 UTF-8 文本"))?;
    let start = text
        .find("<modules>")
        .ok_or_else(|| operation("xcproj 里没有 <modules> 节点"))?
        + 9;
    let end = text[start..]
        .find("</modules>")
        .map(|v| start + v)
        .ok_or_else(|| operation("xcproj 里没有 </modules> 节点"))?;
    let mut raw_items = Vec::new();
    let mut cursor = start;
    while let Some(offset) = text[cursor..end].find("<item") {
        let begin = cursor + offset;
        let tag_end = text[begin..end]
            .find('>')
            .map(|offset| begin + offset)
            .ok_or_else(|| operation("xcproj item 无效"))?;
        let item_end = if tag_end > begin && text.as_bytes()[tag_end - 1] == b'/' {
            tag_end + 1
        } else {
            text[tag_end + 1..end]
                .find("</item>")
                .map(|offset| tag_end + 1 + offset + "</item>".len())
                .ok_or_else(|| operation("xcproj item 无效"))?
        };
        raw_items.push(text[begin..item_end].to_owned());
        cursor = item_end;
    }
    let mut block = String::from("\n");
    for (item_path, name) in items {
        let existing = raw_items
            .iter()
            .find(|item| xml_attr(item, "path") == *item_path);
        let line = if let Some(existing) = existing {
            update_item_name(existing, name)
        } else {
            format!(
                "<item path=\"{}\" name=\"{}\" />",
                xml_escape(item_path),
                xml_escape(name)
            )
        };
        block.push_str("\t\t");
        block.push_str(&line);
        block.push('\n');
    }
    block.push('\t');
    let output = format!("{}{}{}", &text[..start], block, &text[end..]);
    let (bytes, _, _) = encode_for_existing(path, &output, None)?;
    atomic_write(path, &bytes)
}
fn xml_attr(tag: &str, key: &str) -> String {
    xml_unescape(&xml_attr_raw(tag, key))
}
fn xml_attr_raw(tag: &str, key: &str) -> String {
    let marker = format!("{key}=\"");
    let Some(start) = tag.find(&marker) else {
        return String::new();
    };
    let start = start + marker.len();
    let Some(end) = tag[start..].find('"') else {
        return String::new();
    };
    tag[start..start + end].to_owned()
}
fn update_item_name(item: &str, name: &str) -> String {
    let Some(marker) = item.find("name=\"") else {
        let end = item.rfind('>').unwrap_or(item.len());
        let insert = if end > 0 && item.as_bytes()[end - 1] == b'/' {
            let slash = end - 1;
            let padding = if slash > 0 && item.as_bytes()[slash - 1] == b' ' {
                ""
            } else {
                " "
            };
            return format!(
                "{}{}name=\"{}\"{}",
                &item[..slash],
                padding,
                xml_escape(name),
                &item[slash..]
            );
        } else {
            end
        };
        let padding = if insert > 0 && item.as_bytes()[insert - 1] == b' ' {
            ""
        } else {
            " "
        };
        return format!(
            "{}{}name=\"{}\"{}",
            &item[..insert],
            padding,
            xml_escape(name),
            &item[insert..]
        );
    };
    let value_start = marker + "name=\"".len();
    let Some(value_len) = item[value_start..].find('"') else {
        return item.to_owned();
    };
    let value_end = value_start + value_len;
    format!(
        "{}{}{}",
        &item[..value_start],
        xml_escape(name),
        &item[value_end..]
    )
}
fn xml_escape(value: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}
fn xml_unescape(value: &str) -> String {
    let mut output = String::with_capacity(value.len());
    let mut remaining = value;
    while let Some(ampersand) = remaining.find('&') {
        output.push_str(&remaining[..ampersand]);
        let entity_start = &remaining[ampersand..];
        let replacement = [
            ("&amp;", "&"),
            ("&lt;", "<"),
            ("&gt;", ">"),
            ("&quot;", "\""),
            ("&apos;", "'"),
        ]
        .iter()
        .find_map(|(entity, replacement)| {
            entity_start
                .starts_with(entity)
                .then_some((*entity, *replacement))
        });
        if let Some((entity, replacement)) = replacement {
            output.push_str(replacement);
            remaining = &entity_start[entity.len()..];
        } else {
            output.push('&');
            remaining = &entity_start[1..];
        }
    }
    output.push_str(remaining);
    output
}
fn json_map(value: Value) -> Map<String, Value> {
    value.as_object().cloned().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;

    struct CancelAfterFirstChunk<'a> {
        cancellation: &'a xcmcp_core::Cancellation,
        read_calls: &'a Cell<usize>,
    }

    impl Read for CancelAfterFirstChunk<'_> {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            self.read_calls.set(self.read_calls.get() + 1);
            buffer.fill(b'x');
            self.cancellation.cancel();
            Ok(buffer.len())
        }
    }

    struct FilledReader {
        remaining: u64,
    }

    impl Read for FilledReader {
        fn read(&mut self, buffer: &mut [u8]) -> io::Result<usize> {
            let read = buffer.len().min(self.remaining as usize);
            buffer[..read].fill(b'x');
            self.remaining -= read as u64;
            Ok(read)
        }
    }

    #[test]
    fn function_scanning_keeps_filter_and_crlf_line_numbers() {
        let content = "// 注释\r\n函数 foo()\r\n函数 bar()\n";
        let functions = scan_function_lines(content, "bar", || Ok(())).unwrap();

        assert_eq!(functions, vec![(String::from("bar"), 3)]);
    }

    #[test]
    fn function_scanning_propagates_cancellation_and_deadline_mid_file() {
        let content = "x".repeat(FUNCTION_SCAN_CHECK_BYTES * 4);
        for kind in [ErrorKind::Cancelled, ErrorKind::TimedOut] {
            let mut checks = 0;
            let error = scan_function_lines(&content, "", || {
                checks += 1;
                if checks == 3 {
                    Err(ToolError::new(
                        kind,
                        "scan interrupted",
                        RetrySafety::OutcomeUnknown,
                    ))
                } else {
                    Ok(())
                }
            })
            .unwrap_err();

            assert_eq!(error.kind, kind);
            assert_eq!(error.message, "scan interrupted");
            assert_eq!(checks, 3);
        }
    }

    #[test]
    fn function_output_conversion_stops_on_cancellation_between_matches() {
        let cancellation = xcmcp_core::Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        let yielded = Cell::new(0);
        let matches = std::iter::from_fn(|| {
            let next = yielded.get() + 1;
            if next > 3 {
                return None;
            }
            yielded.set(next);
            if next == 2 {
                cancellation.cancel();
            }
            Some((format!("function_{next}"), next))
        });
        let mut output = Vec::new();

        let error =
            append_function_matches(&mut output, matches, "sample.xc", &context).unwrap_err();

        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(yielded.get(), 2);
        assert_eq!(
            output,
            vec![json!({"name":"function_1","file":"sample.xc","line":1})]
        );
    }

    #[test]
    fn bounded_reader_stops_when_cancelled_between_chunks() {
        let cancellation = xcmcp_core::Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        let read_calls = Cell::new(0);
        let reader = CancelAfterFirstChunk {
            cancellation: &cancellation,
            read_calls: &read_calls,
        };

        let error = read_bounded_reader(reader, || context.check()).unwrap_err();

        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(read_calls.get(), 1);
    }

    #[test]
    fn bounded_reader_propagates_timeout_after_a_chunk() {
        let mut checks = 0;
        let error = read_bounded_reader(
            FilledReader {
                remaining: (FILE_READ_CHUNK_BYTES * 2) as u64,
            },
            || {
                checks += 1;
                if checks == 2 {
                    Err(ToolError::new(
                        ErrorKind::TimedOut,
                        "read timed out",
                        RetrySafety::OutcomeUnknown,
                    ))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();

        assert_eq!(error.kind, ErrorKind::TimedOut);
        assert_eq!(checks, 2);
    }

    #[test]
    fn bounded_reader_rejects_files_over_64_mib() {
        let error = read_bounded_reader(
            FilledReader {
                remaining: MAX_FILE_BYTES + 1,
            },
            || Ok(()),
        )
        .unwrap_err();

        assert_eq!(error.kind, ErrorKind::OperationFailed);
        assert_eq!(error.message, "文件超过 64MB，拒绝读取");
    }

    #[test]
    fn function_filter_handles_long_repeated_prefix_nonmatch() {
        let needle = format!("{}b", "a".repeat(FUNCTION_MATCH_CHECK_STEPS * 4));
        let haystack = "a".repeat(FUNCTION_MATCH_CHECK_STEPS * 8);
        let mut check = || Ok(());

        assert!(!contains_with_check(&haystack, &needle, &mut check).unwrap());
    }

    #[test]
    fn function_filter_matches_across_a_read_chunk_boundary() {
        let needle = "cross-boundary-pattern";
        let mut haystack = "x".repeat(FILE_READ_CHUNK_BYTES - needle.len() / 2);
        haystack.push_str(needle);
        let mut check = || Ok(());

        assert!(contains_with_check(&haystack, needle, &mut check).unwrap());
    }

    #[test]
    fn function_filter_propagates_cancellation_during_matching() {
        let cancellation = xcmcp_core::Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        let haystack = "a".repeat(FUNCTION_MATCH_CHECK_STEPS * 2);
        let mut checks = 0;
        let error = contains_with_check(&haystack, "z", &mut || {
            checks += 1;
            if checks == 2 {
                cancellation.cancel();
            }
            context.check()
        })
        .unwrap_err();

        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(checks, 2);
    }

    #[test]
    fn function_filter_propagates_timeout_during_preprocessing() {
        let needle = format!("{}b", "a".repeat(FUNCTION_MATCH_CHECK_STEPS * 3));
        let haystack = "a".repeat(needle.len());
        let mut checks = 0;
        let error = contains_with_check(&haystack, &needle, &mut || {
            checks += 1;
            if checks == 2 {
                Err(ToolError::new(
                    ErrorKind::TimedOut,
                    "filter preprocessing timed out",
                    RetrySafety::OutcomeUnknown,
                ))
            } else {
                Ok(())
            }
        })
        .unwrap_err();

        assert_eq!(error.kind, ErrorKind::TimedOut);
        assert_eq!(checks, 2);
    }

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
    fn probe_preflight_checks_command_range_before_typed_dispatch() {
        for arguments in [
            json!({"cmd_id":4}),
            json!({"cmd_id":4,"allow_unsafe":true,"confirm":"I-UNDERSTAND-THE-RISK"}),
            json!({"cmd_id":20}),
            json!({"cmd_id":21,"allow_unsafe":"true"}),
        ] {
            let arguments = serde_json::from_value(arguments).unwrap();
            assert!(preflight_probe(&arguments).is_none());
        }

        let invalid = serde_json::from_value(json!({"cmd_id":22})).unwrap();
        assert_eq!(
            preflight_probe(&invalid).unwrap()["error"],
            "cmd_id 必须在 1..21 之间（对应 funSet 的 type 编号）"
        );
    }

    #[test]
    fn probe_confirmation_fields_never_enable_plugin_events() {
        let tools = LiveTools::new();
        let cancellation = xcmcp_core::Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        let error = tools
            .call_json(
                "xc_probe_cmd",
                r#"{"cmd_id":20,"arg0":123,"allow_unsafe":true,"confirm":"I-UNDERSTAND-THE-RISK"}"#,
                &context,
            )
            .unwrap_err();

        assert_eq!(error.kind, ErrorKind::HostUnavailable);
        assert!(error.message.contains("execution is disabled"));
        assert!(error
            .message
            .contains("allow_unsafe and confirm do not enable it"));
        assert!(error.message.contains("callbacks 13/14"));
        assert!(error.message.contains("null UTF-16 payload"));
    }

    #[test]
    fn output_tail_matches_cpp_reverse_line_scanning() {
        assert_eq!(tail_text("a\nb\nc\n", 2, 100), "b\nc\n");
        assert_eq!(tail_text("a\nb\nc", 2, 100), "b\nc");
        assert_eq!(tail_text("a\nb", 0, 100), "a\nb");
        assert_eq!(tail_text("中文\n尾", 1, 4), "尾");
    }

    #[test]
    fn module_cache_observes_file_edits_and_directory_changes() {
        let root = std::env::temp_dir().join(format!("xcmcp-module-scan-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let path = root.join("module_demo.h");
        fs::write(&path, "//@模块名称 初始").unwrap();
        let cache = ModuleScanCache::default();
        let cancellation = xcmcp_core::Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        let scan = || {
            let mut modules = Vec::new();
            scan_module_dir(&root, 0, &mut modules, 10, &cache, &context).unwrap();
            modules
        };
        assert_eq!(scan()[0].name, "初始");
        assert_eq!(cache.stats(), (0, 1));
        assert_eq!(scan()[0].name, "初始");
        assert_eq!(cache.stats(), (1, 1));
        fs::write(&path, "//@模块名称 已修改").unwrap();
        assert_eq!(scan()[0].name, "已修改");
        assert_eq!(cache.stats(), (1, 2));
        let stamp = fs::metadata(&path).unwrap().modified().unwrap();
        assert!(cache
            .get_header(
                &path,
                Some(stamp + std::time::Duration::from_secs(1)),
                fs::metadata(&path).unwrap().len()
            )
            .is_none());
        let added = root.join("module_second.xc");
        fs::write(&added, "").unwrap();
        assert_eq!(scan().len(), 2);
        fs::remove_file(path).unwrap();
        let entries = scan();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].name, "module_second.xc");
        cancellation.cancel();
        let error = scan_module_dir(&root, 0, &mut Vec::new(), 10, &cache, &context).unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        fs::remove_file(added).unwrap();
        fs::remove_dir(root).unwrap();
    }

    #[test]
    fn module_library_paths_follow_the_cpp_platform_expansion() {
        assert_eq!(
            expand_platform_list(
                "common.lib;vendor\\sdk\\x.lib;folder/sub.dll",
                "legacy86.lib;x64\\explicit86.lib"
            ),
            (
                vec![
                    String::from("x64\\common.lib"),
                    String::from("vendor\\sdk\\x.lib"),
                    String::from("folder/sub.dll")
                ],
                vec![
                    String::from("x86\\legacy86.lib"),
                    String::from("x64\\explicit86.lib")
                ]
            )
        );
        assert_eq!(
            expand_platform_list("vendor\\sdk\\x.lib;flat.lib", ""),
            (
                vec![
                    String::from("vendor\\sdk\\x.lib"),
                    String::from("x64\\flat.lib")
                ],
                vec![
                    String::from("x86\\sdk\\x.lib"),
                    String::from("x86\\flat.lib")
                ]
            )
        );
    }

    #[test]
    fn installed_ide_root_wins_over_environment_and_plugin_directory_is_scoped() {
        static NEXT_PATH: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let id = NEXT_PATH.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let base = std::env::temp_dir().join(format!("xcmcp-paths-{}-{id}", std::process::id()));
        let installed = base.join("installed");
        let override_root = base.join("override");
        let plugin_dir = installed.join("data").join("plug");
        fs::create_dir_all(installed.join("data")).unwrap();
        fs::create_dir_all(override_root.join("data")).unwrap();
        fs::create_dir_all(&plugin_dir).unwrap();
        let paths = xcmcp_host_win::HostPaths {
            ide_root: installed.clone(),
            plugin_file: plugin_dir.join("plug_xcmcp.dll"),
        };

        assert_eq!(
            ide_root_from_paths(Some(&paths), Some(override_root.clone())).unwrap(),
            installed
        );
        assert_eq!(
            ide_root_from_paths(None, Some(override_root.clone())).unwrap(),
            override_root
        );

        let roots = scoped_roots(None, None, Some(&paths));
        let candidate = plugin_dir.join("plugin-state.json");
        assert_eq!(
            checked_path(&candidate.to_string_lossy(), false, &roots).unwrap(),
            fs::canonicalize(&plugin_dir)
                .unwrap()
                .join("plugin-state.json")
        );
        let _ = fs::remove_dir_all(base);
    }

    #[test]
    fn xml_unescaping_matches_one_pass_entity_decoding() {
        assert_eq!(xml_unescape("a&amp;b &lt;x&gt; &amp;lt;"), "a&b <x> &lt;");
    }

    #[test]
    fn project_module_items_preserve_the_cpp_raw_attribute_values() {
        let path =
            std::env::temp_dir().join(format!("xcmcp-module-items-{}.xcproj", std::process::id()));
        fs::write(
            &path,
            "<project><modules><item path=\"nested/a&amp;lt;b.h\" name=\"M&amp;lt;N\" /></modules></project>",
        )
        .unwrap();

        let items = read_project_modules(&path).unwrap();
        let _ = fs::remove_file(path);

        assert_eq!(
            items,
            vec![("nested/a&amp;lt;b.h".into(), "M&amp;lt;N".into())]
        );
    }
}
