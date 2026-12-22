//! POSIX interactive job-control signal setup, controlling-TTY process-group handoff,
//! and async-signal-safe `SIGHUP`/`SIGTERM` graceful shutdown (`FR-5`, `Core Invariants #6 & #7`).

use std::os::fd::{BorrowedFd, RawFd};
use std::sync::atomic::{AtomicI32, Ordering};

use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction, signal};
use nix::unistd::{Pid, getpgrp, getpid, setpgid, tcgetpgrp, tcsetpgrp};

/// Atomic flag storing the raw POSIX signal number (`SIGHUP` or `SIGTERM`) when received.
/// Only touched via lock-free atomic operations inside the async-signal-safe handler.
static TERMINATE_SIGNAL: AtomicI32 = AtomicI32::new(0);

extern "C" fn handle_terminate_signal(sig: libc::c_int) {
    // Preserve the first termination signal received (e.g., SIGHUP before a follow-up SIGTERM).
    let _ = TERMINATE_SIGNAL.compare_exchange(0, sig, Ordering::SeqCst, Ordering::SeqCst);
}

/// Install async-signal-safe handlers for `SIGHUP` and `SIGTERM` (without `SA_RESTART` so
/// blocking syscalls return `EINTR` promptly) and ignore `SIGPIPE` in the parent shell process.
pub fn install_termination_handlers() {
    let action = SigAction::new(
        SigHandler::Handler(handle_terminate_signal),
        SaFlags::empty(),
        SigSet::empty(),
    );
    unsafe {
        let _ = sigaction(Signal::SIGHUP, &action);
        let _ = sigaction(Signal::SIGTERM, &action);
        let _ = signal(Signal::SIGPIPE, SigHandler::SigIgn);
    }
}

/// Return the pending termination signal (`SIGHUP` or `SIGTERM`), if one has arrived.
pub fn pending_termination_signal() -> Option<Signal> {
    let raw = TERMINATE_SIGNAL.load(Ordering::SeqCst);
    if raw == 0 {
        None
    } else {
        Signal::try_from(raw).ok()
    }
}

/// Initialize interactive shell process group and ignore job-control stop/interrupt signals
/// in the parent shell process (`ARCHITECTURE.md` §4).
///
/// Returns the shell's own PGID if controlling terminal job control is active.
pub fn init_interactive_job_control(tty_fd: RawFd) -> Option<Pid> {
    // Safety: tty_fd is open for the lifetime of this call.
    let borrowed = unsafe { BorrowedFd::borrow_raw(tty_fd) };
    if tcgetpgrp(borrowed).is_err() {
        return None;
    }

    // Ignore job-control signals in the interactive shell process itself.
    unsafe {
        let _ = signal(Signal::SIGINT, SigHandler::SigIgn);
        let _ = signal(Signal::SIGQUIT, SigHandler::SigIgn);
        let _ = signal(Signal::SIGTSTP, SigHandler::SigIgn);
        let _ = signal(Signal::SIGTTIN, SigHandler::SigIgn);
        let _ = signal(Signal::SIGTTOU, SigHandler::SigIgn);
    }

    let pid = getpid();
    if getpgrp() != pid {
        let _ = setpgid(pid, pid);
    }
    let pgid = getpgrp();
    let _ = tcsetpgrp(borrowed, pgid);
    Some(pgid)
}

/// Transfer foreground controlling terminal ownership to `pgid`.
pub fn give_terminal_to(tty_fd: RawFd, pgid: Pid) {
    let borrowed = unsafe { BorrowedFd::borrow_raw(tty_fd) };
    let _ = tcsetpgrp(borrowed, pgid);
}

/// Reset all signal dispositions to `SIG_DFL` inside a newly forked child before `exec`.
pub fn reset_child_signals() {
    TERMINATE_SIGNAL.store(0, Ordering::SeqCst);
    unsafe {
        let _ = signal(Signal::SIGINT, SigHandler::SigDfl);
        let _ = signal(Signal::SIGQUIT, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTSTP, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTTIN, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTTOU, SigHandler::SigDfl);
        let _ = signal(Signal::SIGPIPE, SigHandler::SigDfl);
        let _ = signal(Signal::SIGCHLD, SigHandler::SigDfl);
        let _ = signal(Signal::SIGHUP, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTERM, SigHandler::SigDfl);
    }
}
