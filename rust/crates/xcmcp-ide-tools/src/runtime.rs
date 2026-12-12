//! Runtime controls and health data supplied by plugin/transport composition.

use xcmcp_core::{ToolContext, ToolError};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ServerAction {
    Start,
    Stop,
    Status,
}

#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub struct RuntimeLogStats {
    pub pane: bool,
    pub visible: bool,
    pub rows: u32,
    pub pending: usize,
    pub exchanges: u64,
    pub lines: u64,
    pub dropped: u64,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct RuntimeStatus {
    pub running: bool,
    pub port: u16,
    pub instance_id: String,
    pub pid: u32,
    pub log: RuntimeLogStats,
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct ServerActionResult {
    pub ok: bool,
    pub running: bool,
    pub port: u16,
    pub instance_id: String,
    pub pid: u32,
}

/// Runtime/transport operations used by the live status and server tools.
///
/// Implementations belong to plugin composition and should refer to the
/// transport generation they own rather than a global listener snapshot.
pub trait LiveRuntime: Send + Sync {
    fn status(&self, context: &ToolContext<'_>) -> Result<RuntimeStatus, ToolError>;

    fn server_action(
        &self,
        action: ServerAction,
        context: &ToolContext<'_>,
    ) -> Result<ServerActionResult, ToolError>;
}
