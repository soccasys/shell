//! Multi-thread and real multi-process SQLite WAL concurrency stress tests (`FR-10`, `NFR-4`,
//! Core Invariant #4).
//!
//! Verifies that simultaneous active shells opening, writing, querying (`Up`/`Down`/`Ctrl+R`),
//! importing, and pruning the exact same `history.db` suffer zero `SQLITE_BUSY` failures, zero
//! dropped commands, and zero database corruption.

use std::fs;
use std::process::Command;
use std::sync::{Arc, Barrier};
use std::thread;

use rusqlite::Connection;
use tempfile::TempDir;

use shell::config::Config;
use shell::history::{HistoryStore, RecentCommand, ScopeFilter, now_epoch_ms};
use shell::predict::predict_next_commands;
use shell::project::ActivePlaybook;

fn shell_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shell")
}

#[test]
fn eight_concurrent_connections_write_query_and_prune_without_errors_or_data_loss() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("concurrent.db");
    let cfg = Config::default_for_tests(db_path.clone());

    // Pre-create DB once, then launch 8 concurrent sessions (6 writers + 2 readers/pruners).
    let _init = HistoryStore::open(&db_path).unwrap();
    drop(_init);

    let writers = 6usize;
    let writes_per_writer = 100usize;
    let barrier = Arc::new(Barrier::new(writers + 2));
    let mut handles = Vec::new();

    for w_id in 0..writers {
        let db = db_path.clone();
        let cfg = cfg.clone();
        let bar = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mut store = HistoryStore::open(&db).expect("concurrent writer open");
            bar.wait();

            let session = format!("writer-{w_id}");
            let cwd = format!("/repo/sub-{}", w_id % 3);
            let mut recent: Vec<RecentCommand> = Vec::new();
            let base_ts = now_epoch_ms();

            for i in 0..writes_per_writer {
                let cmd = format!("cargo test --bin w{w_id}_{i}");
                let rec = store
                    .record_command(
                        &session,
                        base_ts + (i as i64) * 10 + w_id as i64,
                        &cwd,
                        Some("/repo"),
                        &cmd,
                        if i % 7 == 0 { 1 } else { 0 },
                        25,
                        &recent,
                        &cfg.history,
                        &cfg.predict,
                    )
                    .expect("concurrent record_command must not fail with SQLITE_BUSY")
                    .expect("command should be recorded");
                recent.push(rec);
                if recent.len() > 4 {
                    recent.remove(0);
                }
            }
        }));
    }

    // Reader thread continuously running Up, Down, and Ctrl+R fuzzy queries during write storm.
    {
        let db = db_path.clone();
        let cfg = cfg.clone();
        let bar = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let store = HistoryStore::open(&db).expect("concurrent reader open");
            let pb = ActivePlaybook::default();
            let recent = vec![RecentCommand {
                cmd_raw: "cargo test --bin w0_0".into(),
                cmd_norm: "cargo test <arg>".into(),
                exit_code: 0,
            }];
            bar.wait();

            for _ in 0..120 {
                let _ = store
                    .query_up_history("/repo/sub-0", Some("/repo"), "cargo ", ScopeFilter::Auto, &pb, 50)
                    .expect("concurrent query_up_history");
                let _ = predict_next_commands(
                    &store,
                    "/repo/sub-0",
                    Some("/repo"),
                    &recent,
                    "cargo ",
                    ScopeFilter::Auto,
                    &pb,
                    now_epoch_ms(),
                    true,
                    &cfg.predict,
                    &cfg.project_commands,
                    20,
                )
                .expect("concurrent predict_next_commands");
                let _ = store
                    .query_fuzzy("/repo/sub-0", Some("/repo"), "test", ScopeFilter::Auto, &pb, 20)
                    .expect("concurrent query_fuzzy");
            }
        }));
    }

    // Maintenance thread running periodic stats() and non-destructive prune() during write storm.
    {
        let db = db_path.clone();
        let cfg = cfg.clone();
        let bar = Arc::clone(&barrier);
        handles.push(thread::spawn(move || {
            let mut store = HistoryStore::open(&db).expect("concurrent pruner open");
            bar.wait();

            for _ in 0..8 {
                let _ = store.stats().expect("concurrent stats");
                let _ = store
                    .prune(now_epoch_ms(), &cfg.history, &cfg.predict, false)
                    .expect("concurrent prune");
                thread::sleep(std::time::Duration::from_millis(5));
            }
        }));
    }

    for h in handles {
        h.join().expect("worker thread panicked");
    }

    // Verify zero dropped writes and clean SQLite integrity check.
    let store = HistoryStore::open(&db_path).unwrap();
    let expected = (writers * writes_per_writer) as i64;
    assert_eq!(store.command_count().unwrap(), expected);

    let conn = Connection::open(&db_path).unwrap();
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
}

#[test]
fn eight_simultaneous_shell_os_processes_share_history_db_cleanly() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("multiprocess.db");

    // Prepare 8 distinct bash history files imported simultaneously by 8 parallel `shell` processes.
    let now_secs = now_epoch_ms() / 1000 - 3600;
    let mut children = Vec::new();
    for p in 0..8usize {
        let hist_file = tmp.path().join(format!("bash_{p}.hist"));
        let mut content = String::new();
        for i in 0..25usize {
            let ts = now_secs + (p * 30 + i) as i64;
            content.push_str(&format!("#{ts}\necho proc_{p}_cmd_{i}\n"));
        }
        fs::write(&hist_file, content).unwrap();

        let cmd = format!(
            "history import --bash {} && history stats > /dev/null && history prune > /dev/null",
            hist_file.display()
        );
        let child = Command::new(shell_bin())
            .args([
                "--no-rc",
                "--history-db",
                &db_path.display().to_string(),
                "-c",
                &cmd,
            ])
            .spawn()
            .expect("spawn concurrent shell process");
        children.push((p, child));
    }

    for (p, child) in children {
        let out = child.wait_with_output().unwrap();
        assert!(
            out.status.success(),
            "concurrent shell process {p} failed: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    let store = HistoryStore::open(&db_path).unwrap();
    assert_eq!(store.command_count().unwrap(), 8 * 25);

    let conn = Connection::open(&db_path).unwrap();
    let integrity: String = conn
        .query_row("PRAGMA integrity_check", [], |r| r.get(0))
        .unwrap();
    assert_eq!(integrity, "ok");
}
