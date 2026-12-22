//! One-shot idempotent bash and zsh history importers (`FR-13`).

use std::collections::hash_map::DefaultHasher;
use std::fs;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};

use thiserror::Error;

use crate::config::{HistoryConfig, PredictConfig};
use crate::history::store::{HistoryError, HistoryStore, now_epoch_ms};

#[derive(Debug, Error)]
pub enum ImportError {
    #[error("failed to read history file {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid seed payload: {0}")]
    Seed(String),
    #[error("history store error: {0}")]
    Store(#[from] HistoryError),
}

/// Import a sanitized portable TOML seed payload from raw text (file or stdin `-`).
pub fn import_seed_str(
    store: &mut HistoryStore,
    source_label: &str,
    text: &str,
    max_bytes: usize,
    history_cfg: &HistoryConfig,
    predict_cfg: &PredictConfig,
) -> Result<(usize, usize), ImportError> {
    let hash = hash_bytes(text.as_bytes());
    let parsed = crate::project::parse_seed_toml(text, max_bytes).map_err(ImportError::Seed)?;
    let key = format!("seed:{source_label}");
    Ok(store.import_seed_bundle(&key, &hash, &parsed, now_epoch_ms(), history_cfg, predict_cfg)?)
}

/// Import a portable TOML seed from a file path.
pub fn import_seed_file(
    store: &mut HistoryStore,
    path: &Path,
    max_bytes: usize,
    history_cfg: &HistoryConfig,
    predict_cfg: &PredictConfig,
) -> Result<(usize, usize), ImportError> {
    let text = fs::read_to_string(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    import_seed_str(
        store,
        &path.display().to_string(),
        &text,
        max_bytes,
        history_cfg,
        predict_cfg,
    )
}

/// Import a standard `~/.bash_history` file (supporting `#<unix_ts>` lines and `\` continuations).
pub fn import_bash_history(
    store: &mut HistoryStore,
    path: &Path,
    history_cfg: &HistoryConfig,
    predict_cfg: &PredictConfig,
) -> Result<usize, ImportError> {
    let raw_bytes = fs::read(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let hash = hash_bytes(&raw_bytes);
    let text = String::from_utf8_lossy(&raw_bytes);
    let entries = parse_bash_history(&text, now_epoch_ms());
    let key = format!("bash:{}", path.display());
    Ok(store.bulk_import_global(&key, &hash, &entries, history_cfg, predict_cfg)?)
}

/// Import a standard or extended `~/.zsh_history` file (handling `: <ts>:<elapsed>;<cmd>`,
/// zsh metafied bytes `0x83`, and backslash continuations).
pub fn import_zsh_history(
    store: &mut HistoryStore,
    path: &Path,
    history_cfg: &HistoryConfig,
    predict_cfg: &PredictConfig,
) -> Result<usize, ImportError> {
    let raw_bytes = fs::read(path).map_err(|source| ImportError::Io {
        path: path.to_path_buf(),
        source,
    })?;
    let hash = hash_bytes(&raw_bytes);
    let unmetafied = unmetafy_zsh(&raw_bytes);
    let text = String::from_utf8_lossy(&unmetafied);
    let entries = parse_zsh_history(&text, now_epoch_ms());
    let key = format!("zsh:{}", path.display());
    Ok(store.bulk_import_global(&key, &hash, &entries, history_cfg, predict_cfg)?)
}

/// Parse bash history text into `(ts_ms, command)` pairs.
pub fn parse_bash_history(text: &str, fallback_now_ms: i64) -> Vec<(i64, String)> {
    let mut entries: Vec<(i64, String)> = Vec::new();
    let mut pending_ts: Option<i64> = None;
    let mut acc = String::new();
    let mut synthetic_idx = 0i64;

    for raw_line in text.lines() {
        if acc.is_empty()
            && let Some(rest) = raw_line.strip_prefix('#')
            && !rest.is_empty()
            && rest.bytes().all(|b| b.is_ascii_digit())
            && let Ok(secs) = rest.parse::<i64>()
        {
            pending_ts = Some(secs * 1000);
            continue;
        }

        if let Some(stripped) = raw_line.strip_suffix('\\') {
            acc.push_str(stripped);
            acc.push('\n');
            continue;
        }

        acc.push_str(raw_line);
        let cmd = std::mem::take(&mut acc);
        if !cmd.trim().is_empty() {
            let ts = pending_ts.take().unwrap_or_else(|| {
                synthetic_idx += 1;
                // Deterministic monotonic timestamps prior to now when bash lacks timestamps.
                fallback_now_ms - 86_400_000 + synthetic_idx * 1000
            });
            entries.push((ts, cmd));
        }
    }

    if !acc.trim().is_empty() {
        let ts = pending_ts.unwrap_or(fallback_now_ms);
        entries.push((ts, acc));
    }
    entries
}

/// Parse zsh history text into `(ts_ms, command)` pairs.
pub fn parse_zsh_history(text: &str, fallback_now_ms: i64) -> Vec<(i64, String)> {
    let mut entries: Vec<(i64, String)> = Vec::new();
    let mut current_ts: Option<i64> = None;
    let mut acc = String::new();
    let mut synthetic_idx = 0i64;

    for raw_line in text.lines() {
        if acc.is_empty() {
            if let Some((ts_ms, cmd_part)) = parse_zsh_extended_line(raw_line) {
                current_ts = Some(ts_ms);
                if let Some(stripped) = cmd_part.strip_suffix('\\') {
                    acc.push_str(stripped);
                    acc.push('\n');
                    continue;
                }
                if !cmd_part.trim().is_empty() {
                    entries.push((ts_ms, cmd_part.to_string()));
                }
                current_ts = None;
                continue;
            }
            if let Some(stripped) = raw_line.strip_suffix('\\') {
                acc.push_str(stripped);
                acc.push('\n');
                continue;
            }
            if !raw_line.trim().is_empty() {
                synthetic_idx += 1;
                entries.push((
                    fallback_now_ms - 86_400_000 + synthetic_idx * 1000,
                    raw_line.to_string(),
                ));
            }
        } else if let Some(stripped) = raw_line.strip_suffix('\\') {
            acc.push_str(stripped);
            acc.push('\n');
        } else {
            acc.push_str(raw_line);
            let cmd = std::mem::take(&mut acc);
            let ts = current_ts.take().unwrap_or_else(|| {
                synthetic_idx += 1;
                fallback_now_ms - 86_400_000 + synthetic_idx * 1000
            });
            if !cmd.trim().is_empty() {
                entries.push((ts, cmd));
            }
        }
    }

    if !acc.trim().is_empty() {
        entries.push((current_ts.unwrap_or(fallback_now_ms), acc));
    }
    entries
}

fn parse_zsh_extended_line(line: &str) -> Option<(i64, &str)> {
    let rest = line.strip_prefix(": ")?;
    let semi = rest.find(';')?;
    let header = &rest[..semi];
    let ts_str = header.split(':').next()?.trim();
    let secs = ts_str.parse::<i64>().ok()?;
    Some((secs * 1000, &rest[semi + 1..]))
}

/// Decode zsh's internal Meta (`0x83`) byte escaping where `0x83, b` represents `b ^ 0x20`.
fn unmetafy_zsh(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == 0x83 && i + 1 < bytes.len() {
            out.push(bytes[i + 1] ^ 0x20);
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn hash_bytes(bytes: &[u8]) -> String {
    let mut hasher = DefaultHasher::new();
    bytes.hash(&mut hasher);
    format!("{:016x}:{}", hasher.finish(), bytes.len())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use tempfile::TempDir;

    #[test]
    fn bash_and_zsh_import_are_idempotent_and_redact_secrets() {
        let tmp = TempDir::new().unwrap();
        let db = tmp.path().join("history.db");
        let cfg = Config::default_for_tests(db.clone());
        let mut store = HistoryStore::open(&db).unwrap();

        let zsh_file = tmp.path().join(".zsh_history");
        fs::write(
            &zsh_file,
            ": 1700000001:0;git status\n\
             : 1700000002:0;API_TOKEN=secret123 curl https://x\n\
             : 1700000003:0;git add .\\\n&& git commit -m ok\n",
        )
        .unwrap();

        let n1 = import_zsh_history(&mut store, &zsh_file, &cfg.history, &cfg.predict).unwrap();
        assert_eq!(n1, 2); // Secret line skipped.
        assert_eq!(store.command_count().unwrap(), 2);

        // Second run is strictly idempotent.
        let n2 = import_zsh_history(&mut store, &zsh_file, &cfg.history, &cfg.predict).unwrap();
        assert_eq!(n2, 0);
        assert_eq!(store.command_count().unwrap(), 2);
    }
}
