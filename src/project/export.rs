//! Generator for `.shell/commands.toml` (`history export --project`, `FR-15`).

use crate::project::sanitize::sanitize_command;

/// Input summary of a frequent command in the active repo/directory.
#[derive(Debug, Clone)]
pub struct ExportCommandStat {
    pub cmd: String,
    pub count: i64,
}

/// Input summary of a frequent 2-step transition in the active repo/directory.
#[derive(Debug, Clone)]
pub struct ExportTransitionStat {
    pub prev_cmd: String,
    pub next_cmd: String,
    pub count: i64,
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

    // Chain high-frequency transitions into 2- or 3-step workflows.
    let mut used_pairs = std::collections::HashSet::new();
    let mut wf_idx = 1usize;
    for tr in transitions {
        let (Ok(a), Ok(b)) = (sanitize_command(&tr.prev_cmd), sanitize_command(&tr.next_cmd))
        else {
            continue;
        };
        if a == b || !used_pairs.insert((a.clone(), b.clone())) {
            continue;
        }
        let mut steps = vec![a, b.clone()];
        if let Some(ext) = transitions.iter().find(|next_tr| {
            next_tr.prev_cmd == b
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
        if wf_idx > 10 {
            break;
        }
    }

    out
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
