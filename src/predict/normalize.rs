//! Command-head and subcommand normalization for generalizable Markov transitions (`FR-8`).

use crate::lang::lexer::{TokenKind, lex, split_assignment};

/// Tools where the first non-flag argument identifies the logical subcommand.
const SUBCOMMAND_TOOLS: &[&str] = &[
    "git",
    "cargo",
    "docker",
    "kubectl",
    "systemctl",
    "npm",
    "pnpm",
    "yarn",
    "uv",
    "pip",
    "pip3",
    "gh",
    "jj",
    "nix",
    "terraform",
    "make",
    "go",
    "rustup",
    "apt",
    "apt-get",
    "brew",
    "tmux",
    "podman",
    "helm",
    "aws",
    "gcloud",
    "az",
];

/// Two-level subcommand prefixes (e.g., `docker compose up`, `git stash pop`).
const TWO_LEVEL_SUBCOMMANDS: &[(&str, &str)] = &[
    ("docker", "compose"),
    ("podman", "compose"),
    ("git", "stash"),
    ("git", "remote"),
    ("git", "submodule"),
    ("git", "worktree"),
    ("cargo", "clippy"),
    ("cargo", "nextest"),
    ("gh", "pr"),
    ("gh", "issue"),
    ("gh", "run"),
    ("tmux", "new-session"),
];

/// Flags that are structural enough to keep alongside `<arg>` (e.g., `git commit -m <arg>`).
const STRUCTURAL_FLAGS: &[&str] = &["-m", "-a", "-d", "-D", "-f", "-p", "-u", "--amend", "--staged", "--cached", "--check", "--release", "--all-targets"];

/// Normalize a raw shell command into a canonical structural pattern (`cmd_norm`).
///
/// Examples:
/// - `git add src/foo.rs` -> `git add <arg>`
/// - `RUST_LOG=debug cargo test foo` -> `cargo test <arg>`
/// - `git commit -m "fix bug"` -> `git commit -m <arg>`
/// - `rg "TODO" src/ | head -n 20` -> `rg <arg> | head`
pub fn normalize_command(cmd_raw: &str) -> String {
    let tokens = lex(cmd_raw);
    if tokens.is_empty() {
        return String::new();
    }

    // Split token stream by pipe operators into stages.
    let mut stages: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();

    for tok in &tokens {
        match tok.kind {
            TokenKind::Pipe | TokenKind::PipeAnd => {
                if !current.is_empty() {
                    stages.push(std::mem::take(&mut current));
                }
            }
            TokenKind::Comment | TokenKind::Newline => {}
            TokenKind::Word => {
                current.push(tok.slice(cmd_raw));
            }
            // Stop at list separators if normalizing a compound line; keep pipeline stages clean.
            TokenKind::Semi | TokenKind::AndIf | TokenKind::OrIf | TokenKind::Amp => {
                if !current.is_empty() {
                    stages.push(std::mem::take(&mut current));
                }
                break;
            }
            _ => {}
        }
    }
    if !current.is_empty() {
        stages.push(current);
    }

    let normalized_stages: Vec<String> = stages
        .into_iter()
        .map(|words| normalize_stage(&words))
        .filter(|s| !s.is_empty())
        .collect();

    normalized_stages.join(" | ")
}

fn normalize_stage(words: &[&str]) -> String {
    // Strip leading env assignments (`FOO=bar cmd ...`).
    let mut idx = 0;
    while idx < words.len() && split_assignment(words[idx]).is_some() {
        idx += 1;
    }
    if idx >= words.len() {
        // Pure assignment(s) like `FOO=bar`.
        return words
            .first()
            .and_then(|w| split_assignment(w))
            .map(|(k, _)| format!("{k}=<arg>"))
            .unwrap_or_default();
    }

    // Strip optional `sudo` prefix cleanly while preserving it.
    let mut out: Vec<String> = Vec::new();
    let head = words[idx];
    let tool = if head == "sudo" && idx + 1 < words.len() {
        out.push("sudo".to_string());
        idx += 1;
        // Skip sudo flags like `-E`, `-u user`.
        while idx < words.len() && words[idx].starts_with('-') {
            idx += 1;
        }
        if idx >= words.len() {
            return "sudo".to_string();
        }
        words[idx]
    } else {
        head
    };

    // Strip path prefix on executable (e.g. `/usr/bin/git` -> `git`, `./scripts/run.sh` kept as-is).
    let tool_name = if tool.starts_with('/') {
        tool.rsplit('/').next().unwrap_or(tool)
    } else {
        tool
    };
    out.push(tool_name.to_string());
    idx += 1;

    if SUBCOMMAND_TOOLS.contains(&tool_name) {
        // Skip leading global flags before subcommand (e.g. `git -C dir status`).
        while idx < words.len() && words[idx].starts_with('-') {
            let flag = words[idx];
            idx += 1;
            // Flags like `-C <dir>` take an argument; skip it if next word doesn't look like a subcommand flag.
            if matches!(flag, "-C" | "-c" | "-f" | "-n" | "--context" | "--manifest-path")
                && idx < words.len()
            {
                idx += 1;
            }
        }
        if idx < words.len() {
            let sub = words[idx];
            out.push(sub.to_string());
            idx += 1;
            if TWO_LEVEL_SUBCOMMANDS.contains(&(tool_name, sub)) && idx < words.len() {
                while idx < words.len() && words[idx].starts_with('-') {
                    idx += 1;
                }
                if idx < words.len() {
                    out.push(words[idx].to_string());
                    idx += 1;
                }
            }
        }
    }

    // Collapse remaining tokens: keep selected structural flags, collapse args to `<arg>` (deduped).
    let mut last_was_arg = false;
    while idx < words.len() {
        let w = words[idx];
        if STRUCTURAL_FLAGS.contains(&w) {
            out.push(w.to_string());
            last_was_arg = false;
        } else if !w.starts_with('-') && !last_was_arg {
            out.push("<arg>".to_string());
            last_was_arg = true;
        }
        idx += 1;
    }

    out.join(" ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn normalizes_subcommands_env_prefixes_and_pipelines() {
        assert_eq!(normalize_command("git add src/foo.rs"), "git add <arg>");
        assert_eq!(
            normalize_command("git add src/a.rs src/b.rs"),
            "git add <arg>"
        );
        assert_eq!(
            normalize_command("git -C /tmp/repo commit -m \"fix bug\""),
            "git commit -m <arg>"
        );
        assert_eq!(
            normalize_command("RUST_LOG=debug cargo test my_test"),
            "cargo test <arg>"
        );
        assert_eq!(
            normalize_command("docker compose up -d db"),
            "docker compose up -d <arg>"
        );
        assert_eq!(
            normalize_command("rg \"TODO\" src/ | head -n 20"),
            "rg <arg> | head <arg>"
        );
    }
}
