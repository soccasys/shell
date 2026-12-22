//! Dynamic `Viewport::Inline` terminal host loop, modal alternate-screen switching,
//! clean pre-execution scrollback commit, and RAII + panic terminal hygiene (`Core Invariant #7`).

use std::io::{self, Write};
use std::path::Path;
use std::sync::Once;
use std::time::Duration;

use crossterm::cursor::{MoveToColumn, MoveUp, Show};
use crossterm::event::{
    self, DisableBracketedPaste, EnableBracketedPaste, Event,
};
use crossterm::execute;
use crossterm::terminal::{
    Clear, ClearType, EnterAlternateScreen, LeaveAlternateScreen, disable_raw_mode,
    enable_raw_mode, size as term_size,
};
use ratatui::backend::CrosstermBackend;
use ratatui::{Terminal, TerminalOptions, Viewport};

use crate::complete::{PathCommandIndex, complete_at_cursor};
use crate::config::Config;
use crate::exec::{ShellState, pending_termination_signal};
use crate::history::{
    HistoryStore, RecentCommand, ScopeFilter, canonical_dir_string, find_git_root, now_epoch_ms,
};
use crate::lang::ShellEnvView;
use crate::predict::predict_next_commands;
use crate::project::ActivePlaybook;
use crate::tui::app::{PromptAction, PromptApp, PromptContext};
use crate::tui::layout::{format_duration_ms, shorten_home};
use crate::tui::prompt_worker::{GitPromptInfo, read_git_branch_fast, spawn_git_dirty_check};
use crate::tui::render::{draw_inline, draw_modal};

/// Outcome of one interactive prompt turn.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PromptTurnOutcome {
    Execute(String),
    Exit,
    /// Interrupted cleanly by `SIGHUP` or `SIGTERM` (raw mode & viewport already restored).
    Signal(i32),
}

static PANIC_HOOK_ONCE: Once = Once::new();

/// Install a one-time panic hook restoring raw mode, bracketed paste, alternate screen, and cursor.
pub fn install_terminal_panic_hook() {
    PANIC_HOOK_ONCE.call_once(|| {
        let prev = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            restore_terminal_best_effort();
            prev(info);
        }));
    });
}

fn restore_terminal_best_effort() {
    let mut stdout = io::stdout();
    let _ = disable_raw_mode();
    let _ = execute!(stdout, DisableBracketedPaste, LeaveAlternateScreen, Show);
    let _ = stdout.flush();
}

/// RAII guard guaranteeing terminal raw mode & bracketed paste are always restored on drop.
struct RawPromptGuard {
    in_alt_screen: bool,
}

impl RawPromptGuard {
    fn enter() -> io::Result<Self> {
        enable_raw_mode()?;
        execute!(io::stdout(), EnableBracketedPaste)?;
        Ok(Self {
            in_alt_screen: false,
        })
    }

    fn enter_alt(&mut self) -> io::Result<()> {
        if !self.in_alt_screen {
            execute!(io::stdout(), EnterAlternateScreen)?;
            self.in_alt_screen = true;
        }
        Ok(())
    }

    fn leave_alt(&mut self) -> io::Result<()> {
        if self.in_alt_screen {
            execute!(io::stdout(), LeaveAlternateScreen)?;
            self.in_alt_screen = false;
        }
        Ok(())
    }
}

impl Drop for RawPromptGuard {
    fn drop(&mut self) {
        let mut stdout = io::stdout();
        if self.in_alt_screen {
            let _ = execute!(stdout, LeaveAlternateScreen);
        }
        let _ = execute!(stdout, DisableBracketedPaste, Show);
        let _ = disable_raw_mode();
        let _ = stdout.flush();
    }
}

/// Run one interactive prompt turn using `ratatui::Viewport::Inline`, cleanly committing the
/// executed prompt line to native scrollback before returning `PromptTurnOutcome::Execute`.
#[allow(clippy::too_many_arguments)]
pub fn run_prompt_turn(
    state: &ShellState,
    cfg: &Config,
    history: &HistoryStore,
    playbook: &ActivePlaybook,
    recent_session: &[RecentCommand],
    path_index: &mut PathCommandIndex,
    last_duration_ms: Option<u64>,
) -> io::Result<PromptTurnOutcome> {
    install_terminal_panic_hook();

    let path_var = state.get_var("PATH").unwrap_or_default();
    path_index.refresh(&path_var);

    let cwd_canon = canonical_dir_string(&state.cwd);
    let repo_root_path = find_git_root(&state.cwd);
    let repo_root_str = repo_root_path
        .as_ref()
        .map(|p| p.to_string_lossy().into_owned());

    // Instant branch name read + bounded non-blocking dirty check (`NFR-2`).
    let mut git_rx = None;
    let initial_git = if cfg.prompt.git_status
        && let Some(root) = &repo_root_path
        && let Some(branch) = read_git_branch_fast(root)
    {
        git_rx = Some(spawn_git_dirty_check(
            root.clone(),
            branch.clone(),
            cfg.prompt.git_timeout_ms,
        ));
        Some(GitPromptInfo {
            branch,
            dirty: false,
        })
    } else {
        None
    };

    let home = state.home_dir();
    let cwd_display = shorten_home(&state.cwd, home.as_deref());
    let shown_duration = last_duration_ms.filter(|&ms| ms >= cfg.prompt.duration_threshold_ms);

    let ctx = PromptContext {
        cwd_display,
        git: initial_git,
        last_status: state.last_status,
        last_duration_ms: shown_duration,
        active_jobs: state.jobs.active_count(),
        has_repo: repo_root_str.is_some(),
        has_project_playbook: !playbook.is_empty(),
        now_ms: now_epoch_ms(),
        prompt_symbol: cfg.prompt.symbol.clone(),
    };

    let mut app = PromptApp::new(cfg.ui.clone(), ctx);
    let mut guard = RawPromptGuard::enter()?;

    let (_, mut term_h) = term_size().unwrap_or((80, 24));
    let mut inline_height = app.desired_inline_height(term_h);
    let mut inline_term = build_inline_terminal(inline_height)?;
    let mut modal_term: Option<Terminal<CrosstermBackend<io::Stdout>>> = None;

    let alias_names: Vec<String> = state.aliases.keys().cloned().collect();
    let var_names: Vec<String> = state.vars.keys().cloned().collect();

    loop {
        // Check for graceful termination signal (SIGHUP / SIGTERM) before drawing or waiting.
        if let Some(sig) = pending_termination_signal() {
            if modal_term.take().is_some() {
                let _ = guard.leave_alt();
            }
            let _ = clear_inline_region(&mut inline_term, inline_height);
            drop(guard);
            return Ok(PromptTurnOutcome::Signal(sig as i32));
        }

        // Draw either full-screen modal (alt screen) or dynamic inline viewport.
        let draw_res: io::Result<()> = (|| {
            if app.is_modal_open() {
                if modal_term.is_none() {
                    clear_inline_region(&mut inline_term, inline_height)?;
                    guard.enter_alt()?;
                    modal_term = Some(Terminal::new(CrosstermBackend::new(io::stdout()))?);
                }
                if let Some(mt) = &mut modal_term {
                    mt.draw(|f| draw_modal(f, &app))?;
                }
            } else {
                if modal_term.take().is_some() {
                    guard.leave_alt()?;
                    inline_height = app.desired_inline_height(term_h);
                    inline_term = build_inline_terminal(inline_height)?;
                }
                let wanted_h = app.desired_inline_height(term_h);
                if wanted_h != inline_height {
                    clear_inline_region(&mut inline_term, inline_height)?;
                    inline_height = wanted_h;
                    inline_term = build_inline_terminal(inline_height)?;
                }
                inline_term.draw(|f| {
                    draw_inline(f, &app, |cmd| {
                        state.aliases.contains_key(cmd)
                            || path_index.contains(cmd)
                            || (cmd.contains('/') && state.resolve_executable(cmd).is_some())
                    })
                })?;
            }
            Ok(())
        })();

        if let Err(e) = draw_res {
            if let Some(sig) = pending_termination_signal() {
                drop(guard);
                return Ok(PromptTurnOutcome::Signal(sig as i32));
            }
            return Err(e);
        }

        // Poll with short timeout so SIGHUP/SIGTERM and async Git dirty updates are handled
        // promptly while waking immediately (0 ms latency) on any keystroke.
        let poll_ms = if git_rx.is_some() { 15 } else { 80 };
        match event::poll(Duration::from_millis(poll_ms)) {
            Ok(false) => {
                if let Some(rx) = &git_rx
                    && let Ok(updated) = rx.try_recv()
                {
                    app.ctx.git = Some(updated);
                    git_rx = None;
                }
                continue;
            }
            Err(_) if pending_termination_signal().is_some() => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
            Ok(true) => {}
        }

        let ev = match event::read() {
            Ok(ev) => ev,
            Err(_) if pending_termination_signal().is_some() => continue,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        let action = match ev {
            Event::Key(key) => app.handle_key(key),
            Event::Paste(text) => app.handle_paste(&text),
            Event::Resize(_, h) => {
                term_h = h;
                PromptAction::None
            }
            _ => PromptAction::None,
        };

        match action {
            PromptAction::None => {}
            PromptAction::QueryUp { prefix, scope } => {
                app.ctx.now_ms = now_epoch_ms();
                let items = history
                    .query_up_history(&cwd_canon, repo_root_str.as_deref(), &prefix, scope, playbook, 200)
                    .unwrap_or_default();
                app.apply_history_results(items);
            }
            PromptAction::QueryDown { prefix, scope } => {
                let now = now_epoch_ms();
                app.ctx.now_ms = now;
                let items = predict_next_commands(
                    history,
                    &cwd_canon,
                    repo_root_str.as_deref(),
                    recent_session,
                    &prefix,
                    scope,
                    playbook,
                    now,
                    cfg.history.suppress_exit_127_predictions,
                    &cfg.predict,
                    &cfg.project_commands,
                    50,
                )
                .unwrap_or_default();
                app.apply_prediction_results(items);
            }
            PromptAction::QueryGhost { prefix } => {
                let ghost = compute_ghost(
                    history,
                    &cwd_canon,
                    repo_root_str.as_deref(),
                    recent_session,
                    &prefix,
                    playbook,
                    cfg,
                );
                app.set_ghost(ghost);
            }
            PromptAction::QueryComplete { input, cursor } => {
                let res = complete_at_cursor(
                    &input,
                    cursor,
                    &state.cwd,
                    home.as_deref(),
                    &var_names,
                    &alias_names,
                    path_index,
                );
                app.apply_completion_results(res);
            }
            PromptAction::QueryFuzzy { query, scope } => {
                app.ctx.now_ms = now_epoch_ms();
                let items = history
                    .query_fuzzy(
                        &cwd_canon,
                        repo_root_str.as_deref(),
                        &query,
                        scope,
                        playbook,
                        100,
                    )
                    .unwrap_or_default();
                app.apply_fuzzy_results(items);
            }
            PromptAction::Submit(cmd) => {
                if modal_term.take().is_some() {
                    guard.leave_alt()?;
                }
                clear_inline_region(&mut inline_term, inline_height)?;
                drop(guard);
                print_committed_prompt(&app.ctx, &cmd)?;
                return Ok(PromptTurnOutcome::Execute(cmd));
            }
            PromptAction::ExitShell => {
                if modal_term.take().is_some() {
                    guard.leave_alt()?;
                }
                clear_inline_region(&mut inline_term, inline_height)?;
                drop(guard);
                println!();
                return Ok(PromptTurnOutcome::Exit);
            }
        }
    }
}

fn build_inline_terminal(height: u16) -> io::Result<Terminal<CrosstermBackend<io::Stdout>>> {
    Terminal::with_options(
        CrosstermBackend::new(io::stdout()),
        TerminalOptions {
            viewport: Viewport::Inline(height),
        },
    )
}

/// Clear all rows owned by the inline viewport and move cursor cleanly to row 0, col 0 of that region.
fn clear_inline_region(
    term: &mut Terminal<CrosstermBackend<io::Stdout>>,
    height: u16,
) -> io::Result<()> {
    let origin = term.get_frame().area();
    term.clear()?;
    let mut stdout = io::stdout();
    // Ensure cursor lands at the top of the inline region and erases any trailing drawer rows.
    let _ = execute!(
        stdout,
        crossterm::cursor::MoveTo(0, origin.y),
        Clear(ClearType::FromCursorDown),
        MoveToColumn(0),
    );
    let _ = height;
    let _ = MoveUp(0);
    stdout.flush()
}

/// Commit a clean, static prompt + executed command line into native terminal scrollback
/// using standard terminal background (`Color::Reset` — Core Invariant #7).
fn print_committed_prompt(ctx: &PromptContext, cmd: &str) -> io::Result<()> {
    let mut stdout = io::stdout();
    // True-color ANSI foregrounds with reset background so scrollback matches host terminal cleanly.
    write!(stdout, "\x1b[1;38;2;110;168;254m{}\x1b[0m", ctx.cwd_display)?;
    if let Some(git) = &ctx.git {
        if git.dirty {
            write!(stdout, " \x1b[38;2;240;180;90m{}*\x1b[0m", git.branch)?;
        } else {
            write!(stdout, " \x1b[38;2;110;215;130m{}\x1b[0m", git.branch)?;
        }
    }
    if let Some(ms) = ctx.last_duration_ms {
        write!(
            stdout,
            " \x1b[38;2;142;144;156m· {}\x1b[0m",
            format_duration_ms(ms)
        )?;
    }
    if ctx.last_status != 0 {
        write!(
            stdout,
            " \x1b[1;38;2;240;108;118m· exit {}\x1b[0m",
            ctx.last_status
        )?;
    }
    writeln!(
        stdout,
        "\n\x1b[1;38;2;110;215;130m{}\x1b[0m {cmd}",
        ctx.symbol()
    )?;
    stdout.flush()
}

#[allow(clippy::too_many_arguments)]
fn compute_ghost(
    history: &HistoryStore,
    cwd: &str,
    repo_root: Option<&str>,
    recent_session: &[RecentCommand],
    prefix: &str,
    playbook: &ActivePlaybook,
    cfg: &Config,
) -> Option<String> {
    if prefix.is_empty() {
        return None;
    }
    // Prefer a strong next-command prediction matching `prefix` if above threshold, else top local/project history prefix match.
    if let Ok(preds) = predict_next_commands(
        history,
        cwd,
        repo_root,
        recent_session,
        prefix,
        ScopeFilter::Auto,
        playbook,
        now_epoch_ms(),
        cfg.history.suppress_exit_127_predictions,
        &cfg.predict,
        &cfg.project_commands,
        3,
    ) && let Some(top) = preds.first()
        && !top.is_fallback
        && top.confidence >= cfg.predict.min_ghost_confidence
        && top.cmd.len() > prefix.len()
    {
        return Some(top.cmd.clone());
    }
    if let Ok(up) = history.query_up_history(cwd, repo_root, prefix, ScopeFilter::Auto, playbook, 3)
        && let Some(first) = up.first()
        && first.cmd.len() > prefix.len()
    {
        return Some(first.cmd.clone());
    }
    let _ = Path::new(cwd);
    None
}
