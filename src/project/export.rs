//! Generators for `.shell/commands.toml` (`history export --project`, `FR-15`) and portable
//! cross-machine SSH seed bundles (`history export --seed`).

use crate::lang::lexer::{TokenKind, lex, split_assignment};
use crate::project::sanitize::sanitize_command;

/// Input summary of a frequent command in the active repo/directory or global history.
#[derive(Debug, Clone)]
pub struct ExportCommandStat {
    pub cmd: String,
    pub count: i64,
}

/// Input summary of a frequent 2-step transition.
#[derive(Debug, Clone)]
pub struct ExportTransitionStat {
    pub prev_cmd: String,
    pub next_cmd: String,
    pub count: i64,
    pub weight: f64,
    pub on_fail: bool,
}

/// Filter options for `history export --seed`.
#[derive(Debug, Clone)]
pub struct SeedExportOptions {
    pub tools: Vec<String>,
    pub since_days: u64,
    pub min_count: i64,
    pub include_host_paths: bool,
}

impl Default for SeedExportOptions {
    fn default() -> Self {
        Self {
            tools: Vec::new(),
            since_days: 180,
            min_count: 2,
            include_host_paths: false,
        }
    }
}

/// Returns `true` if `cmd` appears to contain host-specific absolute paths (e.g. `/home/user/...`,
/// `/Users/...`, `/tmp/...`, `/var/folders/...`, `/mnt/...`, `/media/...`) that rarely make sense
/// on another machine.
pub fn has_host_specific_path(cmd: &str) -> bool {
    const HOST_PREFIXES: &[&str] = &[
        "/home/",
        "/Users/",
        "/tmp/",
        "/var/folders/",
        "/mnt/",
        "/media/",
        "/Volumes/",
    ];
    for token in cmd.split_whitespace() {
        let stripped = token.trim_matches(|c| matches!(c, '\'' | '"' | '(' | ')' | ';'));
        if HOST_PREFIXES.iter().any(|p| stripped.starts_with(p)) {
            return true;
        }
        // Also catch `--flag=/home/...` or `KEY=/home/...`.
        if let Some((_, rhs)) = stripped.split_once('=')
            && HOST_PREFIXES.iter().any(|p| rhs.starts_with(p))
        {
            return true;
        }
    }
    false
}

/// Extract the primary command executable head (skipping leading `KEY=val` assignments and `sudo`).
pub fn command_head(cmd: &str) -> Option<String> {
    let tokens = lex(cmd);
    let mut skip_sudo = false;
    for tok in &tokens {
        if tok.kind != TokenKind::Word {
            continue;
        }
        let s = tok.slice(cmd);
        if split_assignment(s).is_some() {
            continue;
        }
        if !skip_sudo && s == "sudo" {
            skip_sudo = true;
            continue;
        }
        if skip_sudo && s.starts_with('-') {
            continue;
        }
        let name = if s.starts_with('/') {
            s.rsplit('/').next().unwrap_or(s)
        } else {
            s
        };
        return Some(name.to_string());
    }
    None
}

fn passes_seed_filters(cmd: &str, opts: &SeedExportOptions) -> bool {
    if !opts.include_host_paths && has_host_specific_path(cmd) {
        return false;
    }
    if !opts.tools.is_empty() {
        let Some(head) = command_head(cmd) else {
            return false;
        };
        if !opts.tools.iter().any(|t| t == &head) {
            return false;
        }
    }
    true
}

/// Render a clean, human-editable `.shell/commands.toml` starter playbook from already-redacted
/// personal repository history statistics.
pub fn render_project_playbook(
    commands: &[ExportCommandStat],
    transitions: &[ExportTransitionStat],
) -> String {
    let mut out = String::new();
    out.push_str("# Project command playbook for `shell` (.shell/commands.toml)\n");
    out.push_str("# Commit to your repository so newcomers get curated Up/Down suggestions immediately.\n");
    out.push_str("# Strictly declarative & read-only — commands are never auto-executed.\n\n");

    let mut emitted_cmds = 0usize;
    for stat in commands {
        let Ok(clean) = sanitize_command(&stat.cmd) else {
            continue;
        };
        out.push_str("[[commands]]\n");
        out.push_str(&format!("cmd = {}\n", toml_quote(&clean)));
        out.push_str(&format!(
            "# desc = \"Used {} times in this project\"\n\n",
            stat.count
        ));
        emitted_cmds += 1;
        if emitted_cmds >= 25 {
            break;
        }
    }

    append_workflows(&mut out, transitions, 10);
    out
}

/// Render a portable cross-machine seed TOML (`history export --seed`) that can be either:
/// 1. Piped over SSH into `shell -c "history import --seed -"`, OR
/// 2. Saved directly as a read-only user playbook in `~/.config/shell/playbooks/<name>.toml`.
pub fn render_portable_seed(
    commands: &[ExportCommandStat],
    transitions: &[ExportTransitionStat],
    opts: &SeedExportOptions,
) -> String {
    let mut out = String::new();
    out.push_str("# Portable `shell` history seed / global playbook\n");
    out.push_str("# Pipe over SSH:  history export --seed ... | ssh host 'shell -c \"history import --seed -\"'\n");
    out.push_str("# Or save as:     ~/.config/shell/playbooks/<pack>.toml\n\n");

    let filtered_cmds: Vec<&ExportCommandStat> = commands
        .iter()
        .filter(|c| c.count >= opts.min_count && passes_seed_filters(&c.cmd, opts))
        .collect();

    let mut emitted_cmds = 0usize;
    for stat in filtered_cmds {
        let Ok(clean) = sanitize_command(&stat.cmd) else {
            continue;
        };
        out.push_str("[[commands]]\n");
        out.push_str(&format!("cmd = {}\n\n", toml_quote(&clean)));
        emitted_cmds += 1;
        if emitted_cmds >= 80 {
            break;
        }
    }

    let filtered_trs: Vec<ExportTransitionStat> = transitions
        .iter()
        .filter(|t| {
            t.count >= opts.min_count
                && passes_seed_filters(&t.prev_cmd, opts)
                && passes_seed_filters(&t.next_cmd, opts)
        })
        .cloned()
        .collect();

    append_workflows(&mut out, &filtered_trs, 8);

    let mut emitted_trs = 0usize;
    for tr in &filtered_trs {
        let (Ok(prev), Ok(next)) = (
            sanitize_command(&tr.prev_cmd),
            sanitize_command(&tr.next_cmd),
        ) else {
            continue;
        };
        if prev == next {
            continue;
        }
        out.push_str("[[transitions]]\n");
        out.push_str(&format!("prev = {}\n", toml_quote(&prev)));
        out.push_str(&format!("next = {}\n", toml_quote(&next)));
        out.push_str(&format!("weight = {:.2}\n", tr.weight.clamp(0.5, 5.0)));
        if tr.on_fail {
            out.push_str("on_fail = true\n");
        }
        out.push('\n');
        emitted_trs += 1;
        if emitted_trs >= 100 {
            break;
        }
    }

    out
}

fn append_workflows(out: &mut String, transitions: &[ExportTransitionStat], max_workflows: usize) {
    let mut used_pairs = std::collections::HashSet::new();
    let mut wf_idx = 1usize;
    for tr in transitions {
        if tr.on_fail {
            continue;
        }
        let (Ok(a), Ok(b)) = (sanitize_command(&tr.prev_cmd), sanitize_command(&tr.next_cmd))
        else {
            continue;
        };
        if a == b || !used_pairs.insert((a.clone(), b.clone())) {
            continue;
        }
        let mut steps = vec![a, b.clone()];
        if let Some(ext) = transitions.iter().find(|next_tr| {
            !next_tr.on_fail
                && next_tr.prev_cmd == b
                && next_tr.next_cmd != steps[0]
                && next_tr.next_cmd != b
                && sanitize_command(&next_tr.next_cmd).is_ok()
        }) && let Ok(c) = sanitize_command(&ext.next_cmd)
        {
            used_pairs.insert((b.clone(), c.clone()));
            steps.push(c);
        }

        out.push_str("[[workflows]]\n");
        out.push_str(&format!("name = \"workflow-{wf_idx}\"\n"));
        out.push_str("steps = [\n");
        for step in &steps {
            out.push_str(&format!("  {},\n", toml_quote(step)));
        }
        out.push_str("]\n\n");
        wf_idx += 1;
        if wf_idx > max_workflows {
            break;
        }
    }
}

fn toml_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for ch in s.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn host_path_and_tool_filters_strip_non_portable_entries() {
        assert!(has_host_specific_path("cat /home/alice/secret.txt"));
        assert!(has_host_specific_path("cd /tmp/build-123"));
        assert!(has_host_specific_path("FOO=/Users/bob/bin cmd"));
        assert!(!has_host_specific_path("systemctl status nginx"));
        assert!(!has_host_specific_path("git add src/main.rs"));

        assert_eq!(command_head("RUST_LOG=debug sudo -E cargo test").as_deref(), Some("cargo"));
        assert_eq!(command_head("/usr/bin/git status").as_deref(), Some("git"));

        let cmds = vec![
            ExportCommandStat { cmd: "git status".into(), count: 10 },
            ExportCommandStat { cmd: "git add /home/alice/x".into(), count: 10 },
            ExportCommandStat { cmd: "cargo test".into(), count: 10 },
        ];
        let opts = SeedExportOptions {
            tools: vec!["git".into()],
            since_days: 90,
            min_count: 2,
            include_host_paths: false,
        };
        let rendered = render_portable_seed(&cmds, &[], &opts);
        assert!(rendered.contains("git status"));
        assert!(!rendered.contains("/home/alice/x"));
        assert!(!rendered.contains("cargo test"));
    }
}
