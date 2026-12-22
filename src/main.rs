use std::io::{self, IsTerminal, Read};
use std::process::ExitCode;
use std::time::Instant;

use anyhow::Result;
use clap::Parser;

use shell::complete::PathCommandIndex;
use shell::config::{CliArgs, Config};
use shell::exec::{
    JobStatus, ShellState, install_termination_handlers, pending_termination_signal,
};
use shell::history::{
    HistoryStore, RecentCommand, canonical_dir_string, find_git_root, now_epoch_ms,
};
use shell::project::PlaybookLoader;
use shell::tui::{PromptTurnOutcome, install_terminal_panic_hook, run_prompt_turn};

fn main() -> Result<ExitCode> {
    let cli = CliArgs::parse();
    let cfg = Config::load(&cli)?;
    for w in &cfg.warnings {
        eprintln!("shell: warning: {w}");
    }

    // Non-interactive `-c <command>` execution (`FR-5`, `FR-24`).
    if let Some(cmd) = &cli.command {
        let mut history = open_history_store(&cfg);
        let arg0 = cli
            .args
            .first()
            .cloned()
            .unwrap_or_else(|| "shell".to_string());
        let positional = if cli.args.len() > 1 {
            cli.args[1..].to_vec()
        } else {
            Vec::new()
        };
        let mut state = ShellState::from_env(&cfg, arg0, positional, false);
        let code = state.eval_source(cmd, Some(&mut history));
        return Ok(ExitCode::from((code & 0xFF) as u8));
    }

    // Script file execution (`shell script.sh arg1 ...`).
    if let Some(script_path) = cli.args.first() {
        let mut history = open_history_store(&cfg);
        let content = std::fs::read_to_string(script_path)?;
        let positional = cli.args[1..].to_vec();
        let mut state = ShellState::from_env(&cfg, script_path.clone(), positional, false);
        let code = state.eval_source(&content, Some(&mut history));
        return Ok(ExitCode::from((code & 0xFF) as u8));
    }

    // Non-interactive piped stdin execution.
    if !io::stdin().is_terminal() {
        let mut history = open_history_store(&cfg);
        let mut buf = String::new();
        io::stdin().read_to_string(&mut buf)?;
        let mut state = ShellState::from_env(&cfg, "shell".into(), Vec::new(), false);
        let code = state.eval_source(&buf, Some(&mut history));
        return Ok(ExitCode::from((code & 0xFF) as u8));
    }

    // Interactive REPL with inline `ratatui` prompt (`FR-6`–`FR-24`).
    install_terminal_panic_hook();
    install_termination_handlers();
    let mut history = open_history_store(&cfg);
    if !cfg.ephemeral {
        let _ = history.maybe_lazy_prune(now_epoch_ms(), &cfg.history, &cfg.predict);
    }
    let mut state = ShellState::from_env(&cfg, "shell".into(), Vec::new(), true);

    if !cfg.no_rc
        && cfg.startup.rc_path.exists()
        && let Ok(rc) = std::fs::read_to_string(&cfg.startup.rc_path)
    {
        state.eval_source(&rc, Some(&mut history));
        state.exit_requested = None;
    }

    let session_id = format!("s-{}-{}", std::process::id(), now_epoch_ms());
    let mut playbook_loader = PlaybookLoader::new();
    let mut path_index = PathCommandIndex::new();
    let mut recent_session: Vec<RecentCommand> = Vec::new();
    let mut last_duration_ms: Option<u64> = None;

    loop {
        // Reap finished background jobs and surface clean notices before drawing next prompt.
        for notice in state.reap_jobs() {
            if let JobStatus::Done(code) = notice.status {
                if code == 0 {
                    println!("[{}] Done     {}", notice.id, notice.command);
                } else {
                    println!("[{}] Exit {:<3} {}", notice.id, code, notice.command);
                }
            }
        }

        let repo_root_path = find_git_root(&state.cwd);
        let playbook =
            playbook_loader.load_for_dir(&state.cwd, repo_root_path.as_deref(), &cfg.project_commands);

        let outcome = match run_prompt_turn(
            &state,
            &cfg,
            &history,
            &playbook,
            &recent_session,
            &mut path_index,
            last_duration_ms,
        ) {
            Ok(out) => out,
            Err(e) => {
                if let Some(sig) = pending_termination_signal() {
                    PromptTurnOutcome::Signal(sig as i32)
                } else {
                    return Err(e.into());
                }
            }
        };

        match outcome {
            PromptTurnOutcome::Exit => break,
            PromptTurnOutcome::Signal(sig) => {
                if sig == libc::SIGHUP {
                    state.jobs.notify_jobs_on_sighup();
                }
                history.checkpoint_passive();
                return Ok(ExitCode::from(((128 + sig) & 0xFF) as u8));
            }
            PromptTurnOutcome::Execute(raw_cmd) => {
                if raw_cmd.trim().is_empty() {
                    last_duration_ms = None;
                    continue;
                }

                // Capture canonical directory BEFORE executing (so `cd foo` records in origin dir).
                let exec_cwd = canonical_dir_string(&state.cwd);
                let exec_repo = repo_root_path
                    .as_ref()
                    .map(|p| p.to_string_lossy().into_owned());

                let started = Instant::now();
                let status = state.eval_source(&raw_cmd, Some(&mut history));
                let elapsed_ms = started.elapsed().as_millis() as u64;
                last_duration_ms = Some(elapsed_ms);

                if !cfg.ephemeral
                    && let Ok(Some(rec)) = history.record_command(
                        &session_id,
                        now_epoch_ms(),
                        &exec_cwd,
                        exec_repo.as_deref(),
                        &raw_cmd,
                        status,
                        elapsed_ms as i64,
                        &recent_session,
                        &cfg.history,
                        &cfg.predict,
                    )
                {
                    recent_session.push(rec);
                    if recent_session.len() > 8 {
                        recent_session.remove(0);
                    }
                    let _ = history.maybe_lazy_prune(now_epoch_ms(), &cfg.history, &cfg.predict);
                }

                if let Some(sig) = pending_termination_signal() {
                    if sig == nix::sys::signal::Signal::SIGHUP {
                        state.jobs.notify_jobs_on_sighup();
                    }
                    history.checkpoint_passive();
                    return Ok(ExitCode::from(((128 + sig as i32) & 0xFF) as u8));
                }

                if let Some(code) = state.exit_requested {
                    history.checkpoint_passive();
                    return Ok(ExitCode::from((code & 0xFF) as u8));
                }
            }
        }
    }

    history.checkpoint_passive();
    Ok(ExitCode::from((state.last_status & 0xFF) as u8))
}

fn open_history_store(cfg: &Config) -> HistoryStore {
    if cfg.ephemeral {
        return HistoryStore::open_in_memory().expect("in-memory sqlite");
    }
    match HistoryStore::open(&cfg.history.db_path) {
        Ok(s) => s,
        Err(e) => {
            eprintln!(
                "shell: warning: history database unavailable ({}): {e}; using ephemeral in-memory history",
                cfg.history.db_path.display()
            );
            HistoryStore::open_in_memory().expect("in-memory sqlite")
        }
    }
}
