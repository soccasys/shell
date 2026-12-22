//! POSIX interactive job-control signal setup & controlling-TTY process-group handoff (`FR-5`).

use std::os::fd::{BorrowedFd, RawFd};

use nix::sys::signal::{SigHandler, Signal, signal};
use nix::unistd::{Pid, getpgrp, getpid, setpgid, tcgetpgrp, tcsetpgrp};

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

/// Reset signal dispositions to `SIG_DFL` inside a newly forked child before `exec`.
pub fn reset_child_signals() {
    unsafe {
        let _ = signal(Signal::SIGINT, SigHandler::SigDfl);
        let _ = signal(Signal::SIGQUIT, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTSTP, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTTIN, SigHandler::SigDfl);
        let _ = signal(Signal::SIGTTOU, SigHandler::SigDfl);
        let _ = signal(Signal::SIGPIPE, SigHandler::SigDfl);
        let _ = signal(Signal::SIGCHLD, SigHandler::SigDfl);
    }
}
