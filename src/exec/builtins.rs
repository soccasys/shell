//! Built-in POSIX and `shell`-specific commands (`FR-4`, `FR-13`, `FR-15`).

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use nix::sys::signal::{Signal, killpg};

use crate::config::expand_tilde_str;
use crate::exec::jobs::JobStatus;
use crate::exec::runner::{ControlFlow, ShellState};
use crate::history::{
    HistoryStore, ScopeFilter, canonical_dir_string, find_git_root, import_bash_history,
    import_seed_file, import_seed_str, import_zsh_history,
};
use crate::lang::ShellEnvView;
use crate::project::{
    ActivePlaybook, SeedExportOptions, render_portable_seed, render_project_playbook,
};

/// Names of all recognized built-in commands (reused by `type`, syntax highlighter, and Tab completion).
pub const BUILTIN_NAMES: &[&str] = &[
    "cd", "pwd", "export", "unset", "set", "alias", "unalias", "source", ".", "echo", "printf",
    "type", "true", "false", "test", "[", "exit", "jobs", "fg", "bg", "history", "break",
    "continue",
];

pub fn is_builtin(name: &str) -> bool {
    BUILTIN_NAMES.contains(&name)
}

/// Outcome of executing a built-in command.
pub struct BuiltinOutcome {
    pub status: i32,
    pub flow: ControlFlow,
}

impl BuiltinOutcome {
    fn ok() -> Self {
        Self {
            status: 0,
            flow: ControlFlow::None,
        }
    }
    fn code(status: i32) -> Self {
        Self {
            status,
            flow: ControlFlow::None,
        }
    }
}

/// Dispatch and execute a built-in command in the current [`ShellState`].
pub fn run_builtin(
    name: &str,
    args: &[String],
    state: &mut ShellState,
    history: Option<&mut HistoryStore>,
) -> BuiltinOutcome {
    match name {
        "true" => BuiltinOutcome::ok(),
        "false" => BuiltinOutcome::code(1),
        "cd" => builtin_cd(args, state),
        "pwd" => builtin_pwd(args, state),
        "export" => builtin_export(args, state),
        "unset" => builtin_unset(args, state),
        "set" => builtin_set(args, state),
        "alias" => builtin_alias(args, state),
        "unalias" => builtin_unalias(args, state),
        "echo" => builtin_echo(args),
        "printf" => builtin_printf(args),
        "type" => builtin_type(args, state),
        "test" => builtin_test(args, false),
        "[" => builtin_test(args, true),
        "exit" => {
            let code = args
                .first()
                .and_then(|s| s.parse::<i32>().ok())
                .unwrap_or(state.last_status);
            BuiltinOutcome {
                status: code,
                flow: ControlFlow::Exit(code),
            }
        }
        "break" => BuiltinOutcome {
            status: 0,
            flow: ControlFlow::Break,
        },
        "continue" => BuiltinOutcome {
            status: 0,
            flow: ControlFlow::Continue,
        },
        "source" | "." => builtin_source(args, state, history),
        "jobs" => builtin_jobs(state),
        "fg" => builtin_fg(args, state),
        "bg" => builtin_bg(args, state),
        "history" => builtin_history(args, state, history),
        _ => BuiltinOutcome::code(127),
    }
}

fn builtin_cd(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    let target = match args.first().map(String::as_str) {
        None | Some("~") => match state.home_dir() {
            Some(h) => h,
            None => {
                eprintln!("cd: HOME not set");
                return BuiltinOutcome::code(1);
            }
        },
        Some("-") => match state.get_var("OLDPWD") {
            Some(old) if !old.is_empty() => {
                println!("{old}");
                PathBuf::from(old)
            }
            _ => {
                eprintln!("cd: OLDPWD not set");
                return BuiltinOutcome::code(1);
            }
        },
        Some(raw) => {
            let home = state.home_dir();
            let expanded = expand_tilde_str(raw, home.as_deref());
            if expanded.is_absolute() {
                expanded
            } else {
                state.cwd.join(expanded)
            }
        }
    };

    match std::env::set_current_dir(&target) {
        Ok(()) => {
            let old = state.cwd.display().to_string();
            let new_cwd = std::env::current_dir().unwrap_or(target);
            state.set_exported_var("OLDPWD", old);
            state.set_exported_var("PWD", new_cwd.display().to_string());
            state.cwd = new_cwd;
            BuiltinOutcome::ok()
        }
        Err(e) => {
            eprintln!("cd: {}: {e}", target.display());
            BuiltinOutcome::code(1)
        }
    }
}

fn builtin_pwd(args: &[String], state: &ShellState) -> BuiltinOutcome {
    let physical = args.iter().any(|a| a == "-P");
    let dir = if physical {
        fs::canonicalize(&state.cwd).unwrap_or_else(|_| state.cwd.clone())
    } else {
        state.cwd.clone()
    };
    println!("{}", dir.display());
    BuiltinOutcome::ok()
}

fn builtin_export(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    if args.is_empty() {
        let mut pairs: Vec<(&String, &String)> = state
            .vars
            .iter()
            .filter(|(k, _)| state.exported.contains(*k))
            .collect();
        pairs.sort_by_key(|(k, _)| *k);
        for (k, v) in pairs {
            println!("export {k}={v}");
        }
        return BuiltinOutcome::ok();
    }
    for arg in args {
        if let Some((k, v)) = arg.split_once('=') {
            state.set_exported_var(k, v.to_string());
        } else {
            state.export_existing(arg);
        }
    }
    BuiltinOutcome::ok()
}

fn builtin_unset(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    for arg in args {
        state.unset_var(arg);
    }
    BuiltinOutcome::ok()
}

fn builtin_set(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-e" => state.errexit = true,
            "+e" => state.errexit = false,
            "--" => {
                state.positional_args = args[i + 1..].to_vec();
                break;
            }
            _ => {}
        }
        i += 1;
    }
    BuiltinOutcome::ok()
}

fn builtin_alias(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    if args.is_empty() {
        let mut items: Vec<(&String, &String)> = state.aliases.iter().collect();
        items.sort_by_key(|(k, _)| *k);
        for (k, v) in items {
            println!("alias {k}='{v}'");
        }
        return BuiltinOutcome::ok();
    }
    let mut status = 0;
    for arg in args {
        if let Some((k, v)) = arg.split_once('=') {
            state.aliases.insert(k.to_string(), v.to_string());
        } else if let Some(v) = state.aliases.get(arg) {
            println!("alias {arg}='{v}'");
        } else {
            eprintln!("alias: {arg}: not found");
            status = 1;
        }
    }
    BuiltinOutcome::code(status)
}

fn builtin_unalias(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    if args.iter().any(|a| a == "-a") {
        state.aliases.clear();
        return BuiltinOutcome::ok();
    }
    let mut status = 0;
    for arg in args {
        if state.aliases.remove(arg).is_none() {
            eprintln!("unalias: {arg}: not found");
            status = 1;
        }
    }
    BuiltinOutcome::code(status)
}

fn builtin_echo(args: &[String]) -> BuiltinOutcome {
    let mut no_newline = false;
    let mut interpret_escapes = false;
    let mut idx = 0;

    while idx < args.len() {
        let a = args[idx].as_str();
        if a.starts_with('-') && a.len() > 1 && a[1..].chars().all(|c| matches!(c, 'n' | 'e' | 'E')) {
            for c in a[1..].chars() {
                match c {
                    'n' => no_newline = true,
                    'e' => interpret_escapes = true,
                    'E' => interpret_escapes = false,
                    _ => {}
                }
            }
            idx += 1;
        } else {
            break;
        }
    }

    let mut out = String::new();
    for (i, arg) in args[idx..].iter().enumerate() {
        if i > 0 {
            out.push(' ');
        }
        if interpret_escapes {
            out.push_str(&unescape_c_string(arg));
        } else {
            out.push_str(arg);
        }
    }
    if !no_newline {
        out.push('\n');
    }
    let _ = io::stdout().write_all(out.as_bytes());
    let _ = io::stdout().flush();
    BuiltinOutcome::ok()
}

fn builtin_printf(args: &[String]) -> BuiltinOutcome {
    let Some(fmt) = args.first() else {
        return BuiltinOutcome::ok();
    };
    let rest = &args[1..];
    let mut arg_idx = 0usize;
    let mut out = String::new();
    let chars: Vec<char> = fmt.chars().collect();
    let mut i = 0;

    while i < chars.len() {
        match chars[i] {
            '\\' if i + 1 < chars.len() => {
                i += 1;
                match chars[i] {
                    'n' => out.push('\n'),
                    't' => out.push('\t'),
                    'r' => out.push('\r'),
                    '\\' => out.push('\\'),
                    other => {
                        out.push('\\');
                        out.push(other);
                    }
                }
                i += 1;
            }
            '%' if i + 1 < chars.len() => {
                i += 1;
                match chars[i] {
                    '%' => out.push('%'),
                    's' => {
                        if let Some(a) = rest.get(arg_idx) {
                            out.push_str(a);
                        }
                        arg_idx += 1;
                    }
                    'd' | 'i' => {
                        let v: i64 = rest
                            .get(arg_idx)
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        out.push_str(&v.to_string());
                        arg_idx += 1;
                    }
                    'x' => {
                        let v: i64 = rest
                            .get(arg_idx)
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        out.push_str(&format!("{v:x}"));
                        arg_idx += 1;
                    }
                    'f' => {
                        let v: f64 = rest
                            .get(arg_idx)
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0.0);
                        out.push_str(&format!("{v:.6}"));
                        arg_idx += 1;
                    }
                    other => {
                        out.push('%');
                        out.push(other);
                    }
                }
                i += 1;
            }
            c => {
                out.push(c);
                i += 1;
            }
        }
    }

    let _ = io::stdout().write_all(out.as_bytes());
    let _ = io::stdout().flush();
    BuiltinOutcome::ok()
}

fn unescape_c_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn builtin_type(args: &[String], state: &ShellState) -> BuiltinOutcome {
    let mut status = 0;
    for name in args {
        if let Some(val) = state.aliases.get(name) {
            println!("{name} is aliased to `{val}`");
        } else if is_builtin(name) {
            println!("{name} is a shell builtin");
        } else if let Some(path) = state.resolve_executable(name) {
            println!("{name} is {}", path.display());
        } else {
            eprintln!("type: {name}: not found");
            status = 1;
        }
    }
    BuiltinOutcome::code(status)
}

fn builtin_test(args: &[String], bracket: bool) -> BuiltinOutcome {
    let slice = if bracket {
        if args.last().map(String::as_str) != Some("]") {
            eprintln!("[: missing `]`");
            return BuiltinOutcome::code(2);
        }
        &args[..args.len() - 1]
    } else {
        args
    };
    let ok = eval_test_expr(slice);
    BuiltinOutcome::code(if ok { 0 } else { 1 })
}

fn eval_test_expr(args: &[String]) -> bool {
    if args.is_empty() {
        return false;
    }
    if let Some(pos) = args.iter().position(|a| a == "-o") {
        return eval_test_expr(&args[..pos]) || eval_test_expr(&args[pos + 1..]);
    }
    if let Some(pos) = args.iter().position(|a| a == "-a") {
        return eval_test_expr(&args[..pos]) && eval_test_expr(&args[pos + 1..]);
    }
    if args[0] == "!" {
        return !eval_test_expr(&args[1..]);
    }
    match args.len() {
        1 => !args[0].is_empty(),
        2 => eval_test_unary(&args[0], &args[1]),
        3 => eval_test_binary(&args[0], &args[1], &args[2]),
        _ => false,
    }
}

fn eval_test_unary(op: &str, arg: &str) -> bool {
    let p = Path::new(arg);
    match op {
        "-z" => arg.is_empty(),
        "-n" => !arg.is_empty(),
        "-e" => p.exists(),
        "-f" => p.is_file(),
        "-d" => p.is_dir(),
        "-L" | "-h" => fs::symlink_metadata(p)
            .map(|m| m.file_type().is_symlink())
            .unwrap_or(false),
        "-s" => fs::metadata(p).map(|m| m.len() > 0).unwrap_or(false),
        "-r" => fs::File::open(p).is_ok() || p.is_dir(),
        "-w" => fs::metadata(p)
            .map(|m| !m.permissions().readonly())
            .unwrap_or(false),
        "-x" => {
            use std::os::unix::fs::PermissionsExt;
            fs::metadata(p)
                .map(|m| (m.permissions().mode() & 0o111) != 0)
                .unwrap_or(false)
        }
        _ => false,
    }
}

fn eval_test_binary(lhs: &str, op: &str, rhs: &str) -> bool {
    match op {
        "=" | "==" => lhs == rhs,
        "!=" => lhs != rhs,
        "-eq" => parse_int(lhs) == parse_int(rhs),
        "-ne" => parse_int(lhs) != parse_int(rhs),
        "-lt" => parse_int(lhs) < parse_int(rhs),
        "-le" => parse_int(lhs) <= parse_int(rhs),
        "-gt" => parse_int(lhs) > parse_int(rhs),
        "-ge" => parse_int(lhs) >= parse_int(rhs),
        _ => false,
    }
}

fn parse_int(s: &str) -> i64 {
    s.trim().parse::<i64>().unwrap_or(0)
}

fn builtin_source(
    args: &[String],
    state: &mut ShellState,
    history: Option<&mut HistoryStore>,
) -> BuiltinOutcome {
    let Some(path_arg) = args.first() else {
        eprintln!("source: filename argument required");
        return BuiltinOutcome::code(2);
    };
    let home = state.home_dir();
    let path = expand_tilde_str(path_arg, home.as_deref());
    let content = match fs::read_to_string(&path) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("source: {}: {e}", path.display());
            return BuiltinOutcome::code(1);
        }
    };
    let status = state.eval_source(&content, history);
    BuiltinOutcome::code(status)
}

fn builtin_jobs(state: &mut ShellState) -> BuiltinOutcome {
    for job in state.jobs.list() {
        let label = match job.status {
            JobStatus::Running => "Running",
            JobStatus::Stopped => "Stopped",
            JobStatus::Done(_) => "Done",
        };
        println!("[{}] {label:<8} {}", job.id, job.command);
    }
    BuiltinOutcome::ok()
}

fn builtin_fg(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    let spec = args.first().map(String::as_str);
    let Some(job) = state.jobs.find_mut(spec) else {
        eprintln!("fg: no such job");
        return BuiltinOutcome::code(1);
    };
    let job_id = job.id;
    let pgid = job.pgid;
    let pids = job.pids.clone();
    let cmd = job.command.clone();
    job.status = JobStatus::Running;
    println!("{cmd}");

    let _ = killpg(pgid, Signal::SIGCONT);
    let status = state.wait_for_foreground(pgid, pids, cmd, Some(job_id));
    BuiltinOutcome::code(status)
}

fn builtin_bg(args: &[String], state: &mut ShellState) -> BuiltinOutcome {
    let spec = args.first().map(String::as_str);
    let Some(job) = state.jobs.find_mut(spec) else {
        eprintln!("bg: no such job");
        return BuiltinOutcome::code(1);
    };
    let pgid = job.pgid;
    job.status = JobStatus::Running;
    println!("[{}] {} &", job.id, job.command);
    let _ = killpg(pgid, Signal::SIGCONT);
    BuiltinOutcome::ok()
}

fn builtin_history(
    args: &[String],
    state: &ShellState,
    history: Option<&mut HistoryStore>,
) -> BuiltinOutcome {
    let Some(store) = history else {
        eprintln!("history: store unavailable");
        return BuiltinOutcome::code(1);
    };

    match args.first().map(String::as_str) {
        Some("import") => builtin_history_import(&args[1..], state, store),
        Some("export") => builtin_history_export(&args[1..], state, store),
        Some("playbook") => builtin_history_playbook(&args[1..], state, store),
        Some("stats") => builtin_history_stats(store),
        Some("prune") => builtin_history_prune(&args[1..], state, store),
        Some("search") => {
            let query = args[1..].join(" ");
            let cwd = canonical_dir_string(&state.cwd);
            let repo = find_git_root(&state.cwd).map(|p| p.to_string_lossy().into_owned());
            match store.query_fuzzy(
                &cwd,
                repo.as_deref(),
                &query,
                ScopeFilter::Auto,
                &ActivePlaybook::default(),
                50,
            ) {
                Ok(items) => {
                    for item in items {
                        println!("[{}] {}", item.scope.badge(), item.cmd);
                    }
                    BuiltinOutcome::ok()
                }
                Err(e) => {
                    eprintln!("history search: {e}");
                    BuiltinOutcome::code(1)
                }
            }
        }
        other => {
            let limit = other
                .and_then(|s| s.parse::<usize>().ok())
                .unwrap_or(50);
            match store.recent_commands(limit) {
                Ok(rows) => {
                    for (id, _ts, cmd, code) in rows {
                        if code == 0 {
                            println!("{id:>6}  {cmd}");
                        } else {
                            println!("{id:>6}  [{code}] {cmd}");
                        }
                    }
                    BuiltinOutcome::ok()
                }
                Err(e) => {
                    eprintln!("history: {e}");
                    BuiltinOutcome::code(1)
                }
            }
        }
    }
}

fn builtin_history_import(
    args: &[String],
    state: &ShellState,
    store: &mut HistoryStore,
) -> BuiltinOutcome {
    let home = state.home_dir();
    match args.first().map(String::as_str) {
        Some("--bash") => {
            let path = args
                .get(1)
                .map(|p| expand_tilde_str(p, home.as_deref()))
                .or_else(|| home.as_ref().map(|h| h.join(".bash_history")))
                .unwrap_or_else(|| PathBuf::from(".bash_history"));
            match import_bash_history(store, &path, &state.history_cfg, &state.predict_cfg) {
                Ok(n) => {
                    println!("imported {n} bash history entries from {}", path.display());
                    BuiltinOutcome::ok()
                }
                Err(e) => {
                    eprintln!("history import: {e}");
                    BuiltinOutcome::code(1)
                }
            }
        }
        Some("--zsh") => {
            let path = args
                .get(1)
                .map(|p| expand_tilde_str(p, home.as_deref()))
                .or_else(|| home.as_ref().map(|h| h.join(".zsh_history")))
                .unwrap_or_else(|| PathBuf::from(".zsh_history"));
            match import_zsh_history(store, &path, &state.history_cfg, &state.predict_cfg) {
                Ok(n) => {
                    println!("imported {n} zsh history entries from {}", path.display());
                    BuiltinOutcome::ok()
                }
                Err(e) => {
                    eprintln!("history import: {e}");
                    BuiltinOutcome::code(1)
                }
            }
        }
        Some("--seed") => {
            const MAX_SEED_BYTES: usize = 512 * 1024;
            let src = args.get(1).map(String::as_str).unwrap_or("-");
            let res = if src == "-" {
                use std::io::Read;
                let mut text = String::new();
                if let Err(e) = io::stdin().take(MAX_SEED_BYTES as u64 + 1).read_to_string(&mut text)
                {
                    eprintln!("history import --seed: failed to read stdin: {e}");
                    return BuiltinOutcome::code(1);
                }
                import_seed_str(
                    store,
                    "stdin",
                    &text,
                    MAX_SEED_BYTES,
                    &state.history_cfg,
                    &state.predict_cfg,
                )
            } else {
                let path = expand_tilde_str(src, home.as_deref());
                import_seed_file(
                    store,
                    &path,
                    MAX_SEED_BYTES,
                    &state.history_cfg,
                    &state.predict_cfg,
                )
            };
            match res {
                Ok((cmds, trs)) => {
                    println!("imported {cmds} seed commands and {trs} global transitions");
                    BuiltinOutcome::ok()
                }
                Err(e) => {
                    eprintln!("history import --seed: {e}");
                    BuiltinOutcome::code(1)
                }
            }
        }
        _ => {
            eprintln!("usage: history import --bash [path] | --zsh [path] | --seed [path|-]");
            BuiltinOutcome::code(2)
        }
    }
}

fn builtin_history_export(
    args: &[String],
    state: &ShellState,
    store: &HistoryStore,
) -> BuiltinOutcome {
    let is_project = args.iter().any(|a| a == "--project");
    let is_seed = args.iter().any(|a| a == "--seed");
    if !is_project && !is_seed {
        eprintln!(
            "usage: history export --project [--dir <path>]... [--min-count <N>] [--out <path>]\n       history export --seed [--dir <path>]... [--tools a,b] [--since <days>] [--min-count <N>] [--include-host-paths] [--out <path>]"
        );
        return BuiltinOutcome::code(2);
    }

    let home = state.home_dir();
    let out_path = args
        .windows(2)
        .find(|w| w[0] == "--out")
        .map(|w| expand_tilde_str(&w[1], home.as_deref()));

    let mut dir_filters: Vec<String> = Vec::new();
    let mut opts = SeedExportOptions::default();
    let mut explicit_min_count: Option<i64> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" if i + 1 < args.len() => {
                let expanded = expand_tilde_str(&args[i + 1], home.as_deref());
                let resolved = if expanded.is_absolute() {
                    expanded
                } else {
                    state.cwd.join(expanded)
                };
                dir_filters.push(canonical_dir_string(&resolved));
                i += 2;
            }
            "--tools" if i + 1 < args.len() => {
                opts.tools = args[i + 1]
                    .split(',')
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .collect();
                i += 2;
            }
            "--since" if i + 1 < args.len() => {
                let raw = args[i + 1].trim_end_matches('d');
                if let Ok(days) = raw.parse::<u64>() {
                    opts.since_days = days;
                }
                i += 2;
            }
            "--min-count" if i + 1 < args.len() => {
                if let Ok(n) = args[i + 1].parse::<i64>() {
                    let v = n.max(1);
                    opts.min_count = v;
                    explicit_min_count = Some(v);
                }
                i += 2;
            }
            "--include-host-paths" => {
                opts.include_host_paths = true;
                i += 1;
            }
            _ => {
                i += 1;
            }
        }
    }

    let now = crate::history::now_epoch_ms();
    let toml_text = if is_seed {
        let stats_res = if !dir_filters.is_empty() {
            store.export_subtree_stats(&dir_filters, now, opts.since_days, opts.min_count)
        } else {
            store.export_global_seed_stats(now, opts.since_days, opts.min_count)
        };
        match stats_res {
            Ok((cmds, trs)) => render_portable_seed(&cmds, &trs, &opts),
            Err(e) => {
                eprintln!("history export --seed: {e}");
                return BuiltinOutcome::code(1);
            }
        }
    } else {
        let min_c = explicit_min_count.unwrap_or(2);
        let stats_res = if !dir_filters.is_empty() {
            store.export_subtree_stats(&dir_filters, now, 0, min_c)
        } else {
            let cwd = canonical_dir_string(&state.cwd);
            let repo = find_git_root(&state.cwd).map(|p| p.to_string_lossy().into_owned());
            store.export_project_stats(&cwd, repo.as_deref())
        };
        match stats_res {
            Ok((cmds, trs)) => render_project_playbook(&cmds, &trs),
            Err(e) => {
                eprintln!("history export --project: {e}");
                return BuiltinOutcome::code(1);
            }
        }
    };

    if let Some(p) = out_path {
        if let Some(parent) = p.parent()
            && !parent.as_os_str().is_empty()
            && let Err(e) = fs::create_dir_all(parent)
        {
            eprintln!("history export: {e}");
            return BuiltinOutcome::code(1);
        }
        if let Err(e) = fs::write(&p, &toml_text) {
            eprintln!("history export: {}: {e}", p.display());
            return BuiltinOutcome::code(1);
        }
        println!("wrote playbook to {}", p.display());
    } else {
        print!("{toml_text}");
    }
    BuiltinOutcome::ok()
}

fn builtin_history_playbook(
    args: &[String],
    state: &ShellState,
    store: &HistoryStore,
) -> BuiltinOutcome {
    use std::io::IsTerminal;
    if !io::stdin().is_terminal() || !io::stdout().is_terminal() {
        eprintln!("history playbook: requires an interactive terminal (TTY)");
        return BuiltinOutcome::code(1);
    }

    let home = state.home_dir();
    let mut is_global = false;
    let target_path: PathBuf = if let Some(pos) = args.iter().position(|a| a == "--global") {
        is_global = true;
        let name = match args.get(pos + 1) {
            Some(n) if !n.trim().is_empty() => n.trim(),
            _ => {
                eprintln!("usage: history playbook [path | --global <name>]");
                return BuiltinOutcome::code(2);
            }
        };
        if name.contains('/') || name.contains("..") || name.contains('\0') {
            eprintln!("history playbook: invalid global playbook name `{name}`");
            return BuiltinOutcome::code(2);
        }
        let fname = if name.ends_with(".toml") {
            name.to_string()
        } else {
            format!("{name}.toml")
        };
        state.project_commands_cfg.global_playbooks_dir.join(fname)
    } else if let Some(path_arg) = args.first() {
        let p = expand_tilde_str(path_arg, home.as_deref());
        if p.is_absolute() {
            p
        } else {
            state.cwd.join(p)
        }
    } else if let Some(root) = find_git_root(&state.cwd) {
        root.join(crate::project::PLAYBOOK_REL_PATH)
    } else {
        state.cwd.join(crate::project::PLAYBOOK_REL_PATH)
    };

    // Load history picker candidates (global stats for --global playbooks, else current repo/cwd).
    let (hist_cmds, hist_trs) = if is_global {
        store
            .export_global_seed_stats(crate::history::now_epoch_ms(), 180, 1)
            .unwrap_or_default()
    } else {
        let cwd = canonical_dir_string(&state.cwd);
        let repo = find_git_root(&state.cwd).map(|p| p.to_string_lossy().into_owned());
        let target_dir = repo.unwrap_or(cwd);
        store
            .export_subtree_stats(&[target_dir], crate::history::now_epoch_ms(), 0, 1)
            .unwrap_or_default()
    };

    match crate::tui::run_playbook_editor_tui(&target_path, hist_cmds, hist_trs) {
        Ok(()) => BuiltinOutcome::ok(),
        Err(e) => {
            eprintln!("history playbook: {e}");
            BuiltinOutcome::code(1)
        }
    }
}

fn builtin_history_stats(store: &HistoryStore) -> BuiltinOutcome {
    match store.stats() {
        Ok(s) => {
            let total = s.db_bytes + s.wal_bytes;
            println!("history database: {}", store.db_path().display());
            println!("  commands:        {}", s.commands_count);
            println!("  unique entries:  {}", s.unique_commands_count);
            println!("  transitions:     {}", s.transitions_count);
            println!(
                "  disk usage:      {} (db {}, wal {})",
                format_bytes(total),
                format_bytes(s.db_bytes),
                format_bytes(s.wal_bytes)
            );
            if let Some(ts) = s.last_pruned_at_ms {
                let age_h = (crate::history::now_epoch_ms() - ts).max(0) / 3_600_000;
                println!("  last pruned:     {age_h}h ago");
            } else {
                println!("  last pruned:     never");
            }
            BuiltinOutcome::ok()
        }
        Err(e) => {
            eprintln!("history stats: {e}");
            BuiltinOutcome::code(1)
        }
    }
}

fn builtin_history_prune(
    args: &[String],
    state: &ShellState,
    store: &mut HistoryStore,
) -> BuiltinOutcome {
    let full_vacuum = args.iter().any(|a| a == "--vacuum");
    let now = crate::history::now_epoch_ms();
    match store.prune(now, &state.history_cfg, &state.predict_cfg, full_vacuum) {
        Ok(r) => {
            let reclaimed = r.bytes_before.saturating_sub(r.bytes_after);
            println!(
                "pruned {} commands and {} stale transitions (disk: {} -> {}, reclaimed {})",
                r.commands_deleted,
                r.transitions_deleted,
                format_bytes(r.bytes_before),
                format_bytes(r.bytes_after),
                format_bytes(reclaimed)
            );
            BuiltinOutcome::ok()
        }
        Err(e) => {
            eprintln!("history prune: {e}");
            BuiltinOutcome::code(1)
        }
    }
}

fn format_bytes(bytes: u64) -> String {
    const KIB: f64 = 1024.0;
    const MIB: f64 = 1024.0 * 1024.0;
    let b = bytes as f64;
    if b >= MIB {
        format!("{:.2} MiB", b / MIB)
    } else if b >= KIB {
        format!("{:.1} KiB", b / KIB)
    } else {
        format!("{bytes} B")
    }
}
