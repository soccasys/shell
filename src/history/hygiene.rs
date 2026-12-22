//! Pre-persistence history hygiene: `ignorespace`, empty filtering, and secret redaction (`FR-12`).

use std::sync::OnceLock;

use regex::Regex;

use crate::config::{HistoryConfig, RedactMode};

/// Decision produced by [`filter_command`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HygieneAction {
    /// Persist this command text (unchanged or scrubbed).
    Record(String),
    /// Skip recording (empty, leading space, or secret-bearing in `Skip` mode).
    Skip,
}

fn builtin_secret_patterns() -> &'static [Regex] {
    static PATTERNS: OnceLock<Vec<Regex>> = OnceLock::new();
    PATTERNS.get_or_init(|| {
        [
            // Inline secret env assignments: FOO_TOKEN=xyz, API_KEY="abc", DB_PASSWORD=secret
            r#"(?i)\b([A-Z0-9_]*(?:TOKEN|SECRET|PASSWORD|PASSWD|API_KEY|ACCESS_KEY|PRIVATE_KEY)\s*=\s*)(\S+)"#,
            // Authorization: Bearer <token>
            r#"(?i)(Authorization\s*:\s*Bearer\s+)(\S+)"#,
            // CLI flags: --password=foo, --token foo, --api-key=bar
            r#"(?i)(--(?:password|passwd|token|secret|api-key|access-key)(?:=|\s+))(\S+)"#,
            // URL embedded credentials: https://user:pass@host
            r#"(?i)((?:https?|ftp|postgres|mysql|redis|amqp|mongodb)://[^/\s:@]+:)([^/\s@]+)(@)"#,
        ]
        .iter()
        .map(|p| Regex::new(p).expect("built-in secret regex must compile"))
        .collect()
    })
}

/// Apply `ignorespace`, emptiness check, and secret redaction (`Skip` / `Scrub` / `Off`).
pub fn filter_command(raw: &str, cfg: &HistoryConfig) -> HygieneAction {
    if raw.trim().is_empty() {
        return HygieneAction::Skip;
    }
    if cfg.ignorespace && (raw.starts_with(' ') || raw.starts_with('\t')) {
        return HygieneAction::Skip;
    }

    let trimmed = raw.trim_end_matches(['\r', '\n']);
    let extra: Vec<Regex> = cfg
        .extra_redact_patterns
        .iter()
        .filter_map(|p| Regex::new(p).ok())
        .collect();

    match cfg.redact_mode {
        RedactMode::Off => HygieneAction::Record(trimmed.to_string()),
        RedactMode::Skip => {
            if matches_any_secret(trimmed, &extra) {
                HygieneAction::Skip
            } else {
                HygieneAction::Record(trimmed.to_string())
            }
        }
        RedactMode::Scrub => {
            let mut scrubbed = trimmed.to_string();
            for re in builtin_secret_patterns() {
                if re.captures_len() >= 4 {
                    scrubbed = re.replace_all(&scrubbed, "${1}[REDACTED]${3}").into_owned();
                } else if re.captures_len() >= 3 {
                    scrubbed = re.replace_all(&scrubbed, "${1}[REDACTED]").into_owned();
                } else {
                    scrubbed = re.replace_all(&scrubbed, "[REDACTED]").into_owned();
                }
            }
            for re in &extra {
                scrubbed = re.replace_all(&scrubbed, "[REDACTED]").into_owned();
            }
            HygieneAction::Record(scrubbed)
        }
    }
}

fn matches_any_secret(text: &str, extra: &[Regex]) -> bool {
    builtin_secret_patterns().iter().any(|re| re.is_match(text))
        || extra.iter().any(|re| re.is_match(text))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;

    fn cfg_with_mode(mode: RedactMode) -> HistoryConfig {
        HistoryConfig {
            db_path: PathBuf::from("test.db"),
            ignorespace: true,
            suppress_exit_127_predictions: true,
            redact_mode: mode,
            extra_redact_patterns: Vec::new(),
            max_commands: 100_000,
            max_age_days: 365,
            max_transitions: 200_000,
            min_transition_weight: 0.01,
            auto_prune: true,
        }
    }

    #[test]
    fn skips_empty_leading_space_and_secrets_in_skip_mode() {
        let cfg = cfg_with_mode(RedactMode::Skip);
        assert_eq!(filter_command("   ", &cfg), HygieneAction::Skip);
        assert_eq!(filter_command(" echo secret", &cfg), HygieneAction::Skip);
        assert_eq!(
            filter_command("API_TOKEN=ghp_123456 env", &cfg),
            HygieneAction::Skip
        );
        assert_eq!(
            filter_command("curl -H 'Authorization: Bearer tok123' https://api.test", &cfg),
            HygieneAction::Skip
        );
        assert_eq!(
            filter_command("git clone https://alice:s3cr3t@git.example.com/a/b", &cfg),
            HygieneAction::Skip
        );
        assert_eq!(
            filter_command("cargo test --workspace", &cfg),
            HygieneAction::Record("cargo test --workspace".into())
        );
    }

    #[test]
    fn scrubs_secrets_preserving_command_shape_in_scrub_mode() {
        let cfg = cfg_with_mode(RedactMode::Scrub);
        assert_eq!(
            filter_command("API_TOKEN=secret123 cargo run", &cfg),
            HygieneAction::Record("API_TOKEN=[REDACTED] cargo run".into())
        );
        assert_eq!(
            filter_command("curl https://u:pw@host.local/path", &cfg),
            HygieneAction::Record("curl https://u:[REDACTED]@host.local/path".into())
        );
    }
}
