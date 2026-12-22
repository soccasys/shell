//! Bundled SQLite WAL history and pre-aggregated Markov transition store (`FR-10`, `NFR-4`, `NFR-5`).

use std::collections::HashSet;
use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};
use thiserror::Error;

use crate::config::{HistoryConfig, PredictConfig};
use crate::history::hygiene::{HygieneAction, filter_command};
use crate::predict::normalize::normalize_command;
use crate::project::{ActivePlaybook, ExportCommandStat, ExportTransitionStat};

/// Scope level attached to history and prediction candidates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ScopeKind {
    Local = 0,
    Repo = 1,
    Global = 2,
    Project = 3,
    Playbook = 4,
}

impl ScopeKind {
    pub fn badge(self) -> &'static str {
        match self {
            ScopeKind::Local => "local",
            ScopeKind::Project => "project",
            ScopeKind::Repo => "repo",
            ScopeKind::Global => "global",
            ScopeKind::Playbook => "playbook",
        }
    }
}

/// Interactive scope filter toggled by `Ctrl+G`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ScopeFilter {
    #[default]
    Auto,
    Local,
    Project,
    Repo,
    Global,
}

impl ScopeFilter {
    pub fn next(self, has_project: bool, has_repo: bool) -> Self {
        match self {
            ScopeFilter::Auto => ScopeFilter::Local,
            ScopeFilter::Local => {
                if has_project {
                    ScopeFilter::Project
                } else if has_repo {
                    ScopeFilter::Repo
                } else {
                    ScopeFilter::Global
                }
            }
            ScopeFilter::Project => {
                if has_repo {
                    ScopeFilter::Repo
                } else {
                    ScopeFilter::Global
                }
            }
            ScopeFilter::Repo => ScopeFilter::Global,
            ScopeFilter::Global => ScopeFilter::Auto,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            ScopeFilter::Auto => "auto",
            ScopeFilter::Local => "local",
            ScopeFilter::Project => "project",
            ScopeFilter::Repo => "repo",
            ScopeFilter::Global => "global",
        }
    }
}

/// One deduplicated history entry returned for `Up`-arrow browsing or `Ctrl+R` fuzzy search.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryCandidate {
    pub cmd: String,
    pub scope: ScopeKind,
    pub ts_ms: i64,
    pub exit_code: i32,
    pub cwd: String,
    pub description: Option<String>,
}

/// One recent command in the active session ring buffer (feeding Markov context).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RecentCommand {
    pub cmd_raw: String,
    pub cmd_norm: String,
    pub exit_code: i32,
}

/// One raw row queried from the `transitions` table for Markov scoring.
#[derive(Debug, Clone)]
pub struct TransitionRow {
    pub next_cmd: String,
    pub decayed_count: f64,
    pub raw_count: i64,
    pub last_ts_ms: i64,
}

/// One recency-weighted frequency fallback candidate.
#[derive(Debug, Clone)]
pub struct FrequencyRow {
    pub cmd: String,
    pub scope: ScopeKind,
    pub count: i64,
    pub last_ts_ms: i64,
}

/// Errors produced by [`HistoryStore`].
#[derive(Debug, Error)]
pub enum HistoryError {
    #[error("failed to prepare history directory {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
}

/// Storage and retention telemetry returned by [`HistoryStore::stats`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryStats {
    pub commands_count: i64,
    pub unique_commands_count: i64,
    pub transitions_count: i64,
    pub db_bytes: u64,
    pub wal_bytes: u64,
    pub oldest_ts_ms: Option<i64>,
    pub newest_ts_ms: Option<i64>,
    pub last_pruned_at_ms: Option<i64>,
}

/// Summary returned by [`HistoryStore::prune`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PruneReport {
    pub commands_deleted: usize,
    pub transitions_deleted: usize,
    pub unique_rebuilt: bool,
    pub bytes_before: u64,
    pub bytes_after: u64,
}

/// Persistent SQLite WAL history & transition store.
pub struct HistoryStore {
    conn: Connection,
    db_path: PathBuf,
    inserts_since_prune: usize,
}

const LAZY_PRUNE_INTERVAL_MS: i64 = 86_400_000; // 24 hours
const LAZY_PRUNE_INSERT_THRESHOLD: usize = 1_000;

const SCHEMA_SQL: &str = r#"
CREATE TABLE IF NOT EXISTS commands (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id    TEXT    NOT NULL,
    ts_ms         INTEGER NOT NULL,
    cwd           TEXT    NOT NULL,
    repo_root     TEXT,
    cmd_raw       TEXT    NOT NULL,
    cmd_norm      TEXT    NOT NULL,
    exit_code     INTEGER NOT NULL,
    duration_ms   INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_commands_cwd_ts    ON commands (cwd, ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_commands_repo_ts   ON commands (repo_root, ts_ms DESC);
CREATE INDEX IF NOT EXISTS idx_commands_ts        ON commands (ts_ms DESC);

CREATE TABLE IF NOT EXISTS transitions (
    scope_kind    INTEGER NOT NULL,
    scope_key     TEXT    NOT NULL,
    ctx_order     INTEGER NOT NULL,
    ctx_mode      INTEGER NOT NULL,
    prev_exit_ok  INTEGER NOT NULL,
    ctx_key       TEXT    NOT NULL,
    next_cmd      TEXT    NOT NULL,
    decayed_count REAL    NOT NULL,
    raw_count     INTEGER NOT NULL,
    last_ts_ms    INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, next_cmd)
);

CREATE INDEX IF NOT EXISTS idx_transitions_lookup
    ON transitions (scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, decayed_count DESC);

CREATE TABLE IF NOT EXISTS unique_commands (
    scope_kind    INTEGER NOT NULL,
    scope_key     TEXT    NOT NULL,
    cmd_raw       TEXT    NOT NULL,
    last_ts_ms    INTEGER NOT NULL,
    last_exit     INTEGER NOT NULL,
    last_cwd      TEXT    NOT NULL,
    run_count     INTEGER NOT NULL,
    ok_run_count  INTEGER NOT NULL,
    PRIMARY KEY (scope_kind, scope_key, cmd_raw)
);

CREATE INDEX IF NOT EXISTS idx_unique_scope_ts
    ON unique_commands (scope_kind, scope_key, last_ts_ms DESC);

CREATE INDEX IF NOT EXISTS idx_unique_scope_freq
    ON unique_commands (scope_kind, scope_key, ok_run_count DESC, last_ts_ms DESC);

CREATE TABLE IF NOT EXISTS imports (
    source_key    TEXT PRIMARY KEY,
    last_hash     TEXT NOT NULL,
    imported_at   INTEGER NOT NULL,
    row_count     INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS meta (
    key           TEXT PRIMARY KEY,
    value         TEXT NOT NULL
);
"#;

impl HistoryStore {
    /// Open or initialize the SQLite WAL database with owner-only `0700`/`0600` permissions.
    pub fn open(db_path: &Path) -> Result<Self, HistoryError> {
        if let Some(parent) = db_path.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent).map_err(|source| HistoryError::Io {
                path: parent.to_path_buf(),
                source,
            })?;
            let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
        }

        let mut conn = Connection::open(db_path)?;
        let _ = fs::set_permissions(db_path, fs::Permissions::from_mode(0o600));

        conn.busy_timeout(Duration::from_millis(5_000))?;
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA synchronous = NORMAL;")?;

        // Read-only fast path for already-initialized WAL databases so concurrent shell launches
        // avoid unnecessary exclusive/write locks on startup.
        let has_meta: bool = conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type='table' AND name='meta')",
                [],
                |r| r.get(0),
            )
            .unwrap_or(false);

        if !has_meta {
            // Serialize cold DB initialization across simultaneous shell startups.
            retry_on_busy(|| {
                let cur_auto_vac: i64 = conn
                    .query_row("PRAGMA auto_vacuum", [], |r| r.get(0))
                    .unwrap_or(0);
                if cur_auto_vac != 2 {
                    let _ = conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;");
                }
                let cur_journal: String = conn
                    .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                    .unwrap_or_default();
                if !cur_journal.eq_ignore_ascii_case("wal") {
                    conn.execute_batch("PRAGMA journal_mode = WAL;")?;
                }
                let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
                tx.execute_batch(SCHEMA_SQL)?;
                tx.commit()?;
                Ok(())
            })?;
        } else {
            let cur_journal: String = conn
                .query_row("PRAGMA journal_mode", [], |r| r.get(0))
                .unwrap_or_default();
            if !cur_journal.eq_ignore_ascii_case("wal") {
                retry_on_busy(|| conn.execute_batch("PRAGMA journal_mode = WAL;"))?;
            }
        }

        let store = Self {
            conn,
            db_path: db_path.to_path_buf(),
            inserts_since_prune: 0,
        };
        store.ensure_unique_commands_populated()?;
        Ok(store)
    }

    /// Open an in-memory SQLite database (for `--ephemeral` sessions or fallback).
    pub fn open_in_memory() -> Result<Self, HistoryError> {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch("PRAGMA auto_vacuum = INCREMENTAL;")?;
        conn.execute_batch(SCHEMA_SQL)?;
        Ok(Self {
            conn,
            db_path: PathBuf::from(":memory:"),
            inserts_since_prune: 0,
        })
    }

    /// Rebuild `unique_commands` from `commands` if `commands` is non-empty and `unique_commands` is empty.
    pub fn ensure_unique_commands_populated(&self) -> Result<(), HistoryError> {
        let has_cmd: bool = self
            .conn
            .query_row("SELECT EXISTS(SELECT 1 FROM commands)", [], |r| r.get(0))?;
        if !has_cmd {
            return Ok(());
        }
        let has_uniq: bool = self.conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM unique_commands)",
            [],
            |r| r.get(0),
        )?;
        if has_uniq {
            return Ok(());
        }
        self.rebuild_unique_commands()
    }

    /// Deterministically rebuild the pre-deduplicated `unique_commands` index from raw `commands`.
    pub fn rebuild_unique_commands(&self) -> Result<(), HistoryError> {
        self.conn.execute_batch(
            "BEGIN IMMEDIATE;
             DELETE FROM unique_commands;
             INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
             SELECT 0, cwd, cmd_raw, MAX(ts_ms), exit_code, cwd, COUNT(*), SUM(CASE WHEN exit_code != 127 THEN 1 ELSE 0 END)
             FROM commands WHERE cwd != '' GROUP BY cwd, cmd_raw;

             INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
             SELECT 1, repo_root, cmd_raw, MAX(ts_ms), exit_code, cwd, COUNT(*), SUM(CASE WHEN exit_code != 127 THEN 1 ELSE 0 END)
             FROM commands WHERE repo_root IS NOT NULL AND repo_root != '' GROUP BY repo_root, cmd_raw;

             INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
             SELECT 2, '', cmd_raw, MAX(ts_ms), exit_code, cwd, COUNT(*), SUM(CASE WHEN exit_code != 127 THEN 1 ELSE 0 END)
             FROM commands GROUP BY cmd_raw;
             COMMIT;",
        )?;
        Ok(())
    }

    pub fn db_path(&self) -> &Path {
        &self.db_path
    }

    /// Record an executed command and update up to 18 keyed Markov transitions atomically.
    /// Returns the sanitized `RecentCommand` if recorded, or `None` if skipped by hygiene rules.
    #[allow(clippy::too_many_arguments)]
    pub fn record_command(
        &mut self,
        session_id: &str,
        ts_ms: i64,
        cwd: &str,
        repo_root: Option<&str>,
        raw_cmd: &str,
        exit_code: i32,
        duration_ms: i64,
        recent_session: &[RecentCommand],
        history_cfg: &HistoryConfig,
        predict_cfg: &PredictConfig,
    ) -> Result<Option<RecentCommand>, HistoryError> {
        let clean = match filter_command(raw_cmd, history_cfg) {
            HygieneAction::Skip => return Ok(None),
            HygieneAction::Record(s) => s,
        };
        let norm = normalize_command(&clean);
        let lambda = decay_lambda_per_ms(predict_cfg.recency_half_life_days);

        // Use BEGIN IMMEDIATE with bounded SQLITE_BUSY retry so bursts of concurrent writers on
        // slow disks serialize cleanly without failing.
        let conn = &mut self.conn;
        retry_on_busy(|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT INTO commands (session_id, ts_ms, cwd, repo_root, cmd_raw, cmd_norm, exit_code, duration_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
                params![
                    session_id,
                    ts_ms,
                    cwd,
                    repo_root,
                    clean,
                    norm,
                    exit_code,
                    duration_ms
                ],
            )?;

            let ok_inc = if exit_code != 127 { 1i64 } else { 0i64 };
            if !cwd.is_empty() {
                upsert_unique_command(&tx, 0, cwd, &clean, ts_ms, exit_code, cwd, ok_inc)?;
            }
            if let Some(root) = repo_root
                && !root.is_empty()
            {
                upsert_unique_command(&tx, 1, root, &clean, ts_ms, exit_code, cwd, ok_inc)?;
            }
            upsert_unique_command(&tx, 2, "", &clean, ts_ms, exit_code, cwd, ok_inc)?;

            let record_as_prediction_target =
                !(history_cfg.suppress_exit_127_predictions && exit_code == 127);

            if record_as_prediction_target && !recent_session.is_empty() {
                let prev_exit_ok = if recent_session.last().is_some_and(|r| r.exit_code == 0) {
                    1i64
                } else {
                    0i64
                };

                let mut scopes: Vec<(i64, &str)> = vec![(0, cwd), (2, "")];
                if let Some(root) = repo_root {
                    scopes.push((1, root));
                }

                let max_order = recent_session.len().min(3);
                for order in 1..=max_order {
                    let tail = &recent_session[recent_session.len() - order..];
                    let exact_key = join_ctx_key(tail.iter().map(|r| r.cmd_raw.as_str()));
                    let norm_key = join_ctx_key(tail.iter().map(|r| r.cmd_norm.as_str()));

                    for &(scope_kind, scope_key) in &scopes {
                        for (ctx_mode, ctx_key) in
                            [(0i64, exact_key.as_str()), (1i64, norm_key.as_str())]
                        {
                            if ctx_key.is_empty() {
                                continue;
                            }
                            upsert_transition(
                                &tx,
                                scope_kind,
                                scope_key,
                                order as i64,
                                ctx_mode,
                                prev_exit_ok,
                                ctx_key,
                                &clean,
                                ts_ms,
                                lambda,
                            )?;
                        }
                    }
                }
            }

            tx.commit()
        })?;
        self.inserts_since_prune = self.inserts_since_prune.saturating_add(1);

        Ok(Some(RecentCommand {
            cmd_raw: clean,
            cmd_norm: norm,
            exit_code,
        }))
    }

    /// Query deduplicated `Up`-arrow history matching `prefix`, ordered:
    /// `local personal` -> `project bundled` -> `repo personal` -> `global personal` (or filtered by `scope`).
    pub fn query_up_history(
        &self,
        cwd: &str,
        repo_root: Option<&str>,
        prefix: &str,
        scope: ScopeFilter,
        playbook: &ActivePlaybook,
        limit: usize,
    ) -> Result<Vec<HistoryCandidate>, HistoryError> {
        let mut results = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();

        let include_local = matches!(scope, ScopeFilter::Auto | ScopeFilter::Local);
        let include_project = matches!(scope, ScopeFilter::Auto | ScopeFilter::Project);
        let include_repo =
            repo_root.is_some() && matches!(scope, ScopeFilter::Auto | ScopeFilter::Repo);
        let include_global = matches!(scope, ScopeFilter::Auto | ScopeFilter::Global);

        if include_local && results.len() < limit {
            self.append_personal_tier(
                ScopeKind::Local,
                Some(cwd),
                prefix,
                playbook,
                limit - results.len(),
                &mut seen,
                &mut results,
            )?;
        }

        if include_project && results.len() < limit {
            for pc in &playbook.commands {
                if results.len() >= limit {
                    break;
                }
                if !prefix.is_empty() && !pc.cmd.starts_with(prefix) {
                    continue;
                }
                if seen.insert(pc.cmd.clone()) {
                    results.push(HistoryCandidate {
                        cmd: pc.cmd.clone(),
                        scope: ScopeKind::Project,
                        ts_ms: 0,
                        exit_code: 0,
                        cwd: pc.scope_dir.to_string_lossy().into_owned(),
                        description: pc.desc.clone(),
                    });
                }
            }
        }

        if include_repo
            && results.len() < limit
            && let Some(root) = repo_root
        {
            self.append_personal_tier(
                ScopeKind::Repo,
                Some(root),
                prefix,
                playbook,
                limit - results.len(),
                &mut seen,
                &mut results,
            )?;
        }

        if include_global && results.len() < limit {
            self.append_personal_tier(
                ScopeKind::Global,
                None,
                prefix,
                playbook,
                limit - results.len(),
                &mut seen,
                &mut results,
            )?;
        }

        // User-level global playbooks (`~/.config/shell/playbooks/*.toml`) sit after personal global history.
        if include_global && results.len() < limit {
            for gc in &playbook.global_commands {
                if results.len() >= limit {
                    break;
                }
                if !prefix.is_empty() && !gc.cmd.starts_with(prefix) {
                    continue;
                }
                if seen.insert(gc.cmd.clone()) {
                    results.push(HistoryCandidate {
                        cmd: gc.cmd.clone(),
                        scope: ScopeKind::Playbook,
                        ts_ms: 0,
                        exit_code: 0,
                        cwd: String::new(),
                        description: gc.desc.clone(),
                    });
                }
            }
        }

        Ok(results)
    }

    #[allow(clippy::too_many_arguments)]
    fn append_personal_tier(
        &self,
        tier: ScopeKind,
        scope_val: Option<&str>,
        prefix: &str,
        playbook: &ActivePlaybook,
        limit: usize,
        seen: &mut HashSet<String>,
        out: &mut Vec<HistoryCandidate>,
    ) -> Result<(), HistoryError> {
        let fetch_limit = (limit.saturating_add(seen.len())).min(500) as i64;
        let sk = tier as i64;
        let scope_key = scope_val.unwrap_or("");
        let upper = prefix_upper_bound(prefix);

        let rows: Vec<(String, i64, i32, String)> = if let Some(hi) = upper {
            let mut stmt = self.conn.prepare_cached(
                "SELECT cmd_raw, last_ts_ms, last_exit, last_cwd
                 FROM unique_commands
                 WHERE scope_kind = ?1 AND scope_key = ?2 AND cmd_raw >= ?3 AND cmd_raw < ?4
                 ORDER BY last_ts_ms DESC
                 LIMIT ?5",
            )?;
            stmt.query_map(params![sk, scope_key, prefix, hi, fetch_limit], map_hist_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let mut stmt = self.conn.prepare_cached(
                "SELECT cmd_raw, last_ts_ms, last_exit, last_cwd
                 FROM unique_commands
                 WHERE scope_kind = ?1 AND scope_key = ?2
                 ORDER BY last_ts_ms DESC
                 LIMIT ?3",
            )?;
            stmt.query_map(params![sk, scope_key, fetch_limit], map_hist_row)?
                .collect::<Result<Vec<_>, _>>()?
        };

        let target_total = out.len() + limit;
        for (cmd, ts_ms, exit_code, cwd) in rows {
            if !prefix.is_empty() && !cmd.starts_with(prefix) {
                continue;
            }
            if seen.insert(cmd.clone()) {
                let description = playbook.description_for(&cmd).map(str::to_string);
                out.push(HistoryCandidate {
                    cmd,
                    scope: tier,
                    ts_ms,
                    exit_code,
                    cwd,
                    description,
                });
                if out.len() >= target_total {
                    break;
                }
            }
        }
        Ok(())
    }

    /// Indexed lookup into the pre-aggregated `transitions` table (`ARCHITECTURE.md` §6.3).
    #[allow(clippy::too_many_arguments)]
    pub fn query_transitions(
        &self,
        scope_kind: ScopeKind,
        scope_key: &str,
        ctx_order: usize,
        ctx_mode: i64,
        prev_exit_ok: bool,
        ctx_key: &str,
        prefix: &str,
        top_k: usize,
    ) -> Result<Vec<TransitionRow>, HistoryError> {
        let exit_flag = if prev_exit_ok { 1i64 } else { 0i64 };
        let sk = scope_kind as i64;
        let lim = top_k as i64;

        let rows = if let Some(hi) = prefix_upper_bound(prefix) {
            let mut stmt = self.conn.prepare_cached(
                "SELECT next_cmd, decayed_count, raw_count, last_ts_ms
                 FROM transitions
                 WHERE scope_kind = ?1 AND scope_key = ?2 AND ctx_order = ?3
                   AND ctx_mode = ?4 AND prev_exit_ok = ?5 AND ctx_key = ?6
                   AND next_cmd >= ?7 AND next_cmd < ?8
                 ORDER BY decayed_count DESC
                 LIMIT ?9",
            )?;
            stmt.query_map(
                params![sk, scope_key, ctx_order as i64, ctx_mode, exit_flag, ctx_key, prefix, hi, lim],
                map_transition_row,
            )?
            .collect::<Result<Vec<_>, _>>()?
        } else {
            let mut stmt = self.conn.prepare_cached(
                "SELECT next_cmd, decayed_count, raw_count, last_ts_ms
                 FROM transitions
                 WHERE scope_kind = ?1 AND scope_key = ?2 AND ctx_order = ?3
                   AND ctx_mode = ?4 AND prev_exit_ok = ?5 AND ctx_key = ?6
                 ORDER BY decayed_count DESC
                 LIMIT ?7",
            )?;
            stmt.query_map(
                params![sk, scope_key, ctx_order as i64, ctx_mode, exit_flag, ctx_key, lim],
                map_transition_row,
            )?
            .collect::<Result<Vec<_>, _>>()?
        };

        Ok(rows)
    }

    /// Frequency-and-recency fallback for cold-start `Down` predictions (excluding exit 127).
    pub fn query_frequency_fallback(
        &self,
        cwd: &str,
        repo_root: Option<&str>,
        prefix: &str,
        scope: ScopeFilter,
        suppress_exit_127: bool,
        limit: usize,
    ) -> Result<Vec<FrequencyRow>, HistoryError> {
        let mut out = Vec::new();
        let mut seen = HashSet::new();
        let exit_filter = if suppress_exit_127 { 127i32 } else { -999_999i32 };

        let tiers: Vec<(ScopeKind, Option<&str>)> = match scope {
            ScopeFilter::Auto => {
                let mut v = vec![(ScopeKind::Local, Some(cwd))];
                if let Some(r) = repo_root {
                    v.push((ScopeKind::Repo, Some(r)));
                }
                v.push((ScopeKind::Global, None));
                v
            }
            ScopeFilter::Local => vec![(ScopeKind::Local, Some(cwd))],
            ScopeFilter::Project => Vec::new(),
            ScopeFilter::Repo => repo_root.map(|r| vec![(ScopeKind::Repo, Some(r))]).unwrap_or_default(),
            ScopeFilter::Global => vec![(ScopeKind::Global, None)],
        };

        let upper = prefix_upper_bound(prefix);
        for (tier, key) in tiers {
            if out.len() >= limit {
                break;
            }
            let fetch = (limit * 2) as i64;
            let sk = tier as i64;
            let scope_key = key.unwrap_or("");
            let min_ok = if suppress_exit_127 { 1i64 } else { 0i64 };

            let rows: Vec<(String, i64, i64)> = if let Some(hi) = &upper {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT cmd_raw, CASE WHEN ?5 > 0 THEN ok_run_count ELSE run_count END AS cnt, last_ts_ms
                     FROM unique_commands
                     WHERE scope_kind = ?1 AND scope_key = ?2
                       AND cmd_raw >= ?3 AND cmd_raw < ?4
                       AND ok_run_count >= ?5
                     ORDER BY cnt DESC, last_ts_ms DESC
                     LIMIT ?6",
                )?;
                stmt.query_map(params![sk, scope_key, prefix, hi, min_ok, fetch], map_freq_row)?
                    .collect::<Result<Vec<_>, _>>()?
            } else {
                let mut stmt = self.conn.prepare_cached(
                    "SELECT cmd_raw, CASE WHEN ?3 > 0 THEN ok_run_count ELSE run_count END AS cnt, last_ts_ms
                     FROM unique_commands
                     WHERE scope_kind = ?1 AND scope_key = ?2
                       AND ok_run_count >= ?3
                     ORDER BY ok_run_count DESC, last_ts_ms DESC
                     LIMIT ?4",
                )?;
                stmt.query_map(params![sk, scope_key, min_ok, fetch], map_freq_row)?
                    .collect::<Result<Vec<_>, _>>()?
            };

            for (cmd, count, last_ts_ms) in rows {
                if seen.insert(cmd.clone()) {
                    out.push(FrequencyRow {
                        cmd,
                        scope: tier,
                        count,
                        last_ts_ms,
                    });
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        let _ = exit_filter;
        Ok(out)
    }

    /// Interactive fuzzy search across personal history and active project playbook (`Ctrl+R`, `FR-19`).
    pub fn query_fuzzy(
        &self,
        cwd: &str,
        repo_root: Option<&str>,
        query: &str,
        scope: ScopeFilter,
        playbook: &ActivePlaybook,
        limit: usize,
    ) -> Result<Vec<HistoryCandidate>, HistoryError> {
        // Pull a bounded pool of recent deduplicated candidates and rank with fuzzy matching.
        let pool = self.query_up_history(cwd, repo_root, "", scope, playbook, 400)?;
        let q = query.trim();
        if q.is_empty() {
            return Ok(pool.into_iter().take(limit).collect());
        }

        let mut scored: Vec<(i32, HistoryCandidate)> = pool
            .into_iter()
            .filter_map(|cand| {
                let cmd_score = fuzzy_match_score(q, &cand.cmd);
                let desc_score = cand
                    .description
                    .as_deref()
                    .and_then(|d| fuzzy_match_score(q, d))
                    .map(|s| s - 10);
                let best = match (cmd_score, desc_score) {
                    (Some(a), Some(b)) => Some(a.max(b)),
                    (Some(a), None) => Some(a),
                    (None, Some(b)) => Some(b),
                    (None, None) => None,
                }?;
                let scope_bonus = match cand.scope {
                    ScopeKind::Local => 25,
                    ScopeKind::Project => 20,
                    ScopeKind::Repo => 12,
                    ScopeKind::Global => 0,
                    ScopeKind::Playbook => 8,
                };
                Some((best + scope_bonus, cand))
            })
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| b.1.ts_ms.cmp(&a.1.ts_ms)));
        Ok(scored.into_iter().take(limit).map(|(_, c)| c).collect())
    }

    /// Return recent commands for `history` builtin printing.
    pub fn recent_commands(&self, limit: usize) -> Result<Vec<(i64, i64, String, i32)>, HistoryError> {
        let mut stmt = self.conn.prepare_cached(
            "SELECT id, ts_ms, cmd_raw, exit_code FROM commands ORDER BY id DESC LIMIT ?1",
        )?;
        let mut rows: Vec<(i64, i64, String, i32)> = stmt
            .query_map(params![limit as i64], |r| {
                Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        rows.reverse();
        Ok(rows)
    }

    /// Gather top commands and transitions in `cwd`/`repo_root` for `history export --project` (`FR-15`).
    pub fn export_project_stats(
        &self,
        cwd: &str,
        repo_root: Option<&str>,
    ) -> Result<(Vec<ExportCommandStat>, Vec<ExportTransitionStat>), HistoryError> {
        let (scope_kind, scope_key, cmd_sql) = if let Some(root) = repo_root {
            (
                1i64,
                root,
                "SELECT cmd_raw, COUNT(*) AS cnt
                 FROM commands
                 WHERE repo_root = ?1 AND exit_code != 127
                 GROUP BY cmd_raw
                 HAVING cnt >= 2
                 ORDER BY cnt DESC, MAX(ts_ms) DESC
                 LIMIT 30",
            )
        } else {
            (
                0i64,
                cwd,
                "SELECT cmd_raw, COUNT(*) AS cnt
                 FROM commands
                 WHERE cwd = ?1 AND exit_code != 127
                 GROUP BY cmd_raw
                 HAVING cnt >= 2
                 ORDER BY cnt DESC, MAX(ts_ms) DESC
                 LIMIT 30",
            )
        };

        let mut cmd_stmt = self.conn.prepare(cmd_sql)?;
        let commands: Vec<ExportCommandStat> = cmd_stmt
            .query_map(params![scope_key], |r| {
                Ok(ExportCommandStat {
                    cmd: r.get(0)?,
                    count: r.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut tr_stmt = self.conn.prepare(
            "SELECT ctx_key, next_cmd, raw_count, decayed_count
             FROM transitions
             WHERE scope_kind = ?1 AND scope_key = ?2
               AND ctx_order = 1 AND ctx_mode = 0 AND prev_exit_ok = 1
               AND raw_count >= 2
             ORDER BY raw_count DESC, decayed_count DESC
             LIMIT 30",
        )?;
        let transitions: Vec<ExportTransitionStat> = tr_stmt
            .query_map(params![scope_kind, scope_key], |r| {
                Ok(ExportTransitionStat {
                    prev_cmd: r.get(0)?,
                    next_cmd: r.get(1)?,
                    count: r.get(2)?,
                    weight: r.get(3)?,
                    on_fail: false,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok((commands, transitions))
    }

    /// Gather commands and transitions executed under one or more canonical directory subtrees
    /// (`cwd == dir || cwd LIKE 'dir/%'`), supporting `history export --seed --dir <path>` and
    /// `history export --project --dir <subdir>`.
    pub fn export_subtree_stats(
        &self,
        dirs: &[String],
        now_ms: i64,
        since_days: u64,
        min_count: i64,
    ) -> Result<(Vec<ExportCommandStat>, Vec<ExportTransitionStat>), HistoryError> {
        if dirs.is_empty() {
            return Ok((Vec::new(), Vec::new()));
        }
        let cutoff_ms = if since_days > 0 {
            now_ms.saturating_sub((since_days as i64).saturating_mul(86_400_000))
        } else {
            0
        };
        let min_c = min_count.max(1);

        let normalized_dirs: Vec<String> = dirs
            .iter()
            .map(|d| {
                if d == "/" {
                    "/".to_string()
                } else {
                    d.trim_end_matches('/').to_string()
                }
            })
            .collect();

        let matches_any_dir = |path: &str| -> bool {
            normalized_dirs.iter().any(|root| {
                if root == "/" {
                    path.starts_with('/')
                } else {
                    path == root
                        || (path.starts_with(root.as_str())
                            && path.as_bytes().get(root.len()) == Some(&b'/'))
                }
            })
        };

        // Aggregate matching commands from `unique_commands` (scope_kind = 0 local dirs) for O(U) speed.
        let mut cmd_counts: std::collections::HashMap<String, (i64, i64)> =
            std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT scope_key, cmd_raw, ok_run_count, last_ts_ms
                 FROM unique_commands
                 WHERE scope_kind = 0 AND ok_run_count > 0 AND last_ts_ms >= ?1",
            )?;
            let mut rows = stmt.query(params![cutoff_ms])?;
            while let Some(r) = rows.next()? {
                let dir: String = r.get(0)?;
                if !matches_any_dir(&dir) {
                    continue;
                }
                let cmd: String = r.get(1)?;
                let cnt: i64 = r.get(2)?;
                let ts: i64 = r.get(3)?;
                let entry = cmd_counts.entry(cmd).or_insert((0, 0));
                entry.0 += cnt;
                entry.1 = entry.1.max(ts);
            }
        }

        let mut commands: Vec<(ExportCommandStat, i64)> = cmd_counts
            .into_iter()
            .filter(|(_, (cnt, _))| *cnt >= min_c)
            .map(|(cmd, (count, ts))| (ExportCommandStat { cmd, count }, ts))
            .collect();
        commands.sort_by(|a, b| b.0.count.cmp(&a.0.count).then_with(|| b.1.cmp(&a.1)));
        commands.truncate(300);

        // Aggregate matching local transitions (`scope_kind = 0`, order 1, exact mode).
        let mut tr_counts: std::collections::HashMap<(String, String, bool), (i64, f64)> =
            std::collections::HashMap::new();
        {
            let mut stmt = self.conn.prepare(
                "SELECT scope_key, ctx_key, next_cmd, raw_count, decayed_count, prev_exit_ok
                 FROM transitions
                 WHERE scope_kind = 0 AND ctx_order = 1 AND ctx_mode = 0 AND last_ts_ms >= ?1",
            )?;
            let mut rows = stmt.query(params![cutoff_ms])?;
            while let Some(r) = rows.next()? {
                let dir: String = r.get(0)?;
                if !matches_any_dir(&dir) {
                    continue;
                }
                let prev: String = r.get(1)?;
                let next: String = r.get(2)?;
                let raw_c: i64 = r.get(3)?;
                let w: f64 = r.get(4)?;
                let exit_ok: i64 = r.get(5)?;
                let entry = tr_counts
                    .entry((prev, next, exit_ok == 0))
                    .or_insert((0, 0.0));
                entry.0 += raw_c;
                entry.1 += w;
            }
        }

        let mut transitions: Vec<ExportTransitionStat> = tr_counts
            .into_iter()
            .filter(|(_, (cnt, _))| *cnt >= min_c)
            .map(|((prev_cmd, next_cmd, on_fail), (count, weight))| ExportTransitionStat {
                prev_cmd,
                next_cmd,
                count,
                weight,
                on_fail,
            })
            .collect();
        transitions.sort_by(|a, b| {
            b.weight
                .partial_cmp(&a.weight)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| b.count.cmp(&a.count))
        });
        transitions.truncate(300);

        Ok((
            commands.into_iter().map(|(c, _)| c).collect(),
            transitions,
        ))
    }

    /// Gather portable global commands and transitions for `history export --seed`.
    pub fn export_global_seed_stats(
        &self,
        now_ms: i64,
        since_days: u64,
        min_count: i64,
    ) -> Result<(Vec<ExportCommandStat>, Vec<ExportTransitionStat>), HistoryError> {
        let cutoff_ms = if since_days > 0 {
            now_ms.saturating_sub((since_days as i64).saturating_mul(86_400_000))
        } else {
            0
        };
        let min_c = min_count.max(1);

        let mut cmd_stmt = self.conn.prepare(
            "SELECT cmd_raw, ok_run_count
             FROM unique_commands
             WHERE scope_kind = 2 AND scope_key = ''
               AND ok_run_count >= ?1 AND last_ts_ms >= ?2
             ORDER BY ok_run_count DESC, last_ts_ms DESC
             LIMIT 300",
        )?;
        let commands: Vec<ExportCommandStat> = cmd_stmt
            .query_map(params![min_c, cutoff_ms], |r| {
                Ok(ExportCommandStat {
                    cmd: r.get(0)?,
                    count: r.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut tr_stmt = self.conn.prepare(
            "SELECT ctx_key, next_cmd, raw_count, decayed_count, prev_exit_ok
             FROM transitions
             WHERE scope_kind = 2 AND scope_key = ''
               AND ctx_order = 1 AND ctx_mode = 0
               AND raw_count >= ?1 AND last_ts_ms >= ?2
             ORDER BY decayed_count DESC, raw_count DESC
             LIMIT 300",
        )?;
        let transitions: Vec<ExportTransitionStat> = tr_stmt
            .query_map(params![min_c, cutoff_ms], |r| {
                let exit_ok: i64 = r.get(4)?;
                Ok(ExportTransitionStat {
                    prev_cmd: r.get(0)?,
                    next_cmd: r.get(1)?,
                    count: r.get(2)?,
                    weight: r.get(3)?,
                    on_fail: exit_ok == 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok((commands, transitions))
    }

    /// Idempotently import a sanitized portable TOML seed (`commands`, `workflows`, `transitions`)
    /// into global SQLite history & transition tables (`history import --seed`).
    pub fn import_seed_bundle(
        &mut self,
        source_key: &str,
        content_hash: &str,
        parsed: &crate::project::ParsedSeed,
        now_ms: i64,
        history_cfg: &HistoryConfig,
        predict_cfg: &PredictConfig,
    ) -> Result<(usize, usize), HistoryError> {
        let existing_hash: Option<String> = self
            .conn
            .query_row(
                "SELECT last_hash FROM imports WHERE source_key = ?1",
                params![source_key],
                |r| r.get(0),
            )
            .optional()?;
        if existing_hash.as_deref() == Some(content_hash) {
            return Ok((0, 0));
        }

        let lambda = decay_lambda_per_ms(predict_cfg.recency_half_life_days);
        let conn = &mut self.conn;
        let (cmds_imported, trs_imported) = retry_on_busy(|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut cmds_imported = 0usize;
            let mut trs_imported = 0usize;

            for (idx, (raw_cmd, _desc)) in parsed.commands.iter().enumerate() {
                let clean = match filter_command(raw_cmd, history_cfg) {
                    HygieneAction::Skip => continue,
                    HygieneAction::Record(s) => s,
                };
                let exists_globally: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM unique_commands WHERE scope_kind = 2 AND scope_key = '' AND cmd_raw = ?1)",
                    params![clean],
                    |r| r.get(0),
                )?;
                if !exists_globally {
                    let ts = now_ms - (parsed.commands.len() as i64 - idx as i64) * 1000;
                    let norm = normalize_command(&clean);
                    tx.execute(
                        "INSERT INTO commands (session_id, ts_ms, cwd, repo_root, cmd_raw, cmd_norm, exit_code, duration_ms)
                         VALUES (?1, ?2, '', NULL, ?3, ?4, 0, 0)",
                        params![source_key, ts, clean, norm],
                    )?;
                    upsert_unique_command(&tx, 2, "", &clean, ts, 0, "", 1)?;
                    cmds_imported += 1;
                }
            }

            let mut all_edges: Vec<(&str, &str, f64, bool)> = Vec::new();
            for wf in &parsed.workflow_edges {
                all_edges.push((&wf.prev_exact, &wf.next_cmd, wf.weight, wf.on_fail));
            }
            for tr in &parsed.transitions {
                all_edges.push((&tr.prev, &tr.next, tr.weight, tr.on_fail));
            }

            for (raw_prev, raw_next, weight, on_fail) in all_edges {
                let (HygieneAction::Record(prev), HygieneAction::Record(next)) = (
                    filter_command(raw_prev, history_cfg),
                    filter_command(raw_next, history_cfg),
                ) else {
                    continue;
                };
                let prev_exit_ok = if on_fail { 0i64 } else { 1i64 };
                let capped_w = weight.clamp(0.5, 3.0);
                let prev_norm = normalize_command(&prev);

                for (ctx_mode, ctx_key) in [(0i64, prev.as_str()), (1i64, prev_norm.as_str())] {
                    if ctx_key.is_empty() {
                        continue;
                    }
                    upsert_weighted_transition(
                        &tx,
                        2,
                        "",
                        1,
                        ctx_mode,
                        prev_exit_ok,
                        ctx_key,
                        &next,
                        now_ms,
                        capped_w,
                        lambda,
                    )?;
                }
                trs_imported += 1;
            }

            tx.execute(
                "INSERT INTO imports (source_key, last_hash, imported_at, row_count)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source_key) DO UPDATE SET
                    last_hash = excluded.last_hash,
                    imported_at = excluded.imported_at,
                    row_count = excluded.row_count",
                params![source_key, content_hash, now_ms, (cmds_imported + trs_imported) as i64],
            )?;
            tx.commit()?;
            Ok((cmds_imported, trs_imported))
        })?;
        Ok((cmds_imported, trs_imported))
    }

    /// Perform an idempotent bulk import of `(ts_ms, cmd_raw)` entries into global history & transitions.
    pub fn bulk_import_global(
        &mut self,
        source_key: &str,
        content_hash: &str,
        entries: &[(i64, String)],
        history_cfg: &HistoryConfig,
        predict_cfg: &PredictConfig,
    ) -> Result<usize, HistoryError> {
        let existing_hash: Option<String> = self
            .conn
            .query_row(
                "SELECT last_hash FROM imports WHERE source_key = ?1",
                params![source_key],
                |r| r.get(0),
            )
            .optional()?;

        if existing_hash.as_deref() == Some(content_hash) {
            return Ok(0);
        }

        let lambda = decay_lambda_per_ms(predict_cfg.recency_half_life_days);
        let conn = &mut self.conn;
        let inserted = retry_on_busy(|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut inserted = 0usize;
            let mut recent: Vec<RecentCommand> = Vec::new();

            for (ts_ms, raw) in entries {
                let clean = match filter_command(raw, history_cfg) {
                    HygieneAction::Skip => continue,
                    HygieneAction::Record(s) => s,
                };
                let exists: bool = tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM commands WHERE ts_ms = ?1 AND cmd_raw = ?2)",
                    params![ts_ms, clean],
                    |r| r.get(0),
                )?;
                let norm = normalize_command(&clean);
                if !exists {
                    tx.execute(
                        "INSERT INTO commands (session_id, ts_ms, cwd, repo_root, cmd_raw, cmd_norm, exit_code, duration_ms)
                         VALUES (?1, ?2, '', NULL, ?3, ?4, 0, 0)",
                        params![source_key, ts_ms, clean, norm],
                    )?;
                    upsert_unique_command(&tx, 2, "", &clean, *ts_ms, 0, "", 1)?;
                    inserted += 1;

                    let max_order = recent.len().min(2);
                    for order in 1..=max_order {
                        let tail = &recent[recent.len() - order..];
                        let exact_key = join_ctx_key(tail.iter().map(|r| r.cmd_raw.as_str()));
                        let norm_key = join_ctx_key(tail.iter().map(|r| r.cmd_norm.as_str()));
                        for (ctx_mode, ctx_key) in
                            [(0i64, exact_key.as_str()), (1i64, norm_key.as_str())]
                        {
                            if ctx_key.is_empty() {
                                continue;
                            }
                            upsert_transition(
                                &tx,
                                2,
                                "",
                                order as i64,
                                ctx_mode,
                                1,
                                ctx_key,
                                &clean,
                                *ts_ms,
                                lambda,
                            )?;
                        }
                    }
                }

                recent.push(RecentCommand {
                    cmd_raw: clean,
                    cmd_norm: norm,
                    exit_code: 0,
                });
                if recent.len() > 3 {
                    recent.remove(0);
                }
            }

            let now_ms = now_epoch_ms();
            tx.execute(
                "INSERT INTO imports (source_key, last_hash, imported_at, row_count)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(source_key) DO UPDATE SET
                    last_hash = excluded.last_hash,
                    imported_at = excluded.imported_at,
                    row_count = excluded.row_count",
                params![source_key, content_hash, now_ms, inserted as i64],
            )?;
            tx.commit()?;
            Ok(inserted)
        })?;
        Ok(inserted)
    }

    pub fn command_count(&self) -> Result<i64, HistoryError> {
        Ok(self
            .conn
            .query_row("SELECT COUNT(*) FROM commands", [], |r| r.get(0))?)
    }

    /// Best-effort passive WAL checkpoint called during graceful shutdown (`SIGHUP`/`SIGTERM`/exit).
    pub fn checkpoint_passive(&self) {
        let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
    }

    /// Collect row counts, timestamp bounds, and on-disk `.db` + `.db-wal` byte sizes (`history stats`).
    pub fn stats(&self) -> Result<HistoryStats, HistoryError> {
        let commands_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM commands", [], |r| r.get(0))?;
        let unique_commands_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM unique_commands", [], |r| r.get(0))?;
        let transitions_count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM transitions", [], |r| r.get(0))?;
        let (oldest_ts_ms, newest_ts_ms): (Option<i64>, Option<i64>) = self.conn.query_row(
            "SELECT MIN(ts_ms), MAX(ts_ms) FROM commands",
            [],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )?;
        let last_pruned_at_ms = self.get_meta_i64("last_pruned_at")?;
        let (db_bytes, wal_bytes) = self.disk_usage_bytes();

        Ok(HistoryStats {
            commands_count,
            unique_commands_count,
            transitions_count,
            db_bytes,
            wal_bytes,
            oldest_ts_ms,
            newest_ts_ms,
            last_pruned_at_ms,
        })
    }

    /// Run lazy periodic maintenance at most once every 24h or 1,000 recorded commands (`FR-10`).
    pub fn maybe_lazy_prune(
        &mut self,
        now_ms: i64,
        history_cfg: &HistoryConfig,
        predict_cfg: &PredictConfig,
    ) -> Result<Option<PruneReport>, HistoryError> {
        if !history_cfg.auto_prune {
            return Ok(None);
        }
        let last_pruned = self.get_meta_i64("last_pruned_at")?.unwrap_or(0);
        let due_by_time = last_pruned == 0 || (now_ms - last_pruned) >= LAZY_PRUNE_INTERVAL_MS;
        let due_by_inserts = self.inserts_since_prune >= LAZY_PRUNE_INSERT_THRESHOLD;
        if !due_by_time && !due_by_inserts {
            return Ok(None);
        }
        let report = self.prune(now_ms, history_cfg, predict_cfg, false)?;
        Ok(Some(report))
    }

    /// Enforce retention caps (`max_age_days`, `max_commands`, decay-floor transition pruning,
    /// `max_transitions`), resync `unique_commands` if rows were removed, and reclaim freed pages.
    pub fn prune(
        &mut self,
        now_ms: i64,
        history_cfg: &HistoryConfig,
        predict_cfg: &PredictConfig,
        full_vacuum: bool,
    ) -> Result<PruneReport, HistoryError> {
        let (db_before, wal_before) = self.disk_usage_bytes();
        let bytes_before = db_before + wal_before;
        let lambda = decay_lambda_per_ms(predict_cfg.recency_half_life_days);
        let conn = &mut self.conn;
        let (commands_deleted, transitions_deleted, unique_rebuilt) = retry_on_busy(|| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let mut commands_deleted = 0usize;

            if history_cfg.max_age_days > 0 {
                let cutoff_ms = now_ms.saturating_sub(
                    (history_cfg.max_age_days as i64).saturating_mul(86_400_000),
                );
                commands_deleted +=
                    tx.execute("DELETE FROM commands WHERE ts_ms < ?1", params![cutoff_ms])?;
            }

            if history_cfg.max_commands > 0 {
                let remaining: i64 =
                    tx.query_row("SELECT COUNT(*) FROM commands", [], |r| r.get(0))?;
                if remaining as usize > history_cfg.max_commands {
                    commands_deleted += tx.execute(
                        "DELETE FROM commands
                         WHERE id NOT IN (
                             SELECT id FROM commands ORDER BY ts_ms DESC, id DESC LIMIT ?1
                         )",
                        params![history_cfg.max_commands as i64],
                    )?;
                }
            }

            let mut transitions_deleted = 0usize;
            if history_cfg.min_transition_weight > 0.0 {
                let stale_rowids: Vec<i64> = {
                    let mut stmt =
                        tx.prepare("SELECT rowid, decayed_count, last_ts_ms FROM transitions")?;
                    let mut dead = Vec::new();
                    let mut rows = stmt.query([])?;
                    while let Some(row) = rows.next()? {
                        let rowid: i64 = row.get(0)?;
                        let w: f64 = row.get(1)?;
                        let last_ts: i64 = row.get(2)?;
                        let dt = (now_ms - last_ts).max(0) as f64;
                        let eff = w * (-lambda * dt).exp();
                        if eff < history_cfg.min_transition_weight {
                            dead.push(rowid);
                        }
                    }
                    dead
                };

                if !stale_rowids.is_empty() {
                    let mut del_stmt = tx.prepare("DELETE FROM transitions WHERE rowid = ?1")?;
                    for rid in stale_rowids {
                        transitions_deleted += del_stmt.execute(params![rid])?;
                    }
                }
            }

            if history_cfg.max_transitions > 0 {
                let tr_count: i64 =
                    tx.query_row("SELECT COUNT(*) FROM transitions", [], |r| r.get(0))?;
                if tr_count as usize > history_cfg.max_transitions {
                    let excess = tr_count - history_cfg.max_transitions as i64;
                    transitions_deleted += tx.execute(
                        "DELETE FROM transitions
                         WHERE rowid IN (
                             SELECT rowid FROM transitions
                             ORDER BY decayed_count ASC, last_ts_ms ASC
                             LIMIT ?1
                         )",
                        params![excess],
                    )?;
                }
            }

            tx.execute(
                "INSERT INTO meta (key, value) VALUES ('last_pruned_at', ?1)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![now_ms.to_string()],
            )?;

            let unique_rebuilt = commands_deleted > 0;
            if unique_rebuilt {
                tx.execute("DELETE FROM unique_commands", [])?;
                tx.execute(
                    "INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
                     SELECT 0, cwd, cmd_raw, MAX(ts_ms), exit_code, cwd, COUNT(*), SUM(CASE WHEN exit_code != 127 THEN 1 ELSE 0 END)
                     FROM commands WHERE cwd != '' GROUP BY cwd, cmd_raw",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
                     SELECT 1, repo_root, cmd_raw, MAX(ts_ms), exit_code, cwd, COUNT(*), SUM(CASE WHEN exit_code != 127 THEN 1 ELSE 0 END)
                     FROM commands WHERE repo_root IS NOT NULL AND repo_root != '' GROUP BY repo_root, cmd_raw",
                    [],
                )?;
                tx.execute(
                    "INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
                     SELECT 2, '', cmd_raw, MAX(ts_ms), exit_code, cwd, COUNT(*), SUM(CASE WHEN exit_code != 127 THEN 1 ELSE 0 END)
                     FROM commands GROUP BY cmd_raw",
                    [],
                )?;
            }
            tx.commit()?;
            Ok((commands_deleted, transitions_deleted, unique_rebuilt))
        })?;

        // 6. Reclaim freed SQLite pages and checkpoint WAL cleanly without stalling concurrent tabs.
        if full_vacuum {
            let _ = self
                .conn
                .execute_batch("PRAGMA wal_checkpoint(TRUNCATE); VACUUM; PRAGMA wal_checkpoint(TRUNCATE);");
        } else {
            if commands_deleted > 0 || transitions_deleted > 0 {
                let _ = self.conn.execute_batch("PRAGMA incremental_vacuum(256);");
            }
            let (_, cur_wal) = self.disk_usage_bytes();
            if cur_wal > 4 * 1024 * 1024 {
                let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(TRUNCATE);");
            } else {
                let _ = self.conn.execute_batch("PRAGMA wal_checkpoint(PASSIVE);");
            }
        }

        self.inserts_since_prune = 0;
        let (db_after, wal_after) = self.disk_usage_bytes();
        Ok(PruneReport {
            commands_deleted,
            transitions_deleted,
            unique_rebuilt,
            bytes_before,
            bytes_after: db_after + wal_after,
        })
    }

    fn get_meta_i64(&self, key: &str) -> Result<Option<i64>, HistoryError> {
        let raw: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM meta WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(raw.and_then(|s| s.parse::<i64>().ok()))
    }

    fn disk_usage_bytes(&self) -> (u64, u64) {
        if self.db_path == Path::new(":memory:") {
            return (0, 0);
        }
        let db = fs::metadata(&self.db_path).map(|m| m.len()).unwrap_or(0);
        let wal_path = PathBuf::from(format!("{}-wal", self.db_path.display()));
        let wal = fs::metadata(&wal_path).map(|m| m.len()).unwrap_or(0);
        (db, wal)
    }
}

/// Retry a short SQLite operation on transient `SQLITE_BUSY` / `SQLITE_LOCKED` with bounded
/// backoff (protects simultaneous cold-startup DDL and burst multi-process writers on slow CI I/O).
fn retry_on_busy<T, F>(mut op: F) -> Result<T, rusqlite::Error>
where
    F: FnMut() -> Result<T, rusqlite::Error>,
{
    let mut attempt = 0u32;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e) if is_sqlite_busy(&e) && attempt < 6 => {
                attempt += 1;
                let jitter = (std::process::id() as u64 + attempt as u64 * 17) % 35;
                let delay_ms = (25u64 * attempt as u64) + jitter;
                std::thread::sleep(Duration::from_millis(delay_ms));
            }
            Err(e) => return Err(e),
        }
    }
}

fn is_sqlite_busy(err: &rusqlite::Error) -> bool {
    matches!(
        err,
        rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error {
                code: rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked,
                ..
            },
            _
        )
    )
}

#[allow(clippy::too_many_arguments)]
fn upsert_unique_command(
    tx: &rusqlite::Transaction<'_>,
    scope_kind: i64,
    scope_key: &str,
    cmd_raw: &str,
    ts_ms: i64,
    exit_code: i32,
    cwd: &str,
    ok_inc: i64,
) -> Result<(), rusqlite::Error> {
    tx.execute(
        "INSERT INTO unique_commands (scope_kind, scope_key, cmd_raw, last_ts_ms, last_exit, last_cwd, run_count, ok_run_count)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, 1, ?7)
         ON CONFLICT(scope_kind, scope_key, cmd_raw)
         DO UPDATE SET
            last_ts_ms   = MAX(unique_commands.last_ts_ms, excluded.last_ts_ms),
            last_exit    = CASE WHEN excluded.last_ts_ms >= unique_commands.last_ts_ms THEN excluded.last_exit ELSE unique_commands.last_exit END,
            last_cwd     = CASE WHEN excluded.last_ts_ms >= unique_commands.last_ts_ms THEN excluded.last_cwd ELSE unique_commands.last_cwd END,
            run_count    = unique_commands.run_count + 1,
            ok_run_count = unique_commands.ok_run_count + excluded.ok_run_count",
        params![scope_kind, scope_key, cmd_raw, ts_ms, exit_code, cwd, ok_inc],
    )?;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn upsert_transition(
    tx: &rusqlite::Transaction<'_>,
    scope_kind: i64,
    scope_key: &str,
    ctx_order: i64,
    ctx_mode: i64,
    prev_exit_ok: i64,
    ctx_key: &str,
    next_cmd: &str,
    ts_ms: i64,
    lambda: f64,
) -> Result<(), rusqlite::Error> {
    upsert_weighted_transition(
        tx,
        scope_kind,
        scope_key,
        ctx_order,
        ctx_mode,
        prev_exit_ok,
        ctx_key,
        next_cmd,
        ts_ms,
        1.0,
        lambda,
    )
}

#[allow(clippy::too_many_arguments)]
fn upsert_weighted_transition(
    tx: &rusqlite::Transaction<'_>,
    scope_kind: i64,
    scope_key: &str,
    ctx_order: i64,
    ctx_mode: i64,
    prev_exit_ok: i64,
    ctx_key: &str,
    next_cmd: &str,
    ts_ms: i64,
    add_weight: f64,
    lambda: f64,
) -> Result<(), rusqlite::Error> {
    let existing: Option<(f64, i64, i64)> = tx
        .query_row(
            "SELECT decayed_count, raw_count, last_ts_ms
             FROM transitions
             WHERE scope_kind = ?1 AND scope_key = ?2 AND ctx_order = ?3
               AND ctx_mode = ?4 AND prev_exit_ok = ?5 AND ctx_key = ?6 AND next_cmd = ?7",
            params![
                scope_kind,
                scope_key,
                ctx_order,
                ctx_mode,
                prev_exit_ok,
                ctx_key,
                next_cmd
            ],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;

    let (new_decayed, new_raw, new_ts) = match existing {
        Some((old_w, old_raw, old_ts)) => {
            let dt = (ts_ms - old_ts).max(0) as f64;
            let decayed = old_w * (-lambda * dt).exp() + add_weight;
            (decayed, old_raw + 1, ts_ms.max(old_ts))
        }
        None => (add_weight, 1, ts_ms),
    };

    tx.execute(
        "INSERT INTO transitions
            (scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, next_cmd, decayed_count, raw_count, last_ts_ms)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)
         ON CONFLICT(scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, next_cmd)
         DO UPDATE SET
            decayed_count = excluded.decayed_count,
            raw_count = excluded.raw_count,
            last_ts_ms = excluded.last_ts_ms",
        params![
            scope_kind,
            scope_key,
            ctx_order,
            ctx_mode,
            prev_exit_ok,
            ctx_key,
            next_cmd,
            new_decayed,
            new_raw,
            new_ts
        ],
    )?;
    Ok(())
}

/// Join 1–3 context commands with NUL separator for composite `ctx_key`.
pub fn join_ctx_key<'a>(parts: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    for (idx, p) in parts.enumerate() {
        if idx > 0 {
            out.push('\0');
        }
        out.push_str(p);
    }
    out
}

/// Exponential decay constant $\lambda = \ln(2) / H_{\text{ms}}$.
pub fn decay_lambda_per_ms(half_life_days: f64) -> f64 {
    let half_life_ms = half_life_days.max(0.001) * 86_400_000.0;
    std::f64::consts::LN_2 / half_life_ms
}

/// Current UTC epoch time in milliseconds.
pub fn now_epoch_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Compute exclusive UTF-8 lexicographic upper bound for prefix range queries (`cmd >= p AND cmd < hi`).
fn prefix_upper_bound(prefix: &str) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    let mut chars: Vec<char> = prefix.chars().collect();
    while let Some(last) = chars.pop() {
        if let Some(next) = next_valid_char(last) {
            chars.push(next);
            return Some(chars.into_iter().collect());
        }
    }
    None
}

fn next_valid_char(c: char) -> Option<char> {
    let mut code = c as u32 + 1;
    while code <= char::MAX as u32 {
        if let Some(ch) = char::from_u32(code) {
            return Some(ch);
        }
        code += 1;
    }
    None
}

/// Fast case-insensitive fuzzy subsequence matcher returning a score (higher is better).
pub fn fuzzy_match_score(query: &str, haystack: &str) -> Option<i32> {
    let q_lower: Vec<char> = query.to_lowercase().chars().collect();
    if q_lower.is_empty() {
        return Some(0);
    }
    let h_lower: Vec<char> = haystack.to_lowercase().chars().collect();

    // Strong bonus for exact substring match.
    let q_str: String = q_lower.iter().collect();
    let h_str: String = h_lower.iter().collect();
    if let Some(pos) = h_str.find(&q_str) {
        let bonus = if pos == 0 { 120 } else { 80 };
        return Some(bonus - (pos as i32).min(40) - (h_lower.len() as i32 / 8));
    }

    // Subsequence scan with consecutive & word-boundary bonuses.
    let mut qi = 0usize;
    let mut score = 0i32;
    let mut prev_hit: Option<usize> = None;

    for (hi, &hc) in h_lower.iter().enumerate() {
        if hc == q_lower[qi] {
            score += 10;
            if prev_hit.is_some_and(|p| p + 1 == hi) {
                score += 8;
            }
            if hi == 0 || matches!(h_lower[hi - 1], ' ' | '/' | '-' | '_' | '.') {
                score += 6;
            }
            prev_hit = Some(hi);
            qi += 1;
            if qi == q_lower.len() {
                return Some(score - (h_lower.len() as i32 / 10));
            }
        }
    }
    None
}

fn map_hist_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, i64, i32, String)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?))
}

fn map_transition_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<TransitionRow> {
    Ok(TransitionRow {
        next_cmd: r.get(0)?,
        decayed_count: r.get(1)?,
        raw_count: r.get(2)?,
        last_ts_ms: r.get(3)?,
    })
}

fn map_freq_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<(String, i64, i64)> {
    Ok((r.get(0)?, r.get(1)?, r.get(2)?))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use tempfile::TempDir;

    #[test]
    fn enforces_permissions_dedup_tier_order_and_exit_127_exclusion() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("state").join("history.db");
        let cfg = Config::default_for_tests(db.clone());
        let mut store = HistoryStore::open(&db).unwrap();

        let dir_mode = fs::metadata(db.parent().unwrap()).unwrap().permissions().mode() & 0o777;
        let file_mode = fs::metadata(&db).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        assert_eq!(file_mode, 0o600);

        let mut recent = Vec::new();
        let r1 = store
            .record_command(
                "s1",
                1000,
                "/repo/a",
                Some("/repo"),
                "cargo build",
                0,
                100,
                &recent,
                &cfg.history,
                &cfg.predict,
            )
            .unwrap()
            .unwrap();
        recent.push(r1);

        // Exit 127 typo is recorded for Up-arrow recall, NOT as a transition target.
        let _r2 = store
            .record_command(
                "s1",
                2000,
                "/repo/a",
                Some("/repo"),
                "cagro test",
                127,
                5,
                &recent,
                &cfg.history,
                &cfg.predict,
            )
            .unwrap()
            .unwrap();

        // Global command in another dir.
        store
            .record_command(
                "s1",
                3000,
                "/other",
                None,
                "cargo check",
                0,
                50,
                &[],
                &cfg.history,
                &cfg.predict,
            )
            .unwrap();

        let pb = ActivePlaybook::default();
        let up = store
            .query_up_history("/repo/a", Some("/repo"), "ca", ScopeFilter::Auto, &pb, 20)
            .unwrap();
        let cmds: Vec<&str> = up.iter().map(|c| c.cmd.as_str()).collect();
        // Local dir commands come before global even though global is newer!
        assert_eq!(cmds, vec!["cagro test", "cargo build", "cargo check"]);
        assert_eq!(up[0].scope, ScopeKind::Local);
        assert_eq!(up[2].scope, ScopeKind::Global);

        // Transitions must NOT contain exit-127 typo.
        let trs = store
            .query_transitions(ScopeKind::Local, "/repo/a", 1, 0, true, "cargo build", "", 10)
            .unwrap();
        assert!(trs.is_empty());
    }

    #[test]
    fn supports_concurrent_multi_session_wal_writes() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("history.db");
        let cfg = Config::default_for_tests(db.clone());
        let mut s1 = HistoryStore::open(&db).unwrap();
        let mut s2 = HistoryStore::open(&db).unwrap();

        s1.record_command("tab1", 1000, "/work", None, "git status", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap();
        s2.record_command("tab2", 2000, "/work", None, "git diff", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap();

        // Tab 1 immediately sees Tab 2's command.
        let pb = ActivePlaybook::default();
        let up = s1
            .query_up_history("/work", None, "git ", ScopeFilter::Local, &pb, 10)
            .unwrap();
        assert_eq!(up.len(), 2);
        assert_eq!(up[0].cmd, "git diff");
        assert_eq!(up[1].cmd, "git status");
    }

    #[test]
    fn prunes_old_commands_enforces_caps_and_drops_decayed_transitions() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("prune.db");
        let mut cfg = Config::default_for_tests(db.clone());
        cfg.history.max_commands = 3;
        cfg.history.max_age_days = 30;
        cfg.history.min_transition_weight = 0.01;
        cfg.history.max_transitions = 100;

        let mut store = HistoryStore::open(&db).unwrap();
        let now_ms: i64 = 1_800_000_000_000;
        let old_ts = now_ms - 120 * 86_400_000; // 120 days old (decayed weight < 0.01 at 14d half-life!)

        // Old transition that will decay below 0.01 and exceed max_age_days.
        let old1 = store
            .record_command("s1", old_ts, "/w", None, "ancient_a", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap()
            .unwrap();
        store
            .record_command("s1", old_ts + 1000, "/w", None, "ancient_b", 0, 10, &[old1], &cfg.history, &cfg.predict)
            .unwrap();

        // 4 recent commands (exceeds max_commands = 3 by 1) with a fresh transition.
        let mut recent = Vec::new();
        for (i, cmd) in ["cmd1", "cmd2", "cmd3", "cmd4"].iter().enumerate() {
            let r = store
                .record_command(
                    "s1",
                    now_ms - 10_000 + (i as i64) * 1000,
                    "/w",
                    None,
                    cmd,
                    0,
                    10,
                    &recent,
                    &cfg.history,
                    &cfg.predict,
                )
                .unwrap()
                .unwrap();
            recent.push(r);
        }

        let report = store.prune(now_ms, &cfg.history, &cfg.predict, true).unwrap();
        // 2 expired ancient commands + 1 oldest excess recent command = 3 deleted, leaving 3.
        assert_eq!(report.commands_deleted, 3);
        assert!(report.unique_rebuilt);
        assert!(report.transitions_deleted >= 2); // Ancient decayed transitions removed!

        let stats = store.stats().unwrap();
        assert_eq!(stats.commands_count, 3);
        assert_eq!(stats.last_pruned_at_ms, Some(now_ms));

        // Ancient commands are gone from unique_commands too.
        let up = store
            .query_up_history("/w", None, "ancient", ScopeFilter::Auto, &ActivePlaybook::default(), 10)
            .unwrap();
        assert!(up.is_empty());

        // Lazy prune skips immediately when already pruned within 24h.
        let skipped = store.maybe_lazy_prune(now_ms + 60_000, &cfg.history, &cfg.predict).unwrap();
        assert!(skipped.is_none());
    }
}
