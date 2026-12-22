# Testing Strategy & Test Plan

> **Status:** Implemented v0.1.0 verification suite covering unit, property, headless TUI, real subprocess, and POSIX PTY integration tests.

## 1. Testing Strategy

`shell` spans three distinct risk domains: **shell language & POSIX process execution**, **statistical history/prediction accuracy under concurrent access (plus untrusted repository playbooks)**, and **inline `ratatui` terminal ergonomics**. The architecture isolates every pure subsystem (`lang`, `predict`, `project`, `complete`, `tui::app`, `tui::render`, `tui::layout`, `config`) behind trait boundaries and data-only state machines so the vast majority of verification executes headlessly in milliseconds without a real TTY, while real POSIX subprocess and pseudo-terminal (`openpty`) integration suites validate actual kernel process-group and terminal behavior (`NFR-7`).

```mermaid
flowchart BT
    L1["Layer 1: Pure Unit & Property Tests<br/>Lexer, parser, expander, normalizer, Markov scoring,<br/>playbook sanitizer, redaction, config & layout math (zero I/O)"]
    L2["Layer 2: Headless SQLite, Playbook & TUI Suites<br/>Temp-dir SQLite WAL concurrency, .shell/commands.toml merge,<br/>bash/zsh import, ratatui TestBackend drawers & modals"]
    L3["Layer 3: Real POSIX Subprocess & PTY E2E<br/>Pipelines, redirections, control flow, builtins,<br/>real openpty interactive prompt handoff & Ctrl+D exit"]
    L4["Layer 4: Interactive Terminal Emulator Manual QA<br/>Real TTY apps (vim, less, htop, ssh), resize feel,<br/>dark/light/tinted terminal legibility"]

    L1 --> L2 --> L3 --> L4
```

---

## 2. Automated Test Suites

Run the full automated test suite and strict Clippy lints:

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

Run the opt-in `100,000`-row release performance & RSS verification benchmark (`NFR-2`, `NFR-6`):

```bash
cargo test --release --test perf_benchmark -- --ignored --nocapture
```

### Suite Inventory

| Suite / Module | Scope & Verified Behaviors | Flagship / Property Tests |
| :--- | :--- | :--- |
| `src/config.rs` (unit) | Layered precedence (`CLI > env > TOML > defaults`), `~/` expansion, `deny_unknown_fields` explicit fail-fast vs. default graceful fallback, regex & numeric bounds validation | `precedence_cli_over_env_over_toml_over_defaults`, `rejects_unknown_toml_fields_on_explicit_config_and_falls_back_on_default`, `validates_bounds_and_extra_redact_regexes` |
| `src/lang/` (unit) | Span-preserving lexing (`|&`, `2>&1`, `<<<`, nested `$(...)`, incomplete quotes/escapes/substitutions), recursive-descent AST parsing (`if`/`for`/`while`, subshells, lists, `&`), multiline completeness detection, POSIX expansion (`~`, `$VAR`, `${VAR:-default}`, `${VAR:+alt}`, `$?`, `$(...)`, unquoted globs vs. quotes/dotfiles) | `lexes_pipes_redirs_quotes_and_nested_substitutions`, `parses_if_for_while_and_subshell`, `detects_multiline_completeness`, `expands_vars_defaults_specials_tilde_and_command_subst`, `expands_globs_respecting_quotes_and_dotfiles` |
| `src/history/` (unit) | Canonical `realpath` symlink unification & upward `.git` detection, `ignorespace` + secret redaction (`Skip` / `Scrub`), owner-only `0700`/`0600` SQLite WAL permissions, deduplicated `local → project → repo → global` `Up` ordering, exit-127 typo exclusion from transitions, concurrent multi-connection WAL writes, idempotent zsh/bash import with secret filtering, age/count retention pruning, decay-floor transition pruning, `unique_commands` resync & lazy prune cadence | `unifies_symlinked_dirs_and_detects_git_root`, `skips_empty_leading_space_and_secrets_in_skip_mode`, `enforces_permissions_dedup_tier_order_and_exit_127_exclusion`, `supports_concurrent_multi_session_wal_writes`, `bash_and_zsh_import_are_idempotent_and_redact_secrets`, `prunes_old_commands_enforces_caps_and_drops_decayed_transitions` |
| `src/project/` (unit) | Strict control-char/ANSI/CR/NUL/BiDi/`..`/absolute-dir rejection, ancestor-to-cwd monorepo `.shell/commands.toml` merging with subdir override precedence, user-global `~/.config/shell/playbooks/*.toml` & `[[transitions]]` loading, workflow entry-step (`steps[0]`) auto-discovery in `Ctrl+R` & cold-start `Down`, editable `PlaybookDocument` atomic round-trip, host-specific path & `--tools` seed filtering, oversized file rejection, workflow sequential & `on_fail` edge compilation | `rejects_ansi_cr_nul_and_bidi_spoofing`, `merges_root_and_subdir_playbooks_and_strips_hostile_entries`, `skips_oversized_playbook_files_safely`, `loads_global_user_playbooks_and_transitions_from_playbooks_dir`, `workflow_entry_step_is_searchable_by_workflow_name_in_fuzzy_and_cold_start_down`, `roundtrips_validated_playbook_atomically_and_rejects_control_chars`, `host_path_and_tool_filters_strip_non_portable_entries` |
| `src/predict/` (unit) | Subcommand/env-prefix/pipeline normalization, normalized pattern generalization across varying arguments, exit-status conditioning (`ok` vs. `failed`), Day-1 project workflow prior victory vs. Day-30 personal habit override | `normalizes_subcommands_env_prefixes_and_pipelines`, `pattern_transition_exit_status_and_scope_precedence_work`, `project_workflow_prior_wins_on_day_1_and_personal_habits_outrank_by_day_30` |
| `src/complete.rs` (unit) | Context-aware completion for builtins, aliases, `$VARS` with longest-common-prefix, and filesystem paths with dotfile gating & space escaping | `completes_builtins_vars_and_paths_with_escaping` |
| `src/tui/` (unit) | `Up`/`Down`/`Esc` exact snapped prefix restoration, multiline Up/Down cursor-before-navigation safety, `Ctrl+G` scope cycling (`auto → local → project → repo → global`), `unicode-width` wide-character truncation, relative age & duration formatting | `up_down_symmetry_preserves_exact_snapped_prefix`, `multiline_up_down_moves_cursor_before_history_or_prediction`, `ctrl_g_cycles_scopes_including_project`, `truncates_wide_unicode_cleanly_within_column_budget` |
| `tests/exec_integration.rs` | Compiled `shell` binary executing pipelines, `|&`, `>`, `>>`, `<<<`, `1>&2`, `if`/`for`/subshell/`$(...)`, temporary vs. exported env vars, exit codes, command-not-found `127` recovery, `history import`/`stats`/`prune`, `--dir` subtree-scoped export & non-TTY `history playbook` check, and cross-machine `history export --seed` piped into `history import --seed -` with host-path stripping & idempotency | `executes_pipelines_redirs_herestrings_and_lists`, `executes_stderr_redirs_and_pipe_stderr`, `executes_if_for_while_subshell_and_command_subst`, `handles_env_assignments_export_aliases_and_exit_codes`, `history_import_and_export_builtins_work_via_cli`, `portable_seed_export_pipes_cleanly_into_remote_history_import_seed`, `export_dir_filter_scopes_strictly_to_subtrees_and_playbook_checks_tty` |
| `tests/tui_headless.rs` | Headless `ratatui::backend::TestBackend` rendering of prompt chrome (cwd, dirty git, bg jobs, duration, exit badge), dimmed ghost autosuggestions (`Alt+Right`/`Right`), `Up`/`Down`/`Tab` inline drawers with left `┃`/`▎` rails, `Ctrl+R` fuzzy modal, `F1` help modal, dedicated `history playbook` TUI editor (add/validate/import-from-history/reorder/unsaved-guard), narrow (`55`) & tiny (`30×8`) resize guards, and zero ANSI-16 color leaks | `renders_prompt_chrome_ghost_suggestion_and_up_down_drawers`, `renders_completion_drawer_fuzzy_modal_help_modal_and_narrow_tiny_guards`, `playbook_editor_tui_supports_add_validate_import_reorder_delete_and_unsaved_guard` |
| `tests/invariants_proptest.rs` | `proptest` fuzzing proving non-panicking lexer/parser/expander/normalizer/sanitizer/highlighter on arbitrary UTF-8, unconditional rejection of ESC/CR/NUL/BiDi payloads, and exact prefix restoration under `Up`/`Down`/`Esc` | `arbitrary_input_never_panics_language_or_highlight`, `sanitizer_always_rejects_control_ansi_and_bidi`, `up_down_esc_always_restores_exact_prefix` |
| `tests/pty_e2e.rs` | Real POSIX `openpty` interactive sessions launching compiled `shell`: command execution + `Ctrl+D` clean exit, `SIGTERM` graceful exit (`143`) with `ICANON`/`ECHO` termios restoration, and `SIGHUP` graceful exit (`129`) with termios restoration & background job `SIGHUP` cleanup (zero orphans) | `interactive_pty_executes_command_and_exits_cleanly_on_ctrl_d`, `interactive_pty_sigterm_exits_cleanly_and_restores_termios`, `interactive_pty_sighup_restores_termios_and_terminates_background_jobs` |
| `tests/concurrency_stress.rs` | Multi-thread (8 simultaneous WAL connections writing, querying `Up`/`Down`/`Ctrl+R`, and pruning concurrently) and real multi-process (8 parallel `shell` OS processes importing, statting, and pruning the same `history.db` simultaneously) stress tests asserting zero `SQLITE_BUSY` errors, zero dropped writes, and `PRAGMA integrity_check == "ok"` | `eight_concurrent_connections_write_query_and_prune_without_errors_or_data_loss`, `eight_simultaneous_shell_os_processes_share_history_db_cleanly` |
| `tests/perf_benchmark.rs` (`#[ignore]`) | Seeds a realistic `100,000`-row SQLite WAL database (`+ >10,000` transitions + `.shell/commands.toml`) and enforces `NFR-2` / `NFR-6` budgets for `Up` prefix/global fallback, `Down` Markov scoring, keystroke highlight + ghost, `Ctrl+R` fuzzy search, cached playbook load, cold startup, and `VmRSS` | `benchmark_100k_history_latency_startup_and_rss` |

---

## 3. Core Invariants

Every implementation, refactor, and bug fix **must** preserve these ten non-negotiable invariants:

1. **Up/Down Navigation Symmetry & Prefix Preservation (`FR-6`, `FR-7`, `FR-9`):** Pressing `Up` from `Editing` (cursor on line 1) snapshots the exact typed prefix `P` and returns only deduplicated history/project candidates matching `P` in `local → project → repo → global` order; stepping `Down` back past index 0 (or pressing `Esc`) must restore the exact original `P` verbatim. Pressing `Down` from `Editing` (cursor on last line) snapshots `P` and returns only prediction/fallback candidates matching `P`; stepping `Up` back past index 0 (or pressing `Esc`) must restore `P` verbatim.
2. **Multiline Cursor Safety (`FR-9`):** On a multi-line input buffer, `Up` must move the cursor up a line (never triggering `HistoryBrowse`) whenever the cursor is not on the first line, and `Down` must move the cursor down a line (never triggering `PredictionBrowse`) whenever the cursor is not on the last line.
3. **Prediction Hygiene, Exit-127 Exclusion & Scope Precedence (`FR-8`, `FR-12`):** Commands with `exit_code == 127` must never appear as `Down`-arrow prediction candidates (while remaining recallable via `Up`). Empty commands, `ignorespace` commands, and skipped secret-bearing commands must never be written to SQLite or influence Markov transition weights. Given equal recency and frequency, a local-directory transition must strictly outrank a repo-only transition, which must strictly outrank a global-only transition; repeated personal transitions must outrank bundled project workflow priors.
4. **Canonical Directory & Multi-Session Durability (`FR-10`, `FR-11`, `NFR-4`):** Executing commands from two symlink-equivalent paths must map to the identical canonical directory key. Concurrent shell processes writing to the same SQLite WAL database must never corrupt the database, drop committed commands, or fail interactive execution.
5. **Idempotent History Import (`FR-13`):** Re-importing the same unchanged bash or zsh history file must produce zero duplicate history rows and zero inflated Markov transition counts, and must apply the exact same secret redaction rules as live interactive commands.
6. **Native TTY Ownership & Signal Isolation (`FR-5`, `NFR-3`):** Every foreground pipeline must run in its own process group owning the controlling terminal (`tcsetpgrp`). Sending `SIGINT` (`Ctrl+C`) or `SIGTSTP` (`Ctrl+Z`) while a foreground job is running must signal only the foreground process group—never killing or suspending the parent `shell`—and terminal ownership must always return to `shell` once the foreground job exits or stops.
7. **Terminal Hygiene & Zero Inline Artifacts (`§3.7`):** Before executing any foreground command, all inline drawer and ghost rows must be cleared cleanly so native scrollback contains only the committed prompt/command line and child output. On normal exit, `Ctrl+D`, `SIGTERM`/`SIGHUP`, or panic, raw mode, bracketed paste, alternate screen, cursor visibility, and original `termios` must be unconditionally restored.
8. **Bounded Latency & Non-Blocking Prompt (`NFR-2`, `NFR-6`):** Slow filesystems, huge Git repositories, or large histories (`100,000+` rows) must never block prompt readiness past the configured Git timeout or cause full-table scans on `Up`/`Down` keystrokes.
9. **Non-Panicking Adversarial Input & Resize Safety (`FR-1`, `§3.7`):** Arbitrary malformed shell syntax, unclosed quotes, invalid UTF-8 bytes, wide Unicode/emoji strings, tiny terminal dimensions (`< 40×10`), and rapid `SIGWINCH` resizes must never panic the lexer, parser, expander, predictor, or TUI renderer.
10. **Untrusted Repository Playbook Isolation & Sanitization (`FR-14`, `NFR-5`):** Loading `.shell/commands.toml` must never execute any command or mutate shell environment variables. Control characters, carriage returns (`\r`), NUL bytes, ANSI escape sequences, and BiDi overrides must never survive sanitization into TUI buffers; oversized files must be rejected safely; and unexecuted playbook entries must never be written into SQLite or leak outside their repository/subdirectory scope.

---

## 4. Manual / Interactive QA Checklist

Run this checklist on a real terminal emulator (e.g., Ghostty, Alacritty, Kitty, GNOME Terminal, tmux) before releases:

- [ ] **Native Interactive PTY Programs:** Launch `vim`, `less`, `htop`, `ssh`, and `agent` directly from `shell`; verify full-screen rendering, mouse/keyboard input, `SIGWINCH` window resizing, and clean return to the inline prompt on exit with native scrollback preserved.
- [ ] **Per-Directory `Up` History & Fallback:** Run distinct commands in `/tmp/dir-a` and `/tmp/dir-b`; verify `Up` in `dir-a` surfaces only `dir-a` commands first (`local` badge) before falling back to `repo` / `global`; type a prefix (e.g., `git `) and verify `Up` filters strictly to that prefix; press `Ctrl+G` to cycle scope filters and `Esc` to restore the exact prefix.
- [ ] **Contextual `Down` Predictions & Exit-Status Awareness:** Execute a repeated sequence (`git status` → `git add ...` → `git commit ...`) in a repository; verify `Down` after `git add other_file.rs` ranks `git commit` high with an explainable hint (`after git add · …% · repo`); verify a failing command (`false` or failing test) shifts predictions relative to a succeeding one, and that a typo (`nonexistent_cmd_xyz`, exit 127) is recallable via `Up` but never suggested via `Down`.
- [ ] **Inline Drawer Hygiene & Multiline Editing:** Open a 6-row inline drawer near the bottom of the terminal, execute a command, and confirm zero stray background bars or blank lines remain in scrollback; write a multi-line `if ...; then ... fi` block and verify `Up`/`Down` move across lines inside the buffer before triggering history/predictions.
- [ ] **Completion, Ghost Text & Modals:** Verify live syntax coloring (valid vs. unknown command), dimmed ghost suggestion acceptance (`Right`/`End`), `Tab` completion drawer for commands/`$VARS`/paths (including filenames with spaces), `Ctrl+R` fuzzy history search modal with scope toggle, and `F1`/`Alt+?` help overlay over dark and light terminal themes.
- [ ] **Job Control & Multi-Session Sync:** Run `sleep 30`, press `Ctrl+Z`, verify `jobs` lists it, resume with `bg` and `fg`, and interrupt with `Ctrl+C` (confirming `shell` survives); open two terminals in the same directory and verify a command run in Tab A immediately appears on `Up` in Tab B.
- [ ] **History Hygiene & Import:** Run a leading-space command (` echo secret`) and a token-bearing command (`API_TOKEN=abc123 env`) and confirm neither appears in history or predictions; run `history import --bash` (or `--zsh`) twice and verify imported commands work without duplicates.
- [ ] **Repository & Global Playbooks + TUI Editor (`history playbook`):** Enter a fresh repository containing `.shell/commands.toml` (plus a monorepo subdir `.shell/commands.toml`) and a user-global `~/.config/shell/playbooks/ops.toml` with zero local history; verify `Up`, `Down` (workflow entry step `start <name>`, sequential steps + `on_fail`), `Ctrl+G` (`project` scope), and `Ctrl+R` (matching workflow names & descriptions) surface sanitized `project`/`playbook`-badged suggestions immediately, that personal runs outrank them over time, that unexecuted entries never leak outside the repo, and that `history playbook` (`a`/`e`/`d`/`i` history picker/`Ctrl+S`) and `history export --project|--seed --dir ...` work cleanly.
- [ ] **Terminal Restoration:** Exit via `exit`, `Ctrl+D`, `SIGTERM`, and `SIGHUP`; verify cursor visibility, echo, and normal terminal state are fully restored.

---

## 5. Planned Test Expansion

High-value verification to add as `shell` matures:

1. **Interactive PTY Job-Control Stress Suite:** Automate `Ctrl+Z` → `jobs` → `bg` → `fg` → `Ctrl+C` sequences inside `openpty` to continuously prove Core Invariant #6 across Linux and macOS.
2. **Visual Snapshot Regression Tests (`insta` + `TestBackend`):** Lock rendered inline drawer and modal layouts across `120×30`, `80×24`, `55×20`, and `40×10` geometries.
3. **Cross-Platform CI Matrix:** Run the full automated suite across `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin` (macOS) in GitHub Actions.
