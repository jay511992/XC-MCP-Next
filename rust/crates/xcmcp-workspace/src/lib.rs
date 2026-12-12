//! Portable workspace domain services. IDE and Win32 behavior is supplied by
//! adapters; these services never claim that a real IDE operation occurred.

pub mod archive;
pub mod config;
pub mod domain;
pub mod encoding;
pub mod io;
mod registry;

pub use registry::{HostUnavailableWorkspaceHost, WorkspaceHost, WorkspaceRequest, WorkspaceTools};

use std::path::{Component, Path, PathBuf};
use xcmcp_core::{ErrorKind, RetrySafety, ToolError};

pub(crate) fn invalid(message: impl Into<String>) -> ToolError {
    ToolError::new(ErrorKind::InvalidInput, message, RetrySafety::NotRetryable)
}

pub(crate) fn operation(message: impl Into<String>) -> ToolError {
    ToolError::new(
        ErrorKind::OperationFailed,
        message,
        RetrySafety::NotRetryable,
    )
}

/// Canonicalize an existing path or its deepest existing parent and reject
/// paths that escape `root`. Call this at the boundary for every user path.
pub fn validate_path(root: &Path, input: &str) -> Result<PathBuf, ToolError> {
    if input.is_empty() || input.contains('\0') {
        return Err(invalid("Path is empty or contains NUL"));
    }
    let candidate = Path::new(input);
    if candidate
        .components()
        .any(|part| matches!(part, Component::ParentDir))
    {
        return Err(invalid("Path traversal is not allowed"));
    }
    let root =
        std::fs::canonicalize(root).map_err(|_| operation("Workspace root is unavailable"))?;
    let joined = if candidate.is_absolute() {
        candidate.to_path_buf()
    } else {
        root.join(candidate)
    };
    let normalized = canonicalize_missing(&joined)?;
    if !normalized.starts_with(&root) {
        return Err(invalid("Path escapes workspace root"));
    }
    Ok(normalized)
}

fn canonicalize_missing(path: &Path) -> Result<PathBuf, ToolError> {
    let mut missing = Vec::new();
    let mut current = path;
    while !current.exists() {
        let name = current.file_name().ok_or_else(|| invalid("Invalid path"))?;
        missing.push(name.to_os_string());
        current = current.parent().ok_or_else(|| invalid("Invalid path"))?;
    }
    let mut result =
        std::fs::canonicalize(current).map_err(|_| operation("Path cannot be resolved"))?;
    for name in missing.into_iter().rev() {
        result.push(name);
    }
    Ok(result)
}
