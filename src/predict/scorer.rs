//! Multi-signal local Markov next-command prediction engine (`FR-7`, `FR-8`, `ARCHITECTURE.md` §6.2).

use std::collections::HashMap;

use crate::config::{PredictConfig, ProjectCommandsConfig};
use crate::history::{
    HistoryError, HistoryStore, RecentCommand, ScopeFilter, ScopeKind, decay_lambda_per_ms,
    join_ctx_key,
};
use crate::project::ActivePlaybook;

const LAPLACE_ALPHA: f64 = 0.5;
const ORDER_WEIGHTS: [f64; 3] = [0.15, 0.35, 0.50]; // n = 1, 2, 3
const TOP_K_PER_BUCKET: usize = 24;

/// One ranked next-command prediction candidate with explainable metadata.
#[derive(Debug, Clone)]
pub struct PredictionCandidate {
    pub cmd: String,
    pub score: f64,
    /// Normalized share `[0.0, 1.0]` among the returned top candidates.
    pub confidence: f64,
    pub scope: ScopeKind,
    /// Concise human-readable explanation (e.g. `after git add · 68% · repo` or `project · pre-commit`).
    pub reason: String,
    pub description: Option<String>,
    pub is_fallback: bool,
}

#[derive(Debug, Clone)]
struct ScoreAccumulator {
    total_score: f64,
    best_contrib: f64,
    best_scope: ScopeKind,
    best_trigger: String,
    best_failed: bool,
    best_workflow: Option<String>,
}

/// Rank the most likely next commands given recent session history, active directory/repo,
/// optional repository-bundled `.shell/commands.toml` playbook, and typed `prefix`.
#[allow(clippy::too_many_arguments)]
pub fn predict_next_commands(
    store: &HistoryStore,
    cwd: &str,
    repo_root: Option<&str>,
    recent_session: &[RecentCommand],
    prefix: &str,
    scope_filter: ScopeFilter,
    playbook: &ActivePlaybook,
    now_ms: i64,
    suppress_exit_127: bool,
    predict_cfg: &PredictConfig,
    project_cfg: &ProjectCommandsConfig,
    limit: usize,
) -> Result<Vec<PredictionCandidate>, HistoryError> {
    let lambda = decay_lambda_per_ms(predict_cfg.recency_half_life_days);
    let mut scores: HashMap<String, ScoreAccumulator> = HashMap::new();
    let mut personal_mass_total = 0.0f64;

    if !recent_session.is_empty() {
        let last = recent_session.last().unwrap();
        let prev_exit_ok = last.exit_code == 0;
        let max_order = recent_session.len().min(3);

        // Personal transition scopes allowed by `scope_filter`.
        let mut personal_scopes: Vec<(ScopeKind, &str, f64)> = Vec::new();
        if matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Local) {
            personal_scopes.push((ScopeKind::Local, cwd, predict_cfg.weight_local));
        }
        if matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Repo)
            && let Some(root) = repo_root
        {
            personal_scopes.push((ScopeKind::Repo, root, predict_cfg.weight_repo));
        }
        if matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Global) {
            personal_scopes.push((ScopeKind::Global, "", predict_cfg.weight_global));
        }

        for &(scope_kind, scope_key, beta) in &personal_scopes {
            if beta <= 0.0 {
                continue;
            }
            for order in 1..=max_order {
                let gamma = ORDER_WEIGHTS[order - 1];
                let tail = &recent_session[recent_session.len() - order..];
                let exact_key = join_ctx_key(tail.iter().map(|r| r.cmd_raw.as_str()));
                let norm_key = join_ctx_key(tail.iter().map(|r| r.cmd_norm.as_str()));
                let trigger_label = short_trigger(&last.cmd_norm, &last.cmd_raw);

                for (mode_id, mu, ctx_key) in [
                    (0i64, predict_cfg.weight_exact, exact_key.as_str()),
                    (1i64, predict_cfg.weight_pattern, norm_key.as_str()),
                ] {
                    if mu <= 0.0 || ctx_key.is_empty() {
                        continue;
                    }
                    let rows = store.query_transitions(
                        scope_kind,
                        scope_key,
                        order,
                        mode_id,
                        prev_exit_ok,
                        ctx_key,
                        prefix,
                        TOP_K_PER_BUCKET,
                    )?;
                    if rows.is_empty() {
                        continue;
                    }

                    // Lazy on-read exponential decay and Laplace-smoothed conditional probability.
                    let decayed: Vec<(&str, f64)> = rows
                        .iter()
                        .map(|r| {
                            let dt = (now_ms - r.last_ts_ms).max(0) as f64;
                            let w = r.decayed_count * (-lambda * dt).exp();
                            (r.next_cmd.as_str(), w)
                        })
                        .collect();
                    let denom = LAPLACE_ALPHA + decayed.iter().map(|(_, w)| *w).sum::<f64>();
                    personal_mass_total += decayed.iter().map(|(_, w)| *w).sum::<f64>();

                    for (cmd, w) in decayed {
                        if w <= 0.0 {
                            continue;
                        }
                        let prob = w / denom;
                        let contrib = beta * gamma * mu * prob;
                        accumulate(
                            &mut scores,
                            cmd,
                            contrib,
                            scope_kind,
                            &trigger_label,
                            !prev_exit_ok,
                            None,
                        );
                    }
                }
            }
        }

        // Repository-bundled workflow prior (`FR-14`, `ARCHITECTURE.md` §6.2)
        // plus lower-weight user-level global playbook prior (`~/.config/shell/playbooks/*.toml`).
        let playbook_tiers: &[(&[crate::project::WorkflowEdge], ScopeKind, f64, bool)] = &[
            (
                &playbook.workflow_edges,
                ScopeKind::Project,
                predict_cfg.weight_project,
                project_cfg.enabled && matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Project),
            ),
            (
                &playbook.global_workflow_edges,
                ScopeKind::Playbook,
                predict_cfg.weight_project * 0.55,
                project_cfg.global_playbooks_enabled
                    && matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Global),
            ),
        ];

        for &(edges, scope_kind, tier_weight, active) in playbook_tiers {
            if !active || edges.is_empty() || tier_weight <= 0.0 || project_cfg.prior_weight <= 0.0 {
                continue;
            }
            let mut matched_edges: Vec<(&str, f64, &str)> = Vec::new();
            for edge in edges {
                if edge.on_fail == prev_exit_ok {
                    continue;
                }
                if !prefix.is_empty() && !edge.next_cmd.starts_with(prefix) {
                    continue;
                }
                let exact_hit = edge.prev_exact == last.cmd_raw;
                let norm_hit = !edge.prev_norm.is_empty() && edge.prev_norm == last.cmd_norm;
                if !exact_hit && !norm_hit {
                    continue;
                }
                let mode_mul = if exact_hit { 1.0 } else { 0.75 };
                let subdir_mul = if edge.is_subdir_scoped { 1.15 } else { 1.0 };
                matched_edges.push((
                    edge.next_cmd.as_str(),
                    project_cfg.prior_weight * edge.weight * mode_mul * subdir_mul,
                    edge.workflow_name.as_str(),
                ));
            }

            if !matched_edges.is_empty() {
                let prior_denom = LAPLACE_ALPHA
                    + matched_edges.iter().map(|(_, w, _)| *w).sum::<f64>()
                    + (personal_mass_total * 0.5);
                let trigger_label = short_trigger(&last.cmd_norm, &last.cmd_raw);
                for (cmd, w, wf_name) in matched_edges {
                    let contrib = tier_weight * (w / prior_denom);
                    accumulate(
                        &mut scores,
                        cmd,
                        contrib,
                        scope_kind,
                        &trigger_label,
                        !prev_exit_ok,
                        Some(wf_name),
                    );
                }
            }
        }
    }

    if !scores.is_empty() {
        let mut ranked: Vec<(String, ScoreAccumulator)> = scores.into_iter().collect();
        ranked.sort_by(|a, b| {
            b.1.total_score
                .partial_cmp(&a.1.total_score)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });
        ranked.truncate(limit);

        let sum_top: f64 = ranked.iter().map(|(_, s)| s.total_score).sum();
        let out = ranked
            .into_iter()
            .map(|(cmd, acc)| {
                let confidence = if sum_top > 0.0 {
                    (acc.total_score / sum_top).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                let pct = (confidence * 100.0).round() as u32;
                let reason = if let Some(wf) = acc.best_workflow {
                    format!("{} · {wf} · {pct}%", acc.best_scope.badge())
                } else if acc.best_failed {
                    format!(
                        "after failed {} · {}% · {}",
                        acc.best_trigger,
                        pct,
                        acc.best_scope.badge()
                    )
                } else {
                    format!(
                        "after {} · {}% · {}",
                        acc.best_trigger,
                        pct,
                        acc.best_scope.badge()
                    )
                };
                let description = playbook.description_for(&cmd).map(str::to_string);
                PredictionCandidate {
                    cmd,
                    score: acc.total_score,
                    confidence,
                    scope: acc.best_scope,
                    reason,
                    description,
                    is_fallback: false,
                }
            })
            .collect();
        return Ok(out);
    }

    // Cold-start / zero-transition fallback: project commands first, then frequency-ranked history.
    let mut fallback: Vec<PredictionCandidate> = Vec::new();
    let mut seen = std::collections::HashSet::new();

    if project_cfg.enabled && matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Project) {
        for pc in &playbook.commands {
            if fallback.len() >= limit {
                break;
            }
            if !prefix.is_empty() && !pc.cmd.starts_with(prefix) {
                continue;
            }
            if seen.insert(pc.cmd.clone()) {
                let reason = match &pc.desc {
                    Some(d) => format!("{d} · project"),
                    None => "project".to_string(),
                };
                fallback.push(PredictionCandidate {
                    cmd: pc.cmd.clone(),
                    score: 0.5,
                    confidence: 0.5,
                    scope: ScopeKind::Project,
                    reason,
                    description: pc.desc.clone(),
                    is_fallback: true,
                });
            }
        }
    }

    if fallback.len() < limit {
        let freq_rows = store.query_frequency_fallback(
            cwd,
            repo_root,
            prefix,
            scope_filter,
            suppress_exit_127,
            limit - fallback.len(),
        )?;
        let max_cnt = freq_rows.iter().map(|r| r.count).max().unwrap_or(1).max(1) as f64;
        for row in freq_rows {
            if seen.insert(row.cmd.clone()) {
                let conf = (row.count as f64 / max_cnt).clamp(0.05, 0.99) * 0.5;
                let desc = playbook.description_for(&row.cmd).map(str::to_string);
                fallback.push(PredictionCandidate {
                    cmd: row.cmd,
                    score: conf,
                    confidence: conf,
                    scope: row.scope,
                    reason: format!("freq · {}", row.scope.badge()),
                    description: desc,
                    is_fallback: true,
                });
                if fallback.len() >= limit {
                    break;
                }
            }
        }
    }

    if fallback.len() < limit
        && project_cfg.global_playbooks_enabled
        && matches!(scope_filter, ScopeFilter::Auto | ScopeFilter::Global)
    {
        for gc in &playbook.global_commands {
            if fallback.len() >= limit {
                break;
            }
            if !prefix.is_empty() && !gc.cmd.starts_with(prefix) {
                continue;
            }
            if seen.insert(gc.cmd.clone()) {
                let reason = match &gc.desc {
                    Some(d) => format!("{d} · playbook"),
                    None => "playbook".to_string(),
                };
                fallback.push(PredictionCandidate {
                    cmd: gc.cmd.clone(),
                    score: 0.25,
                    confidence: 0.25,
                    scope: ScopeKind::Playbook,
                    reason,
                    description: gc.desc.clone(),
                    is_fallback: true,
                });
            }
        }
    }

    Ok(fallback)
}

#[allow(clippy::too_many_arguments)]
fn accumulate(
    map: &mut HashMap<String, ScoreAccumulator>,
    cmd: &str,
    contrib: f64,
    scope: ScopeKind,
    trigger: &str,
    failed: bool,
    workflow: Option<&str>,
) {
    let entry = map
        .entry(cmd.to_string())
        .or_insert_with(|| ScoreAccumulator {
            total_score: 0.0,
            best_contrib: -1.0,
            best_scope: scope,
            best_trigger: trigger.to_string(),
            best_failed: failed,
            best_workflow: workflow.map(str::to_string),
        });
    entry.total_score += contrib;
    if contrib > entry.best_contrib {
        entry.best_contrib = contrib;
        entry.best_scope = scope;
        entry.best_trigger = trigger.to_string();
        entry.best_failed = failed;
        entry.best_workflow = workflow.map(str::to_string);
    }
}

fn short_trigger(cmd_norm: &str, cmd_raw: &str) -> String {
    let base = if !cmd_norm.is_empty() {
        cmd_norm.trim_end_matches(" <arg>")
    } else {
        cmd_raw
    };
    let mut parts = base.split_whitespace();
    match (parts.next(), parts.next()) {
        (Some(a), Some(b)) => format!("{a} {b}"),
        (Some(a), None) => a.to_string(),
        _ => String::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::Config;
    use crate::project::{ProjectCommand, WorkflowEdge};
    use std::path::PathBuf;
    use tempfile::TempDir;

    #[test]
    fn pattern_transition_exit_status_and_scope_precedence_work() {
        let tmp = TempDir::new().unwrap();
        let cfg = Config::default_for_tests(tmp.path().join("h.db"));
        let mut store = HistoryStore::open(&cfg.history.db_path).unwrap();

        // Train: after `git add src/a.rs` (ok) -> `git commit -m "wip"` in local dir.
        let r1 = store
            .record_command("s1", 10_000, "/repo/sub", Some("/repo"), "git add src/a.rs", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap()
            .unwrap();
        store
            .record_command("s1", 11_000, "/repo/sub", Some("/repo"), "git commit -m \"wip\"", 0, 10, &[r1], &cfg.history, &cfg.predict)
            .unwrap();

        // Train: after `cargo test` (FAIL) -> `git diff`, after `cargo test` (OK) -> `git push`.
        let rf = store
            .record_command("s1", 20_000, "/repo/sub", Some("/repo"), "cargo test", 101, 500, &[], &cfg.history, &cfg.predict)
            .unwrap()
            .unwrap();
        store
            .record_command("s1", 21_000, "/repo/sub", Some("/repo"), "git diff", 0, 10, &[rf], &cfg.history, &cfg.predict)
            .unwrap();

        let rok = store
            .record_command("s1", 30_000, "/repo/sub", Some("/repo"), "cargo test", 0, 500, &[], &cfg.history, &cfg.predict)
            .unwrap()
            .unwrap();
        store
            .record_command("s1", 31_000, "/repo/sub", Some("/repo"), "git push", 0, 10, &[rok], &cfg.history, &cfg.predict)
            .unwrap();

        let pb = ActivePlaybook::default();

        // Now user runs `git add src/brand_new.rs` (different arg!) -> normalized pattern predicts `git commit -m "wip"`.
        let recent_add = vec![RecentCommand {
            cmd_raw: "git add src/brand_new.rs".into(),
            cmd_norm: "git add <arg>".into(),
            exit_code: 0,
        }];
        let preds = predict_next_commands(
            &store,
            "/repo/sub",
            Some("/repo"),
            &recent_add,
            "git ",
            ScopeFilter::Auto,
            &pb,
            32_000,
            true,
            &cfg.predict,
            &cfg.project_commands,
            6,
        )
        .unwrap();
        assert_eq!(preds[0].cmd, "git commit -m \"wip\"");
        assert!(!preds[0].is_fallback);

        // Exit-status conditioning: failed cargo test predicts `git diff`, succeeded predicts `git push`.
        let preds_fail = predict_next_commands(
            &store,
            "/repo/sub",
            Some("/repo"),
            &[RecentCommand {
                cmd_raw: "cargo test".into(),
                cmd_norm: "cargo test".into(),
                exit_code: 101,
            }],
            "",
            ScopeFilter::Auto,
            &pb,
            32_000,
            true,
            &cfg.predict,
            &cfg.project_commands,
            6,
        )
        .unwrap();
        assert_eq!(preds_fail[0].cmd, "git diff");
        assert!(preds_fail[0].reason.contains("failed"));

        let preds_ok = predict_next_commands(
            &store,
            "/repo/sub",
            Some("/repo"),
            &[RecentCommand {
                cmd_raw: "cargo test".into(),
                cmd_norm: "cargo test".into(),
                exit_code: 0,
            }],
            "",
            ScopeFilter::Auto,
            &pb,
            32_000,
            true,
            &cfg.predict,
            &cfg.project_commands,
            6,
        )
        .unwrap();
        assert_eq!(preds_ok[0].cmd, "git push");
    }

    #[test]
    fn project_workflow_prior_wins_on_day_1_and_personal_habits_outrank_by_day_30() {
        let tmp = TempDir::new().unwrap();
        let cfg = Config::default_for_tests(tmp.path().join("h.db"));
        let mut store = HistoryStore::open(&cfg.history.db_path).unwrap();

        let pb = ActivePlaybook {
            commands: vec![ProjectCommand {
                cmd: "cargo clippy".into(),
                desc: Some("Lint".into()),
                scope_dir: PathBuf::from("/repo"),
                is_subdir_scoped: false,
                tags: vec![],
            }],
            workflow_edges: vec![WorkflowEdge {
                prev_exact: "cargo fmt --check".into(),
                prev_norm: "cargo fmt --check".into(),
                next_cmd: "cargo clippy".into(),
                on_fail: false,
                workflow_name: "pre-commit".into(),
                is_subdir_scoped: false,
                weight: 1.0,
            }],
            global_commands: vec![],
            global_workflow_edges: vec![],
            loaded_files: vec![],
            warnings: vec![],
        };

        let recent = vec![RecentCommand {
            cmd_raw: "cargo fmt --check".into(),
            cmd_norm: "cargo fmt --check".into(),
            exit_code: 0,
        }];

        // Day 1 (zero personal history): project workflow wins #1.
        let day1 = predict_next_commands(
            &store,
            "/repo",
            Some("/repo"),
            &recent,
            "",
            ScopeFilter::Auto,
            &pb,
            10_000,
            true,
            &cfg.predict,
            &cfg.project_commands,
            6,
        )
        .unwrap();
        assert_eq!(day1[0].cmd, "cargo clippy");
        assert_eq!(day1[0].scope, ScopeKind::Project);

        // Developer repeatedly prefers `cargo test` after `cargo fmt --check` (4 times).
        for i in 0..4 {
            let t = 20_000 + i * 2_000;
            let r = store
                .record_command("s1", t, "/repo", Some("/repo"), "cargo fmt --check", 0, 10, &[], &cfg.history, &cfg.predict)
                .unwrap()
                .unwrap();
            store
                .record_command("s1", t + 500, "/repo", Some("/repo"), "cargo test", 0, 10, &[r], &cfg.history, &cfg.predict)
                .unwrap();
        }

        // Personal habit now smoothly outranks bundled prior.
        let day30 = predict_next_commands(
            &store,
            "/repo",
            Some("/repo"),
            &recent,
            "",
            ScopeFilter::Auto,
            &pb,
            30_000,
            true,
            &cfg.predict,
            &cfg.project_commands,
            6,
        )
        .unwrap();
        assert_eq!(day30[0].cmd, "cargo test");
        assert_eq!(day30[0].scope, ScopeKind::Local);
    }
}
