use std::path::Path;
use xcmcp_core::{ErrorKind, RetrySafety, ToolContext, ToolError};
use xcmcp_host_win::{
    CodeEditor, EditorSnapshot, EditorText, HostContext, HostElement, KeyCommand, MainWindow,
    MenuCommand, ModuleInfo, ModuleLookup, ProjectInfo, SymbolInfo,
};

pub struct TestHost {
    pub project: String,
}

impl HostContext for TestHost {
    fn dispatch_ui(
        &self,
        operation: &mut dyn FnMut() -> Result<(), ToolError>,
        context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        context.check()?;
        operation()
    }

    fn pane_handle(
        &self,
        _pane_id: i32,
        _context: &ToolContext<'_>,
    ) -> Result<Option<HostElement>, ToolError> {
        Ok(None)
    }

    fn log(&self, _message: &str, _context: &ToolContext<'_>) -> Result<(), ToolError> {
        Ok(())
    }

    fn main_window(&self, _context: &ToolContext<'_>) -> Result<MainWindow, ToolError> {
        Err(unavailable("No live IDE is needed by this fixture"))
    }

    fn project(&self, _context: &ToolContext<'_>) -> Result<ProjectInfo, ToolError> {
        Ok(ProjectInfo {
            name: "Fixture".into(),
            file: self.project.clone(),
            directory: Path::new(&self.project)
                .parent()
                .unwrap()
                .to_string_lossy()
                .into_owned(),
        })
    }

    fn symbol(
        &self,
        _name: &str,
        _location: Option<(&str, i32)>,
        _context: &ToolContext<'_>,
    ) -> Result<SymbolInfo, ToolError> {
        Err(unavailable("No symbols in this fixture"))
    }

    fn active_editor(&self, _context: &ToolContext<'_>) -> Result<Option<CodeEditor>, ToolError> {
        Ok(None)
    }

    fn editor_text(
        &self,
        _pane_id: i32,
        _max_chars: usize,
        _context: &ToolContext<'_>,
    ) -> Result<EditorText, ToolError> {
        Err(unavailable("No live editor is needed by this fixture"))
    }

    fn active_editor_snapshot(
        &self,
        _max_chars: usize,
        _context: &ToolContext<'_>,
    ) -> Result<Option<EditorSnapshot>, ToolError> {
        Ok(None)
    }

    fn module_info(
        &self,
        _lookup: ModuleLookup<'_>,
        _context: &ToolContext<'_>,
    ) -> Result<ModuleInfo, ToolError> {
        Err(unavailable(
            "No live module lookup is needed by this fixture",
        ))
    }

    fn import_file(
        &self,
        _path: &str,
        _open: bool,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Err(unavailable("No live import is needed by this fixture"))
    }

    fn send_menu_command(
        &self,
        _command: MenuCommand,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Err(unavailable(
            "No live menu command is needed by this fixture",
        ))
    }

    fn post_key_command(
        &self,
        _command: KeyCommand,
        _context: &ToolContext<'_>,
    ) -> Result<(), ToolError> {
        Err(unavailable("No live key command is needed by this fixture"))
    }
}

fn unavailable(message: &str) -> ToolError {
    ToolError::new(
        ErrorKind::HostUnavailable,
        message,
        RetrySafety::SafeToRetry,
    )
}
