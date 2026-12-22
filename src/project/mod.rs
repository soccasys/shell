//! Repository-bundled `.shell/commands.toml` playbooks: sanitization, monorepo discovery/merge,
//! workflow transition compilation, and starter export (`FR-14`, `FR-15`).

pub mod export;
pub mod loader;
pub mod sanitize;

pub use export::{ExportCommandStat, ExportTransitionStat, render_project_playbook};
pub use loader::{ActivePlaybook, PLAYBOOK_REL_PATH, PlaybookLoader, ProjectCommand, WorkflowEdge};
pub use sanitize::{SanitizeError, sanitize_command, sanitize_rel_dir, sanitize_single_line};
