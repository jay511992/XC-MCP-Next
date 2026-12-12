#![doc = include_str!("../README.md")]

pub mod archive;
pub mod config;
pub mod domain;
pub mod encoding;
pub mod io;
mod native;
mod registry;

pub use native::NativeWorkspaceHost;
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
    let mut resolved = PathBuf::new();
    for component in path.components() {
        match component {
            Component::Prefix(_) | Component::RootDir => {
                resolved.push(component.as_os_str());
            }
            Component::CurDir => {}
            Component::ParentDir => {
                if let Some(parent) = resolved.parent() {
                    resolved = parent.to_path_buf();
                } else if !resolved.is_absolute() {
                    resolved.push(component.as_os_str());
                }
            }
            Component::Normal(_) => {
                resolved.push(component.as_os_str());
                if resolved.exists() {
                    resolved = std::fs::canonicalize(&resolved)
                        .map_err(|_| operation("Path cannot be resolved"))?;
                }
            }
        }
    }
    Ok(resolved)
}

#[cfg(test)]
mod path_tests {
    use super::*;

    #[test]
    fn safe_parent_segments_normalize_before_root_policy_is_applied() {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().join("workspace");
        std::fs::create_dir(&root).unwrap();
        let root = std::fs::canonicalize(root).unwrap();

        let resolved = validate_path(&root, "nested/../notes.txt").unwrap();
        assert_eq!(resolved, root.join("notes.txt"));
        assert!(validate_path(&root, "../outside.txt").is_err());
    }
}
