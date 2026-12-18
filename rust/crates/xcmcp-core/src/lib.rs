//! Stable Rust-side contracts shared by the plugin and its implementation crates.
//!
//! JSON remains a string at this boundary so the skeleton has no runtime or
//! serializer dependency. Concrete crates validate and decode it at the owning
//! protocol boundary.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Canonical raw JSON for the live IDE tool catalog shared by its owner and
/// workspace tools. Kept as text so core has no serializer dependency.
pub const LIVE_TOOL_CATALOG_JSON: &str = include_str!("live_catalog.json");

/// The IDE uses different wording for startup checks and explicit builds.
/// Neither a location nor an error-count footer is guaranteed to follow.
pub fn code_check_failed(output: &str) -> bool {
    output.lines().any(|line| {
        let line =
            line.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '🐞' | '🐛' | '*'));
        [
            "检查代码失败",
            "代码检查失败",
            "解析代码失败",
            "代码解析失败",
            "检查错误:",
            "检查错误：",
            "解析错误:",
            "解析错误：",
        ]
        .iter()
        .any(|marker| line.starts_with(marker))
    })
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RetrySafety {
    SafeToRetry,
    OutcomeUnknown,
    NotRetryable,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ErrorKind {
    InvalidInput,
    MissingSelection,
    PolicyDenied,
    HostUnavailable,
    OperationFailed,
    TimedOut,
    Cancelled,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ToolError {
    pub kind: ErrorKind,
    pub message: String,
    pub retry_safety: RetrySafety,
}

impl ToolError {
    pub fn new(kind: ErrorKind, message: impl Into<String>, retry_safety: RetrySafety) -> Self {
        Self {
            kind,
            message: message.into(),
            retry_safety,
        }
    }
}

#[derive(Debug, Default)]
pub struct Cancellation(AtomicBool);

impl Cancellation {
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug)]
pub struct ToolContext<'a> {
    pub cancellation: &'a Cancellation,
    pub deadline: Option<Instant>,
}

impl ToolContext<'_> {
    pub fn check(&self) -> Result<(), ToolError> {
        if self.cancellation.is_cancelled() {
            return Err(ToolError::new(
                ErrorKind::Cancelled,
                "operation cancelled",
                RetrySafety::OutcomeUnknown,
            ));
        }
        if self
            .deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
        {
            return Err(ToolError::new(
                ErrorKind::TimedOut,
                "operation deadline expired",
                RetrySafety::OutcomeUnknown,
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct WorkspaceSession {
    pub project_file: Option<String>,
    pub history: Vec<String>,
    /// Zero-based position between entries; `history[..cursor]` is applied.
    pub cursor: usize,
}

pub trait ToolRegistry: Send + Sync {
    /// A JSON array with the canonical MCP tool definitions and schemas.
    fn list_json(&self) -> Result<String, ToolError>;

    /// Invoke a known tool with an object-valued JSON argument string.
    fn call_json(
        &self,
        name: &str,
        arguments_json: &str,
        context: &ToolContext<'_>,
    ) -> Result<String, ToolError>;
}

pub trait SessionStore: Send + Sync {
    fn snapshot(&self, name: &str) -> Result<WorkspaceSession, ToolError>;
    fn select(&self, name: &str, project_file: &str) -> Result<WorkspaceSession, ToolError>;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_without_deadline_checks_cancellation_only() {
        let cancellation = Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: None,
        };
        assert!(context.check().is_ok());

        cancellation.cancel();
        let error = context.check().unwrap_err();
        assert_eq!(error.kind, ErrorKind::Cancelled);
        assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
    }

    #[test]
    fn expired_deadline_is_outcome_unknown() {
        let cancellation = Cancellation::default();
        let context = ToolContext {
            cancellation: &cancellation,
            deadline: Some(Instant::now()),
        };
        let error = context.check().unwrap_err();
        assert_eq!(error.kind, ErrorKind::TimedOut);
        assert_eq!(error.retry_safety, RetrySafety::OutcomeUnknown);
    }
}
