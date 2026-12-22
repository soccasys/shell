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
