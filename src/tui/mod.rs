//! Inline `ratatui` TUI: pure state machine, surface-layered theme, layout tokens,
//! live syntax highlighting, bounded Git prompt worker, and dynamic `Viewport::Inline` driver.

pub mod app;
pub mod highlight;
pub mod inline;
pub mod layout;
pub mod prompt_worker;
pub mod render;
pub mod theme;

pub use app::{PromptAction, PromptApp, PromptContext, UiMode};
pub use inline::{PromptTurnOutcome, install_terminal_panic_hook, run_prompt_turn};
pub use prompt_worker::GitPromptInfo;
pub use render::{draw_inline, draw_modal};
