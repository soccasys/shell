//! Real POSIX PTY end-to-end tests verifying interactive inline prompt startup, command execution,
//! clean scrollback output, `Ctrl+D` exit, and `SIGTERM`/`SIGHUP` graceful restoration & job
//! cleanup (`Core Invariants #6 & #7`).

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, BorrowedFd, FromRawFd, IntoRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use nix::pty::openpty;
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{LocalFlags, tcgetattr};
use nix::unistd::Pid;
use tempfile::TempDir;

fn shell_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shell")
}

struct PtySession {
    child: Child,
    master_writer: File,
    slave_check_fd: i32,
    cpr_count: Arc<AtomicUsize>,
    stop_reader: Arc<AtomicBool>,
    reader_handle: Option<JoinHandle<String>>,
}

impl PtySession {
    fn spawn(dir: &std::path::Path, db: &std::path::Path) -> Self {
        let pty = openpty(None, None).expect("openpty");
        let master_fd = pty.master.into_raw_fd();
        let slave_fd = pty.slave.into_raw_fd();
        let slave_check_fd = unsafe { libc::dup(slave_fd) };

        let slave_in = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
        let slave_out = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
        let slave_err = unsafe { Stdio::from_raw_fd(slave_fd) };

        let child = unsafe {
            Command::new(shell_bin())
                .args(["--no-rc", "--history-db", &db.display().to_string()])
                .current_dir(dir)
                .env("TERM", "xterm-256color")
                .stdin(slave_in)
                .stdout(slave_out)
                .stderr(slave_err)
                .pre_exec(|| {
                    libc::setsid();
                    #[allow(clippy::useless_conversion)]
                    libc::ioctl(0, libc::TIOCSCTTY.into(), 0);
                    Ok(())
                })
                .spawn()
                .expect("spawn interactive shell on PTY")
        };

        let master_writer = unsafe { File::from_raw_fd(libc::dup(master_fd)) };
        let mut master_reader = unsafe { File::from_raw_fd(master_fd) };
        unsafe {
            let flags = libc::fcntl(master_reader.as_raw_fd(), libc::F_GETFL);
            libc::fcntl(
                master_reader.as_raw_fd(),
                libc::F_SETFL,
                flags | libc::O_NONBLOCK,
            );
        }

        let mut cpr_writer = unsafe { File::from_raw_fd(libc::dup(master_writer.as_raw_fd())) };
        let cpr_count = Arc::new(AtomicUsize::new(0));
        let cpr_counter = Arc::clone(&cpr_count);
        let stop_reader = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop_reader);

        let reader_handle = thread::spawn(move || {
            let mut collected = Vec::new();
            let mut buf = [0u8; 4096];
            let deadline = Instant::now() + Duration::from_secs(10);
            while Instant::now() < deadline && !stop_flag.load(Ordering::SeqCst) {
                match master_reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => {
                        let chunk = &buf[..n];
                        collected.extend_from_slice(chunk);
                        // Answer VT100 cursor position queries (`ESC [ 6 n`) issued by ratatui Viewport::Inline
                        // and increment `cpr_counter` so tests synchronize deterministically on prompt init.
                        let mut search = chunk;
                        while let Some(pos) = search.windows(4).position(|w| w == b"\x1b[6n") {
                            let _ = cpr_writer.write_all(b"\x1b[1;1R");
                            let _ = cpr_writer.flush();
                            cpr_counter.fetch_add(1, Ordering::SeqCst);
                            search = &search[pos + 4..];
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
            String::from_utf8_lossy(&collected).into_owned()
        });

        Self {
            child,
            master_writer,
            slave_check_fd,
            cpr_count,
            stop_reader,
            reader_handle: Some(reader_handle),
        }
    }

    /// Deterministically wait until `shell` has initialized its inline prompt at least `target`
    /// times (signaled by ratatui's CPR query after signal handlers + raw mode are active).
    fn wait_for_prompt_count(&self, target: usize) {
        let deadline = Instant::now() + Duration::from_secs(6);
        while self.cpr_count.load(Ordering::SeqCst) < target {
            assert!(
                Instant::now() < deadline,
                "timed out waiting for interactive prompt #{target} (got {})",
                self.cpr_count.load(Ordering::SeqCst)
            );
            thread::sleep(Duration::from_millis(10));
        }
        // Give the inline loop a brief tick to finish drawing the first frame.
        thread::sleep(Duration::from_millis(40));
    }

    fn wait_exit(&mut self, timeout: Duration) -> std::process::ExitStatus {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                return status;
            }
            if Instant::now() >= deadline {
                let _ = self.child.kill();
                let _ = self.child.wait();
                panic!("interactive shell did not exit within {timeout:?}");
            }
            thread::sleep(Duration::from_millis(15));
        }
    }

    fn assert_termios_restored(&self) {
        // On macOS, BSD revokes the slave pty vnode when the session leader exits (ENOTTY),
        // so fall back cleanly to the still-open master fd.
        let termios = tcgetattr(unsafe { BorrowedFd::borrow_raw(self.slave_check_fd) })
            .or_else(|_| {
                tcgetattr(unsafe { BorrowedFd::borrow_raw(self.master_writer.as_raw_fd()) })
            })
            .expect("tcgetattr on PTY slave or master");
        assert!(
            termios.local_flags.contains(LocalFlags::ICANON),
            "expected ICANON restored"
        );
        assert!(
            termios.local_flags.contains(LocalFlags::ECHO),
            "expected ECHO restored"
        );
    }

    fn finish(mut self) -> String {
        self.stop_reader.store(true, Ordering::SeqCst);
        unsafe { libc::close(self.slave_check_fd) };
        drop(self.master_writer);
        self.reader_handle
            .take()
            .map(|h| h.join().unwrap())
            .unwrap_or_default()
    }
}

#[test]
fn interactive_pty_executes_command_and_exits_cleanly_on_ctrl_d() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("pty-hist.db");
    let mut sess = PtySession::spawn(tmp.path(), &db);

    sess.wait_for_prompt_count(1);
    sess.master_writer
        .write_all(b"echo PTY_OK_12345\r")
        .unwrap();
    sess.master_writer.flush().unwrap();

    sess.wait_for_prompt_count(2);
    sess.master_writer.write_all(b"\x04").unwrap(); // Ctrl+D on empty prompt exits cleanly.
    sess.master_writer.flush().unwrap();

    let status = sess.wait_exit(Duration::from_secs(5));
    let transcript = sess.finish();

    assert!(
        status.success(),
        "expected clean exit 0, got {status:?}; transcript:\n{transcript}"
    );
    assert!(
        transcript.contains("PTY_OK_12345"),
        "expected command output in PTY transcript; got:\n{transcript}"
    );
}

#[test]
fn interactive_pty_sigterm_exits_cleanly_and_restores_termios() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("pty-sigterm.db");
    let mut sess = PtySession::spawn(tmp.path(), &db);

    // Wait deterministically until signal handlers and raw-mode inline prompt are active.
    sess.wait_for_prompt_count(1);
    kill(Pid::from_raw(sess.child.id() as i32), Signal::SIGTERM).expect("send SIGTERM");

    let status = sess.wait_exit(Duration::from_secs(4));
    assert_eq!(status.code(), Some(128 + libc::SIGTERM));
    sess.assert_termios_restored();
    let _ = sess.finish();
}

#[test]
fn interactive_pty_sighup_restores_termios_and_terminates_background_jobs() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("pty-sighup.db");
    let pid_file = tmp.path().join("bg.pid");
    let mut sess = PtySession::spawn(tmp.path(), &db);

    sess.wait_for_prompt_count(1);
    let cmd = format!("sleep 30 & echo $! > {}\r", pid_file.display());
    sess.master_writer.write_all(cmd.as_bytes()).unwrap();
    sess.master_writer.flush().unwrap();

    // Wait for background job PID file and next prompt to be active.
    let pid_deadline = Instant::now() + Duration::from_secs(4);
    let bg_pid: i32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(p) = text.trim().parse::<i32>()
        {
            break p;
        }
        assert!(
            Instant::now() < pid_deadline,
            "background job pid file never appeared"
        );
        thread::sleep(Duration::from_millis(20));
    };
    sess.wait_for_prompt_count(2);

    kill(Pid::from_raw(sess.child.id() as i32), Signal::SIGHUP).expect("send SIGHUP");

    let status = sess.wait_exit(Duration::from_secs(4));
    assert_eq!(status.code(), Some(128 + libc::SIGHUP));
    sess.assert_termios_restored();

    // Verify background job process group received SIGHUP and exited (zero orphans).
    let orphan_deadline = Instant::now() + Duration::from_secs(3);
    loop {
        let alive = unsafe { libc::kill(bg_pid, 0) } == 0;
        if !alive {
            break;
        }
        if Instant::now() >= orphan_deadline {
            let _ = unsafe { libc::kill(bg_pid, libc::SIGKILL) };
            panic!("background job pid {bg_pid} survived SIGHUP as an orphan");
        }
        thread::sleep(Duration::from_millis(20));
    }

    let _ = sess.finish();
}
