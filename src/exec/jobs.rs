//! POSIX background & stopped job tracking (`FR-5`).

use nix::sys::signal::{Signal, killpg};
use nix::sys::wait::{WaitPidFlag, WaitStatus, waitpid};
use nix::unistd::Pid;

/// Lifecycle state of a tracked job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobStatus {
    Running,
    Stopped,
    Done(i32),
}

/// One foreground-suspended or backgrounded process group.
#[derive(Debug, Clone)]
pub struct Job {
    pub id: usize,
    pub pgid: Pid,
    pub pids: Vec<Pid>,
    pub command: String,
    pub status: JobStatus,
}

/// Notification produced when a background job completes or changes state.
#[derive(Debug, Clone)]
pub struct JobNotice {
    pub id: usize,
    pub status: JobStatus,
    pub command: String,
}

/// Active job table owned by the interactive shell.
#[derive(Debug, Default)]
pub struct JobTable {
    jobs: Vec<Job>,
    next_id: usize,
}

impl JobTable {
    pub fn new() -> Self {
        Self {
            jobs: Vec::new(),
            next_id: 1,
        }
    }

    pub fn add(&mut self, pgid: Pid, pids: Vec<Pid>, command: String, status: JobStatus) -> usize {
        let id = self.next_id;
        self.next_id += 1;
        self.jobs.push(Job {
            id,
            pgid,
            pids,
            command,
            status,
        });
        id
    }

    pub fn active_count(&self) -> usize {
        self.jobs
            .iter()
            .filter(|j| matches!(j.status, JobStatus::Running | JobStatus::Stopped))
            .count()
    }

    pub fn list(&self) -> &[Job] {
        &self.jobs
    }

    /// Resolve a job spec (`None` / `"%+"` / `"%%"` -> most recent, `"%1"` or `"1"` -> job 1).
    pub fn find_mut(&mut self, spec: Option<&str>) -> Option<&mut Job> {
        match spec {
            None | Some("%") | Some("%+") | Some("%%") => self.jobs.last_mut(),
            Some(s) => {
                let num_str = s.strip_prefix('%').unwrap_or(s);
                let id = num_str.parse::<usize>().ok()?;
                self.jobs.iter_mut().find(|j| j.id == id)
            }
        }
    }

    pub fn remove(&mut self, id: usize) -> Option<Job> {
        let pos = self.jobs.iter().position(|j| j.id == id)?;
        let job = self.jobs.remove(pos);
        if self.jobs.is_empty() {
            self.next_id = 1;
        }
        Some(job)
    }

    /// Forward `SIGHUP` to every active tracked job process group (plus `SIGCONT` to stopped jobs
    /// so they wake up and handle `SIGHUP` instead of remaining orphaned on SSH disconnect).
    pub fn notify_jobs_on_sighup(&self) {
        for job in &self.jobs {
            match job.status {
                JobStatus::Running => {
                    let _ = killpg(job.pgid, Signal::SIGHUP);
                }
                JobStatus::Stopped => {
                    let _ = killpg(job.pgid, Signal::SIGHUP);
                    let _ = killpg(job.pgid, Signal::SIGCONT);
                }
                JobStatus::Done(_) => {}
            }
        }
    }

    /// Non-blocking reap of all background/stopped child status changes.
    pub fn reap(&mut self) -> Vec<JobNotice> {
        let mut notices = Vec::new();
        loop {
            match waitpid(
                Pid::from_raw(-1),
                Some(WaitPidFlag::WNOHANG | WaitPidFlag::WUNTRACED | WaitPidFlag::WCONTINUED),
            ) {
                Ok(WaitStatus::StillAlive) | Err(_) => break,
                Ok(WaitStatus::Exited(pid, code)) => {
                    self.mark_pid_done(pid, code, &mut notices);
                }
                Ok(WaitStatus::Signaled(pid, sig, _)) => {
                    self.mark_pid_done(pid, 128 + sig as i32, &mut notices);
                }
                Ok(WaitStatus::Stopped(pid, _)) => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.pids.contains(&pid)) {
                        job.status = JobStatus::Stopped;
                    }
                }
                Ok(WaitStatus::Continued(pid)) => {
                    if let Some(job) = self.jobs.iter_mut().find(|j| j.pids.contains(&pid)) {
                        job.status = JobStatus::Running;
                    }
                }
                #[allow(unreachable_patterns)]
                Ok(_) => {}
            }
        }
        self.jobs.retain(|j| !matches!(j.status, JobStatus::Done(_)));
        if self.jobs.is_empty() {
            self.next_id = 1;
        }
        notices
    }

    fn mark_pid_done(&mut self, pid: Pid, code: i32, notices: &mut Vec<JobNotice>) {
        if let Some(job) = self.jobs.iter_mut().find(|j| j.pids.contains(&pid)) {
            job.pids.retain(|&p| p != pid);
            if job.pids.is_empty() {
                job.status = JobStatus::Done(code);
                notices.push(JobNotice {
                    id: job.id,
                    status: JobStatus::Done(code),
                    command: job.command.clone(),
                });
            }
        }
    }
}
