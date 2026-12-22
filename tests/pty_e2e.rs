//! Real POSIX PTY end-to-end test verifying interactive inline prompt startup, command execution,
//! clean scrollback output, and Ctrl+D exit (`Core Invariants #6 & #7`).

use std::fs::File;
use std::io::{Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use nix::pty::openpty;
use nix::sys::signal::{Signal, kill};
use nix::sys::termios::{LocalFlags, tcgetattr};
use nix::unistd::Pid;
use std::os::fd::BorrowedFd;
use tempfile::TempDir;

fn shell_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shell")
}

#[test]
fn interactive_pty_executes_command_and_exits_cleanly_on_ctrl_d() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("pty-hist.db");
    let pty = openpty(None, None).expect("openpty");

    let master_fd = pty.master.into_raw_fd();
    let slave_fd = pty.slave.into_raw_fd();

    let slave_in = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
    let slave_out = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
    let slave_err = unsafe { Stdio::from_raw_fd(slave_fd) };

    let mut child = unsafe {
        Command::new(shell_bin())
            .args(["--no-rc", "--history-db", &db.display().to_string()])
            .current_dir(tmp.path())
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

    let mut master_writer = unsafe { File::from_raw_fd(libc::dup(master_fd)) };
    let mut master_reader = unsafe { File::from_raw_fd(master_fd) };

    // Set master non-blocking for bounded reads.
    unsafe {
        let flags = libc::fcntl(master_reader.as_raw_fd(), libc::F_GETFL);
        libc::fcntl(
            master_reader.as_raw_fd(),
            libc::F_SETFL,
            flags | libc::O_NONBLOCK,
        );
    }

    // Drain output on a reader thread while responding to CPR (`\x1b[6n`) if ratatui Viewport::Inline queries cursor position.
    let mut cpr_writer = unsafe { File::from_raw_fd(libc::dup(master_writer.as_raw_fd())) };
    let reader_handle = thread::spawn(move || {
        let mut collected = Vec::new();
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(6);
        while Instant::now() < deadline {
            match master_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let chunk = &buf[..n];
                    collected.extend_from_slice(chunk);
                    // Answer VT100 cursor position queries (`ESC [ 6 n`) so ratatui inline viewport never blocks.
                    let mut search = chunk;
                    while let Some(pos) = search.windows(4).position(|w| w == b"\x1b[6n") {
                        let _ = cpr_writer.write_all(b"\x1b[1;1R");
                        let _ = cpr_writer.flush();
                        search = &search[pos + 4..];
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(15));
                }
                Err(_) => break,
            }
        }
        String::from_utf8_lossy(&collected).into_owned()
    });

    // Wait briefly for inline prompt to initialize, send a command, then Ctrl+D to exit.
    thread::sleep(Duration::from_millis(250));
    master_writer.write_all(b"echo PTY_OK_12345\r").unwrap();
    master_writer.flush().unwrap();

    thread::sleep(Duration::from_millis(350));
    master_writer.write_all(b"\x04").unwrap(); // Ctrl+D on empty prompt exits cleanly.
    master_writer.flush().unwrap();

    let wait_deadline = Instant::now() + Duration::from_secs(5);
    let exit_status = loop {
        if let Some(status) = child.try_wait().unwrap() {
            break status;
        }
        if Instant::now() >= wait_deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("interactive shell did not exit cleanly on Ctrl+D");
        }
        thread::sleep(Duration::from_millis(20));
    };

    drop(master_writer);
    let transcript = reader_handle.join().unwrap();

    assert!(
        exit_status.success(),
        "expected clean exit 0, got {exit_status:?}; transcript:\n{transcript}"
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
    let pty = openpty(None, None).expect("openpty");

    let master_fd = pty.master.into_raw_fd();
    let slave_fd = pty.slave.into_raw_fd();
    let slave_check_fd = unsafe { libc::dup(slave_fd) };

    let slave_in = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
    let slave_out = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
    let slave_err = unsafe { Stdio::from_raw_fd(slave_fd) };

    let mut child = unsafe {
        Command::new(shell_bin())
            .args(["--no-rc", "--history-db", &db.display().to_string()])
            .current_dir(tmp.path())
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
    let reader_handle = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(4);
        while Instant::now() < deadline {
            match master_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut search = &buf[..n];
                    while let Some(pos) = search.windows(4).position(|w| w == b"\x1b[6n") {
                        let _ = cpr_writer.write_all(b"\x1b[1;1R");
                        let _ = cpr_writer.flush();
                        search = &search[pos + 4..];
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Let shell enter raw mode in inline prompt, then send SIGTERM.
    thread::sleep(Duration::from_millis(250));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGTERM).expect("send SIGTERM");

    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("shell did not exit cleanly on SIGTERM");
        }
        thread::sleep(Duration::from_millis(15));
    };

    // Assert exit code == 128 + SIGTERM (143) and PTY termios restored out of raw mode (ICANON + ECHO).
    // On macOS, BSD revokes the slave pty vnode when the session leader exits (ENOTTY), so fall
    // back to querying the still-open master fd.
    assert_eq!(status.code(), Some(128 + libc::SIGTERM));
    let termios = tcgetattr(unsafe { BorrowedFd::borrow_raw(slave_check_fd) })
        .or_else(|_| tcgetattr(unsafe { BorrowedFd::borrow_raw(master_writer.as_raw_fd()) }))
        .expect("tcgetattr on PTY slave or master");
    assert!(
        termios.local_flags.contains(LocalFlags::ICANON),
        "expected ICANON restored after SIGTERM"
    );
    assert!(
        termios.local_flags.contains(LocalFlags::ECHO),
        "expected ECHO restored after SIGTERM"
    );

    unsafe { libc::close(slave_check_fd) };
    drop(master_writer);
    let _ = reader_handle.join();
}

#[test]
fn interactive_pty_sighup_restores_termios_and_terminates_background_jobs() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("pty-sighup.db");
    let pid_file = tmp.path().join("bg.pid");
    let pty = openpty(None, None).expect("openpty");

    let master_fd = pty.master.into_raw_fd();
    let slave_fd = pty.slave.into_raw_fd();
    let slave_check_fd = unsafe { libc::dup(slave_fd) };

    let slave_in = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
    let slave_out = unsafe { Stdio::from_raw_fd(libc::dup(slave_fd)) };
    let slave_err = unsafe { Stdio::from_raw_fd(slave_fd) };

    let mut child = unsafe {
        Command::new(shell_bin())
            .args(["--no-rc", "--history-db", &db.display().to_string()])
            .current_dir(tmp.path())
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

    let mut master_writer = unsafe { File::from_raw_fd(libc::dup(master_fd)) };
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
    let reader_handle = thread::spawn(move || {
        let mut buf = [0u8; 4096];
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            match master_reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    let mut search = &buf[..n];
                    while let Some(pos) = search.windows(4).position(|w| w == b"\x1b[6n") {
                        let _ = cpr_writer.write_all(b"\x1b[1;1R");
                        let _ = cpr_writer.flush();
                        search = &search[pos + 4..];
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    // Launch a background sleep job that records its PID so we can verify zero orphans after SIGHUP.
    thread::sleep(Duration::from_millis(250));
    let cmd = format!("sleep 30 & echo $! > {}\r", pid_file.display());
    master_writer.write_all(cmd.as_bytes()).unwrap();
    master_writer.flush().unwrap();

    // Wait for pid file to appear.
    let pid_deadline = Instant::now() + Duration::from_secs(3);
    let bg_pid: i32 = loop {
        if let Ok(text) = std::fs::read_to_string(&pid_file)
            && let Ok(p) = text.trim().parse::<i32>()
        {
            break p;
        }
        assert!(Instant::now() < pid_deadline, "background job pid file never appeared");
        thread::sleep(Duration::from_millis(20));
    };

    // Wait briefly for prompt to re-enter raw mode, then deliver SIGHUP.
    thread::sleep(Duration::from_millis(200));
    kill(Pid::from_raw(child.id() as i32), Signal::SIGHUP).expect("send SIGHUP");

    let deadline = Instant::now() + Duration::from_secs(3);
    let status = loop {
        if let Some(st) = child.try_wait().unwrap() {
            break st;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            panic!("shell did not exit cleanly on SIGHUP");
        }
        thread::sleep(Duration::from_millis(15));
    };

    assert_eq!(status.code(), Some(128 + libc::SIGHUP));

    // Verify PTY termios restored cleanly out of raw mode (slave or master fallback on macOS).
    let termios = tcgetattr(unsafe { BorrowedFd::borrow_raw(slave_check_fd) })
        .or_else(|_| tcgetattr(unsafe { BorrowedFd::borrow_raw(master_writer.as_raw_fd()) }))
        .expect("tcgetattr on PTY slave or master");
    assert!(termios.local_flags.contains(LocalFlags::ICANON));
    assert!(termios.local_flags.contains(LocalFlags::ECHO));

    // Verify the background job process group received SIGHUP and exited (no orphan).
    let orphan_deadline = Instant::now() + Duration::from_secs(2);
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

    unsafe { libc::close(slave_check_fd) };
    drop(master_writer);
    let _ = reader_handle.join();
}
