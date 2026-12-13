//! MCP registry for the canonical 62-tool workspace catalog.
//!
//! The registry owns the wire catalog, common argument/session rules and
//! commit semantics. Filesystem/domain services stay in this crate; operations
//! that need the IDE, process runner, compiler, preview host or private desktop
//! are supplied by `WorkspaceHost`. An absent host fails closed.

use crate::domain::{validate_session_name, MemorySessionStore};
use serde_json::{json, Map, Value};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use xcmcp_core::{
    ErrorKind, RetrySafety, SessionStore, ToolContext, ToolError, ToolRegistry, WorkspaceSession,
};

const WORKSPACE_CATALOG: &str = include_str!("catalog.json");

/// Context supplied to the operation adapter after the registry has validated
/// arguments and resolved the call-scoped/session project selection.
pub struct WorkspaceRequest<'a> {
    pub tool: &'a str,
    pub arguments: &'a Value,
    pub session: &'a str,
    pub project: Option<&'a str>,
    pub workspace_ide: Option<&'a str>,
    pub dry_run: bool,
}

/// Injected boundary for IDE, compiler, process, preview and private-IDE work.
/// Implementations return the operation's JSON object only after its actual
/// outcome is known. Compiler diagnostics belong in that object; compiler exit
/// failures must be `OperationFailed`, and deadlines must be `TimedOut`.
pub trait WorkspaceHost: Send + Sync {
    /// `default` may resolve to the IDE's current project; named sessions must
    /// return `None` instead of inheriting the IDE selection.
    fn current_project(&self, context: &ToolContext<'_>) -> Result<Option<String>, ToolError>;

    /// Validate a historical session selection before undo/redo applies it.
    /// Existing adapters may rely on the registry's historical in-memory
    /// contract; concrete filesystem hosts should validate the actual project.
    fn validate_project(
        &self,
        _project_file: &str,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Ok(())
    }

    fn execute(
        &self,
        request: WorkspaceRequest<'_>,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError>;
}

/// Explicit fail-closed adapter for callers that do not provide a host.
/// The production plugin composes `NativeWorkspaceHost`; this remains useful
/// for offline consumers and tests that must not claim host-backed success.
#[derive(Clone, Copy, Debug, Default)]
pub struct HostUnavailableWorkspaceHost;

impl WorkspaceHost for HostUnavailableWorkspaceHost {
    fn current_project(&self, _context: &ToolContext<'_>) -> Result<Option<String>, ToolError> {
        Err(host_unavailable("IDE project state is unavailable"))
    }

    fn execute(
        &self,
        request: WorkspaceRequest<'_>,
        _context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        Err(host_unavailable(&format!(
            "Workspace operation is unavailable without its host adapter: {}",
            request.tool
        )))
    }
}

/// The workspace crate's implementation of the shared MCP registry contract.
pub struct WorkspaceTools {
    sessions: Arc<MemorySessionStore>,
    host: Arc<dyn WorkspaceHost>,
}

impl WorkspaceTools {
    pub fn tool_count(&self) -> usize {
        catalog().len()
    }

    pub fn new(host: Arc<dyn WorkspaceHost>) -> Self {
        Self {
            sessions: Arc::new(MemorySessionStore::default()),
            host,
        }
    }

    pub fn with_sessions(host: Arc<dyn WorkspaceHost>, sessions: Arc<MemorySessionStore>) -> Self {
        Self { sessions, host }
    }

    pub fn sessions(&self) -> &Arc<MemorySessionStore> {
        &self.sessions
    }

    fn call(&self, name: &str, arguments: &str, context: &ToolContext<'_>) -> Value {
        match self.call_inner(name, arguments, context) {
            Ok(mut result) => {
                if !result.is_object() {
                    return error_result(
                        name,
                        ToolError::new(
                            ErrorKind::OperationFailed,
                            "Workspace host returned a non-object result",
                            RetrySafety::NotRetryable,
                        ),
                    );
                }
                if result.get("ok").is_none() {
                    result["ok"] = Value::Bool(true);
                }
                if request_dry_run(arguments) {
                    result["dry_run"] = Value::Bool(true);
                }
                result
            }
            Err(error) => error_result(name, error),
        }
    }

    fn call_inner(
        &self,
        name: &str,
        arguments: &str,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        context.check()?;
        let definition = catalog()
            .iter()
            .find(|definition| definition.get("name").and_then(Value::as_str) == Some(name))
            .ok_or_else(|| invalid(format!("Unknown workspace tool: {name}")))?;
        let schema = definition
            .get("inputSchema")
            .ok_or_else(|| operation("Workspace catalog schema is missing"))?;
        let mut arguments: Value = serde_json::from_str(arguments)
            .map_err(|_| invalid("Tool arguments must be a JSON object"))?;
        let session_name = {
            let values = arguments
                .as_object_mut()
                .ok_or_else(|| invalid("Tool arguments must be a JSON object"))?;
            validate_schema(values, schema)?;
            apply_defaults(values, schema);

            let session_name = values
                .get("workspace_session")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_owned();
            validate_session_name(&session_name)?;

            session_name
        };
        let lock = self.sessions.call_lock(&session_name)?;
        let _session = lock
            .lock()
            .map_err(|_| operation("Workspace session operation is unavailable"))?;
        let values = arguments
            .as_object()
            .ok_or_else(|| invalid("Tool arguments must be a JSON object"))?;

        if is_session_tool(name) {
            return self.session_call(name, values, &session_name, context);
        }

        let stored = self.sessions.snapshot(&session_name)?;
        let project = self.resolve_project(name, values, &session_name, &stored, context)?;
        if project.is_none() && requires_project(name) {
            return Err(ToolError::new(
                ErrorKind::MissingSelection,
                "No project selected for this workspace_session",
                RetrySafety::NotRetryable,
            ));
        }
        context.check()?;
        let dry_run = values
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let request = WorkspaceRequest {
            tool: name,
            arguments: &arguments,
            session: &session_name,
            project: project.as_deref(),
            workspace_ide: values.get("workspace_ide").and_then(Value::as_str),
            dry_run,
        };
        let result = self.host.execute(request, context)?;
        context.check()?;

        if !dry_run && result.get("ok").and_then(Value::as_bool) != Some(false) {
            if let Some(selected) = selection_after_success(name, &result)? {
                self.sessions.select(&session_name, &selected)?;
            }
        }
        Ok(result)
    }

    fn resolve_project(
        &self,
        name: &str,
        values: &Map<String, Value>,
        session_name: &str,
        stored: &WorkspaceSession,
        context: &ToolContext<'_>,
    ) -> Result<Option<String>, ToolError> {
        let workspace_project = nonempty_string(values, "workspace_project")?;
        let mut operation_project = None;
        for field in ["project_file", "target_project"] {
            if let Some(candidate) = nonempty_string(values, field)? {
                if let Some(existing) = operation_project {
                    if !same_path(existing, candidate) {
                        return Err(identity_mismatch());
                    }
                }
                operation_project = Some(candidate);
            }
        }
        if let (Some(scoped), Some(target)) = (workspace_project, operation_project) {
            if !same_path(scoped, target) {
                return Err(identity_mismatch());
            }
        }

        if let Some(explicit) = workspace_project.or(operation_project) {
            return Ok(Some(explicit.to_owned()));
        }
        if let Some(selected) = stored.project_file.as_deref() {
            return Ok(Some(selected.to_owned()));
        }
        if session_name == "default" {
            return self.host.current_project(context);
        }

        // Named sessions never inherit the IDE's active project.
        let _ = name;
        Ok(None)
    }

    fn session_call(
        &self,
        name: &str,
        values: &Map<String, Value>,
        session_name: &str,
        context: &ToolContext<'_>,
    ) -> Result<Value, ToolError> {
        let snapshot = self.sessions.snapshot(session_name)?;
        let dry_run = values
            .get("dry_run")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let mut state = snapshot.clone();
        match name {
            "xcide_session_undo" => {
                if state.cursor <= 1 {
                    return Err(no_earlier_selection());
                }
                if let Some(project) = state.history.get(state.cursor - 2) {
                    self.host.validate_project(project, context)?;
                }
                if !dry_run {
                    state = self.sessions.undo(session_name)?;
                } else {
                    state.cursor -= 1;
                    state.project_file = state.history.get(state.cursor.saturating_sub(1)).cloned();
                }
            }
            "xcide_session_redo" => {
                if state.cursor >= state.history.len() {
                    return Err(no_later_selection());
                }
                if let Some(project) = state.history.get(state.cursor) {
                    self.host.validate_project(project, context)?;
                }
                if !dry_run {
                    state = self.sessions.redo(session_name)?;
                } else {
                    state.cursor += 1;
                    state.project_file = state.history.get(state.cursor - 1).cloned();
                }
            }
            "xcide_session_status" | "xcide_session_history" => {}
            _ => return Err(invalid(format!("Unknown session tool: {name}"))),
        }

        let mut result = json!({
            "project": state.project_file,
            "cursor": state.cursor,
        });
        if name == "xcide_session_history" {
            let limit = values.get("limit").and_then(Value::as_u64).unwrap_or(20) as usize;
            let start = state.history.len().saturating_sub(limit);
            result["entries"] = Value::Array(
                state
                    .history
                    .iter()
                    .enumerate()
                    .skip(start)
                    .map(|(index, project)| {
                        json!({"project": project, "current": index + 1 == state.cursor})
                    })
                    .collect(),
            );
        }
        Ok(result)
    }
}

impl Default for WorkspaceTools {
    fn default() -> Self {
        Self::new(Arc::new(HostUnavailableWorkspaceHost))
    }
}

impl ToolRegistry for WorkspaceTools {
    fn list_json(&self) -> Result<String, ToolError> {
        Ok(WORKSPACE_CATALOG.to_owned())
    }

    fn call_json(
        &self,
        name: &str,
        arguments_json: &str,
        context: &ToolContext<'_>,
    ) -> Result<String, ToolError> {
        if !catalog()
            .iter()
            .any(|definition| definition.get("name").and_then(Value::as_str) == Some(name))
        {
            return Err(invalid(format!("Unknown workspace tool: {name}")));
        }
        let arguments: Value = serde_json::from_str(arguments_json)
            .map_err(|_| invalid("Tool arguments must be a JSON object"))?;
        if !arguments.is_object() {
            return Err(invalid("Tool arguments must be a JSON object"));
        }
        serde_json::to_string(&self.call(name, arguments_json, context))
            .map_err(|_| operation("Workspace result could not be encoded"))
    }
}

fn catalog() -> &'static [Value] {
    static CATALOG: std::sync::OnceLock<Vec<Value>> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(WORKSPACE_CATALOG)
            .expect("the checked-in workspace catalog must be valid JSON")
    })
}

fn is_session_tool(name: &str) -> bool {
    matches!(
        name,
        "xcide_session_status"
            | "xcide_session_history"
            | "xcide_session_undo"
            | "xcide_session_redo"
    )
}

fn requires_project(name: &str) -> bool {
    matches!(
        name,
        "xcide_project_config_list"
            | "xcide_project_config_set"
            | "xcide_project_sources_list"
            | "xcide_project_sources_add"
            | "xcide_project_sources_remove"
            | "xcide_project_breakpoints_list"
            | "xcide_project_breakpoints_add"
            | "xcide_project_breakpoints_remove"
            | "xcide_project_debug_list"
            | "xcide_project_debug_watch_add"
            | "xcide_project_debug_watch_remove"
            | "xcide_project_debug_bookmark_add"
            | "xcide_project_debug_bookmark_remove"
            | "xcide_project_doctor"
            | "xcide_interface_list"
            | "xcide_interface_check"
            | "xcide_module_add"
            | "xcide_module_remove"
            | "xcide_build"
            | "xcide_preview_capture"
            | "xcide_preview_latest"
            | "xcide_ide_start"
    )
}

fn apply_defaults(arguments: &mut Map<String, Value>, schema: &Value) {
    let Some(properties) = schema.get("properties").and_then(Value::as_object) else {
        return;
    };
    for (name, property) in properties {
        if !arguments.contains_key(name) {
            if let Some(default) = property.get("default") {
                arguments.insert(name.clone(), default.clone());
            }
        }
    }
}

fn validate_schema(arguments: &Map<String, Value>, schema: &Value) -> Result<(), ToolError> {
    let properties = schema
        .get("properties")
        .and_then(Value::as_object)
        .ok_or_else(|| operation("Workspace schema properties are missing"))?;
    if let Some(required) = schema.get("required").and_then(Value::as_array) {
        for field in required {
            let field = field
                .as_str()
                .ok_or_else(|| operation("Workspace required field is invalid"))?;
            if !arguments.contains_key(field) {
                return Err(invalid(format!("Missing required argument: {field}")));
            }
        }
    }
    if schema.get("additionalProperties").and_then(Value::as_bool) == Some(false) {
        if let Some(unknown) = arguments.keys().find(|key| !properties.contains_key(*key)) {
            return Err(invalid(format!("Unknown argument: {unknown}")));
        }
    }
    for (key, value) in arguments {
        let Some(property) = properties.get(key) else {
            continue;
        };
        validate_value(value, property, key)?;
    }
    Ok(())
}

fn validate_value(value: &Value, schema: &Value, field: &str) -> Result<(), ToolError> {
    let expected = schema.get("type").and_then(Value::as_str).unwrap_or("");
    let valid_type = match expected {
        "string" => value.is_string(),
        "boolean" => value.is_boolean(),
        "integer" => value
            .as_f64()
            .is_some_and(|number| number.is_finite() && number.fract() == 0.0),
        "number" => value.as_f64().is_some_and(f64::is_finite),
        "array" => value.is_array(),
        "object" => value.is_object(),
        "" => true,
        _ => return Err(operation("Workspace schema has an unsupported value type")),
    };
    if !valid_type {
        return Err(invalid(format!("Invalid argument type: {field}")));
    }

    if let Some(choices) = schema.get("enum").and_then(Value::as_array) {
        if !choices.contains(value) {
            return Err(invalid(format!("Invalid enum argument: {field}")));
        }
    }
    if let Some(number) = numeric_value(value) {
        if schema
            .get("minimum")
            .and_then(Value::as_f64)
            .is_some_and(|minimum| number < minimum)
        {
            return Err(invalid(format!("Argument below minimum: {field}")));
        }
        if schema
            .get("maximum")
            .and_then(Value::as_f64)
            .is_some_and(|maximum| number > maximum)
        {
            return Err(invalid(format!("Argument above maximum: {field}")));
        }
    }
    if let (Some(items), Some(item_schema)) = (value.as_array(), schema.get("items")) {
        for item in items {
            validate_value(item, item_schema, &format!("{field}[]"))?;
        }
    }
    if field == "workspace_session" {
        let name = value
            .as_str()
            .ok_or_else(|| invalid("workspace_session must be a string"))?;
        validate_session_name(name)?;
    }
    Ok(())
}

fn numeric_value(value: &Value) -> Option<f64> {
    value.as_f64().filter(|number| number.is_finite())
}

fn nonempty_string<'a>(
    values: &'a Map<String, Value>,
    field: &str,
) -> Result<Option<&'a str>, ToolError> {
    let Some(value) = values.get(field) else {
        return Ok(None);
    };
    let value = value
        .as_str()
        .ok_or_else(|| invalid(format!("Invalid argument type: {field}")))?;
    if value.is_empty() || value.contains('\0') {
        return Err(invalid(format!(
            "Argument {field} is empty or contains NUL"
        )));
    }
    Ok(Some(value))
}

fn selection_after_success(name: &str, result: &Value) -> Result<Option<String>, ToolError> {
    let candidate = match name {
        "xcide_project_open" => result.get("project_file").and_then(Value::as_str),
        "xcide_project_new" | "xcide_example_copy" => {
            result.get("project_file").and_then(Value::as_str)
        }
        _ => return Ok(None),
    };
    let Some(candidate) = candidate else {
        return Err(ToolError::new(
            ErrorKind::OperationFailed,
            "Workspace operation succeeded without returning its canonical project_file",
            RetrySafety::OutcomeUnknown,
        ));
    };
    let path = Path::new(candidate);
    if candidate.is_empty() || candidate.contains('\0') || !path.is_absolute() {
        return Err(ToolError::new(
            ErrorKind::OperationFailed,
            "Workspace operation returned a non-canonical project_file",
            RetrySafety::OutcomeUnknown,
        ));
    }
    Ok(Some(candidate.to_owned()))
}

fn same_path(left: &str, right: &str) -> bool {
    fn identity(value: &str) -> String {
        let path = PathBuf::from(value);
        let absolute = if path.is_absolute() {
            path
        } else {
            std::env::current_dir()
                .unwrap_or_else(|_| PathBuf::from("."))
                .join(path)
        };
        let resolved = std::fs::canonicalize(&absolute).unwrap_or(absolute);
        let text = resolved.to_string_lossy().replace('/', "\\");
        if cfg!(windows) {
            text.to_lowercase()
        } else {
            text
        }
    }
    identity(left) == identity(right)
}

fn request_dry_run(arguments: &str) -> bool {
    serde_json::from_str::<Value>(arguments)
        .ok()
        .and_then(|value| value.get("dry_run").and_then(Value::as_bool))
        .unwrap_or(false)
}

fn error_result(tool: &str, error: ToolError) -> Value {
    let error_code = match error.kind {
        ErrorKind::InvalidInput => "invalid_arguments",
        ErrorKind::MissingSelection => "missing_selection",
        ErrorKind::PolicyDenied if error.message == "Conflicting project arguments" => {
            "identity_mismatch"
        }
        ErrorKind::PolicyDenied => "policy_denied",
        ErrorKind::HostUnavailable => "host_unavailable",
        ErrorKind::OperationFailed if tool == "xcide_build" => "compile_failed",
        ErrorKind::OperationFailed => "operation_failed",
        ErrorKind::TimedOut => "timeout",
        ErrorKind::Cancelled => "cancelled",
    };
    let retry_safety = match error.retry_safety {
        RetrySafety::SafeToRetry => "safe_to_retry",
        RetrySafety::OutcomeUnknown => "outcome_unknown",
        RetrySafety::NotRetryable => "not_retryable",
    };
    json!({
        "ok": false,
        "error": error.message,
        "error_code": error_code,
        "retry_safety": retry_safety,
    })
}

fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorKind::InvalidInput, message, RetrySafety::NotRetryable)
}

fn operation(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        message,
        RetrySafety::NotRetryable,
    )
}

fn host_unavailable(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}

fn identity_mismatch() -> ToolError {
    ToolError::new(
        ErrorKind::PolicyDenied,
        "Conflicting project arguments",
        RetrySafety::NotRetryable,
    )
}

fn no_earlier_selection() -> ToolError {
    invalid("No earlier project selection")
}

fn no_later_selection() -> ToolError {
    invalid("No later project selection")
}
