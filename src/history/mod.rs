//! Concurrent SQLite WAL history store, secret hygiene, directory canonicalization, and importers.

pub mod git_root;
pub mod hygiene;
pub mod import;
pub mod store;

pub use git_root::{canonical_dir_string, canonicalize_dir, find_git_root};
pub use hygiene::{HygieneAction, filter_command};
pub use import::{
    ImportError, import_bash_history, import_seed_file, import_seed_str, import_zsh_history,
};
pub use store::{
    FrequencyRow, HistoryCandidate, HistoryError, HistoryStats, HistoryStore, PruneReport,
    RecentCommand, ScopeFilter, ScopeKind, TransitionRow, decay_lambda_per_ms, fuzzy_match_score,
    join_ctx_key, now_epoch_ms,
};
