//! Real-binary POSIX execution & builtin integration tests (`FR-1`–`FR-5`, `FR-13`, `FR-15`).

use std::fs;
use std::process::Command;

use tempfile::TempDir;

fn shell_bin() -> &'static str {
    env!("CARGO_BIN_EXE_shell")
}

#[test]
fn executes_pipelines_redirs_herestrings_and_lists() {
    let tmp = TempDir::new().unwrap();
    let out_file = tmp.path().join("out.txt");
    let cmd = format!(
        "echo hello | tr a-z A-Z > {} && cat <<< \"world\" >> {} && cat {}",
        out_file.display(),
        out_file.display(),
        out_file.display()
    );
    let output = Command::new(shell_bin())
        .args(["--ephemeral", "--no-rc", "-c", &cmd])
        .output()
        .unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(String::from_utf8_lossy(&output.stdout), "HELLO\nworld\n");
}

#[test]
fn executes_stderr_redirs_and_pipe_stderr() {
    let output = Command::new(shell_bin())
        .args([
            "--ephemeral",
            "--no-rc",
            "-c",
            "(echo out; echo err 1>&2) |& sort",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "err\nout\n");
}

#[test]
fn executes_if_for_while_subshell_and_command_subst() {
    let script = r#"
X=0
for item in alpha beta gamma; do
  if [ "$item" = "beta" ]; then
    echo "FOUND:$item:$(echo nested)"
  fi
done
(cd /tmp && pwd > /dev/null)
echo "AFTER:$?"
"#;
    let output = Command::new(shell_bin())
        .args(["--ephemeral", "--no-rc", "-c", script])
        .output()
        .unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "FOUND:beta:nested\nAFTER:0\n"
    );
}

#[test]
fn handles_env_assignments_export_aliases_and_exit_codes() {
    let script = r#"
FOO=local_only
export BAR=exported_val
BAZ=temp_val sh -c 'printf "%s|%s|%s" "$FOO" "$BAR" "$BAZ"'
echo ""
echo "AFTER_BAZ:${BAZ:-unset}"
exit 42
"#;
    let output = Command::new(shell_bin())
        .args(["--ephemeral", "--no-rc", "-c", script])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(42));
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "|exported_val|temp_val\nAFTER_BAZ:unset\n"
    );
}

#[test]
fn command_not_found_returns_127_and_boolean_or_recovers() {
    let output = Command::new(shell_bin())
        .args([
            "--ephemeral",
            "--no-rc",
            "-c",
            "definitely_nonexistent_cmd_999 || echo recovered:$?",
        ])
        .output()
        .unwrap();
    assert!(output.status.success());
    assert_eq!(String::from_utf8_lossy(&output.stdout), "recovered:127\n");
}

#[test]
fn history_import_and_export_builtins_work_via_cli() {
    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("hist.db");
    let bash_hist = tmp.path().join(".bash_history");
    fs::write(
        &bash_hist,
        "#1700000001\ngit status\n#1700000002\ncargo test\n",
    )
    .unwrap();

    let cmd = format!("history import --bash {} && history 10", bash_hist.display());
    let output = Command::new(shell_bin())
        .args([
            "--no-rc",
            "--history-db",
            &db.display().to_string(),
            "-c",
            &cmd,
        ])
        .output()
        .unwrap();
    assert!(output.status.success(), "stderr: {}", String::from_utf8_lossy(&output.stderr));
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(stdout.contains("imported 2 bash history entries"));
    assert!(stdout.contains("git status"));
    assert!(stdout.contains("cargo test"));

    // Verify `history stats` and `history prune --vacuum`.
    let out2 = Command::new(shell_bin())
        .args([
            "--no-rc",
            "--history-db",
            &db.display().to_string(),
            "-c",
            "history stats && history prune --vacuum",
        ])
        .output()
        .unwrap();
    assert!(out2.status.success(), "stderr: {}", String::from_utf8_lossy(&out2.stderr));
    let s2 = String::from_utf8_lossy(&out2.stdout);
    assert!(s2.contains("commands:"));
    assert!(s2.contains("disk usage:"));
    assert!(s2.contains("pruned "));
}

#[test]
fn portable_seed_export_pipes_cleanly_into_remote_history_import_seed() {
    use shell::config::Config;
    use shell::history::{HistoryStore, now_epoch_ms};

    let tmp = TempDir::new().unwrap();
    let src_db = tmp.path().join("laptop.db");
    let dst_db = tmp.path().join("remote.db");
    let cfg = Config::default_for_tests(src_db.clone());
    let mut store = HistoryStore::open(&src_db).unwrap();
    let now = now_epoch_ms();

    // Seed laptop DB with portable git/systemctl sequences + host-specific path noise.
    for i in 0..3 {
        let t = now - 50_000 + i * 5_000;
        let r1 = store
            .record_command("s1", t, "/home/alice/proj", None, "git status", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap()
            .unwrap();
        store
            .record_command("s1", t + 1000, "/home/alice/proj", None, "git diff", 0, 10, &[r1], &cfg.history, &cfg.predict)
            .unwrap();
        store
            .record_command("s1", t + 2000, "/home/alice/proj", None, "cat /home/alice/private.txt", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap();
        store
            .record_command("s1", t + 3000, "/home/alice/proj", None, "cargo test", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap();
    }
    drop(store);

    // Export portable seed filtered to `git` from laptop DB.
    let exp = Command::new(shell_bin())
        .args([
            "--no-rc",
            "--history-db",
            &src_db.display().to_string(),
            "-c",
            "history export --seed --tools git --min-count 2",
        ])
        .output()
        .unwrap();
    assert!(exp.status.success(), "stderr: {}", String::from_utf8_lossy(&exp.stderr));
    let seed_toml = String::from_utf8_lossy(&exp.stdout).into_owned();
    assert!(seed_toml.contains("git status"));
    assert!(seed_toml.contains("git diff"));
    assert!(!seed_toml.contains("/home/alice"));
    assert!(!seed_toml.contains("cargo test"));

    // Pipe seed TOML into fresh remote DB via stdin (`history import --seed -`).
    use std::io::Write;
    use std::process::Stdio;
    let mut child = Command::new(shell_bin())
        .args([
            "--no-rc",
            "--history-db",
            &dst_db.display().to_string(),
            "-c",
            "history import --seed -",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child.stdin.as_mut().unwrap().write_all(seed_toml.as_bytes()).unwrap();
    let imp = child.wait_with_output().unwrap();
    assert!(imp.status.success(), "stderr: {}", String::from_utf8_lossy(&imp.stderr));
    let imp_out = String::from_utf8_lossy(&imp.stdout);
    assert!(imp_out.contains("imported 2 seed commands"));

    // Re-importing the exact same seed is idempotent (0 new imports).
    let mut child2 = Command::new(shell_bin())
        .args([
            "--no-rc",
            "--history-db",
            &dst_db.display().to_string(),
            "-c",
            "history import --seed -",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    child2.stdin.as_mut().unwrap().write_all(seed_toml.as_bytes()).unwrap();
    let imp2 = child2.wait_with_output().unwrap();
    assert!(imp2.status.success());
    assert!(String::from_utf8_lossy(&imp2.stdout).contains("imported 0 seed commands and 0 global transitions"));
}

#[test]
fn export_dir_filter_scopes_strictly_to_subtrees_and_playbook_checks_tty() {
    use shell::config::Config;
    use shell::history::{HistoryStore, canonical_dir_string, now_epoch_ms};

    let tmp = TempDir::new().unwrap();
    let db = tmp.path().join("subtree.db");
    let infra_root = tmp.path().join("infra");
    let infra_sub = infra_root.join("k8s");
    let other_dir = tmp.path().join("frontend");
    fs::create_dir_all(&infra_sub).unwrap();
    fs::create_dir_all(&other_dir).unwrap();

    let cfg = Config::default_for_tests(db.clone());
    let mut store = HistoryStore::open(&db).unwrap();
    let now = now_epoch_ms();
    let infra_sub_canon = canonical_dir_string(&infra_sub);
    let other_canon = canonical_dir_string(&other_dir);

    for i in 0..3 {
        let t = now - 30_000 + i * 2_000;
        let r1 = store
            .record_command("s1", t, &infra_sub_canon, None, "kubectl get pods", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap()
            .unwrap();
        store
            .record_command("s1", t + 500, &infra_sub_canon, None, "kubectl describe pod app", 0, 10, &[r1], &cfg.history, &cfg.predict)
            .unwrap();
        store
            .record_command("s1", t + 1000, &other_canon, None, "npm run dev", 0, 10, &[], &cfg.history, &cfg.predict)
            .unwrap();
    }
    drop(store);

    // Export --seed filtered to `infra/` subtree must include `infra/k8s` commands and exclude `frontend/`.
    let cmd = format!(
        "history export --seed --dir {} --min-count 2",
        infra_root.display()
    );
    let out = Command::new(shell_bin())
        .args(["--no-rc", "--history-db", &db.display().to_string(), "-c", &cmd])
        .output()
        .unwrap();
    assert!(out.status.success(), "stderr: {}", String::from_utf8_lossy(&out.stderr));
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(stdout.contains("kubectl get pods"));
    assert!(stdout.contains("kubectl describe pod app"));
    assert!(!stdout.contains("npm run dev"));

    // Non-interactive `history playbook` fails fast with a clear TTY hint.
    let pb_out = Command::new(shell_bin())
        .args(["--no-rc", "--history-db", &db.display().to_string(), "-c", "history playbook"])
        .output()
        .unwrap();
    assert!(!pb_out.status.success());
    assert!(String::from_utf8_lossy(&pb_out.stderr).contains("interactive terminal"));
}
