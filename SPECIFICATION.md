# Specification (What & Why)

> **Status:** v0.1.0 contract — implemented in Rust and verified against the suites in [`TESTING.md`](TESTING.md).

## Document Overview

- **[1. Problem Statement & Motivation](#1-problem-statement--motivation):** Why classic UNIX shells treat history as a flat, backward-only list and miss directory context and workflow sequences.
- **[2. Core Design Principles](#2-core-design-principles):** Five principles governing native TTY fidelity, contextual intelligence, sub-millisecond responsiveness, calm visual design, and pragmatic POSIX scope.
- **[3. Functional Requirements](#3-functional-requirements):** Numbered behavioral contract (`FR-1`–`FR-24`) covering the command language & execution engine, per-directory history & next-command prediction, history hygiene & import, repository-bundled project playbooks, interactive inline TUI, configuration, and UI/UX standards.
- **[4. Non-Functional Requirements](#4-non-functional-requirements):** Measurable latency, native TTY compatibility, durability, privacy, resource footprint, portability, and headless testability targets.
- **[5. Explicit Non-Goals](#5-explicit-non-goals):** Capabilities deliberately excluded from v1 to keep `shell` fast, focused, and maintainable.

---

## 1. Problem Statement & Motivation

Developers spend hours every day repeating directory-specific workflows in a UNIX shell (`git add` → `git commit` → `git push`, `cargo check` → `cargo test`, `docker compose build` → `docker compose up`), yet traditional shells still model command history in ways that fight real workflows:

- **Global history noise & newcomer cold-start:** Pressing `Up` in a Rust repository surfaces unrelated commands last run in `/etc`, a Terraform folder, or a Python project—forcing users to wade through irrelevant entries just to re-run a local command—while newcomers cloning a repository for the first time have *zero* local history and must hunt through READMEs, Makefiles, or tribal knowledge for the team's everyday commands.
- **Backward-only navigation:** Traditional shells treat `Down` at a fresh prompt as a no-op. Even when you have executed the exact same two- or three-step sequence dozens of times in a repository, the shell offers no way to step *forward* into the most likely next command conditioned on what you just ran (and whether it succeeded or failed).
- **Fragile all-or-nothing terminal takeovers:** Modern "TUI shells" often hijack the entire alternate screen and reimplement terminal emulation, breaking native scrollback, terminal copy/paste, or interactive full-screen programs (`vim`, `less`, `htop`, `ssh`), while classic line editors offer only cryptic single-line cycling with no visibility into *why* a candidate was chosen or which scope it came from.

**Thesis:** `shell` is an interactive UNIX shell written in Rust that executes classical bash-like command pipelines natively on the host TTY while upgrading the prompt into a calm, inline `ratatui` interface: pressing `Up` navigates **per-directory history** (prefix-filtered when characters are typed, with badged fallback to repository-bundled playbooks, repository history, and global history), and pressing `Down` navigates **most likely next commands** predicted locally from recent command sequences, directory/repository context, optional team-committed project workflows, and exit status—with sub-millisecond latency and zero external dependencies.

---

## 2. Core Design Principles

1. **Native TTY First, Inline TUI Second:** Commands execute directly against the host terminal with native scrollback and full interactive PTY support (`vim`, `less`, `htop`, `ssh`, colors, progress bars). Rich `ratatui` elements render inline at the prompt and clear cleanly before any foreground command runs—never trapping command output inside a custom terminal emulator.
2. **Symmetric, Predictable Navigation (`Up` = Past, `Down` = Next):** `Up` always recalls what you ran *before* (prioritizing the current directory); `Down` at the prompt always predicts what you are likely to run *next* (conditioned on what you just ran). Both directions honor any already-typed prefix identically and show transparent ranking context.
3. **Offline, Sub-Millisecond Local Intelligence:** Next-command prediction runs purely on local statistical history transitions with zero network calls, zero LLM latency, and zero cloud telemetry—feeling instantaneous on every keystroke.
4. **Calm, Clutter-Free Visual Hierarchy:** Inline drawers, completion menus, and opt-in overlays use a restrained surface-layered palette and crisp left accent rails (`┃`/`▎`) with zero box-drawing visual noise, staying legible across dark, light, and custom-tinted terminal emulators.
5. **Pragmatic Interactive POSIX Scope:** Support the real everyday bash-like command language—pipelines, redirections, environment variables, quoting, globs, command substitution, basic control flow, aliases, and POSIX job control—while deliberately excluding obscure bash scripting corner cases so the shell stays small, fast, and rock-solid.

---

## 3. Functional Requirements

### 3.1 Command Language, Builtins & Process Execution

- **FR-1 (Classical Command Syntax & Execution):** `shell` must parse and execute classical bash-like command lines, including:
  - Simple commands resolved via `PATH`, relative/absolute executable paths, aliases, or built-ins.
  - Pipelines (`|`, `|&`) connecting stdout (or stdout + stderr) across arbitrarily many stages.
  - Redirections: input (`<`), output truncate (`>`), output append (`>>`), stderr (`2>`, `2>>`), fd duplication (`2>&1`, `1>&2`), combined stdout+stderr (`&>`, `&>>`), and here-strings (`<<<`).
  - Command lists and grouping: sequential (`;`), short-circuit boolean (`&&`, `||`), and subshells (`( ... )`).
  - Quoting and escaping: single quotes (`'...'` literal), double quotes (`"..."` with variable/command expansion), and backslash escapes (`\`).
  - Line continuation (`\` at end of line) and multi-line editing for incomplete quotes or compound commands.
- **FR-2 (Variables, Expansions & Globbing):** `shell` must support:
  - Shell and environment variable assignment (`VAR=value`), per-command temporary environment bindings (`FOO=1 BAR=2 cmd`), `export`, and `unset`.
  - Parameter expansion: `$VAR`, `${VAR}`, default/alternate forms (`${VAR:-default}`, `${VAR:+alt}`), and special parameters (`$?` last exit status, `$$` shell PID, `$!` last background PID, `$0`, positional parameters `$1`–`$9`, `$#`, `$@`, `$*`).
  - Tilde expansion (`~`, `~/path`) and pathname globbing (`*`, `?`, `[abc]`, `[a-z]`, `[!a-z]`) outside quotes.
  - Command substitution (`$(...)`, including nested invocations).
- **FR-3 (Basic Control Flow):** `shell` must support interactive-grade control flow constructs, both single-line and multi-line:
  - Conditionals: `if <list>; then <list>; [elif <list>; then <list>;]* [else <list>;] fi`.
  - Loops: `for <name> in <words...>; do <list>; done` and `while <list>; do <list>; done` (with `break` and `continue`).
- **FR-4 (Essential Built-In Commands):** `shell` must provide built-in implementations for:
  - Navigation & environment: `cd` (supporting `-`, `~`, `$OLDPWD`), `pwd`, `export`, `unset`, `set` (minimal POSIX flags such as `-e` / `+e`), `alias`, `unalias`, `source` / `.`.
  - Inspection & scripting primitives: `echo`, `printf`, `type`, `true`, `false`, `test` / `[`, `exit`.
  - Job control & history: `jobs`, `fg`, `bg`, `history` (including `history import`, `history export --project|--seed`, `history playbook`, `history stats`, `history prune [--vacuum]`, and `history search`).
- **FR-5 (Native TTY Execution & POSIX Job Control):**
  - Foreground commands must inherit the real host TTY directly with proper terminal foreground process group ownership (`tcsetpgrp`) so interactive applications (`vim`, `less`, `htop`, `ssh`, `sudo`, TUI programs) work identically to bash/zsh.
  - Background execution (`cmd &`), suspension (`Ctrl+Z` / `SIGTSTP`), interruption (`Ctrl+C` / `SIGINT` delivered only to the foreground process group, never killing the interactive shell), and resumption (`fg`, `bg`, `jobs`) must be supported cleanly.
  - Running `shell -c "<command>"` (or executing piped stdin when non-interactive) must execute commands non-interactively without initializing the TUI and exit with the command's status code.

### 3.2 Dual-Direction Contextual History & Next-Command Prediction

```mermaid
stateDiagram-v2
    [*] --> Editing : prompt ready

    Editing --> HistoryBrowse : Up (cursor on line 1)\nsnapshot prefix P
    Editing --> PredictionBrowse : Down (cursor on last line)\nsnapshot prefix P
    Editing --> CompletionDrawer : Tab
    Editing --> FuzzySearchModal : Ctrl+R
    Editing --> HelpModal : F1 / Alt+?

    HistoryBrowse --> HistoryBrowse : Up (older match) / Ctrl+G (scope)
    HistoryBrowse --> HistoryBrowse : Down (newer match, idx > 0)
    HistoryBrowse --> Editing : Down at idx 0 (restore P)
    HistoryBrowse --> Editing : Esc (restore P) or Type/Edit (commit preview)

    PredictionBrowse --> PredictionBrowse : Down (next rank) / Ctrl+G (scope)
    PredictionBrowse --> PredictionBrowse : Up (prev rank, idx > 0)
    PredictionBrowse --> Editing : Up at idx 0 (restore P)
    PredictionBrowse --> Editing : Esc (restore P) or Type/Edit (commit preview)

    CompletionDrawer --> Editing : Tab/Enter (accept) or Esc/Type
    FuzzySearchModal --> Editing : Enter (insert/run) or Esc
    HelpModal --> Editing : Esc

    Editing --> Executing : Enter (complete command)
    HistoryBrowse --> Executing : Enter (execute preview)
    PredictionBrowse --> Executing : Enter (execute preview)
    Executing --> Editing : command exits\n(record history + transitions)
```

- **FR-6 (Per-Directory Backward History Navigation — `Up`):**
  - *The "Why":* Most shell commands are tightly coupled to a working directory (build scripts, service paths, project tooling). Searching the current directory first eliminates global history clutter while preserving seamless access to commands run elsewhere.
  - *The "What":* When the cursor is on the first line of the prompt composer and the user presses `Up`:
    - `shell` snapshots the current typed input as prefix `P` (which may be empty).
    - It searches **per-directory history** for the current canonical working directory, matching entries whose text starts with `P` (newest first, deduplicated so each distinct command appears once at its most recent execution).
    - Once matching entries in the current directory are exhausted (or if none exist), navigation seamlessly continues into **repository-bundled project commands** (if present, matching subdirectory-scoped entries first then repo-wide entries), then personal **repository-scoped** history (when inside a Git repository), and finally **global** history, with each candidate clearly badged (`local`, `project`, `repo`, or `global`) alongside relative recency (e.g., `2m ago`, `3d ago`) or curated description.
    - Each `Up` press immediately updates the active prompt line with the selected command (so pressing `Enter` executes it directly) and opens/updates a compact inline `ratatui` drawer below the prompt displaying the surrounding candidates.
- **FR-7 (Contextual Next-Command Prediction — `Down`):**
  - *The "Why":* Command-line work follows strong sequential patterns (`git status` → `git add` → `git commit` → `git push`, or `cargo test` failure → `git diff`). Pressing `Down` from the live prompt turns an otherwise unused key into a zero-friction forward workflow navigator.
  - *The "What":*
    - While browsing `HistoryBrowse` (after pressing `Up`), `Down` steps forward toward newer history entries and returns to the snapped live buffer `P` when passing the newest entry.
    - From the live `Editing` state (when the cursor is on the last line of the composer), pressing `Down` snapshots prefix `P` and enters `PredictionBrowse`, listing the **most likely next commands** conditioned on the user's recent executed commands in the current context, filtered to entries starting with `P`.
    - Pressing `Down` repeatedly steps through ranked predictions (#1, #2, #3, …), updating the active prompt line immediately and highlighting the active row in the inline `ratatui` drawer with right-aligned explainable context (such as trigger context, confidence percentage, and scope badge, e.g., `after git add · 68% · repo`, or `project · pre-commit` for repository-bundled workflow transitions).
    - Pressing `Up` from rank #1 in `PredictionBrowse` returns cleanly to the live buffer `P` (and a subsequent `Up` transitions into `HistoryBrowse`).
    - If no sequential transition matches prefix `P` (e.g., cold start or rare prefix), `PredictionBrowse` falls back gracefully to repository-bundled project commands (when present) and frequency-and-recency-ranked commands matching `P` in the current directory/repo/global scope, labeling them clearly as project or frequency fallbacks rather than personal transition predictions.
- **FR-8 (Multi-Signal Local Prediction Model):**
  - *The "Why":* Pure exact-string bigrams fail whenever arguments vary (`git add src/a.rs` vs. `git add src/b.rs`) or when the next step depends on whether the previous command succeeded or failed.
  - *The "What":* The local predictor must score candidate next commands using combined signals computed strictly from local history plus optional repository-bundled workflow priors:
    1. **Variable-order sequence context:** Recent 1- to 3-command suffix of the active session (with backoff from trigram → bigram → unigram).
    2. **Exact + normalized pattern matching:** Combines exact previous command transitions (e.g., `cargo build` → `cargo test`) with normalized command-head/subcommand transitions (e.g., `git add <args>` → `git commit ...`), so varying file arguments still trigger accurate next-command predictions.
    3. **Hierarchical scope weighting:** Prioritizes transitions observed in the **current canonical directory**, backed off to the **current Git repository root**, backed off to **global** history, alongside a low-weight, non-decaying **project workflow prior** (`FR-14`) so newcomers benefit immediately while repeated personal habits naturally outrank bundled defaults.
    4. **Recency decay & exit-status conditioning:** Applies exponential time decay so current habits outweigh stale ones, and distinguishes previous-command **success (`exit == 0`)** vs. **failure (`exit != 0`)** when ranking the next step.
- **FR-9 (Scope Filtering, Multiline Safety & Edit Commitment):**
  - Inside either `HistoryBrowse` or `PredictionBrowse`, pressing `Ctrl+G` cycles the active scope filter (`auto` → `local` → `project` → `repo` → `global` → `auto`, omitting `project` when no project playbook applies), updating the inline drawer immediately.
  - On multi-line input buffers, `Up` moves the cursor up a visual line until on the first line (only then entering `HistoryBrowse`), and `Down` moves the cursor down a visual line until on the last line (only then stepping forward or entering `PredictionBrowse`).
  - Typing any character, pasting, or editing immediately commits the currently previewed command as the live buffer and dismisses the drawer; pressing `Esc` cancels navigation and restores the exact snapped prefix `P`.

### 3.3 History Persistence, Multi-Session Sync, Hygiene & Import

- **FR-10 (Persistent, Concurrent Multi-Session History & Bounded Retention):**
  - Every interactive execution (command text, canonical working directory, detected Git repository root if any, session identifier, UTC timestamp, exit status, and duration) must be persisted locally in a crash-safe, concurrent-access store so multiple open terminal tabs/windows in the same directory share new history entries and prediction transitions automatically without lock errors or file corruption.
  - Up-arrow history browsing deduplicates repeated commands (surfacing the most recent timestamp), while the underlying execution log retains every occurrence so Markov transition frequencies remain accurate.
  - On-disk storage must stay bounded over multi-year usage via configurable retention limits (default `max_commands = 100_000`, `max_age_days = 365`, `0` = unlimited), exponential decay-floor pruning of stale transitions whose decayed weight falls below `min_transition_weight` (default `0.01`, plus hard `max_transitions = 200_000` cap), lazy periodic maintenance (at most once per 24 hours or 1,000 recorded commands) with incremental page reclamation, and explicit `history stats` and `history prune [--vacuum]` builtins.
- **FR-11 (Directory Canonicalization & Git Root Detection):**
  - Working directories recorded for history and prediction must be canonicalized (resolving symlinks) so accessing the same project via a symlinked path shares the same directory history.
  - When inside a Git repository, `shell` must detect the canonical repository root automatically (without stalling the prompt on large trees) to power the `dir > repo > global` hierarchy.
- **FR-12 (History Hygiene, Typo Suppression & Secret Redaction):**
  - Commands prefixed with leading whitespace (`ignorespace`) and empty/whitespace-only lines must not be persisted to history or transition statistics.
  - Commands exiting with status `127` ("command not found") must be excluded from **next-command prediction candidates** (`Down`) so typos are never suggested as workflows, while still remaining immediately recallable via `Up` so users can fix a typo on the spot.
  - Obvious inline secret assignments (such as `*_TOKEN=...`, `*_SECRET=...`, `*_KEY=...`, `*_PASSWORD=...`, or bearer authorization headers) must be detected and either skipped or scrubbed before persistence so credentials do not leak into history or predictions.
- **FR-13 (Cold-Start History & Portable Seed Import):**
  - Provide a one-shot `history import` subcommand (`--bash [path]`, `--zsh [path]`, and `--seed [path|-]` for stdin piping over SSH) that parses standard bash/zsh history files or sanitized portable seed TOML bundles into global history and global transition statistics, eliminating the day-one cold-start gap on new machines while preserving strict idempotency if re-run.

### 3.4 Repository-Bundled & User-Global Command Playbooks

- **FR-14 (Declarative Project & User-Global Command Playbooks):**
  - *The "Why":* Newcomers joining a project start with an empty per-directory history, and developers logging into a fresh SSH machine lack their everyday global toolkits (`git`, `docker`, `systemctl`, `tmux`). Committing lightweight declarative TOML playbooks—either inside a repository or in user dotfiles—delivers instant curated commands and workflows through `Up`, `Down`, and `Ctrl+R` without risky auto-execution.
  - *The "What":*
    - **Repository Playbooks:** When entering a directory, `shell` automatically discovers and loads read-only declarative `.shell/commands.toml` playbooks merged along the path from the Git repository root down to the current working directory (or only the current directory when outside a Git repo), with nearer subdirectory playbooks taking precedence over ancestor files.
    - **User-Global Playbooks:** `shell` additionally loads optional read-only `*.toml` role/toolkit playbooks from `$XDG_CONFIG_HOME/shell/playbooks/` (default `~/.config/shell/playbooks/`, badged `playbook`) at the lowest priority tier (below personal history and repo `project` playbooks) so portable dotfiles toolkits work cleanly on fresh SSH hosts.
    - Playbooks share one unified TOML format supporting **curated standalone commands** (`[[commands]]`), **curated workflow sequences** (`[[workflows]]`, whose entry step `steps[0]` is also automatically exposed as a discoverable `start <name> (<N> steps)` entry in `Up`, cold-start `Down`, and `Ctrl+R` searchable by workflow name), and **portable weighted transitions** (`[[transitions]]`) that seed `Down`-arrow next-command transitions with a fixed low-weight prior.
    - Bundled entries are strictly **read-only suggestions**—never auto-executed on `cd`, never modifying environment variables, never persisted into the user's personal history until explicitly run, clearly badged (`project` or `playbook`), and strictly sanitized against control characters, terminal escape sequences, and oversized payloads.
    - Personal history always outranks bundled entries in `Up`, and repeated personal command sequences naturally outrank bundled workflow priors in `Down`.
- **FR-15 (Playbook Authoring, Interactive TUI Editor & Portable SSH Seed Export):**
  - Provide `history export --project [--dir <path>]... [--min-count <N>] [--out <path>]` to generate a starter `.shell/commands.toml` from already secret-redacted repository or subdirectory-subtree history and frequent 2–3 step sequences.
  - Provide `history export --seed [--dir <path>]... [--tools a,b,c] [--since <days>] [--min-count <N>] [--include-host-paths] [--out <path>]` to emit a filtered, portable, host-path-stripped TOML seed (optionally restricted to commands recorded under specific canonical directory subtrees) ready to either save into `~/.config/shell/playbooks/` or pipe directly over SSH into `shell -c "history import --seed -"`.
  - Provide an interactive full-screen TUI playbook editor (`history playbook [path | --global <name>]`) with `Commands` / `Workflows` / `Transitions` tabs, add/edit/delete/reorder controls, an in-TUI history import picker (filter + multi-select from SQLite history), live sanitizer validation, atomic file saves, and unsaved-changes quit confirmation.

### 3.5 Interactive Inline TUI, Completion & Modals

- **FR-16 (Inline Prompt Chrome & Composer):**
  - Render the prompt and input area inside a `ratatui` inline viewport directly at the current terminal cursor position (leaving all previous command output untouched in native terminal scrollback).
  - Prompt metadata displays: `~`-shortened working directory, Git branch and dirty indicator (computed asynchronously / with tight time bounds so huge repositories never block typing), last command non-zero exit badge, last command execution duration (when above a configurable threshold, e.g., `>= 2s`), active background job count (when `> 0`), and the prompt symbol (default `$` for normal users, `#` for root, configurable via `[prompt] symbol`).
  - The composer supports full cursor movement (`Left`/`Right`, `Home`/`End`, word-jump `Ctrl+Left`/`Ctrl+Right` or `Alt+B`/`Alt+F`), kill/yank (`Ctrl+U`, `Ctrl+K`, `Ctrl+W`, `Ctrl+A`, `Ctrl+E`), bracketed paste (preserving pasted newlines without premature execution), and explicit newline insertion (`Shift+Enter`, `Alt+Enter`, or `Ctrl+J`).
- **FR-17 (Live Syntax Highlighting & Dimmed Ghost Autosuggestion):**
  - While typing, the composer highlights shell syntax in real time using the semantic palette: valid executable/builtin/alias commands vs. unrecognized command heads, quoted strings, environment variables, pipes/operators, redirections, and comments.
  - When the cursor is at the end of the line in `Editing` mode and a strong matching candidate exists (from history prefix, project playbook, or top prediction), display the unmatched suffix as a subtle dimmed inline ghost suggestion; pressing `Right` or `End` accepts the full ghost suggestion (and `Alt+Right` / `Alt+F` accepts the next word).
- **FR-18 (Context-Aware Inline Tab Completion):**
  - Pressing `Tab` computes completions appropriate to the cursor's syntactic position:
    - **Command position:** builtins, aliases, executables on `$PATH`, and executable relative paths.
    - **Variable position (`$...` / `${...}`):** active shell and environment variable names.
    - **Argument / redirection position:** filesystem paths (supporting `~`, hidden dotfiles when prefixed with `.`, directory trailing `/`, and safe quoting of spaces/special characters).
  - A single unambiguous match inserts immediately; multiple matches insert the longest common prefix and open the inline `ratatui` completion drawer (navigable via `Tab`, `Shift+Tab`, and arrow keys, dismissed on `Esc`).
- **FR-19 (Interactive Fuzzy History Modal — `Ctrl+R`):**
  - Pressing `Ctrl+R` opens a responsive overlay/modal for live fuzzy search across command history and active repository-bundled project commands (matching both command text and curated descriptions), supporting incremental query typing, `Ctrl+G` scope cycling (`local` / `project` / `repo` / `global`), result preview with directory/timestamp/description/exit-status metadata, `Enter` to insert or execute, and `Esc` to cancel back to the original buffer.
- **FR-20 (Categorized Help Overlay — `F1` / `Alt+?`):**
  - Provide an on-demand scrollable help modal documenting keybindings, Up/Down history & prediction controls, scope toggling, project playbooks, and built-in commands without polluting terminal scrollback (`Esc` closes).

### 3.6 Configuration & Startup Lifecycle

- **FR-21 (Layered Configuration Precedence):** Resolve settings in strict descending precedence: CLI flags > environment variables (`SHELL_*`) > optional user TOML configuration (`$XDG_CONFIG_HOME/shell/config.toml` or `~/.config/shell/config.toml`) > built-in defaults.
- **FR-22 (Configurable Parameters):** Allow users to configure history/retention/prediction behavior (`db_path`, `ignorespace`, `suppress_exit_127_predictions`, `redact_mode`, `extra_redact_patterns`, `max_commands`, `max_age_days`, `max_transitions`, `min_transition_weight`, `auto_prune`, prediction recency half-life, scope/mode weights, ghost confidence), project & global playbook behavior (`enabled`, `max_file_bytes`, `max_entries`, `prior_weight`, `global_playbooks_enabled`, `global_playbooks_dir`), prompt modules (`git_status`, `git_timeout_ms`, `duration_threshold_ms`, `symbol`), and UI toggles (`max_drawer_rows`, `syntax_highlighting`, `ghost_autosuggest`, `show_prediction_hints`).
- **FR-23 (Optional Startup RC Script):** On interactive startup (unless suppressed via `--no-rc`), execute an optional user startup script (`~/.config/shell/rc`, or configured path) using `shell`'s own parser/evaluator so users can define `export`s, `alias`es, and `PATH` updates cleanly. Startup errors in the RC script must emit clear diagnostics without preventing the interactive prompt from launching.
- **FR-24 (CLI Entrypoints):** Support standard shell invocation flags: interactive launch (default), `-c <command>` non-interactive execution, `--config <path>`, `--no-rc`, `--ephemeral` (in-memory session without recording history), `--version`, and `--help`.

### 3.7 UI/UX Standards & Guidelines

- **Zero-Line Surface-Layered Aesthetic:** Follow the calm obsidian/charcoal true-color surface hierarchy established across sibling tools (`BG_SURFACE` elevated inline drawers and modals, `BG_ROW_FOCUS` / `BG_ROW_IDLE` row highlights, crisp `┃`/`▎` left accent rails, semantic syntax colors, and zero box-drawing cages or raw ANSI 16-color leaks), while respecting the user's native terminal background for scrollback and command output.
- **Inline Viewport Discipline & Zero Ghost Artifacts:** Before spawning any foreground command, clear the inline drawer/ghost chrome cleanly and commit a crisp one-line executed prompt header to scrollback so command output starts cleanly on a new line with zero stray escape sequences or leftover drawer rows.
- **Responsive Degradation:** Inline drawers and overlays must adapt cleanly to terminal resize (`SIGWINCH`), truncate long commands and right-aligned metadata safely using Unicode display cell widths (`unicode-width`), gracefully drop secondary metadata columns on narrow terminals (`< 60` cols), and avoid panicking down to tiny viewports (`40×10` or smaller).
- **Terminal Hygiene:** Raw mode, bracketed paste, cursor visibility, and terminal process group ownership must always be restored cleanly on normal exit, `EOF` (`Ctrl+D`), signal termination (`SIGTERM`/`SIGHUP`), or panic.

---

## 4. Non-Functional Requirements

- **NFR-1 (Platform & Packaging):** Implemented in **Rust** as a single self-contained native binary with zero external runtime or daemon dependencies. First-class support for **Linux (`x86_64` and `aarch64`)** and POSIX portability for **macOS**.
- **NFR-2 (Interactive Latency Budget):**
  - Keystroke-to-render latency in the inline composer (including live syntax highlighting and ghost suggestion lookup) must stay under **16 ms** on typical local histories (up to 100,000 recorded commands).
  - `Up` (per-directory prefix search) and `Down` (multi-signal Markov prediction) query + drawer render must complete in **< 25 ms** (p99) with zero disk-sync stalls on the UI thread.
  - Prompt readiness must never block indefinitely on slow filesystems or huge Git repositories (Git status inspection bounded by a strict timeout, e.g., `<= 50 ms` or updated asynchronously).
- **NFR-3 (Native Terminal & PTY Fidelity):** Foreground interactive programs (`vim`, `less`, `htop`, `ssh`, `tmux`, `agent`) must receive unobstructed stdin/stdout/stderr TTY control, accurate `SIGWINCH` delivery, and proper `SIGINT`/`SIGTSTP` job-control signals.
- **NFR-4 (Data Integrity & Multi-Session Safety):** History and transition storage must survive sudden terminal closures (`SIGHUP`), power loss, and concurrent writes from multiple simultaneous shell sessions without database corruption or lost prior history.
- **NFR-5 (Privacy & Security Boundary):** Zero network calls and zero telemetry. History storage directories and files must use owner-only permissions (`0700` / `0600`). Secret redaction (`FR-12`) must run prior to disk persistence. Repository-bundled `.shell/commands.toml` files (`FR-14`) must be treated as untrusted read-only data: zero auto-execution, strict sanitization of control characters and ANSI escape sequences, and strict file-size/entry caps.
- **NFR-6 (Resource & Storage Footprint):** Idle interactive shell resident memory (excluding child processes) should stay under **25 MiB**, inline drawer/modal rendering must bound memory strictly regardless of total history size, and on-disk history storage must stay bounded over long-term daily use via configurable retention caps, decay-floor transition pruning, and incremental SQLite page reclamation.
- **NFR-7 (Deterministic Headless Testability):** Lexing, parsing, expansion, pipeline/redirection execution, POSIX builtins, Markov transition scoring, per-directory/repo/global history queries, project playbook merging/sanitization, secret redaction, history import, and `ratatui` inline/modal state & rendering must all be testable deterministically under `cargo test` without requiring a real human TTY.

---

## 5. Explicit Non-Goals

To keep `shell` focused, responsive, and maintainable in v1, the following are **deliberately out of scope**:

- **Full Bash Scripting Parity:** Bash-specific arrays, associative arrays, `[[ ... ]]` extended tests, process substitution (`<(...)` / `>(...)`), arithmetic expansion (`$((...))`), `case`/`esac`, shell function definitions, `shopt`, coprocesses, and executing arbitrary `.bashrc` or bash-completion scripts are excluded from v1. (Scripts needing full bash semantics should declare `#!/usr/bin/env bash`.)
- **Embedded Terminal Emulator / Alternate-Screen Output Multiplexer:** `shell` will not implement a VT100/xterm emulator or capture all command output into alternate-screen cards (preserving native terminal scrollback and zero-overhead interactive PTY compatibility).
- **LLM / Cloud-Backed Command Generation:** Next-command prediction is strictly local, offline, and statistical; integrating remote APIs or LLM inference is out of scope.
- **Structured Data Pipelines (Nushell / PowerShell Object Streams):** Pipelines remain standard UNIX byte streams (`stdin`/`stdout`/`stderr`) for universal interoperability with standard POSIX tools.
- **Windows Native Support:** Windows (`cmd.exe` / PowerShell / ConPTY) is out of scope; `shell` targets POSIX Unix (Linux and macOS).
- **Login Shell Replacement Guarantees in v1:** While `shell` can be launched interactively as a user's daily terminal shell, strict `/etc/profile` POSIX login-shell compatibility and PAM/chsh system-shell certification are deferred beyond v1.
