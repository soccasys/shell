# `shell`

`shell` is an interactive UNIX shell written in Rust that pairs classical bash-like command execution on the native host TTY with a calm, inline `ratatui` interface for **per-directory history** (`Up`), **contextual next-command prediction** (`Down`), and **repository-bundled project playbooks** (`.shell/commands.toml`).

## Highlights

- **Native TTY + Inline `ratatui` UX:** Runs commands directly on the host terminal with native scrollback and full interactive PTY support (`vim`, `less`, `htop`, `ssh`), rendering inline prompt chrome, live syntax highlighting, ghost autosuggestions, and candidate drawers cleanly at the cursor.
- **Per-Directory Prefix History (`Up`):** Navigates backward through history scoped to the current canonical directory first, honoring any already-typed prefix and seamlessly falling back to repository-bundled project commands, repository history, and global history with clear scope badges (`local` / `project` / `repo` / `global`).
- **Local Next-Command Prediction (`Down`):** Steps forward from the live prompt into the most likely next commands based on recent command sequences, normalized command-head patterns, directory/repository context, optional team-committed project workflows, recency decay, and previous exit status—offline and sub-millisecond.
- **Repository-Bundled Project Playbooks (`.shell/commands.toml`):** Lets teams commit curated, read-only commands and multi-step workflows (with monorepo subdirectory merging and a `history export --project` generator) so newcomers immediately benefit from shared project knowledge without auto-execution risk.
- **Classical Bash-Like Command Language:** Pipelines (`|`, `|&`), redirections (`<`, `>`, `>>`, `2>`, `2>&1`, `&>`, `<<<`), lists (`&&`, `||`, `;`), subshells, quoting, globs, environment/shell variables, `$(...)` command substitution, basic control flow (`if`/`for`/`while`), aliases, builtins, and POSIX job control (`&`, `Ctrl+Z`, `fg`, `bg`, `jobs`).
- **Practical Daily-Driver Ergonomics:** Context-aware inline `Tab` completion, `Ctrl+R` fuzzy history search modal, `F1`/`Alt+?` help overlay, concurrent SQLite WAL multi-session history, secret redaction, exit-127 typo suppression in predictions, and one-shot `history import` from bash/zsh.

## Quick Start

### Prerequisites

- Rust toolchain (`rustc` / `cargo` supporting Rust 2024 edition)
- POSIX Unix OS (Linux `x86_64`/`aarch64` primary; macOS supported)
- Optional: `git` on `PATH` for prompt dirty-state checks

### Build & Run

```bash
cargo build --release
./target/release/shell
```

### Run Tests & Lints

```bash
cargo test
cargo clippy --all-targets -- -D warnings
```

## Usage Reference

### CLI Options

```bash
shell                              # Launch interactive shell
shell -c "echo hi | tr a-z A-Z"    # Non-interactive command execution
shell --ephemeral                  # In-memory session (no history written)
shell --no-rc                      # Skip ~/.config/shell/rc
shell --config /path/config.toml   # Explicit TOML config file
shell --history-db /path/hist.db   # Custom SQLite history database path
```

### Key Interactive Shortcuts

- **`Up` / `Down`:** Walk per-directory prefix history (`Up`) or predicted next commands (`Down`); inside multi-line input, moves across lines before triggering navigation.
- **`Ctrl+G`:** Cycle active drawer/modal scope filter (`auto` → `local` → `project` → `repo` → `global`).
- **`Right` / `End` (or `Alt+Right` / `Alt+F`):** Accept dimmed inline ghost autosuggestion (full or next word).
- **`Tab` / `Shift+Tab`:** Context-aware completion for commands, `$VARS`, and filesystem paths.
- **`Ctrl+R`:** Interactive fuzzy search across personal history and active `.shell/commands.toml` playbooks.
- **`F1` / `Alt+?`:** Scrollable categorized help modal (`Esc` closes).
- **`Shift+Enter` / `Alt+Enter` / `Ctrl+J`:** Insert literal newline for multiline editing.
- **`Ctrl+C` / `Ctrl+D`:** Clear prompt / exit on empty prompt.

### Built-In Playbook & History Commands

```bash
history 30                         # Print recent history entries
history stats                      # Show row counts, DB + WAL disk usage, and last prune time
history prune [--vacuum]           # Prune expired/excess rows and decayed transitions (opt. VACUUM)
history import --bash              # Idempotently import ~/.bash_history
history import --zsh               # Idempotently import ~/.zsh_history
history import --seed [path|-]     # Idempotently import portable TOML seed (supports stdin `-`)
history export --project [--dir <subpath>] [--out .shell/commands.toml]
history playbook [path | --global <name>]   # Interactive TUI editor for repo or global playbooks
# Transfer filtered portable habits (optionally scoped to specific dir subtrees) to a new SSH host:
history export --seed --dir ~/projects/infra --tools git,docker,systemctl,kubectl --since 90d \
  | ssh newbox 'shell -c "history import --seed -"'
```

### Configuration Locations

- TOML config: `$XDG_CONFIG_HOME/shell/config.toml` (default `~/.config/shell/config.toml`)
- Optional interactive startup script: `~/.config/shell/rc`
- User-level global playbooks: `$XDG_CONFIG_HOME/shell/playbooks/*.toml` (default `~/.config/shell/playbooks/*.toml`)
- History database (`0700`/`0600`): `$XDG_STATE_HOME/shell/history.db` (default `~/.local/state/shell/history.db`)
- Repository playbooks: `<repo-root>/.shell/commands.toml` (and optional nested `<subdir>/.shell/commands.toml`)

## Documentation

- [`SPECIFICATION.md`](SPECIFICATION.md) — Product motivation, design principles, functional requirements (`FR-1`–`FR-24`), non-functional requirements, and explicit non-goals.
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — Layered architecture, POSIX execution & job-control pipeline, SQLite WAL schema, repository-bundled playbook discovery & sanitization, multi-signal Markov scoring equations, inline `ratatui` visual contract, and configuration schema.
- [`TESTING.md`](TESTING.md) — Verification pyramid, automated test suites, ten non-negotiable Core Invariants, manual terminal QA checklist, and planned test expansion.

## Project Layout

```text
.
├── .github/
│   └── workflows/
│       ├── ci.yml                 # Linux & macOS CI: cargo test --locked, clippy -D warnings
│       └── release.yml            # Tagged v* builds (Linux x86_64/aarch64, macOS arm64), SHA256SUMS, draft Release
├── .shell/
│   └── commands.toml              # Dogfooded project playbook for this repo
├── skills/
│   └── shell-playbook/            # Reusable LLM skill for authoring/auditing shell playbooks
├── Cargo.toml
├── LICENSE
├── src/
│   ├── main.rs                    # CLI dispatch, -c/script/stdin modes, interactive REPL loop
│   ├── lib.rs                     # Public library exports
│   ├── config.rs                  # Layered config (CLI > env > TOML > defaults) & validation
│   ├── complete.rs                # Context-aware Tab completion (PATH, builtins, aliases, $VARS, paths)
│   ├── lang/
│   │   ├── mod.rs                 # Language frontend exports
│   │   ├── ast.rs                 # Program/Pipeline/Command/Redir AST types
│   │   ├── lexer.rs               # Span-preserving error-tolerant lexer
│   │   ├── parser.rs              # Recursive-descent parser & multiline completeness check
│   │   └── expand.rs              # Aliases, ~, $VAR/${VAR:-...}, $(...), globs, quote removal
│   ├── exec/
│   │   ├── mod.rs                 # Execution exports
│   │   ├── runner.rs              # POSIX fork/exec/pipes/redirs/subshells/control flow
│   │   ├── builtins.rs            # cd, export, alias, test, jobs/fg/bg, history import/export, etc.
│   │   ├── jobs.rs                # Background & stopped job table + non-blocking reaping
│   │   └── signals.rs             # Controlling-TTY tcsetpgrp handoff & SIGHUP/SIGTERM handlers
│   ├── history/
│   │   ├── mod.rs                 # History exports
│   │   ├── store.rs               # Bundled SQLite WAL store (0700/0600), transitions, retention, fuzzy search
│   │   ├── hygiene.rs             # ignorespace & secret redaction (Skip/Scrub/Off)
│   │   ├── git_root.rs            # Canonical realpath & upward .git root detection
│   │   └── import.rs              # Idempotent bash, zsh & portable TOML seed importers
│   ├── project/
│   │   ├── mod.rs                 # Playbook exports
│   │   ├── document.rs            # Editable PlaybookDocument with live validation & atomic save
│   │   ├── sanitize.rs            # Strict control-char/ANSI/CR/BiDi/path sanitizer
│   │   ├── loader.rs              # Mtime-cached ancestor-to-cwd & user-global playbook loader
│   │   └── export.rs              # Starter .shell/commands.toml & portable SSH seed generators
│   ├── predict/
│   │   ├── mod.rs                 # Predictor exports
│   │   ├── normalize.rs           # Subcommand & pipeline structural normalizer
│   │   └── scorer.rs              # Multi-signal Markov scorer + project/playbook workflow priors
│   └── tui/
│       ├── mod.rs                 # TUI exports
│       ├── app.rs                 # Pure PromptApp state machine & editing/navigation logic
│       ├── render.rs              # Inline viewport, drawers, Ctrl+R & F1 modal rendering
│       ├── inline.rs              # Dynamic Viewport::Inline host loop & panic/RAII hygiene
│       ├── playbook.rs            # Interactive Playbook TUI editor (`history playbook`)
│       ├── highlight.rs           # Live O(L) command syntax highlighter
│       ├── prompt_worker.rs       # Fast .git/HEAD reader & bounded dirty-status thread
│       ├── layout.rs              # Responsive breakpoints & unicode-width truncation helpers
│       └── theme.rs               # Obsidian/charcoal true-color surface & accent-rail palette
└── tests/
    ├── exec_integration.rs        # Real-binary pipelines, redirs, control flow & history CLI tests
    ├── tui_headless.rs            # Headless ratatui TestBackend inline drawer & modal tests
    ├── invariants_proptest.rs     # Proptest fuzzing of Core Invariants #1, #9, #10
    ├── pty_e2e.rs                 # Real POSIX openpty execution, Ctrl+D, SIGTERM & SIGHUP tests
    ├── concurrency_stress.rs      # Multi-thread & 8-process simultaneous SQLite WAL stress tests
    └── perf_benchmark.rs          # Opt-in 100k-row SQLite WAL latency, startup & VmRSS benchmark
```

## License

[MIT License](LICENSE) — Copyright (c) 2026 Socca Systems.
