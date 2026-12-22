//! Inline `ratatui` TUI: pure state machine, surface-layered theme, layout tokens,
//! live syntax highlighting, bounded Git prompt worker, and dynamic `Viewport::Inline` driver.

pub mod app;
pub mod highlight;
pub mod inline;
pub mod layout;
pub mod playbook;
pub mod prompt_worker;
pub mod render;
pub mod theme;

pub use app::{PromptAction, PromptApp, PromptContext, UiMode};
pub use inline::{PromptTurnOutcome, install_terminal_panic_hook, run_prompt_turn};
pub use playbook::{
    EditorAction, EditorModal, EditorTab, PlaybookEditorApp, draw_playbook_editor,
    run_playbook_editor_tui,
};
pub use prompt_worker::GitPromptInfo;
pub use render::{draw_inline, draw_modal};
