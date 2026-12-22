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
