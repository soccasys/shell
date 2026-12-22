//! Performance & NFR-2 / NFR-6 verification suite (`100,000`-row SQLite WAL database,
//! cold startup latency, and resident memory check).
//!
//! Run in release mode:
//! `cargo test --release --test perf_benchmark -- --ignored --nocapture`

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};

use rusqlite::Connection;
use tempfile::TempDir;

use shell::config::Config;
use shell::history::{HistoryStore, RecentCommand, ScopeFilter, join_ctx_key};
use shell::predict::{normalize_command, predict_next_commands};
use shell::project::{PLAYBOOK_REL_PATH, PlaybookLoader};
use shell::tui::highlight::highlight_lines;

fn shell_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shell")
}

/// Seed a realistic 100,000-command SQLite WAL database with populated transitions directly in
/// one transaction so benchmark setup completes in ~1-2 seconds.
fn seed_100k_db(db_path: &Path) -> HistoryStore {
    let store = HistoryStore::open(db_path).expect("open history store");
    let conn = Connection::open(db_path).expect("open seeder conn");
    conn.execute_batch(
        "PRAGMA journal_mode = WAL;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;",
    )
    .unwrap();

    let templates = [
        "git status",
        "git diff",
        "git add src/main.rs",
        "git add src/lib.rs",
        "git commit -m \"update\"",
        "git push origin main",
        "git pull --rebase",
        "git log --oneline -n 20",
        "cargo check",
        "cargo test",
        "cargo test --workspace",
        "cargo clippy --all-targets -- -D warnings",
        "cargo build --release",
        "cargo fmt --check",
        "rg TODO src/",
        "ls -la",
        "docker compose up -d",
        "docker compose logs -f",
        "kubectl get pods",
        "make all",
    ];

    let base_ts: i64 = 1_700_000_000_000;
    let tx = conn.unchecked_transaction().unwrap();
    {
        let mut insert_cmd = tx
            .prepare(
                "INSERT INTO commands (session_id, ts_ms, cwd, repo_root, cmd_raw, cmd_norm, exit_code, duration_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            )
            .unwrap();

        for i in 0..100_000usize {
            let (cwd, repo): (String, Option<String>) = if i % 20 == 0 {
                // 5,000 rows in active local directory
                ("/workspace/repo-0/sub-0".into(), Some("/workspace/repo-0".into()))
            } else if i % 7 == 0 {
                // ~14,000 rows in other subdirs of active repo
                (
                    format!("/workspace/repo-0/sub-{}", (i % 5) + 1),
                    Some("/workspace/repo-0".into()),
                )
            } else {
                // ~81,000 rows across 40 other dirs/repos
                let r = (i % 10) + 1;
                let s = i % 4;
                (
                    format!("/workspace/repo-{r}/sub-{s}"),
                    Some(format!("/workspace/repo-{r}")),
                )
            };

            let base = templates[i % templates.len()];
            // Add argument variety across rows (~2,000 distinct commands total)
            let cmd_raw = if i % 3 == 0 {
                format!("{base} --id={}", i % 120)
            } else {
                base.to_string()
            };
            let cmd_norm = normalize_command(&cmd_raw);
            let exit_code = if i % 11 == 0 { 1 } else { 0 };
            let ts = base_ts + (i as i64) * 1000;

            insert_cmd
                .execute(rusqlite::params![
                    "seed",
                    ts,
                    cwd,
                    repo,
                    cmd_raw,
                    cmd_norm,
                    exit_code,
                    42i64
                ])
                .unwrap();
        }

        // Populate realistic Markov transitions across local, repo, and global scopes (~20k rows).
        let mut insert_tr = tx
            .prepare(
                "INSERT OR REPLACE INTO transitions
                 (scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, next_cmd, decayed_count, raw_count, last_ts_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            )
            .unwrap();

        let now_ts = base_ts + 100_000_000;
        let chains: &[(&str, &str, &str)] = &[
            ("git status", "git add src/main.rs", "git commit -m \"update\""),
            ("git add src/main.rs", "git commit -m \"update\"", "git push origin main"),
            ("cargo fmt --check", "cargo clippy --all-targets -- -D warnings", "cargo test"),
            ("cargo test", "git diff", "cargo test --workspace"),
        ];

        for (ci, &(c1, c2, c3)) in chains.iter().enumerate() {
            for (scope_kind, scope_key) in [
                (0i64, "/workspace/repo-0/sub-0"),
                (1i64, "/workspace/repo-0"),
                (2i64, ""),
            ] {
                for exit_ok in [0i64, 1i64] {
                    // Order 1 exact & norm
                    insert_tr
                        .execute(rusqlite::params![
                            scope_kind, scope_key, 1i64, 0i64, exit_ok, c2, c3, 12.0 + ci as f64, 15i64, now_ts
                        ])
                        .unwrap();
                    insert_tr
                        .execute(rusqlite::params![
                            scope_kind,
                            scope_key,
                            1i64,
                            1i64,
                            exit_ok,
                            normalize_command(c2),
                            c3,
                            18.0 + ci as f64,
                            22i64,
                            now_ts
                        ])
                        .unwrap();
                    // Order 2 exact & norm
                    let k2 = join_ctx_key([c1, c2].into_iter());
                    let k2n = join_ctx_key([normalize_command(c1), normalize_command(c2)].iter().map(String::as_str));
                    insert_tr
                        .execute(rusqlite::params![
                            scope_kind, scope_key, 2i64, 0i64, exit_ok, k2, c3, 8.0, 10i64, now_ts
                        ])
                        .unwrap();
                    insert_tr
                        .execute(rusqlite::params![
                            scope_kind, scope_key, 2i64, 1i64, exit_ok, k2n, c3, 10.0, 12i64, now_ts
                        ])
                        .unwrap();
                }
            }
        }

        // Add 10,000 extra background transition rows so the transitions B-tree is realistically large.
        for j in 0..10_000usize {
            let a = format!("cmd_{}", j % 400);
            let b = format!("next_{}", j % 200);
            insert_tr
                .execute(rusqlite::params![
                    2i64, "", 1i64, 0i64, 1i64, a, b, 2.5f64, 3i64, now_ts - (j as i64) * 500
                ])
                .unwrap();
        }
    }
    tx.commit().unwrap();
    store.rebuild_unique_commands().unwrap();
    conn.execute_batch("ANALYZE;").unwrap();
    store
}

fn measure_percentiles<F>(iters: usize, mut f: F) -> (Duration, Duration, Duration)
where
    F: FnMut(),
{
    // Warmup
    for _ in 0..5 {
        f();
    }
    let mut samples = Vec::with_capacity(iters);
    for _ in 0..iters {
        let t0 = Instant::now();
        f();
        samples.push(t0.elapsed());
    }
    samples.sort();
    let p50 = samples[iters / 2];
    let p95 = samples[(iters * 95) / 100];
    let p99 = samples[(iters * 99) / 100];
    (p50, p95, p99)
}

fn fmt_ms(d: Duration) -> String {
    format!("{:.2} ms", d.as_secs_f64() * 1000.0)
}

#[test]
#[ignore = "run explicitly in release mode: cargo test --release --test perf_benchmark -- --ignored --nocapture"]
fn benchmark_100k_history_latency_startup_and_rss() {
    let tmp = TempDir::new().unwrap();
    let db_path = tmp.path().join("bench-100k.db");
    let cfg = Config::default_for_tests(db_path.clone());

    let t_seed = Instant::now();
    let mut store = seed_100k_db(&db_path);
    assert_eq!(store.command_count().unwrap(), 100_000);
    let st = store.stats().unwrap();
    println!("\n=== shell Performance Benchmark (100,000 rows, SQLite WAL) ===");
    println!(
        "Seeded 100,000 commands ({} unique, {} transitions) in {} — disk: {:.2} MiB (db {:.2} MiB + wal {:.2} MiB)",
        st.unique_commands_count,
        st.transitions_count,
        fmt_ms(t_seed.elapsed()),
        (st.db_bytes + st.wal_bytes) as f64 / (1024.0 * 1024.0),
        st.db_bytes as f64 / (1024.0 * 1024.0),
        st.wal_bytes as f64 / (1024.0 * 1024.0),
    );

    // Prepare a realistic .shell/commands.toml playbook.
    let repo_dir = tmp.path().join("repo-0");
    let sub_dir = repo_dir.join("sub-0");
    fs::create_dir_all(repo_dir.join(".shell")).unwrap();
    fs::create_dir_all(&sub_dir).unwrap();
    fs::write(
        repo_dir.join(PLAYBOOK_REL_PATH),
        r#"
[[commands]]
cmd = "cargo test"
desc = "Run test suite"

[[workflows]]
name = "ci"
steps = ["cargo fmt --check", "cargo clippy --all-targets -- -D warnings", "cargo test"]
"#,
    )
    .unwrap();
    let mut loader = PlaybookLoader::new();
    let playbook = loader.load_for_dir(&sub_dir, Some(&repo_dir), &cfg.project_commands);

    let cwd = "/workspace/repo-0/sub-0";
    let repo = Some("/workspace/repo-0");
    let now_ms = 1_700_100_005_000i64;

    let recent = vec![
        RecentCommand {
            cmd_raw: "git status".into(),
            cmd_norm: "git status".into(),
            exit_code: 0,
        },
        RecentCommand {
            cmd_raw: "git add src/main.rs".into(),
            cmd_norm: "git add <arg>".into(),
            exit_code: 0,
        },
    ];

    // 1. Up history (empty prefix, active local dir)
    let (p50, p95, p99) = measure_percentiles(100, || {
        let res = store
            .query_up_history(cwd, repo, "", ScopeFilter::Auto, &playbook, 200)
            .unwrap();
        assert!(!res.is_empty());
    });
    println!("Up history (empty prefix, local+fallback): p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));
    assert!(p99 < Duration::from_millis(25), "Up empty-prefix p99 exceeded 25ms NFR-2: {p99:?}");

    // 2. Up history (typed prefix "git ")
    let (p50, p95, p99) = measure_percentiles(100, || {
        let res = store
            .query_up_history(cwd, repo, "git ", ScopeFilter::Auto, &playbook, 200)
            .unwrap();
        assert!(!res.is_empty());
    });
    println!("Up history (prefix 'git '):                p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));
    assert!(p99 < Duration::from_millis(25), "Up prefix p99 exceeded 25ms NFR-2: {p99:?}");

    // 3. Up history (brand-new cold directory -> falls back to global across 100k rows!)
    let (p50, p95, p99) = measure_percentiles(50, || {
        let res = store
            .query_up_history("/brand/new/dir", None, "git ", ScopeFilter::Auto, &playbook, 200)
            .unwrap();
        assert!(!res.is_empty());
    });
    println!("Up history (cold dir -> global 'git '):    p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));
    assert!(p99 < Duration::from_millis(25), "Up cold-dir global fallback p99 exceeded 25ms NFR-2: {p99:?}");

    // 4. Down prediction (multi-signal Markov + project workflow prior)
    let (p50, p95, p99) = measure_percentiles(200, || {
        let res = predict_next_commands(
            &store,
            cwd,
            repo,
            &recent,
            "",
            ScopeFilter::Auto,
            &playbook,
            now_ms,
            true,
            &cfg.predict,
            &cfg.project_commands,
            50,
        )
        .unwrap();
        assert!(!res.is_empty());
    });
    println!("Down prediction (Markov + prior, empty):   p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));
    assert!(p99 < Duration::from_millis(25), "Down prediction p99 exceeded 25ms NFR-2: {p99:?}");

    // 5. Down prediction with typed prefix "git c"
    let (p50, p95, p99) = measure_percentiles(200, || {
        let res = predict_next_commands(
            &store,
            cwd,
            repo,
            &recent,
            "git c",
            ScopeFilter::Auto,
            &playbook,
            now_ms,
            true,
            &cfg.predict,
            &cfg.project_commands,
            50,
        )
        .unwrap();
        assert!(!res.is_empty());
    });
    println!("Down prediction (prefix 'git c'):          p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));
    assert!(p99 < Duration::from_millis(25), "Down prefix prediction p99 exceeded 25ms NFR-2: {p99:?}");

    // 6. Keystroke budget: live syntax highlight + ghost lookup
    let sample_cmd = "RUST_LOG=debug cargo clippy --all-targets -- -D warnings | rg error";
    let (p50, p95, p99) = measure_percentiles(200, || {
        let _spans = highlight_lines(sample_cmd, true, |c| matches!(c, "cargo" | "rg"));
        let _ghost = predict_next_commands(
            &store,
            cwd,
            repo,
            &recent,
            "git c",
            ScopeFilter::Auto,
            &playbook,
            now_ms,
            true,
            &cfg.predict,
            &cfg.project_commands,
            3,
        )
        .unwrap();
    });
    println!("Keystroke (syntax highlight + ghost):      p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));
    assert!(p99 < Duration::from_millis(16), "Keystroke p99 exceeded 16ms NFR-2: {p99:?}");

    // 7. Ctrl+R fuzzy search
    let (p50, p95, p99) = measure_percentiles(50, || {
        let res = store
            .query_fuzzy(cwd, repo, "clippy", ScopeFilter::Auto, &playbook, 100)
            .unwrap();
        assert!(!res.is_empty());
    });
    println!("Ctrl+R fuzzy search ('clippy'):            p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));

    // 8. Cached .shell/commands.toml load
    let (p50, p95, p99) = measure_percentiles(200, || {
        let pb = loader.load_for_dir(&sub_dir, Some(&repo_dir), &cfg.project_commands);
        assert!(!pb.is_empty());
    });
    println!("Playbook cached load (.shell/commands):    p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));

    // 9. Cold startup latency of release binary (`shell --no-rc --ephemeral -c true`)
    let (p50, p95, p99) = measure_percentiles(30, || {
        let st = Command::new(shell_bin())
            .args(["--no-rc", "--ephemeral", "-c", "true"])
            .status()
            .unwrap();
        assert!(st.success());
    });
    println!("Cold startup (`shell -c true`):            p50={}  p95={}  p99={}", fmt_ms(p50), fmt_ms(p95), fmt_ms(p99));

    // 10. Measure resident memory (VmRSS / VmHWM on Linux via /proc/self/status of child)
    let rss_out = Command::new(shell_bin())
        .args([
            "--no-rc",
            "--history-db",
            &db_path.display().to_string(),
            "-c",
            "grep -E 'VmRSS|VmHWM' /proc/$$/status",
        ])
        .output()
        .unwrap();
    let rss_str = String::from_utf8_lossy(&rss_out.stdout);
    println!("Process memory (with 100k SQLite DB open):\n{}", rss_str.trim());
    for line in rss_str.lines() {
        if line.starts_with("VmRSS:") {
            let kb: u64 = line
                .split_whitespace()
                .nth(1)
                .and_then(|s| s.parse().ok())
                .unwrap_or(0);
            assert!(
                kb < 25 * 1024,
                "VmRSS {kb} KiB exceeded 25 MiB NFR-6 budget!"
            );
        }
    }

    // 11. Measure maintenance prune latency on 100k rows
    let t_prune = Instant::now();
    let pr = store.prune(now_ms, &cfg.history, &cfg.predict, false).unwrap();
    println!(
        "Lazy prune pass on 100k rows: {} (deleted {} cmds, {} transitions; disk {:.2} MiB -> {:.2} MiB)",
        fmt_ms(t_prune.elapsed()),
        pr.commands_deleted,
        pr.transitions_deleted,
        pr.bytes_before as f64 / (1024.0 * 1024.0),
        pr.bytes_after as f64 / (1024.0 * 1024.0),
    );
}
