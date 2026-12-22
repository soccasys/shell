//! Layered configuration resolution (`CLI > env > TOML > defaults`) and validation.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use clap::Parser;
use regex::Regex;
use serde::Deserialize;
use thiserror::Error;

/// Top-level CLI arguments for `shell`.
#[derive(Debug, Clone, Parser)]
#[command(
    name = "shell",
    version,
    about = "Interactive UNIX shell with inline ratatui UX, per-directory history, and next-command prediction"
)]
pub struct CliArgs {
    /// Execute a command string non-interactively and exit.
    #[arg(short = 'c', long = "command", value_name = "CMD")]
    pub command: Option<String>,

    /// Path to TOML configuration file (overrides SHELL_CONFIG and XDG default).
    #[arg(long = "config", value_name = "PATH")]
    pub config: Option<PathBuf>,

    /// Path to SQLite history database (overrides SHELL_HISTORY_DB and config).
    #[arg(long = "history-db", value_name = "PATH")]
    pub history_db: Option<PathBuf>,

    /// Skip executing the interactive startup RC script (~/.config/shell/rc).
    #[arg(long = "no-rc")]
    pub no_rc: bool,

    /// Run an ephemeral session without recording history or transitions to disk.
    #[arg(long = "ephemeral")]
    pub ephemeral: bool,

    /// Optional script path or positional arguments (with -c, sets $0 and $1..).
    #[arg(trailing_var_arg = true)]
    pub args: Vec<String>,
}

/// Errors produced while loading or validating configuration.
#[derive(Debug, Error)]
pub enum ConfigError {
    #[error("failed to read config file {path}: {source}")]
    ReadFile {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid TOML in config file {path}: {source}")]
    ParseToml {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error("invalid environment variable {var}={value}: {reason}")]
    InvalidEnv {
        var: String,
        value: String,
        reason: String,
    },
    #[error("invalid configuration value for {field}: {reason}")]
    Validation { field: String, reason: String },
}

/// How detected secrets in commands are handled before persistence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RedactMode {
    #[default]
    Skip,
    Scrub,
    Off,
}

/// Resolved runtime configuration.
#[derive(Debug, Clone)]
pub struct Config {
    pub history: HistoryConfig,
    pub project_commands: ProjectCommandsConfig,
    pub predict: PredictConfig,
    pub prompt: PromptConfig,
    pub ui: UiConfig,
    pub startup: StartupConfig,
    pub ephemeral: bool,
    pub no_rc: bool,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct HistoryConfig {
    pub db_path: PathBuf,
    pub ignorespace: bool,
    pub suppress_exit_127_predictions: bool,
    pub redact_mode: RedactMode,
    pub extra_redact_patterns: Vec<String>,
    /// Maximum raw command rows retained (`0` = unlimited). Default: `100_000`.
    pub max_commands: usize,
    /// Maximum age in days for raw command rows (`0` = unlimited). Default: `365`.
    pub max_age_days: u64,
    /// Maximum pre-aggregated Markov transition rows retained (`0` = unlimited). Default: `200_000`.
    pub max_transitions: usize,
    /// Transitions whose exponentially decayed weight drops below this floor are pruned. Default: `0.01`.
    pub min_transition_weight: f64,
    /// Enable lazy periodic maintenance (once per 24h or 1,000 inserts). Default: `true`.
    pub auto_prune: bool,
}

#[derive(Debug, Clone)]
pub struct ProjectCommandsConfig {
    pub enabled: bool,
    pub max_file_bytes: usize,
    pub max_entries: usize,
    pub prior_weight: f64,
    /// Enable loading user-level global playbooks from `~/.config/shell/playbooks/*.toml`.
    pub global_playbooks_enabled: bool,
    /// Directory containing user-level global `*.toml` playbooks.
    pub global_playbooks_dir: PathBuf,
}

#[derive(Debug, Clone)]
pub struct PredictConfig {
    pub recency_half_life_days: f64,
    pub weight_local: f64,
    pub weight_repo: f64,
    pub weight_global: f64,
    pub weight_project: f64,
    pub weight_exact: f64,
    pub weight_pattern: f64,
    pub min_ghost_confidence: f64,
}

#[derive(Debug, Clone)]
pub struct PromptConfig {
    pub git_status: bool,
    pub git_timeout_ms: u64,
    pub duration_threshold_ms: u64,
    /// Prompt symbol prefix (default `"$"` for normal users, `"#"` for root).
    pub symbol: String,
}

#[derive(Debug, Clone)]
pub struct UiConfig {
    pub max_drawer_rows: usize,
    pub syntax_highlighting: bool,
    pub ghost_autosuggest: bool,
    pub show_prediction_hints: bool,
}

#[derive(Debug, Clone)]
pub struct StartupConfig {
    pub rc_path: PathBuf,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFileConfig {
    #[serde(default)]
    history: RawHistoryConfig,
    #[serde(default)]
    project_commands: RawProjectCommandsConfig,
    #[serde(default)]
    predict: RawPredictConfig,
    #[serde(default)]
    prompt: RawPromptConfig,
    #[serde(default)]
    ui: RawUiConfig,
    #[serde(default)]
    startup: RawStartupConfig,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawHistoryConfig {
    db_path: Option<String>,
    ignorespace: Option<bool>,
    suppress_exit_127_predictions: Option<bool>,
    redact_mode: Option<RedactMode>,
    extra_redact_patterns: Option<Vec<String>>,
    max_commands: Option<usize>,
    max_age_days: Option<u64>,
    max_transitions: Option<usize>,
    min_transition_weight: Option<f64>,
    auto_prune: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawProjectCommandsConfig {
    enabled: Option<bool>,
    max_file_bytes: Option<usize>,
    max_entries: Option<usize>,
    prior_weight: Option<f64>,
    global_playbooks_enabled: Option<bool>,
    global_playbooks_dir: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPredictConfig {
    recency_half_life_days: Option<f64>,
    weight_local: Option<f64>,
    weight_repo: Option<f64>,
    weight_global: Option<f64>,
    weight_project: Option<f64>,
    weight_exact: Option<f64>,
    weight_pattern: Option<f64>,
    min_ghost_confidence: Option<f64>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPromptConfig {
    git_status: Option<bool>,
    git_timeout_ms: Option<u64>,
    duration_threshold_ms: Option<u64>,
    symbol: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawUiConfig {
    max_drawer_rows: Option<usize>,
    syntax_highlighting: Option<bool>,
    ghost_autosuggest: Option<bool>,
    show_prediction_hints: Option<bool>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawStartupConfig {
    rc_path: Option<String>,
}

impl Config {
    /// Load configuration using the current process environment.
    pub fn load(cli: &CliArgs) -> Result<Self, ConfigError> {
        let env_map: HashMap<String, String> = std::env::vars().collect();
        Self::load_with_env(cli, &env_map)
    }

    /// Deterministic configuration loader accepting an explicit environment map.
    pub fn load_with_env(
        cli: &CliArgs,
        env: &HashMap<String, String>,
    ) -> Result<Self, ConfigError> {
        let home = env.get("HOME").map(PathBuf::from);
        let mut warnings = Vec::new();

        let (config_path, explicit_config) = if let Some(p) = &cli.config {
            (Some(expand_tilde_path(p, home.as_deref())), true)
        } else if let Some(v) = env.get("SHELL_CONFIG").filter(|s| !s.is_empty()) {
            (Some(expand_tilde_str(v, home.as_deref())), true)
        } else {
            (default_config_path(env, home.as_deref()), false)
        };

        let raw: RawFileConfig = match config_path {
            Some(path) if path.exists() => match fs::read_to_string(&path) {
                Ok(text) => match toml::from_str(&text) {
                    Ok(parsed) => parsed,
                    Err(source) => {
                        if explicit_config {
                            return Err(ConfigError::ParseToml { path, source });
                        }
                        warnings.push(format!(
                            "ignoring invalid config file {}: {source}",
                            path.display()
                        ));
                        RawFileConfig::default()
                    }
                },
                Err(source) => {
                    if explicit_config {
                        return Err(ConfigError::ReadFile { path, source });
                    }
                    warnings.push(format!(
                        "could not read config file {}: {source}",
                        path.display()
                    ));
                    RawFileConfig::default()
                }
            },
            Some(path) if explicit_config => {
                return Err(ConfigError::ReadFile {
                    path,
                    source: std::io::Error::new(
                        std::io::ErrorKind::NotFound,
                        "explicit config file does not exist",
                    ),
                });
            }
            _ => RawFileConfig::default(),
        };

        // Resolve history db path: CLI > env > TOML > XDG state default.
        let db_path = if let Some(p) = &cli.history_db {
            expand_tilde_path(p, home.as_deref())
        } else if let Some(v) = env.get("SHELL_HISTORY_DB").filter(|s| !s.is_empty()) {
            expand_tilde_str(v, home.as_deref())
        } else if let Some(v) = raw.history.db_path.as_deref().filter(|s| !s.is_empty()) {
            expand_tilde_str(v, home.as_deref())
        } else {
            default_history_db_path(env, home.as_deref())
        };

        let no_rc = if cli.no_rc {
            true
        } else if let Some(v) = env.get("SHELL_NO_RC").filter(|s| !s.is_empty()) {
            parse_env_bool("SHELL_NO_RC", v)?
        } else {
            false
        };

        let ephemeral = if cli.ephemeral {
            true
        } else if let Some(v) = env.get("SHELL_EPHEMERAL").filter(|s| !s.is_empty()) {
            parse_env_bool("SHELL_EPHEMERAL", v)?
        } else {
            false
        };

        let git_timeout_ms = if let Some(v) = env.get("SHELL_GIT_TIMEOUT_MS").filter(|s| !s.is_empty())
        {
            v.parse::<u64>().map_err(|_| ConfigError::InvalidEnv {
                var: "SHELL_GIT_TIMEOUT_MS".into(),
                value: v.clone(),
                reason: "expected non-negative integer milliseconds".into(),
            })?
        } else {
            raw.prompt.git_timeout_ms.unwrap_or(50)
        };

        let project_enabled =
            if let Some(v) = env.get("SHELL_PROJECT_COMMANDS").filter(|s| !s.is_empty()) {
                parse_env_bool("SHELL_PROJECT_COMMANDS", v)?
            } else {
                raw.project_commands.enabled.unwrap_or(true)
            };

        let rc_path = if let Some(v) = raw.startup.rc_path.as_deref().filter(|s| !s.is_empty()) {
            expand_tilde_str(v, home.as_deref())
        } else {
            default_rc_path(env, home.as_deref())
        };

        let global_playbooks_dir = if let Some(v) = raw
            .project_commands
            .global_playbooks_dir
            .as_deref()
            .filter(|s| !s.is_empty())
        {
            expand_tilde_str(v, home.as_deref())
        } else {
            default_playbooks_dir(env, home.as_deref())
        };

        let cfg = Self {
            history: HistoryConfig {
                db_path,
                ignorespace: raw.history.ignorespace.unwrap_or(true),
                suppress_exit_127_predictions: raw
                    .history
                    .suppress_exit_127_predictions
                    .unwrap_or(true),
                redact_mode: raw.history.redact_mode.unwrap_or(RedactMode::Skip),
                extra_redact_patterns: raw.history.extra_redact_patterns.unwrap_or_default(),
                max_commands: raw.history.max_commands.unwrap_or(100_000),
                max_age_days: raw.history.max_age_days.unwrap_or(365),
                max_transitions: raw.history.max_transitions.unwrap_or(200_000),
                min_transition_weight: raw.history.min_transition_weight.unwrap_or(0.01),
                auto_prune: raw.history.auto_prune.unwrap_or(true),
            },
            project_commands: ProjectCommandsConfig {
                enabled: project_enabled,
                max_file_bytes: raw.project_commands.max_file_bytes.unwrap_or(65_536),
                max_entries: raw.project_commands.max_entries.unwrap_or(256),
                prior_weight: raw.project_commands.prior_weight.unwrap_or(1.5),
                global_playbooks_enabled: raw
                    .project_commands
                    .global_playbooks_enabled
                    .unwrap_or(true),
                global_playbooks_dir,
            },
            predict: PredictConfig {
                recency_half_life_days: raw.predict.recency_half_life_days.unwrap_or(14.0),
                weight_local: raw.predict.weight_local.unwrap_or(1.0),
                weight_repo: raw.predict.weight_repo.unwrap_or(0.55),
                weight_global: raw.predict.weight_global.unwrap_or(0.25),
                weight_project: raw.predict.weight_project.unwrap_or(0.45),
                weight_exact: raw.predict.weight_exact.unwrap_or(0.65),
                weight_pattern: raw.predict.weight_pattern.unwrap_or(0.35),
                min_ghost_confidence: raw.predict.min_ghost_confidence.unwrap_or(0.25),
            },
            prompt: PromptConfig {
                git_status: raw.prompt.git_status.unwrap_or(true),
                git_timeout_ms,
                duration_threshold_ms: raw.prompt.duration_threshold_ms.unwrap_or(2_000),
                symbol: raw
                    .prompt
                    .symbol
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(default_prompt_symbol),
            },
            ui: UiConfig {
                max_drawer_rows: raw.ui.max_drawer_rows.unwrap_or(6),
                syntax_highlighting: raw.ui.syntax_highlighting.unwrap_or(true),
                ghost_autosuggest: raw.ui.ghost_autosuggest.unwrap_or(true),
                show_prediction_hints: raw.ui.show_prediction_hints.unwrap_or(true),
            },
            startup: StartupConfig { rc_path },
            ephemeral,
            no_rc,
            warnings,
        };

        cfg.validate()?;
        Ok(cfg)
    }

    /// Built-in default configuration for tests and fallback scenarios.
    pub fn default_for_tests(db_path: PathBuf) -> Self {
        Self {
            history: HistoryConfig {
                db_path,
                ignorespace: true,
                suppress_exit_127_predictions: true,
                redact_mode: RedactMode::Skip,
                extra_redact_patterns: Vec::new(),
                max_commands: 100_000,
                max_age_days: 365,
                max_transitions: 200_000,
                min_transition_weight: 0.01,
                auto_prune: true,
            },
            project_commands: ProjectCommandsConfig {
                enabled: true,
                max_file_bytes: 65_536,
                max_entries: 256,
                prior_weight: 1.5,
                global_playbooks_enabled: false,
                global_playbooks_dir: PathBuf::from("/nonexistent/playbooks"),
            },
            predict: PredictConfig {
                recency_half_life_days: 14.0,
                weight_local: 1.0,
                weight_repo: 0.55,
                weight_global: 0.25,
                weight_project: 0.45,
                weight_exact: 0.65,
                weight_pattern: 0.35,
                min_ghost_confidence: 0.25,
            },
            prompt: PromptConfig {
                git_status: true,
                git_timeout_ms: 50,
                duration_threshold_ms: 2_000,
                symbol: "$".to_string(),
            },
            ui: UiConfig {
                max_drawer_rows: 6,
                syntax_highlighting: true,
                ghost_autosuggest: true,
                show_prediction_hints: true,
            },
            startup: StartupConfig {
                rc_path: PathBuf::from("/nonexistent/rc"),
            },
            ephemeral: false,
            no_rc: true,
            warnings: Vec::new(),
        }
    }

    fn validate(&self) -> Result<(), ConfigError> {
        if !(self.predict.recency_half_life_days.is_finite()
            && self.predict.recency_half_life_days > 0.0)
        {
            return Err(ConfigError::Validation {
                field: "predict.recency_half_life_days".into(),
                reason: "must be finite and > 0".into(),
            });
        }
        for (name, val) in [
            ("predict.weight_local", self.predict.weight_local),
            ("predict.weight_repo", self.predict.weight_repo),
            ("predict.weight_global", self.predict.weight_global),
            ("predict.weight_project", self.predict.weight_project),
            ("predict.weight_exact", self.predict.weight_exact),
            ("predict.weight_pattern", self.predict.weight_pattern),
            (
                "project_commands.prior_weight",
                self.project_commands.prior_weight,
            ),
        ] {
            if !(val.is_finite() && val >= 0.0) {
                return Err(ConfigError::Validation {
                    field: name.into(),
                    reason: "must be finite and >= 0".into(),
                });
            }
        }
        if !(self.predict.min_ghost_confidence.is_finite()
            && (0.0..=1.0).contains(&self.predict.min_ghost_confidence))
        {
            return Err(ConfigError::Validation {
                field: "predict.min_ghost_confidence".into(),
                reason: "must be within [0.0, 1.0]".into(),
            });
        }
        if self.ui.max_drawer_rows == 0 || self.ui.max_drawer_rows > 30 {
            return Err(ConfigError::Validation {
                field: "ui.max_drawer_rows".into(),
                reason: "must be within 1..=30".into(),
            });
        }
        if self.project_commands.max_file_bytes == 0
            || self.project_commands.max_file_bytes > 1024 * 1024
        {
            return Err(ConfigError::Validation {
                field: "project_commands.max_file_bytes".into(),
                reason: "must be within 1..=1048576".into(),
            });
        }
        if self.project_commands.max_entries == 0 || self.project_commands.max_entries > 4096 {
            return Err(ConfigError::Validation {
                field: "project_commands.max_entries".into(),
                reason: "must be within 1..=4096".into(),
            });
        }
        if !(self.history.min_transition_weight.is_finite()
            && self.history.min_transition_weight >= 0.0
            && self.history.min_transition_weight < 1.0)
        {
            return Err(ConfigError::Validation {
                field: "history.min_transition_weight".into(),
                reason: "must be finite and within [0.0, 1.0)".into(),
            });
        }
        for (i, pat) in self.history.extra_redact_patterns.iter().enumerate() {
            Regex::new(pat).map_err(|e| ConfigError::Validation {
                field: format!("history.extra_redact_patterns[{i}]"),
                reason: format!("invalid regex: {e}"),
            })?;
        }
        Ok(())
    }
}

fn parse_env_bool(var: &str, value: &str) -> Result<bool, ConfigError> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => Err(ConfigError::InvalidEnv {
            var: var.into(),
            value: value.into(),
            reason: "expected true/false or 1/0".into(),
        }),
    }
}

pub fn expand_tilde_str(raw: &str, home: Option<&Path>) -> PathBuf {
    if let Some(h) = home {
        if raw == "~" {
            return h.to_path_buf();
        }
        if let Some(rest) = raw.strip_prefix("~/") {
            return h.join(rest);
        }
    }
    PathBuf::from(raw)
}

fn expand_tilde_path(p: &Path, home: Option<&Path>) -> PathBuf {
    match p.to_str() {
        Some(s) => expand_tilde_str(s, home),
        None => p.to_path_buf(),
    }
}

fn default_prompt_symbol() -> String {
    if unsafe { libc::geteuid() } == 0 {
        "#".to_string()
    } else {
        "$".to_string()
    }
}

fn default_config_dir(env: &HashMap<String, String>, home: Option<&Path>) -> Option<PathBuf> {
    if let Some(xdg) = env.get("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
        Some(expand_tilde_str(xdg, home).join("shell"))
    } else {
        home.map(|h| h.join(".config").join("shell"))
    }
}

fn default_config_path(env: &HashMap<String, String>, home: Option<&Path>) -> Option<PathBuf> {
    default_config_dir(env, home).map(|d| d.join("config.toml"))
}

fn default_rc_path(env: &HashMap<String, String>, home: Option<&Path>) -> PathBuf {
    default_config_dir(env, home)
        .map(|d| d.join("rc"))
        .unwrap_or_else(|| PathBuf::from(".shellrc"))
}

fn default_playbooks_dir(env: &HashMap<String, String>, home: Option<&Path>) -> PathBuf {
    default_config_dir(env, home)
        .map(|d| d.join("playbooks"))
        .unwrap_or_else(|| PathBuf::from(".shell-playbooks"))
}

fn default_history_db_path(env: &HashMap<String, String>, home: Option<&Path>) -> PathBuf {
    if let Some(xdg) = env.get("XDG_STATE_HOME").filter(|s| !s.is_empty()) {
        expand_tilde_str(xdg, home).join("shell").join("history.db")
    } else if let Some(h) = home {
        h.join(".local")
            .join("state")
            .join("shell")
            .join("history.db")
    } else {
        PathBuf::from("shell-history.db")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    fn empty_cli() -> CliArgs {
        CliArgs {
            command: None,
            config: None,
            history_db: None,
            no_rc: false,
            ephemeral: false,
            args: Vec::new(),
        }
    }

    #[test]
    fn precedence_cli_over_env_over_toml_over_defaults() {
        let dir = TempDir::new().unwrap();
        let cfg_file = dir.path().join("config.toml");
        fs::write(
            &cfg_file,
            r#"
[history]
db_path = "~/toml-history.db"
ignorespace = false
redact_mode = "scrub"

[project_commands]
enabled = false
max_entries = 128

[prompt]
git_timeout_ms = 120

[ui]
max_drawer_rows = 8
"#,
        )
        .unwrap();

        let mut env = HashMap::new();
        env.insert("HOME".into(), dir.path().display().to_string());
        env.insert("SHELL_CONFIG".into(), cfg_file.display().to_string());
        env.insert("SHELL_HISTORY_DB".into(), "~/env-history.db".into());
        env.insert("SHELL_GIT_TIMEOUT_MS".into(), "75".into());
        env.insert("SHELL_PROJECT_COMMANDS".into(), "true".into());

        // Env beats TOML.
        let cfg = Config::load_with_env(&empty_cli(), &env).unwrap();
        assert_eq!(cfg.history.db_path, dir.path().join("env-history.db"));
        assert!(!cfg.history.ignorespace);
        assert_eq!(cfg.history.redact_mode, RedactMode::Scrub);
        assert!(cfg.project_commands.enabled);
        assert_eq!(cfg.project_commands.max_entries, 128);
        assert_eq!(cfg.prompt.git_timeout_ms, 75);
        assert_eq!(cfg.ui.max_drawer_rows, 8);

        // CLI beats env.
        let mut cli = empty_cli();
        cli.history_db = Some(PathBuf::from("~/cli-history.db"));
        cli.no_rc = true;
        cli.ephemeral = true;
        let cfg2 = Config::load_with_env(&cli, &env).unwrap();
        assert_eq!(cfg2.history.db_path, dir.path().join("cli-history.db"));
        assert!(cfg2.no_rc);
        assert!(cfg2.ephemeral);
    }

    #[test]
    fn rejects_unknown_toml_fields_on_explicit_config_and_falls_back_on_default() {
        let dir = TempDir::new().unwrap();
        let config_dir = dir.path().join(".config").join("shell");
        fs::create_dir_all(&config_dir).unwrap();
        let default_cfg = config_dir.join("config.toml");
        fs::write(&default_cfg, "[ui]\nunknown_key = true\n").unwrap();

        let mut env = HashMap::new();
        env.insert("HOME".into(), dir.path().display().to_string());

        // Default config degrades gracefully with a warning so user isn't locked out.
        let cfg = Config::load_with_env(&empty_cli(), &env).unwrap();
        assert_eq!(cfg.warnings.len(), 1);
        assert_eq!(cfg.ui.max_drawer_rows, 6);

        // Explicit --config fails fast.
        let mut cli = empty_cli();
        cli.config = Some(default_cfg);
        assert!(matches!(
            Config::load_with_env(&cli, &env),
            Err(ConfigError::ParseToml { .. })
        ));
    }

    #[test]
    fn validates_bounds_and_extra_redact_regexes() {
        let dir = TempDir::new().unwrap();
        let bad = dir.path().join("bad.toml");
        fs::write(&bad, "[history]\nextra_redact_patterns = [\"[unclosed\"]\n").unwrap();

        let mut cli = empty_cli();
        cli.config = Some(bad);
        assert!(matches!(
            Config::load_with_env(&cli, &HashMap::new()),
            Err(ConfigError::Validation { .. })
        ));
    }
}
