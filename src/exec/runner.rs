//! POSIX command & pipeline execution engine (`FR-1`–`FR-5`, `ARCHITECTURE.md` §4).

use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use std::fs::OpenOptions;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd, OwnedFd, RawFd};
use std::path::{Path, PathBuf};

use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::{ForkResult, Pid, close, dup, dup2, execve, fork, pipe, setpgid};

use crate::config::{Config, HistoryConfig, PredictConfig, ProjectCommandsConfig};
use crate::exec::builtins::{is_builtin, run_builtin};
use crate::exec::jobs::{JobNotice, JobStatus, JobTable};
use crate::exec::signals::{
    give_terminal_to, init_interactive_job_control, pending_termination_signal, reset_child_signals,
};
use crate::history::HistoryStore;
use crate::lang::{
    AndOrList, AndOrOp, Command, ListItem, Pipeline, Program, Redir, RedirKind, ShellEnvView,
    SimpleCommand, expand_alias_prefix, expand_scalar, expand_words, parse,
};

/// Control-flow signal propagated inside compound statements (`break`, `continue`, `exit`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlFlow {
    None,
    Break,
    Continue,
    Exit(i32),
}

/// Mutable runtime state of an executing shell instance.
pub struct ShellState {
    pub vars: HashMap<String, String>,
    pub exported: HashSet<String>,
    pub aliases: HashMap<String, String>,
    pub cwd: PathBuf,
    pub last_status: i32,
    pub last_bg_pid: Option<u32>,
    pub arg0: String,
    pub positional_args: Vec<String>,
    pub errexit: bool,
    pub exit_requested: Option<i32>,
    pub jobs: JobTable,
    pub tty_fd: Option<RawFd>,
    pub shell_pgid: Option<Pid>,
    pub history_cfg: HistoryConfig,
    pub predict_cfg: PredictConfig,
    pub project_commands_cfg: ProjectCommandsConfig,
}

impl ShellState {
    /// Initialize shell state from the current process environment and resolved config.
    pub fn from_env(cfg: &Config, arg0: String, positional_args: Vec<String>, interactive: bool) -> Self {
        let mut vars = HashMap::new();
        let mut exported = HashSet::new();
        for (k, v) in std::env::vars() {
            exported.insert(k.clone());
            vars.insert(k, v);
        }
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        vars.insert("PWD".into(), cwd.display().to_string());
        exported.insert("PWD".into());

        let (tty_fd, shell_pgid) = if interactive {
            let fd = libc::STDIN_FILENO;
            if let Some(pgid) = init_interactive_job_control(fd) {
                (Some(fd), Some(pgid))
            } else {
                (None, None)
            }
        } else {
            (None, None)
        };

        Self {
            vars,
            exported,
            aliases: HashMap::new(),
            cwd,
            last_status: 0,
            last_bg_pid: None,
            arg0,
            positional_args,
            errexit: false,
            exit_requested: None,
            jobs: JobTable::new(),
            tty_fd,
            shell_pgid,
            history_cfg: cfg.history.clone(),
            predict_cfg: cfg.predict.clone(),
            project_commands_cfg: cfg.project_commands.clone(),
        }
    }

    pub fn set_shell_var(&mut self, key: impl Into<String>, val: String) {
        self.vars.insert(key.into(), val);
    }

    pub fn set_exported_var(&mut self, key: impl Into<String>, val: String) {
        let k = key.into();
        self.exported.insert(k.clone());
        self.vars.insert(k, val);
    }

    pub fn export_existing(&mut self, key: &str) {
        self.exported.insert(key.to_string());
        self.vars.entry(key.to_string()).or_default();
    }

    pub fn unset_var(&mut self, key: &str) {
        self.vars.remove(key);
        self.exported.remove(key);
    }

    pub fn reap_jobs(&mut self) -> Vec<JobNotice> {
        self.jobs.reap()
    }

    /// Resolve a command name to an executable path via `PATH` (or direct path if it contains `/`).
    pub fn resolve_executable(&self, name: &str) -> Option<PathBuf> {
        if name.is_empty() {
            return None;
        }
        if name.contains('/') {
            let p = Path::new(name);
            let full = if p.is_absolute() {
                p.to_path_buf()
            } else {
                self.cwd.join(p)
            };
            return is_executable_file(&full).then_some(full);
        }
        let path_var = self.vars.get("PATH").map(String::as_str).unwrap_or("");
        for dir in path_var.split(':') {
            let dir = if dir.is_empty() { "." } else { dir };
            let candidate = Path::new(dir).join(name);
            if is_executable_file(&candidate) {
                return Some(candidate);
            }
        }
        None
    }

    /// Parse and execute a shell source string, returning the resulting exit status.
    pub fn eval_source(&mut self, src: &str, history: Option<&mut HistoryStore>) -> i32 {
        let expanded_src = expand_alias_prefix(src, self);
        let prog = match parse(&expanded_src) {
            Ok(p) => p,
            Err(e) => {
                eprintln!("shell: {e}");
                self.last_status = 2;
                return 2;
            }
        };
        let (status, flow) = self.exec_program(&prog, history);
        if let ControlFlow::Exit(code) = flow {
            self.exit_requested = Some(code);
        }
        self.last_status = status;
        status
    }

    /// Execute a parsed [`Program`].
    pub fn exec_program(
        &mut self,
        prog: &Program,
        mut history: Option<&mut HistoryStore>,
    ) -> (i32, ControlFlow) {
        let mut status = self.last_status;
        for item in &prog.items {
            let (s, flow) = self.exec_list_item(item, history.as_deref_mut());
            status = s;
            self.last_status = status;
            match flow {
                ControlFlow::None => {}
                other => return (status, other),
            }
            if self.errexit && status != 0 {
                return (status, ControlFlow::Exit(status));
            }
        }
        (status, ControlFlow::None)
    }

    fn exec_list_item(
        &mut self,
        item: &ListItem,
        history: Option<&mut HistoryStore>,
    ) -> (i32, ControlFlow) {
        if item.background {
            return self.exec_background(item);
        }
        self.exec_and_or(&item.and_or, history)
    }

    fn exec_background(&mut self, item: &ListItem) -> (i32, ControlFlow) {
        // Fork a dedicated background process group to run the entire `and_or` list.
        match unsafe { fork() } {
            Ok(ForkResult::Child) => {
                let pid = nix::unistd::getpid();
                let _ = setpgid(pid, pid);
                reset_child_signals();
                self.tty_fd = None;
                self.shell_pgid = None;
                let (status, _) = self.exec_and_or(&item.and_or, None);
                unsafe { libc::_exit(status) };
            }
            Ok(ForkResult::Parent { child }) => {
                let _ = setpgid(child, child);
                self.last_bg_pid = Some(child.as_raw() as u32);
                let job_id = self
                    .jobs
                    .add(child, vec![child], item.source.clone(), JobStatus::Running);
                if self.tty_fd.is_some() {
                    println!("[{job_id}] {}", child.as_raw());
                }
                (0, ControlFlow::None)
            }
            Err(e) => {
                eprintln!("shell: fork failed: {e}");
                (1, ControlFlow::None)
            }
        }
    }

    fn exec_and_or(
        &mut self,
        list: &AndOrList,
        mut history: Option<&mut HistoryStore>,
    ) -> (i32, ControlFlow) {
        let (mut status, mut flow) = self.exec_pipeline(&list.first, history.as_deref_mut());
        self.last_status = status;
        if flow != ControlFlow::None {
            return (status, flow);
        }

        for (op, pipeline) in &list.rest {
            let should_run = match op {
                AndOrOp::And => status == 0,
                AndOrOp::Or => status != 0,
            };
            if should_run {
                let (s, f) = self.exec_pipeline(pipeline, history.as_deref_mut());
                status = s;
                flow = f;
                self.last_status = status;
                if flow != ControlFlow::None {
                    return (status, flow);
                }
            }
        }
        (status, ControlFlow::None)
    }

    fn exec_pipeline(
        &mut self,
        pipeline: &Pipeline,
        history: Option<&mut HistoryStore>,
    ) -> (i32, ControlFlow) {
        let (mut status, flow) = if pipeline.stages.len() == 1 {
            self.exec_single_command(&pipeline.stages[0].command, history)
        } else {
            (self.exec_multi_stage_pipeline(pipeline), ControlFlow::None)
        };

        if pipeline.negated {
            status = if status == 0 { 1 } else { 0 };
        }
        (status, flow)
    }

    fn exec_single_command(
        &mut self,
        cmd: &Command,
        history: Option<&mut HistoryStore>,
    ) -> (i32, ControlFlow) {
        match cmd {
            Command::Simple(simple) => self.exec_simple(simple, history),
            Command::Subshell { body, redirs } => {
                let expanded_redirs = self.expand_redirs(redirs);
                match unsafe { fork() } {
                    Ok(ForkResult::Child) => {
                        let pid = nix::unistd::getpid();
                        let _ = setpgid(pid, pid);
                        reset_child_signals();
                        if let Err(e) = apply_redirs(&expanded_redirs) {
                            eprintln!("shell: {e}");
                            unsafe { libc::_exit(1) };
                        }
                        self.tty_fd = None;
                        self.shell_pgid = None;
                        let (status, _) = self.exec_program(body, None);
                        unsafe { libc::_exit(status) };
                    }
                    Ok(ForkResult::Parent { child }) => {
                        let _ = setpgid(child, child);
                        let status =
                            self.wait_for_foreground(child, vec![child], "(subshell)".into(), None);
                        (status, ControlFlow::None)
                    }
                    Err(e) => {
                        eprintln!("shell: fork failed: {e}");
                        (1, ControlFlow::None)
                    }
                }
            }
            Command::If {
                branches,
                else_branch,
                redirs,
            } => self.with_compound_redirs(redirs, history, |state, mut hist| {
                for (cond, body) in branches {
                    let (c_status, c_flow) = state.exec_program(cond, hist.as_deref_mut());
                    if c_flow != ControlFlow::None {
                        return (c_status, c_flow);
                    }
                    if c_status == 0 {
                        return state.exec_program(body, hist);
                    }
                }
                if let Some(else_prog) = else_branch {
                    state.exec_program(else_prog, hist)
                } else {
                    (0, ControlFlow::None)
                }
            }),
            Command::For {
                var,
                words,
                body,
                redirs,
            } => {
                let expanded_items = self.expand_word_list(words);
                self.with_compound_redirs(redirs, history, |state, mut hist| {
                    let mut last = 0;
                    for item in &expanded_items {
                        state.set_shell_var(var.clone(), item.clone());
                        let (s, flow) = state.exec_program(body, hist.as_deref_mut());
                        last = s;
                        match flow {
                            ControlFlow::None => {}
                            ControlFlow::Continue => continue,
                            ControlFlow::Break => break,
                            ControlFlow::Exit(c) => return (c, ControlFlow::Exit(c)),
                        }
                    }
                    (last, ControlFlow::None)
                })
            }
            Command::While { cond, body, redirs } => {
                self.with_compound_redirs(redirs, history, |state, mut hist| {
                    let mut last = 0;
                    loop {
                        let (c_status, c_flow) = state.exec_program(cond, hist.as_deref_mut());
                        if c_flow != ControlFlow::None {
                            return (c_status, c_flow);
                        }
                        if c_status != 0 {
                            break;
                        }
                        let (s, flow) = state.exec_program(body, hist.as_deref_mut());
                        last = s;
                        match flow {
                            ControlFlow::None => {}
                            ControlFlow::Continue => continue,
                            ControlFlow::Break => break,
                            ControlFlow::Exit(c) => return (c, ControlFlow::Exit(c)),
                        }
                    }
                    (last, ControlFlow::None)
                })
            }
        }
    }

    fn with_compound_redirs<F>(
        &mut self,
        redirs: &[Redir],
        history: Option<&mut HistoryStore>,
        f: F,
    ) -> (i32, ControlFlow)
    where
        F: FnOnce(&mut ShellState, Option<&mut HistoryStore>) -> (i32, ControlFlow),
    {
        if redirs.is_empty() {
            return f(self, history);
        }
        let expanded = self.expand_redirs(redirs);
        let guard = match SavedStdFds::save() {
            Ok(g) => g,
            Err(e) => {
                eprintln!("shell: redirection failed: {e}");
                return (1, ControlFlow::None);
            }
        };
        if let Err(e) = apply_redirs(&expanded) {
            eprintln!("shell: {e}");
            drop(guard);
            return (1, ControlFlow::None);
        }
        let res = f(self, history);
        let _ = std::io::stdout().flush();
        let _ = std::io::stderr().flush();
        drop(guard);
        res
    }

    fn exec_simple(
        &mut self,
        simple: &SimpleCommand,
        history: Option<&mut HistoryStore>,
    ) -> (i32, ControlFlow) {
        // Expand prefix assignments first.
        let mut expanded_assigns = Vec::with_capacity(simple.assignments.len());
        for (k, v) in &simple.assignments {
            let val = self.expand_one_scalar(v);
            expanded_assigns.push((k.clone(), val));
        }

        let argv = self.expand_word_list(&simple.words);

        // Pure assignment(s) with no command word: mutate current shell variables.
        if argv.is_empty() {
            let expanded_redirs = self.expand_redirs(&simple.redirs);
            if !expanded_redirs.is_empty()
                && let Ok(guard) = SavedStdFds::save()
            {
                if let Err(e) = apply_redirs(&expanded_redirs) {
                    eprintln!("shell: {e}");
                    drop(guard);
                    return (1, ControlFlow::None);
                }
                drop(guard);
            }
            for (k, v) in expanded_assigns {
                self.set_shell_var(k, v);
            }
            return (0, ControlFlow::None);
        }

        let cmd_name = &argv[0];
        let cmd_args = &argv[1..];
        let expanded_redirs = self.expand_redirs(&simple.redirs);

        if is_builtin(cmd_name) {
            // Apply temporary prefix env overrides for the duration of the builtin.
            let mut saved_vars: Vec<(String, Option<String>, bool)> = Vec::new();
            for (k, v) in &expanded_assigns {
                saved_vars.push((
                    k.clone(),
                    self.vars.get(k).cloned(),
                    self.exported.contains(k),
                ));
                self.set_exported_var(k.clone(), v.clone());
            }

            let fd_guard = if !expanded_redirs.is_empty() {
                match SavedStdFds::save() {
                    Ok(g) => {
                        if let Err(e) = apply_redirs(&expanded_redirs) {
                            eprintln!("shell: {e}");
                            restore_saved_vars(self, saved_vars);
                            drop(g);
                            return (1, ControlFlow::None);
                        }
                        Some(g)
                    }
                    Err(e) => {
                        eprintln!("shell: redirection failed: {e}");
                        restore_saved_vars(self, saved_vars);
                        return (1, ControlFlow::None);
                    }
                }
            } else {
                None
            };

            let outcome = run_builtin(cmd_name, cmd_args, self, history);
            let _ = std::io::stdout().flush();
            let _ = std::io::stderr().flush();
            drop(fd_guard);
            restore_saved_vars(self, saved_vars);
            return (outcome.status, outcome.flow);
        }

        // External command execution.
        let Some(exe_path) = self.resolve_executable(cmd_name) else {
            eprintln!("shell: {cmd_name}: command not found");
            return (127, ControlFlow::None);
        };

        let envp = self.build_envp(&expanded_assigns);
        let argv_c = build_cstrings(&argv);
        let exe_c = CString::new(exe_path.to_string_lossy().as_bytes()).unwrap_or_default();

        match unsafe { fork() } {
            Ok(ForkResult::Child) => {
                let pid = nix::unistd::getpid();
                let _ = setpgid(pid, pid);
                if let Some(tty) = self.tty_fd {
                    give_terminal_to(tty, pid);
                }
                reset_child_signals();
                if let Err(e) = apply_redirs(&expanded_redirs) {
                    eprintln!("shell: {e}");
                    unsafe { libc::_exit(1) };
                }
                let _ = execve(&exe_c, &argv_c, &envp);
                let err = std::io::Error::last_os_error();
                eprintln!("shell: {}: {err}", exe_path.display());
                let code = if err.kind() == std::io::ErrorKind::PermissionDenied {
                    126
                } else {
                    127
                };
                unsafe { libc::_exit(code) };
            }
            Ok(ForkResult::Parent { child }) => {
                let _ = setpgid(child, child);
                let label = argv.join(" ");
                let status = self.wait_for_foreground(child, vec![child], label, None);
                (status, ControlFlow::None)
            }
            Err(e) => {
                eprintln!("shell: fork failed: {e}");
                (1, ControlFlow::None)
            }
        }
    }

    fn exec_multi_stage_pipeline(&mut self, pipeline: &Pipeline) -> i32 {
        let n = pipeline.stages.len();
        let mut pipes: Vec<(OwnedFd, OwnedFd)> = Vec::with_capacity(n - 1);
        for _ in 0..(n - 1) {
            match pipe() {
                Ok(p) => pipes.push(p),
                Err(e) => {
                    eprintln!("shell: pipe failed: {e}");
                    return 1;
                }
            }
        }

        let mut pgid: Option<Pid> = None;
        let mut pids: Vec<Pid> = Vec::with_capacity(n);

        for (idx, stage) in pipeline.stages.iter().enumerate() {
            let stdin_fd = if idx > 0 {
                Some(pipes[idx - 1].0.as_raw_fd())
            } else {
                None
            };
            let stdout_fd = if idx + 1 < n {
                Some(pipes[idx].1.as_raw_fd())
            } else {
                None
            };
            let pipe_stderr = stage.pipe_stderr && idx + 1 < n;

            match unsafe { fork() } {
                Ok(ForkResult::Child) => {
                    let my_pid = nix::unistd::getpid();
                    let target_pgid = pgid.unwrap_or(my_pid);
                    let _ = setpgid(my_pid, target_pgid);
                    if let Some(tty) = self.tty_fd {
                        give_terminal_to(tty, target_pgid);
                    }
                    reset_child_signals();

                    if let Some(rfd) = stdin_fd {
                        let _ = dup2(rfd, libc::STDIN_FILENO);
                    }
                    if let Some(wfd) = stdout_fd {
                        let _ = dup2(wfd, libc::STDOUT_FILENO);
                        if pipe_stderr {
                            let _ = dup2(wfd, libc::STDERR_FILENO);
                        }
                    }

                    // Close all pipe fds in child after dup2.
                    drop(pipes);

                    self.tty_fd = None;
                    self.shell_pgid = None;
                    let code = self.exec_in_child(&stage.command);
                    let _ = std::io::stdout().flush();
                    let _ = std::io::stderr().flush();
                    unsafe { libc::_exit(code) };
                }
                Ok(ForkResult::Parent { child }) => {
                    let target_pgid = pgid.unwrap_or(child);
                    if pgid.is_none() {
                        pgid = Some(child);
                    }
                    let _ = setpgid(child, target_pgid);
                    pids.push(child);
                }
                Err(e) => {
                    eprintln!("shell: fork failed: {e}");
                    return 1;
                }
            }
        }

        // Parent closes all pipe ends so readers receive EOF when writers finish.
        drop(pipes);

        if let Some(group) = pgid {
            self.wait_for_foreground(group, pids, "pipeline".into(), None)
        } else {
            1
        }
    }

    fn exec_in_child(&mut self, cmd: &Command) -> i32 {
        match cmd {
            Command::Simple(simple) => {
                let mut assigns = Vec::new();
                for (k, v) in &simple.assignments {
                    assigns.push((k.clone(), self.expand_one_scalar(v)));
                }
                let argv = self.expand_word_list(&simple.words);
                let redirs = self.expand_redirs(&simple.redirs);
                if let Err(e) = apply_redirs(&redirs) {
                    eprintln!("shell: {e}");
                    return 1;
                }
                if argv.is_empty() {
                    return 0;
                }
                if is_builtin(&argv[0]) {
                    for (k, v) in assigns {
                        self.set_exported_var(k, v);
                    }
                    return run_builtin(&argv[0], &argv[1..], self, None).status;
                }
                let Some(exe) = self.resolve_executable(&argv[0]) else {
                    eprintln!("shell: {}: command not found", argv[0]);
                    return 127;
                };
                let envp = self.build_envp(&assigns);
                let argv_c = build_cstrings(&argv);
                let exe_c = CString::new(exe.to_string_lossy().as_bytes()).unwrap_or_default();
                let _ = execve(&exe_c, &argv_c, &envp);
                let err = std::io::Error::last_os_error();
                eprintln!("shell: {}: {err}", exe.display());
                if err.kind() == std::io::ErrorKind::PermissionDenied {
                    126
                } else {
                    127
                }
            }
            other => self.exec_single_command(other, None).0,
        }
    }

    /// Wait for all processes in a foreground process group, handling `SIGTSTP` suspension cleanly
    /// and unconditionally returning controlling TTY ownership to `shell` (`Core Invariant #6`).
    pub fn wait_for_foreground(
        &mut self,
        pgid: Pid,
        mut pids: Vec<Pid>,
        command_label: String,
        existing_job_id: Option<usize>,
    ) -> i32 {
        if let Some(tty) = self.tty_fd {
            give_terminal_to(tty, pgid);
        }

        let last_pid = pids.last().copied();
        let mut last_exit = 0i32;
        let mut stopped = false;

        while !pids.is_empty() {
            match waitpid(Pid::from_raw(-pgid.as_raw()), Some(WaitPidFlag::WUNTRACED)) {
                Ok(WaitStatus::Exited(pid, code)) => {
                    if Some(pid) == last_pid {
                        last_exit = code;
                    }
                    pids.retain(|&p| p != pid);
                }
                Ok(WaitStatus::Signaled(pid, sig, _)) => {
                    if Some(pid) == last_pid {
                        last_exit = 128 + sig as i32;
                    }
                    pids.retain(|&p| p != pid);
                }
                Ok(WaitStatus::Stopped(_, _)) => {
                    stopped = true;
                    last_exit = 148; // 128 + SIGTSTP (20)
                    break;
                }
                Err(nix::errno::Errno::EINTR) => {
                    if let Some(sig) = pending_termination_signal() {
                        let _ = nix::sys::signal::killpg(pgid, sig);
                        if sig == nix::sys::signal::Signal::SIGHUP {
                            let _ = nix::sys::signal::killpg(pgid, nix::sys::signal::Signal::SIGCONT);
                        }
                        last_exit = 128 + sig as i32;
                        break;
                    }
                    continue;
                }
                Err(_) => break,
                Ok(_) => {}
            }
        }

        // Unconditionally reclaim controlling TTY for the parent shell.
        if let (Some(tty), Some(spgid)) = (self.tty_fd, self.shell_pgid) {
            give_terminal_to(tty, spgid);
        }

        if stopped {
            if let Some(id) = existing_job_id {
                if let Some(job) = self.jobs.find_mut(Some(&id.to_string())) {
                    job.status = JobStatus::Stopped;
                    job.pids = pids;
                }
                eprintln!("\n[{id}] Stopped  {command_label}");
            } else {
                let id = self
                    .jobs
                    .add(pgid, pids, command_label.clone(), JobStatus::Stopped);
                eprintln!("\n[{id}] Stopped  {command_label}");
            }
        } else if let Some(id) = existing_job_id {
            self.jobs.remove(id);
        }

        last_exit
    }

    fn expand_word_list(&self, words: &[String]) -> Vec<String> {
        let mut cap = |sub_cmd: &str| self.capture_command_subst(sub_cmd);
        expand_words(words, self, &mut cap)
    }

    fn expand_one_scalar(&self, word: &str) -> String {
        let mut cap = |sub_cmd: &str| self.capture_command_subst(sub_cmd);
        expand_scalar(word, self, &mut cap)
    }

    fn expand_redirs(&self, redirs: &[Redir]) -> Vec<Redir> {
        redirs
            .iter()
            .map(|r| Redir {
                kind: r.kind,
                target: if r.target.is_empty() {
                    String::new()
                } else {
                    self.expand_one_scalar(&r.target)
                },
            })
            .collect()
    }

    /// Execute `$(...)` inside a forked child with stdout captured through a pipe.
    fn capture_command_subst(&self, sub_cmd: &str) -> String {
        let Ok((read_fd, write_fd)) = pipe() else {
            return String::new();
        };
        match unsafe { fork() } {
            Ok(ForkResult::Child) => {
                reset_child_signals();
                let _ = dup2(write_fd.as_raw_fd(), libc::STDOUT_FILENO);
                drop(read_fd);
                drop(write_fd);
                let mut child_state = ShellState {
                    vars: self.vars.clone(),
                    exported: self.exported.clone(),
                    aliases: self.aliases.clone(),
                    cwd: self.cwd.clone(),
                    last_status: self.last_status,
                    last_bg_pid: self.last_bg_pid,
                    arg0: self.arg0.clone(),
                    positional_args: self.positional_args.clone(),
                    errexit: self.errexit,
                    exit_requested: None,
                    jobs: JobTable::new(),
                    tty_fd: None,
                    shell_pgid: None,
                    history_cfg: self.history_cfg.clone(),
                    predict_cfg: self.predict_cfg.clone(),
                    project_commands_cfg: self.project_commands_cfg.clone(),
                };
                let code = child_state.eval_source(sub_cmd, None);
                let _ = std::io::stdout().flush();
                unsafe { libc::_exit(code) };
            }
            Ok(ForkResult::Parent { child }) => {
                drop(write_fd);
                let mut file = unsafe { std::fs::File::from_raw_fd(read_fd.into_raw_fd()) };
                let mut buf = Vec::new();
                let _ = file.read_to_end(&mut buf);
                let _ = waitpid(child, None);
                String::from_utf8_lossy(&buf).into_owned()
            }
            Err(_) => String::new(),
        }
    }

    fn build_envp(&self, overrides: &[(String, String)]) -> Vec<CString> {
        let mut merged: HashMap<&str, &str> = HashMap::new();
        for (k, v) in &self.vars {
            if self.exported.contains(k) {
                merged.insert(k.as_str(), v.as_str());
            }
        }
        for (k, v) in overrides {
            merged.insert(k.as_str(), v.as_str());
        }
        merged
            .into_iter()
            .filter_map(|(k, v)| CString::new(format!("{k}={v}")).ok())
            .collect()
    }
}

impl ShellEnvView for ShellState {
    fn get_var(&self, name: &str) -> Option<String> {
        self.vars.get(name).cloned()
    }
    fn get_alias(&self, name: &str) -> Option<&str> {
        self.aliases.get(name).map(String::as_str)
    }
    fn last_status(&self) -> i32 {
        self.last_status
    }
    fn shell_pid(&self) -> u32 {
        std::process::id()
    }
    fn last_bg_pid(&self) -> Option<u32> {
        self.last_bg_pid
    }
    fn arg0(&self) -> &str {
        &self.arg0
    }
    fn positional_args(&self) -> &[String] {
        &self.positional_args
    }
    fn home_dir(&self) -> Option<PathBuf> {
        self.vars.get("HOME").map(PathBuf::from)
    }
    fn cwd(&self) -> PathBuf {
        self.cwd.clone()
    }
}

fn restore_saved_vars(state: &mut ShellState, saved: Vec<(String, Option<String>, bool)>) {
    for (k, prev_val, was_exported) in saved {
        match prev_val {
            Some(v) => {
                state.vars.insert(k.clone(), v);
            }
            None => {
                state.vars.remove(&k);
            }
        }
        if !was_exported {
            state.exported.remove(&k);
        }
    }
}

fn build_cstrings(args: &[String]) -> Vec<CString> {
    args.iter()
        .map(|s| CString::new(s.as_bytes()).unwrap_or_default())
        .collect()
}

fn is_executable_file(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    match std::fs::metadata(path) {
        Ok(m) => m.is_file() && (m.permissions().mode() & 0o111) != 0,
        Err(_) => false,
    }
}

/// RAII guard preserving stdin/stdout/stderr for in-process builtin/compound redirections.
struct SavedStdFds {
    stdin: RawFd,
    stdout: RawFd,
    stderr: RawFd,
}

impl SavedStdFds {
    fn save() -> Result<Self, nix::Error> {
        Ok(Self {
            stdin: dup(libc::STDIN_FILENO)?,
            stdout: dup(libc::STDOUT_FILENO)?,
            stderr: dup(libc::STDERR_FILENO)?,
        })
    }
}

impl Drop for SavedStdFds {
    fn drop(&mut self) {
        let _ = dup2(self.stdin, libc::STDIN_FILENO);
        let _ = dup2(self.stdout, libc::STDOUT_FILENO);
        let _ = dup2(self.stderr, libc::STDERR_FILENO);
        let _ = close(self.stdin);
        let _ = close(self.stdout);
        let _ = close(self.stderr);
    }
}

fn apply_redirs(redirs: &[Redir]) -> Result<(), String> {
    for r in redirs {
        match r.kind {
            RedirKind::In => {
                let f = OpenOptions::new()
                    .read(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDIN_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::Out => {
                let f = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDOUT_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::Append => {
                let f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDOUT_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::ErrOut => {
                let f = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDERR_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::ErrAppend => {
                let f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDERR_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::ErrToOut => {
                dup2(libc::STDOUT_FILENO, libc::STDERR_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::OutToErr => {
                dup2(libc::STDERR_FILENO, libc::STDOUT_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::BothOut => {
                let f = OpenOptions::new()
                    .write(true)
                    .create(true)
                    .truncate(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDOUT_FILENO).map_err(|e| e.to_string())?;
                dup2(f.as_raw_fd(), libc::STDERR_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::BothAppend => {
                let f = OpenOptions::new()
                    .create(true)
                    .append(true)
                    .open(&r.target)
                    .map_err(|e| format!("{}: {e}", r.target))?;
                dup2(f.as_raw_fd(), libc::STDOUT_FILENO).map_err(|e| e.to_string())?;
                dup2(f.as_raw_fd(), libc::STDERR_FILENO).map_err(|e| e.to_string())?;
            }
            RedirKind::HereString => {
                let (rfd, wfd) = pipe().map_err(|e| e.to_string())?;
                let mut payload = r.target.as_bytes().to_vec();
                payload.push(b'\n');
                let mut wf = unsafe { std::fs::File::from_raw_fd(wfd.into_raw_fd()) };
                let _ = wf.write_all(&payload);
                drop(wf);
                dup2(rfd.as_raw_fd(), libc::STDIN_FILENO).map_err(|e| e.to_string())?;
            }
        }
    }
    Ok(())
}
