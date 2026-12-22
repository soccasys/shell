//! `shell` — Innovative interactive UNIX shell with inline `ratatui` UX, per-directory history,
//! local multi-signal next-command prediction, and repository-bundled project playbooks.

pub mod complete;
pub mod config;
pub mod exec;
pub mod history;
pub mod lang;
pub mod predict;
pub mod project;
pub mod tui;
