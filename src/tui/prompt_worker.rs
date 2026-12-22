//! Bounded non-blocking Git prompt metadata worker (`FR-16`, `NFR-2`).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::{self, Receiver};
use std::thread;
use std::time::{Duration, Instant};

/// Git status metadata displayed in the 1-row inline prompt chrome.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct GitPromptInfo {
    pub branch: String,
    pub dirty: bool,
}

/// Fast pure-Rust `.git/HEAD` reader (`< 1 ms`, zero subprocess).
pub fn read_git_branch_fast(repo_root: &Path) -> Option<String> {
    let dot_git = repo_root.join(".git");
    let git_dir = if dot_git.is_dir() {
        dot_git
    } else if dot_git.is_file() {
        let content = fs::read_to_string(&dot_git).ok()?;
        let rel = content.trim().strip_prefix("gitdir:")?.trim();
        let p = PathBuf::from(rel);
        if p.is_absolute() {
            p
        } else {
            repo_root.join(p)
        }
    } else {
        return None;
    };

    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let trimmed = head.trim();
    if let Some(ref_path) = trimmed.strip_prefix("ref: ") {
        let branch = ref_path
            .strip_prefix("refs/heads/")
            .unwrap_or(ref_path)
            .to_string();
        Some(branch)
    } else if trimmed.len() >= 7 {
        Some(trimmed[..7].to_string())
    } else {
        None
    }
}

/// Spawn a bounded one-shot background thread to check Git dirty status within `timeout_ms`.
/// Kills the child process immediately if the timeout expires (`NFR-2`).
pub fn spawn_git_dirty_check(repo_root: PathBuf, branch: String, timeout_ms: u64) -> Receiver<GitPromptInfo> {
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let dirty = check_dirty_bounded(&repo_root, Duration::from_millis(timeout_ms.max(10)));
        let _ = tx.send(GitPromptInfo { branch, dirty });
    });
    rx
}

fn check_dirty_bounded(repo_root: &Path, timeout: Duration) -> bool {
    let Ok(mut child) = Command::new("git")
        .args(["status", "--porcelain", "--untracked-files=no"])
        .current_dir(repo_root)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };

    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(_)) => {
                if let Ok(out) = child.wait_with_output() {
                    return !out.stdout.is_empty();
                }
                return false;
            }
            Ok(None) => {
                if Instant::now() >= deadline {
                    let _ = child.kill();
                    let _ = child.wait();
                    return false;
                }
                thread::sleep(Duration::from_millis(4));
            }
            Err(_) => {
                let _ = child.kill();
                return false;
            }
        }
    }
}
