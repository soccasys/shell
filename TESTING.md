# Testing Strategy & Test Plan

> **Status:** Planned v1.0 verification strategy (greenfield — pre-implementation). Test modules and suites listed below represent the target verification architecture and will be populated with verified runnable inventories as implementation lands.

## 1. Testing Strategy

`shell` spans three distinct risk domains: **shell language & POSIX process execution**, **statistical history/prediction accuracy under concurrent access (plus untrusted repository playbooks)**, and **inline `ratatui` terminal ergonomics**. The architecture isolates every pure subsystem (`lang`, `predict`, `project`, `complete`, `tui::app`, `tui::render`, `tui::layout`, `config`) behind trait boundaries and data-only state machines so the vast majority of verification executes headlessly in milliseconds without a real TTY, while real POSIX subprocess and pseudo-terminal (PTY) integration suites validate actual kernel process-group and terminal behavior (`NFR-7`).

```mermaid
flowchart BT
    L1["Layer 1: Pure Unit & Property Tests (planned)<br/>Lexer, parser, expander, normalizer, Markov scoring,<br/>playbook sanitizer, redaction, config & layout math (zero I/O)"]
    L2["Layer 2: Headless SQLite, Playbook & TUI Suites (planned)<br/>Temp-dir SQLite WAL concurrency, .shell/commands.toml merge,<br/>bash/zsh import, ratatui TestBackend drawers & modals"]
    L3["Layer 3: Real POSIX Subprocess & PTY E2E (planned)<br/>Pipelines, redirections, job control, SIGINT/SIGTSTP,<br/>interactive PTY prompt handoff & scrollback hygiene"]
    L4["Layer 4: Interactive Terminal Emulator Manual QA<br/>Real TTY apps (vim, less, htop, ssh), resize feel,<br/>dark/light/tinted terminal legibility"]

    L1 --> L2 --> L3 --> L4
```

### Planned Verification Layers

- **Layer 1 — Pure Unit & Property Tests:** Deterministic, zero-I/O checks covering lexing/quoting/escaping, AST parsing, multiline completeness, POSIX expansion order, command-head normalization, exact mathematical invariants of the Markov scorer (decay monotonicity, scope precedence, Day-1 project workflow prior vs. Day-30 personal habit override, exit-status conditioning, cold-start fallback), `.shell/commands.toml` control-char/ANSI/BiDi sanitization, secret redaction patterns, and responsive layout/Unicode-width truncation.
- **Layer 2 — Headless Persistence, Playbook & `TestBackend` TUI Suites:** Temp-directory SQLite WAL tests (multi-connection concurrent writes, canonical symlink directory unification, exit-127 typo suppression, idempotent bash/zsh history import), ancestor-to-cwd `.shell/commands.toml` monorepo merging, size/entry cap rejection, `history export --project` secret-free generation, and headless `ratatui::backend::TestBackend` rendering tests verifying the full `PromptApp` state machine (`Editing` ↔ `HistoryBrowse` ↔ `PredictionBrowse` ↔ `CompletionDrawer` ↔ `FuzzySearchModal` ↔ `HelpModal`), `Ctrl+G` scope cycling (`local` / `project` / `repo` / `global`), multiline Up/Down cursor safety, responsive width breakpoints (`>= 100`, `80`, `< 60`, `40×10`), and zero raw ANSI 16-color leaks.
- **Layer 3 — Real POSIX Execution & PTY Integration Suites:** Run the compiled `shell` binary both non-interactively (`shell -c ...`) and attached to a real POSIX pseudo-terminal (`openpty`) to verify pipeline exit codes, fd redirections (`2>&1`, `&>`, `<<<`), builtins (`cd`, `export`, `alias`, `source`, `test`), `if`/`for`/`while` execution, background jobs (`&`, `jobs`, `fg`, `bg`), `Ctrl+C`/`Ctrl+Z` process-group signal routing, clean pre-execution viewport clearing, and terminal `termios` restoration on exit/signal.

*(Automated test commands and the verified suite inventory table will be added here once the Cargo project and initial test suites exist.)*

---

## 2. Core Invariants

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

## 3. Manual / Interactive QA Checklist

Run this checklist on a real terminal emulator (e.g., Ghostty, Alacritty, Kitty, GNOME Terminal, tmux) before releases:

- [ ] **Native Interactive PTY Programs:** Launch `vim`, `less`, `htop`, `ssh`, and `agent` directly from `shell`; verify full-screen rendering, mouse/keyboard input, `SIGWINCH` window resizing, and clean return to the inline prompt on exit with native scrollback preserved.
- [ ] **Per-Directory `Up` History & Fallback:** Run distinct commands in `/tmp/dir-a` and `/tmp/dir-b`; verify `Up` in `dir-a` surfaces only `dir-a` commands first (`local` badge) before falling back to `repo` / `global`; type a prefix (e.g., `git `) and verify `Up` filters strictly to that prefix; press `Ctrl+G` to cycle scope filters and `Esc` to restore the exact prefix.
- [ ] **Contextual `Down` Predictions & Exit-Status Awareness:** Execute a repeated sequence (`git status` → `git add ...` → `git commit ...`) in a repository; verify `Down` after `git add other_file.rs` ranks `git commit` high with an explainable hint (`after git add · …% · repo`); verify a failing command (`false` or failing test) shifts predictions relative to a succeeding one, and that a typo (`nonexistent_cmd_xyz`, exit 127) is recallable via `Up` but never suggested via `Down`.
- [ ] **Inline Drawer Hygiene & Multiline Editing:** Open a 6-row inline drawer near the bottom of the terminal, execute a command, and confirm zero stray background bars or blank lines remain in scrollback; write a multi-line `if ...; then ... fi` block and verify `Up`/`Down` move across lines inside the buffer before triggering history/predictions.
- [ ] **Completion, Ghost Text & Modals:** Verify live syntax coloring (valid vs. unknown command), dimmed ghost suggestion acceptance (`Right`/`End`), `Tab` completion drawer for commands/`$VARS`/paths (including filenames with spaces), `Ctrl+R` fuzzy history search modal with scope toggle, and `F1`/`Alt+?` help overlay over dark and light terminal themes.
- [ ] **Job Control & Multi-Session Sync:** Run `sleep 30`, press `Ctrl+Z`, verify `jobs` lists it, resume with `bg` and `fg`, and interrupt with `Ctrl+C` (confirming `shell` survives); open two terminals in the same directory and verify a command run in Tab A immediately appears on `Up` in Tab B.
- [ ] **History Hygiene & Import:** Run a leading-space command (` echo secret`) and a token-bearing command (`API_TOKEN=abc123 env`) and confirm neither appears in history or predictions; run `history import --bash` (or `--zsh`) twice and verify imported commands work without duplicates.
- [ ] **Repository-Bundled Project Playbooks (`.shell/commands.toml`):** Enter a fresh repository containing `.shell/commands.toml` (plus a monorepo subdir `.shell/commands.toml`) with zero local history; verify `Up`, `Down` (workflow steps + `on_fail`), `Ctrl+G` (`project` scope), and `Ctrl+R` (matching descriptions) surface sanitized `project`-badged suggestions immediately, that personal runs outrank them over time, that unexecuted entries never leak outside the repo, and that `history export --project` emits clean, secret-free TOML.
- [ ] **Terminal Restoration:** Exit via `exit`, `Ctrl+D`, `SIGTERM`, and `SIGHUP`; verify cursor visibility, echo, and normal terminal state are fully restored.

---

## 4. Planned Test Expansion

High-value automated verification to build alongside and after the v1 core suites:

1. **Property-Based Fuzzing (`proptest`):**
   - Fuzz the lexer, parser, and word expander with arbitrary ASCII/UTF-8 strings, nested quotes, redirections, and control-flow fragments to enforce Core Invariant #9.
   - Fuzz `PromptApp` keystroke sequences (`Up`, `Down`, `Ctrl+G`, `Esc`, `Tab`, edits, resizes) to prove Core Invariant #1 (exact prefix restoration and navigation symmetry) across arbitrary state transitions.
   - Fuzz `normalize_command` and Markov scoring updates to verify probability normalization ($0 \le P \le 1$), decay monotonicity, and scope dominance (Core Invariant #3).
2. **Visual Snapshot Regression Tests (`insta` + `TestBackend`):** Capture rendered inline viewport and modal buffer snapshots across `120×30`, `80×24`, `55×20` (narrow), and `40×10` (tiny) geometries to catch layout or accent-rail regressions automatically.
3. **Latency Benchmarks (`criterion`):** Benchmark `Up` prefix search, `Down` multi-signal Markov scoring, and live syntax highlighting against a seeded `100,000`-row SQLite WAL database to continuously enforce `NFR-2` (`< 16 ms` keystroke, `< 25 ms` p99 query+render).
4. **Cross-Platform CI Matrix:** Run Layers 1–3 across `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, and `aarch64-apple-darwin` (macOS) to guarantee POSIX portability (`NFR-1`).
