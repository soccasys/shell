//! Repository-bundled `.shell/commands.toml` playbooks: sanitization, monorepo discovery/merge,
//! workflow transition compilation, and starter export (`FR-14`, `FR-15`).

pub mod document;
pub mod export;
pub mod loader;
pub mod sanitize;

pub use document::{EditableCommand, EditableTransition, EditableWorkflow, PlaybookDocument};

pub use export::{
    ExportCommandStat, ExportTransitionStat, SeedExportOptions, command_head,
    has_host_specific_path, render_portable_seed, render_project_playbook,
};
pub use loader::{
    ActivePlaybook, PLAYBOOK_REL_PATH, ParsedSeed, PlaybookLoader, ProjectCommand, SeedTransition,
    WorkflowEdge, parse_seed_toml,
};
pub use sanitize::{SanitizeError, sanitize_command, sanitize_rel_dir, sanitize_single_line};
