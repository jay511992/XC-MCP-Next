use std::collections::HashMap;
use std::sync::Mutex;
use xcmcp_core::{ErrorKind, RetrySafety, SessionStore, ToolError, WorkspaceSession};

fn invalid(message: &str) -> ToolError {
    ToolError::new(ErrorKind::InvalidInput, message, RetrySafety::NotRetryable)
}

pub fn validate_session_name(name: &str) -> Result<(), ToolError> {
    if name.is_empty()
        || name.len() > 64
        || !name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    {
        return Err(invalid("Session name must match [A-Za-z0-9_-]{1,64}"));
    }
    Ok(())
}

/// A process-local, per-session serialized history store.
#[derive(Default)]
pub struct MemorySessionStore {
    sessions: Mutex<HashMap<String, WorkspaceSession>>,
    call_locks: Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>,
}

impl MemorySessionStore {
    pub(crate) fn call_lock(&self, name: &str) -> Result<std::sync::Arc<Mutex<()>>, ToolError> {
        let mut locks = self.call_locks.lock().map_err(|_| {
            ToolError::new(
                ErrorKind::OperationFailed,
                "Session store unavailable",
                RetrySafety::NotRetryable,
            )
        })?;
        Ok(locks
            .entry(name.to_owned())
            .or_insert_with(|| std::sync::Arc::new(Mutex::new(())))
            .clone())
    }

    pub fn history(&self, name: &str) -> Result<WorkspaceSession, ToolError> {
        self.snapshot(name)
    }

    pub fn undo(&self, name: &str) -> Result<WorkspaceSession, ToolError> {
        validate_session_name(name)?;
        let mut sessions = self.sessions.lock().map_err(|_| {
            ToolError::new(
                ErrorKind::OperationFailed,
                "Session store unavailable",
                RetrySafety::NotRetryable,
            )
        })?;
        let session = sessions.entry(name.to_owned()).or_default();
        if session.cursor <= 1 {
            return Err(invalid("No earlier project selection"));
        }
        session.cursor -= 1;
        session.project_file = session
            .history
            .get(session.cursor.saturating_sub(1))
            .cloned();
        Ok(session.clone())
    }

    pub fn redo(&self, name: &str) -> Result<WorkspaceSession, ToolError> {
        validate_session_name(name)?;
        let mut sessions = self.sessions.lock().map_err(|_| {
            ToolError::new(
                ErrorKind::OperationFailed,
                "Session store unavailable",
                RetrySafety::NotRetryable,
            )
        })?;
        let session = sessions.entry(name.to_owned()).or_default();
        if session.cursor >= session.history.len() {
            return Err(invalid("No later project selection"));
        }
        session.cursor += 1;
        session.project_file = session.history.get(session.cursor - 1).cloned();
        Ok(session.clone())
    }
}

impl SessionStore for MemorySessionStore {
    fn snapshot(&self, name: &str) -> Result<WorkspaceSession, ToolError> {
        validate_session_name(name)?;
        let sessions = self.sessions.lock().map_err(|_| {
            ToolError::new(
                ErrorKind::OperationFailed,
                "Session store unavailable",
                RetrySafety::NotRetryable,
            )
        })?;
        Ok(sessions.get(name).cloned().unwrap_or_default())
    }

    /// Store a selection only after its owning operation succeeds. `project_file`
    /// must already be the canonical absolute project path produced by the path
    /// validation boundary; this session store intentionally stores it verbatim
    /// and does not turn an arbitrary user-supplied path into a selection.
    fn select(&self, name: &str, project_file: &str) -> Result<WorkspaceSession, ToolError> {
        validate_session_name(name)?;
        if project_file.is_empty() || project_file.contains('\0') {
            return Err(invalid("Project path is invalid"));
        }
        let mut sessions = self.sessions.lock().map_err(|_| {
            ToolError::new(
                ErrorKind::OperationFailed,
                "Session store unavailable",
                RetrySafety::NotRetryable,
            )
        })?;
        let session = sessions.entry(name.to_owned()).or_default();
        if session.project_file.as_deref() != Some(project_file) {
            session.history.truncate(session.cursor);
            session.history.push(project_file.to_owned());
            session.cursor = session.history.len();
            session.project_file = Some(project_file.to_owned());
        }
        Ok(session.clone())
    }
}

/// Testable host boundary for IDE project state. Real IDE adapters implement it.
pub trait ProjectHost: Send + Sync {
    fn current_project(&self) -> Result<Option<String>, ToolError>;
    fn open_project(&self, canonical_path: &str) -> Result<(), ToolError>;
}

/// Catalog boundary for templates, references, examples, themes and resources.
pub trait WorkspaceCatalog: Send + Sync {
    fn list(&self, category: CatalogCategory) -> Result<Vec<CatalogEntry>, ToolError>;
    fn inspect(&self, category: CatalogCategory, name: &str) -> Result<CatalogEntry, ToolError>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CatalogCategory {
    ProjectTemplate,
    Module,
    Reference,
    Example,
    UiTemplate,
    Theme,
    Interface,
    Resource,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CatalogEntry {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ModuleDependency {
    pub module: String,
    pub dependencies: Vec<String>,
}

/// Compute a dependency closure from an injected module catalog. A missing
/// catalog entry or cycle is reported instead of returning a partial answer.
pub fn dependency_closure(
    root: &str,
    modules: &[ModuleDependency],
) -> Result<Vec<String>, ToolError> {
    fn visit(
        name: &str,
        modules: &std::collections::HashMap<&str, &ModuleDependency>,
        active: &mut std::collections::HashSet<String>,
        visited: &mut std::collections::HashSet<String>,
        order: &mut Vec<String>,
    ) -> Result<(), ToolError> {
        if visited.contains(name) {
            return Ok(());
        }
        if !active.insert(name.to_owned()) {
            return Err(invalid("Module dependency cycle"));
        }
        let module = modules
            .get(name)
            .ok_or_else(|| invalid("Module dependency is missing from catalog"))?;
        for dependency in &module.dependencies {
            visit(dependency, modules, active, visited, order)?;
        }
        active.remove(name);
        visited.insert(name.to_owned());
        order.push(name.to_owned());
        Ok(())
    }

    let modules: std::collections::HashMap<_, _> = modules
        .iter()
        .map(|module| (module.module.as_str(), module))
        .collect();
    let mut active = std::collections::HashSet::new();
    let mut visited = std::collections::HashSet::new();
    let mut order = Vec::new();
    visit(root, &modules, &mut active, &mut visited, &mut order)?;
    order.pop();
    Ok(order)
}

/// Operation boundary for copying installed examples/templates into a project.
/// Implementations must validate both paths and report success only after the
/// destination has been committed.
pub trait ProjectScaffolder: Send + Sync {
    fn copy_template(
        &self,
        template: &CatalogEntry,
        destination: &str,
        dry_run: bool,
    ) -> Result<(), ToolError>;
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ProjectMetadata {
    pub file: String,
    pub name: String,
    pub configuration: String,
    pub platform: String,
    pub sources: Vec<String>,
    pub breakpoints: Vec<(String, u32)>,
    pub watches: Vec<String>,
    pub bookmarks: Vec<String>,
}

impl ProjectMetadata {
    pub fn add_source(&mut self, relative_path: &str) -> Result<bool, ToolError> {
        validate_relative_source(relative_path)?;
        if self
            .sources
            .iter()
            .any(|source| source.eq_ignore_ascii_case(relative_path))
        {
            return Ok(false);
        }
        self.sources.push(relative_path.to_owned());
        Ok(true)
    }

    pub fn remove_source(&mut self, relative_path: &str) -> bool {
        let old_len = self.sources.len();
        self.sources
            .retain(|source| !source.eq_ignore_ascii_case(relative_path));
        self.sources.len() != old_len
    }

    pub fn set_breakpoint(
        &mut self,
        relative_path: &str,
        line: u32,
        enabled: bool,
    ) -> Result<bool, ToolError> {
        validate_relative_source(relative_path)?;
        if line == 0 {
            return Err(invalid("Breakpoint line must be greater than zero"));
        }
        let point = (relative_path.to_owned(), line);
        if enabled {
            if self.breakpoints.contains(&point) {
                return Ok(false);
            }
            self.breakpoints.push(point);
            Ok(true)
        } else {
            let old_len = self.breakpoints.len();
            self.breakpoints.retain(|entry| entry != &point);
            Ok(old_len != self.breakpoints.len())
        }
    }

    pub fn set_watch(&mut self, expression: &str, enabled: bool) -> Result<bool, ToolError> {
        if expression.trim().is_empty() {
            return Err(invalid("Watch expression is empty"));
        }
        if enabled {
            if self.watches.iter().any(|watch| watch == expression) {
                return Ok(false);
            }
            self.watches.push(expression.to_owned());
            Ok(true)
        } else {
            let old_len = self.watches.len();
            self.watches.retain(|watch| watch != expression);
            Ok(old_len != self.watches.len())
        }
    }
}

fn validate_relative_source(path: &str) -> Result<(), ToolError> {
    let normalized = path.replace('\\', "/");
    if path.is_empty()
        || normalized.starts_with('/')
        || normalized.contains(':')
        || normalized
            .split('/')
            .any(|part| part.is_empty() || part == "." || part == "..")
    {
        return Err(invalid("Source must be a safe project-relative path"));
    }
    let extension = normalized.rsplit('.').next().unwrap_or("");
    if !matches!(extension.to_ascii_lowercase().as_str(), "xc" | "xcs") {
        return Err(invalid("Expected .xc or .xcs source"));
    }
    Ok(())
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct DoctorFinding {
    pub severity: Severity,
    pub code: String,
    pub message: String,
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Severity {
    Info,
    Warning,
    Error,
}

#[cfg(test)]
mod tests {
    use super::*;
    use xcmcp_core::SessionStore;

    #[test]
    fn selection_undo_redo_and_branch_truncation() {
        let store = MemorySessionStore::default();
        store.select("default", "C:/a.xcproj").unwrap();
        store.select("default", "C:/b.xcproj").unwrap();
        assert_eq!(
            store.undo("default").unwrap().project_file.as_deref(),
            Some("C:/a.xcproj")
        );
        assert_eq!(
            store.redo("default").unwrap().project_file.as_deref(),
            Some("C:/b.xcproj")
        );
        store.undo("default").unwrap();
        store.select("default", "C:/c.xcproj").unwrap();
        assert!(store.redo("default").is_err());
        assert_eq!(
            store.snapshot("default").unwrap().history,
            ["C:/a.xcproj", "C:/c.xcproj"]
        );
    }

    #[test]
    fn sessions_are_isolated_and_names_checked() {
        let store = MemorySessionStore::default();
        store.select("a", "one").unwrap();
        assert_eq!(store.snapshot("b").unwrap().project_file, None);
        assert!(store.snapshot("bad/name").is_err());
        assert!(validate_session_name(&"x".repeat(65)).is_err());
    }

    #[test]
    fn metadata_mutations_validate_project_relative_sources() {
        let mut metadata = ProjectMetadata::default();
        assert!(metadata.add_source("src/main.xc").unwrap());
        assert!(!metadata.add_source("SRC/MAIN.XC").unwrap());
        assert!(metadata.add_source("../escape.xc").is_err());
        assert!(metadata.set_breakpoint("src/main.xc", 0, true).is_err());
        assert!(metadata.set_breakpoint("src/main.xc", 10, true).unwrap());
        assert!(metadata.set_watch("item", true).unwrap());
        assert_eq!(metadata.breakpoints, [("src/main.xc".into(), 10)]);
    }

    #[test]
    fn dependency_closure_is_ordered_and_rejects_cycles() {
        let modules = [
            ModuleDependency {
                module: "app".into(),
                dependencies: vec!["ui".into()],
            },
            ModuleDependency {
                module: "ui".into(),
                dependencies: vec!["base".into()],
            },
            ModuleDependency {
                module: "base".into(),
                dependencies: vec![],
            },
        ];
        assert_eq!(dependency_closure("app", &modules).unwrap(), ["base", "ui"]);
        let cycle = [
            ModuleDependency {
                module: "app".into(),
                dependencies: vec!["ui".into()],
            },
            ModuleDependency {
                module: "ui".into(),
                dependencies: vec!["app".into()],
            },
        ];
        assert!(dependency_closure("app", &cycle).is_err());
    }
}
