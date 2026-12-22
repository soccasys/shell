# Architecture (How)

> **Status:** Implemented v0.1.0 architecture matching [`SPECIFICATION.md`](SPECIFICATION.md).

## Document Overview

- **[1. High-Level Layered Architecture](#1-high-level-layered-architecture):** Single-crate module boundaries, one-way dependency rules, and separation between pure core logic and OS/TTY side effects.
- **[2. Core Standards, Conventions & Approved Crates](#2-core-standards-conventions--approved-crates):** Canonical data contracts, Unicode width rules, secret hygiene, and approved single-purpose crate boundaries.
- **[3. Command Language Pipeline (Lexer, Parser, Expander)](#3-command-language-pipeline-lexer-parser-expander):** Incremental syntax tokenization (shared with live TUI highlighting), AST parsing, multiline completeness checks, and word/glob/command expansion.
- **[4. POSIX Execution Engine, Job Control & Signal Hygiene](#4-posix-execution-engine-job-control--signal-hygiene):** Zero-Tokio synchronous process orchestration, process groups (`tcsetpgrp`), pipeline wiring, builtins, and clean TTY handoff.
- **[5. Concurrent History Store, Hygiene & Project Playbooks](#5-concurrent-history-store-hygiene--project-playbooks):** Owner-only SQLite WAL schema, canonical directory & Git root resolution, secret redaction, deduplicated queries, bash/zsh import, and read-only `.shell/commands.toml` discovery, merging, sanitization & export.
- **[6. Multi-Signal Next-Command Prediction Engine](#6-multi-signal-next-command-prediction-engine):** Command normalization, variable-order Markov backoff ($n \in \{1,2,3\}$), hierarchical scope blending + project workflow Bayesian prior, exponential recency decay, exit-status conditioning, and complexity bounds.
- **[7. Inline `ratatui` TUI, Completion & Overlay Architecture](#7-inline-ratatui-tui-completion--overlay-architecture):** Pure-state `PromptApp`, dynamic `Viewport::Inline` lifecycle, zero-artifact command handoff, obsidian/charcoal surface & rail visual contract, and bounded background prompt metadata.
- **[8. Configuration Schema, Precedence & Failure Semantics](#8-configuration-schema-precedence--failure-semantics):** Layered precedence, `config.toml` schema, `~/.config/shell/rc` startup lifecycle, and graceful degradation guarantees.

---

## 1. High-Level Layered Architecture

`shell` is structured as a **single Rust crate** (with a thin library entrypoint for deterministic integration tests, following the same single-crate discipline as sibling tool `agent`) enforcing a strict boundary between **pure, headless domain/UI logic** and **OS / SQLite / TTY side effects**.

Because an interactive UNIX shell performs zero network I/O and depends heavily on POSIX `fork`/`exec`, process-group terminal control (`tcsetpgrp`), and job-control signals (`SIGINT`, `SIGTSTP`, `SIGCHLD`, `SIGWINCH`), the runtime uses a **synchronous main thread** plus tiny, strictly bounded `std::thread` workers only for non-blocking prompt telemetry (Git status and `$PATH` executable indexing)—avoiding multi-threaded async runtime + `fork()` signal hazards and keeping cold startup `< 10 ms` and idle RSS well under `25 MiB` (`NFR-6`).

```mermaid
flowchart TD
    Main["Bootstrap & CLI<br/>(flags, -c mode, rc load, REPL loop)"] --> Config["Config Layer<br/>CLI > Env > TOML > Defaults"]
    Main --> Exec["POSIX Execution Engine<br/>Pipelines, Redirections, Builtins, Job Control"]
    Main --> TUI["Inline TUI Shell<br/>ratatui Viewport::Inline, Modals, Crossterm"]

    TUI --> TuiCore["Pure TUI State & Layout<br/>PromptApp, Theme, Box-Model Grid, Syntax Spans"]
    TUI --> Complete["Context Completer<br/>PATH, Builtins, Aliases, FS, $VARS"]
    TUI --> PromptWorker["Bounded Prompt Worker<br/>(std::thread: Git branch/dirty <= 50ms)"]

    TuiCore --> Lang["Command Language Core<br/>Lexer, Parser, AST, Completeness, Expander"]
    Exec --> Lang

    TUI --> Predict["Prediction Engine<br/>Multi-Signal Markov Scorer & Normalizer"]
    Main --> History["History & Hygiene Store<br/>SQLite WAL, Redaction, Importers"]
    TUI --> Project["Project Playbooks<br/>.shell/commands.toml Merge & Sanitizer"]
    Predict --> History
    Predict --> Project
```

### Module Responsibilities & Dependency Rules

| Module | Responsibility | Forbidden Dependencies |
| :--- | :--- | :--- |
| `main` / CLI bootstrap | Parse CLI flags, resolve layered config, dispatch `-c` / script / non-interactive stdin mode or interactive REPL loop, run `~/.config/shell/rc`, install panic & `SIGHUP`/`SIGTERM` termination handlers, coordinate TTY handoff between inline TUI and foreground execution, and trigger lazy history pruning & shutdown WAL checkpoint. | Must not embed SQL queries or raw `ratatui` widget drawing. |
| `config` | Merge CLI flags, `SHELL_*` env vars, optional TOML config (`deny_unknown_fields`), and defaults; expand `~/`; validate bounds (drawer height, half-life, retention caps, timeouts, redaction regexes, playbook caps, prompt symbol). | No TTY, no `rusqlite`, no POSIX process syscalls. |
| `lang` (`lexer`, `parser`, `ast`, `expand`) | Pure tokenization with exact UTF-8 byte spans (reused by live syntax highlighting and Tab completion), recursive-descent POSIX + `if`/`for`/`while` AST parser, multiline completeness detector, word/tilde/parameter/glob expander, and `$(...)` capture hook trait. | No `ratatui`, no `crossterm`, no `rusqlite`, no direct TTY control. |
| `exec` (`runner`, `builtins`, `jobs`, `signals`) | Shell runtime state (env/shell vars, aliases, `$?`, `$!`, positional args, cwd), pipeline fd wiring (`pipe`, `dup2`), redirections & here-strings, built-in commands, POSIX process groups (`setpgid`, `tcsetpgrp`), background job table (`jobs`/`fg`/`bg`, `SIGHUP` + `SIGCONT` cleanup), and async-signal-safe `SIGHUP`/`SIGTERM`/`SIGPIPE`/`SIGCHLD`/`SIGINT`/`SIGTSTP` handling. | No `ratatui` or `crossterm` outside the explicit `history playbook` TUI dispatch. |
| `history` (`store`, `hygiene`, `import`, `git_root`) | Bundled SQLite WAL store (`0700`/`0600`, `BEGIN IMMEDIATE`, `busy_timeout = 2000 ms`, `unique_commands` index, bounded retention & incremental vacuum), canonical `realpath` & Git root resolution, `ignorespace` and secret-redaction filter, deduplicated prefix/fuzzy/subtree queries, and idempotent bash/zsh/seed importers. | No `ratatui`, no `crossterm`, no process spawning. |
| `project` (`loader`, `sanitize`, `document`, `export`) | Mtime-cached discovery and ancestor-to-cwd merging of `.shell/commands.toml` plus user-global `~/.config/shell/playbooks/*.toml`, strict control-char/ANSI/BiDi sanitization and size/entry caps, workflow entry-step & transition compilation, editable `PlaybookDocument` with atomic save, and `--project` / `--seed` TOML generators. | No `ratatui`, no `crossterm`, no command execution, no SQLite writes. |
| `predict` (`normalize`, `scorer`) | Pure command-head/subcommand normalizer, variable-order Markov backoff scorer ($n \in \{1,2,3\}$), scope blending (`dir > repo > global`) + project/playbook workflow Bayesian priors, exponential recency decay, exit-status conditioning, exit-127 candidate exclusion, and explainable `PredictionCandidate` generation. | No `ratatui`, no `crossterm`, no POSIX syscalls. |
| `complete` | Syntactic cursor context analyzer (command vs. `$VAR` vs. path/redirection) and candidate generator (cached `$PATH` index, builtins, aliases, shell/env vars, filesystem prefix paths with shell-safe escaping). | No `ratatui` rendering, no SQLite writes. |
| `tui` (`app`, `render`, `layout`, `theme`, `highlight`, `inline`, `playbook`, `prompt_worker`) | Pure `PromptApp` state machine (`Editing`, `HistoryBrowse`, `PredictionBrowse`, `CompletionDrawer`, `FuzzySearchModal`, `HelpModal`) returning `PromptAction` intents; dedicated `PlaybookEditorApp` (`history playbook`); single-source true-color `theme` and responsive `layout`; live syntax span mapper; bounded `std::thread` Git prompt worker; and dynamic `Viewport::Inline` / alternate-screen modal drivers. | Must not execute shell commands or touch SQLite directly inside `app`, `render`, or `PlaybookEditorApp`. |

---

## 2. Core Standards, Conventions & Approved Crates

### Canonical Representations & Units

| Domain | Canonical Representation | Contract / Rationale |
| :--- | :--- | :--- |
| **Directory Identity** | Canonical UTF-8 path string (`fs::canonicalize`) with lossy fallback if a directory was unlinked | Ensures symlinked paths share identical per-directory history and transition stats (`FR-11`). |
| **Git Repository Root** | `Option<String>` (canonical path of directory containing `.git` dir/file, cached per-cwd with TTL) | Powers the `local > repo > global` hierarchy without stalling prompt rendering on huge repos (`FR-11`, `NFR-2`). |
| **Timestamps & Durations** | UTC Unix epoch milliseconds (`i64`) in SQLite; `std::time::Duration` in memory; integer seconds/milliseconds in TOML (`_secs` / `_ms`) | Avoids local timezone drift in recency decay math and relative age labels (`2m ago`, `3d ago`). |
| **Buffer Offsets vs. Display Width** | UTF-8 byte offsets (`usize`) for composer cursor & syntax spans; `unicode-width` display columns for wrapping, truncation, and right-aligned drawer metadata | Prevents multi-byte UTF-8 panics and misaligned columns on CJK/emoji/Nerd-Font glyphs (`FR-16`, §3.7). |
| **Exit Status Bucket** | Raw `i32` exit code stored in DB; predicted transitions bucketed into `ExitClass::{Ok (0), Fail (!= 0)}` | Preserves exact exit codes in history/UI while avoiding sparse transition fragmentation across dozens of error codes (`FR-8`). |
| **Typo Exclusion Flag** | `exit_code == 127` | Retained in raw history for immediate `Up` typo correction, excluded from `Down` prediction candidates (`FR-12`). |

### Approved Single-Purpose Crate Boundaries

- **Terminal UI & Input:** `ratatui` (`Viewport::Inline` + modals + `TestBackend`), `crossterm` (raw mode, keyboard/paste/resize events, ANSI output), `unicode-width`.
- **Storage:** `rusqlite` (`bundled` feature, SQLite WAL mode, foreign keys enabled, forward-only embedded SQL migrations).
- **POSIX Process & Signal APIs:** `nix` (safe wrappers for `fork`, `setpgid`, `tcsetpgrp`, `waitpid`, `pipe`, `dup2`, `killpg`, `sigaction`, `termios`), `libc`.
- **CLI, Config & Serialization:** `clap` (derive), `serde`, `toml`.
- **Pattern Matching & Path Utilities:** `regex` (configurable secret redaction patterns); POSIX pathname globbing (`src/lang/expand.rs`) and XDG/`$HOME` path resolution (`src/config.rs`) are implemented directly with zero extra crates.
- **Error Handling:** `thiserror` for typed module errors; `anyhow` strictly at the top-level binary boundary.
- **Deliberately Excluded Heavy Dependencies:** Zero `tokio` async runtime, zero HTTP client/TLS stack, zero embedded terminal emulator (`vt100`/`alacritty_terminal`), zero external database daemon (`NFR-1`, `NFR-5`, `NFR-6`).

---

## 3. Command Language Pipeline (Lexer, Parser, Expander)

One shared pure-Rust language frontend serves **three** consumers: the execution engine (`exec`), live composer syntax highlighting (`tui::highlight`), and cursor-aware `Tab` completion (`complete`).

```mermaid
flowchart LR
    Src["Input Buffer (&str)"] --> Lex["Span-Preserving Lexer<br/>(words, quotes, ops, redirs, comments)"]
    Lex -->|"live spans"| Hi["TUI Syntax Highlighter<br/>(O(L) zero-I/O coloring)"]
    Lex -->|"cursor token"| Comp["Tab Completer<br/>(Command / Var / Path)"]
    Lex --> Parse["Recursive-Descent Parser<br/>(Pipeline, List, Subshell, if/for/while)"]
    Parse -->|"Incomplete quote/block"| Multi["Multiline Continuation<br/>(keep editing, no error)"]
    Parse -->|"Complete AST"| Exp["Expander<br/>(alias, ~, $VAR, $(...), glob, quote removal)"]
    Exp --> Exec["Execution Engine"]
```

### Key Pipeline Contracts

1. **Error-Tolerant, Span-Preserving Lexing:** Every token carries `(TokenKind, Range<usize>)` byte offsets into the source string. Unterminated quotes or trailing `\` emit an explicit `Incomplete` marker rather than panicking—enabling both live partial syntax highlighting and automatic multi-line continuation on `Enter`.
2. **AST Grammar Scope (`FR-1`–`FR-3`):**
   - `List`: sequences separated by `;`, `&&`, `||`, or background `&`.
   - `Pipeline`: `Command` stages connected by `|` or `|&`, with optional leading `!` negation.
   - `Command`: `Simple { assignments, words, redirs }`, `Subshell(List, redirs)`, `If { branches, else_branch, redirs }`, `For { var, words, body, redirs }`, `While { cond, body, redirs }`.
   - `Redir`: `<`, `>`, `>>`, `2>`, `2>>`, `2>&1`, `1>&2`, `&>`, `&>>`, `<<<` (here-string).
3. **POSIX Expansion Order (`FR-2`):**
   - Single-level alias expansion on command-position words (with recursion cycle guard).
   - Tilde expansion (`~` / `~/...` on unquoted word starts).
   - Parameter expansion (`$VAR`, `${VAR}`, `${VAR:-default}`, `${VAR:+alt}`, `$?`, `$$`, `$!`, `$0`–`$9`, `$#`, `$@`, `$*`) inside unquoted and double-quoted segments.
   - Command substitution `$(...)` executed via an injected `CommandCapture` callback (capturing stdout with trailing newlines stripped, enabling headless mock testing of expansion).
   - Field splitting (on unquoted expansions) and pathname globbing (`*`, `?`, `[...]`) strictly on unquoted glob metacharacters (preserving literal pattern if zero files match, matching standard POSIX fallback).
   - Quote removal.

---

## 4. POSIX Execution Engine, Job Control & Signal Hygiene

Interactive UNIX shells require exact terminal process-group ownership so `Ctrl+C`, `Ctrl+Z`, and full-screen curses/ratatui programs behave identically to bash/zsh (`FR-5`, `NFR-3`).

```mermaid
sequenceDiagram
    participant Shell as shell (Main Process, PGID = S)
    participant TTY as Host Controlling TTY
    participant Child as Foreground Pipeline (PGID = P)

    Note over Shell: Inline ratatui viewport cleared & raw mode disabled
    Shell->>TTY: Restore original termios (canonical mode)
    Shell->>Child: fork() pipeline stages + setpgid(pid, P)
    Shell->>TTY: tcsetpgrp(tty_fd, P)
    Note over Child: Child resets SIGINT/SIGTSTP/SIGQUIT/SIGTTIN/SIGTTOU to SIG_DFL & execve()
    Child-->>TTY: Direct native stdin/stdout/stderr I/O (vim, less, htop, colors)
    alt Normal Exit or SIGINT
        Child-->>Shell: waitpid(-P, WUNTRACED) -> Exited / Signaled
        Shell->>TTY: tcsetpgrp(tty_fd, S)
        Shell->>Shell: Update $? & record history/transition
    else Ctrl+Z (SIGTSTP)
        Child-->>Shell: waitpid(-P, WUNTRACED) -> Stopped
        Shell->>TTY: tcsetpgrp(tty_fd, S)
        Shell->>Shell: Insert into JobTable [n] Stopped + notify user
    end
    Shell->>TTY: Re-enter raw mode & render fresh inline prompt
```

### Execution & Process Safety Rules

- **Interactive Signal Posture:** While initialized in interactive mode, `shell` ignores `SIGTTOU`, `SIGTTIN`, `SIGTSTP`, `SIGQUIT`, `SIGINT`, and `SIGPIPE` in the parent shell process, installs async-signal-safe `sigaction` handlers (without `SA_RESTART`) for `SIGHUP` and `SIGTERM` recording into a lock-free `AtomicI32`, and resets all signal dispositions (`SIGINT`, `SIGQUIT`, `SIGTSTP`, `SIGTTIN`, `SIGTTOU`, `SIGPIPE`, `SIGCHLD`, `SIGHUP`, `SIGTERM`) back to `SIG_DFL` inside every forked child before `execve`.
- **Single-Stage Builtin Fast Path vs. Pipeline Fork:** State-mutating builtins (`cd`, `export`, `unset`, `alias`, `unalias`, `set`, `source`, `fg`, `bg`, `exit`) execute in-process when run as a standalone simple command (saving/restoring redirected fds cleanly). When placed inside a pipeline or subshell `( ... )`, they execute inside a forked child so parent shell state is never corrupted.
- **Job Table & Background Reaping:** Before rendering each prompt, `exec::jobs` polls `waitpid(-1, WNOHANG | WUNTRACED)` in a non-blocking loop to reap completed background jobs and print concise `[n] Done  <cmd>` notices directly to scrollback before drawing the next inline viewport.
- **Graceful Termination & Job Cleanup (`SIGHUP`/`SIGTERM`):** When `SIGHUP` or `SIGTERM` arrives while waiting on a foreground pipeline, `wait_for_foreground` catches `EINTR`, forwards the signal to the foreground PGID (plus `SIGCONT` on `SIGHUP`), and reclaims TTY ownership. On `SIGHUP` (e.g., SSH disconnect), `JobTable::notify_jobs_on_sighup` forwards `SIGHUP` to every tracked running/stopped job PGID (plus `SIGCONT` to wake stopped jobs so none remain orphaned). Both inline and modal TUI loops unwind cleanly through RAII terminal guards (`termios`, raw mode, bracketed paste, cursor), run a passive SQLite WAL checkpoint, and exit with `128 + sig` (or explicit `exit N`).

---

## 5. Concurrent History Store, Hygiene & Project Playbooks

All history and transition statistics live in one owner-only SQLite database at `$XDG_STATE_HOME/shell/history.db` (fallback `~/.local/state/shell/history.db`, overridable via `--history-db` / `SHELL_HISTORY_DB` / `[history] db_path`). Parent directories are created with mode `0700` and the database file with mode `0600` (`NFR-5`).

### 5.1 Hygiene Pipeline (Pre-Persistence)

Before any executed command touches SQLite:
1. **Ephemeral / Empty / `ignorespace` Check:** Skip completely if `--ephemeral` is active, the raw input is empty/whitespace-only, or `ignorespace = true` and the input begins with `' '` or `'\t'`.
2. **Secret Redaction (`FR-12`, `NFR-5`):** Scan the raw command against built-in and user-configured secret patterns:
   - Inline env assignments matching `(?i)\b[A-Z0-9_]*(TOKEN|SECRET|PASSWORD|PASSWD|API_KEY|ACCESS_KEY|PRIVATE_KEY)\s*=\s*\S+`
   - Inline flags/headers such as `Authorization:\s*Bearer\s+\S+`, `--password[= ]\S+`, `--token[= ]\S+`, and embedded URL credentials (`https://user:pass@host`).
   - Configurable policy (`redact_mode = "skip" | "scrub"`, default `"skip"` so credential-bearing commands are never persisted or suggested; `"scrub"` replaces the secret value with `[REDACTED]`).
3. **Normalization (`predict::normalize`):** Compute the canonical structural pattern `cmd_norm` alongside `cmd_raw` (see §6.1).

### 5.2 SQLite WAL Schema

SQLite runs with `PRAGMA auto_vacuum = INCREMENTAL; PRAGMA journal_mode = WAL; PRAGMA synchronous = NORMAL; PRAGMA busy_timeout = 5000; PRAGMA foreign_keys = ON;`, checks existing pragmas/tables read-only on `open()` so simultaneous shell startups take zero write locks, and executes **every** write transaction with `BEGIN IMMEDIATE` (`TransactionBehavior::Immediate`) wrapped in a bounded jittered `SQLITE_BUSY` retry helper so burst multi-process writers serialize cleanly even on slow virtualized disks (`FR-10`, `NFR-4`, `NFR-6`).

```sql
-- Raw execution log (one row per recorded command; feeds deduplicated Up-history, Ctrl+R, and Markov rebuilds)
CREATE TABLE commands (
    id            INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id    TEXT    NOT NULL,        -- UUID/random token per shell process (or 'import:bash'/'import:zsh')
    ts_ms         INTEGER NOT NULL,        -- UTC epoch milliseconds
    cwd           TEXT    NOT NULL,        -- Canonical realpath (empty string for imported global entries)
    repo_root     TEXT,                    -- Canonical git repo root, NULL if outside git repo
    cmd_raw       TEXT    NOT NULL,        -- Exact command text
    cmd_norm      TEXT    NOT NULL,        -- Normalized command pattern (e.g. 'git add <arg>')
    exit_code     INTEGER NOT NULL,        -- Raw POSIX exit status (127 suppressed from Down predictions)
    duration_ms   INTEGER NOT NULL
);

CREATE INDEX idx_commands_cwd_ts    ON commands (cwd, ts_ms DESC);
CREATE INDEX idx_commands_repo_ts   ON commands (repo_root, ts_ms DESC);
CREATE INDEX idx_commands_ts        ON commands (ts_ms DESC);

-- Pre-aggregated variable-order Markov transition table updated transactionally on every command insert
-- Enables O(K) sub-millisecond Down-arrow scoring without scanning 100k raw rows
CREATE TABLE transitions (
    scope_kind    INTEGER NOT NULL,        -- 0 = local (cwd), 1 = repo (repo_root), 2 = global ('')
    scope_key     TEXT    NOT NULL,        -- cwd, repo_root, or ''
    ctx_order     INTEGER NOT NULL,        -- 1, 2, or 3 (number of preceding commands in context)
    ctx_mode      INTEGER NOT NULL,        -- 0 = exact cmd_raw chain, 1 = normalized cmd_norm chain
    prev_exit_ok  INTEGER NOT NULL,        -- 1 = previous cmd exit==0, 0 = previous cmd exit!=0
    ctx_key       TEXT    NOT NULL,        -- NUL-separated preceding command chain
    next_cmd      TEXT    NOT NULL,        -- Candidate exact command to suggest
    decayed_count REAL    NOT NULL,        -- Exponentially decayed transition weight at last_ts_ms
    raw_count     INTEGER NOT NULL,        -- Total historical occurrences
    last_ts_ms    INTEGER NOT NULL,        -- Timestamp of last update (for lazy on-read decay)
    PRIMARY KEY (scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, next_cmd)
);

CREATE INDEX idx_transitions_lookup
    ON transitions (scope_kind, scope_key, ctx_order, ctx_mode, prev_exit_ok, ctx_key, decayed_count DESC);

-- Pre-deduplicated per-scope command summary updated transactionally on every insert/import
-- Eliminates full-table GROUP BY scans so Up-arrow prefix search and frequency fallbacks run in < 0.3 ms at 100k+ rows
CREATE TABLE unique_commands (
    scope_kind    INTEGER NOT NULL,        -- 0 = local (cwd), 1 = repo (repo_root), 2 = global ('')
    scope_key     TEXT    NOT NULL,        -- cwd, repo_root, or ''
    cmd_raw       TEXT    NOT NULL,
    last_ts_ms    INTEGER NOT NULL,
    last_exit     INTEGER NOT NULL,
    last_cwd      TEXT    NOT NULL,
    run_count     INTEGER NOT NULL,
    ok_run_count  INTEGER NOT NULL,        -- count of runs with exit_code != 127
    PRIMARY KEY (scope_kind, scope_key, cmd_raw)
);

CREATE INDEX idx_unique_scope_ts
    ON unique_commands (scope_kind, scope_key, last_ts_ms DESC);

CREATE INDEX idx_unique_scope_freq
    ON unique_commands (scope_kind, scope_key, ok_run_count DESC, last_ts_ms DESC);

-- Idempotent import deduplication bookmark
CREATE TABLE imports (
    source_key    TEXT PRIMARY KEY,        -- e.g. 'bash:<canonical_path>'
    last_hash     TEXT NOT NULL,
    imported_at   INTEGER NOT NULL,
    row_count     INTEGER NOT NULL
);

-- Maintenance bookmarks (e.g. 'last_pruned_at')
CREATE TABLE meta (
    key           TEXT PRIMARY KEY,
    value         TEXT NOT NULL
);
```

### 5.2a Bounded Retention, Decay Pruning & Page Reclamation (`FR-10`, `NFR-6`)

To prevent multi-year unbounded disk growth—especially in `transitions`, which upserts up to 18 rows per command—`HistoryStore::prune` enforces four bounded rules inside a single transaction, triggered lazily via `maybe_lazy_prune` (at most once every `24h` or `1,000` recorded commands) or on demand via `history prune [--vacuum]`:

1. **Raw Command Retention:** Deletes `commands` older than `max_age_days` (default `365`, `0` = unlimited) and trims oldest excess rows above `max_commands` (default `100_000`, `0` = unlimited), rebuilding `unique_commands` whenever any raw rows are removed.
2. **Decay-Floor Transition Pruning:** Removes every transition whose lazily-decayed weight has fallen below `min_transition_weight` (default `0.01`, mathematically negligible for scoring):
   $$w \cdot e^{-\lambda (t_{\text{now}} - t_{\text{last}})} < w_{\min}$$
   followed by a hard `max_transitions` ceiling (default `200_000`, dropping lowest `decayed_count` / oldest first).
3. **Incremental Page Reclamation:** Periodic maintenance executes `PRAGMA incremental_vacuum(256)` (when rows were deleted) and `PRAGMA wal_checkpoint(TRUNCATE)` to return freed pages and collapse WAL growth to zero without stalling concurrent shells; explicit `history prune --vacuum` runs full `VACUUM` compaction.
4. **Inspection (`history stats`):** Reports exact row counts (`commands`, `unique_commands`, `transitions`), on-disk `.db` + `.db-wal` byte sizes, and last prune age.

### 5.3 Deduplicated `Up` History Query Strategy

To guarantee `< 25 ms` p99 response even at `100,000+` rows (`NFR-2`), `Up` queries fetch candidates lazily in tier order (**personal `local`** → **repository-bundled `project`** (matching subdirectory entries first, then repo-wide entries, including auto-registered workflow entry steps `steps[0]`) → **personal `repo`** → **personal `global`** → **user-global `playbook`** (`~/.config/shell/playbooks/*.toml`)) directly from the pre-deduplicated `unique_commands` table—eliminating full-table `GROUP BY` scans entirely. Empty prefixes walk `idx_unique_scope_ts` directly in $O(\text{limit})$, while typed prefixes use `PRIMARY KEY (scope_kind, scope_key, cmd_raw)` UTF-8 lexicographic range bounds (`cmd_raw >= ?prefix AND cmd_raw < ?prefix_upper`), achieving sub-millisecond p99 latency at 100,000 rows while preserving any matching project/playbook description as secondary metadata.

### 5.4 Bash & Zsh History Import (`FR-13`)

`history import --bash [path]` and `--zsh [path]`:
- Parses `~/.bash_history` (handling optional `#<unix_ts>` timestamp lines and backslash continuations) and `~/.zsh_history` (handling `: <unix_ts>:<elapsed>;<cmd>` extended format, metafied bytes `0x83`, and multiline continuations).
- Runs every imported line through the same secret redaction pipeline (`FR-12`).
- Inserts entries inside a single SQLite transaction under `scope_kind = 2` (`global`, `cwd = ''`) and populates global `ctx_order ∈ {1, 2}` transitions (using `prev_exit_ok = 1` since bash/zsh history lacks exit codes).
- Deduplicates against existing `(ts_ms, cmd_raw)` pairs so re-running `history import` is strictly idempotent.

### 5.5 Repository-Bundled & User-Global Playbooks + Portable SSH Seeds (`FR-13`, `FR-14`, `FR-15`)

One unified declarative TOML format powers repository playbooks (`.shell/commands.toml`), user-global dotfile toolkits (`~/.config/shell/playbooks/*.toml`), and selective cross-machine SSH seed transfers (`history export --seed | ssh host 'shell -c "history import --seed -"'`):

- **Repository Ancestor-to-CWD Discovery & Monorepo Merging:**
  - When inside a Git repository (`repo_root`), walk directories from `repo_root` down along the path to canonical `cwd`, loading any `<dir>/.shell/commands.toml` present along that chain. Outside a Git repository, check `<cwd>/.shell/commands.toml` only.
  - Entries declared inside a nested `<subdir>/.shell/commands.toml` default their scope to `<subdir>` and override identical `cmd` entries from ancestor files; root-level entries may optionally declare `dir = "relative/subpath"` to restrict visibility to that subtree.
- **User-Global Playbooks (`~/.config/shell/playbooks/*.toml`):**
  - Scans up to `32` sorted `*.toml` files in `$XDG_CONFIG_HOME/shell/playbooks` (mtime-cached, same sanitizer & size caps), surfaced as read-only `playbook`-badged suggestions right after personal global history in `Up`/`Ctrl+R` and blended at `0.55 × weight_project` in `Down` predictions.
- **Unified Playbook & Seed Schema:**

```toml
# Committed into a repo (.shell/commands.toml), saved in ~/.config/shell/playbooks/*.toml,
# or piped over SSH via `history export --seed | ssh box 'shell -c "history import --seed -"'`

[[commands]]
cmd = "cargo clippy --all-targets -- -D warnings"
desc = "Lint workspace with strict warnings"
tags = ["lint", "rust"]

[[commands]]
cmd = "docker compose up -d db"
desc = "Start local Postgres"
dir = "services/api"          # Optional relative subdir scope (monorepos)

[[workflows]]
name = "pre-commit"
steps = [
  "cargo fmt --check",
  "cargo clippy --all-targets -- -D warnings",
  "cargo test",
]
on_fail = ["git diff"]        # Optional follow-up(s) suggested when a step exits non-zero

[[transitions]]               # Optional weighted edges (emitted by `history export --seed`)
prev = "systemctl restart nginx"
next = "journalctl -u nginx -n 50"
weight = 2.5
on_fail = false
```

- **Untrusted Input Sanitization & Caps (`NFR-5`):**
  - Reject files exceeding `max_file_bytes` (default `64 KiB`; `512 KiB` for explicit `--seed` import) and cap total merged entries at `max_entries` (default `256` commands + `64` workflows + `512` transitions).
  - Reject any command or description containing NUL bytes, carriage returns (`\r`), ANSI/CSI/OSC escape sequences (`\x1b`), BiDi override characters, or C0/C1 control characters (other than harmless spaces/tabs or explicit `\n` inside valid multiline commands), defeating terminal-spoofing payloads.
  - Static playbook entries are **never** written to SQLite `commands` or `transitions` tables until the user explicitly executes them.
- **Portable SSH Seed Export, Subtree Filtering & Interactive Playbook Editor (`FR-13`, `FR-15`):**
  - `history export --project [--dir <path>]...` extracts repo-local or canonical directory-subtree frequent commands and 2–3 step workflows into a starter `.shell/commands.toml`.
  - `history export --seed [--dir <path>]... [--tools a,b] [--since <days>] [--min-count <N>] [--include-host-paths] [--out <path>]` exports global or canonical directory-subtree secret-redacted commands and transitions while automatically excluding commands containing host-specific absolute paths (`/home/`, `/Users/`, `/tmp/`, `/var/folders/`, `/mnt/`, `/media/`, `/Volumes/`).
  - `history import --seed [path|-]` parses, sanitizes, and idempotently seeds global SQLite `commands`, `unique_commands`, and order-1 exact+normalized `transitions` (capping imported weight at `3.0` so remote-host habits naturally take over).
  - `history playbook [path | --global <name>]` launches the dedicated full-screen `ratatui` playbook editor (`src/tui/playbook.rs` backed by `PlaybookDocument` in `src/project/document.rs`) with `1 Commands` / `2 Workflows` / `3 Transitions` tabs, add/edit forms with live sanitizer validation, `i` multi-select history picker, `J`/`K` reordering, `d` delete confirmation, atomic temp+rename save (`Ctrl+S`), and unsaved-changes confirmation on `q`/`Esc`.

---

## 6. Multi-Signal Next-Command Prediction Engine

The prediction engine (`predict`) is pure, deterministic, and offline (`FR-7`, `FR-8`, `NFR-2`).

### 6.1 Command Normalization (`predict::normalize`)

To generalize across changing filenames, commit messages, and flags while preserving meaningful subcommands, `normalize_command(cmd_raw)` uses `lang::lexer` to produce a canonical pattern `cmd_norm`:

- **Two-token subcommand tools** (`git`, `cargo`, `docker`, `kubectl`, `systemctl`, `npm`, `pnpm`, `yarn`, `uv`, `pip`, `gh`, `jj`, `nix`, `terraform`, `make`, `go`, `rustup`, `apt`, `brew`, `tmux`): keep `<tool> <subcommand>` (skipping leading flags like `git -C dir commit` → `git commit`) and collapse positional arguments to `<arg>` (e.g., `git add src/foo.rs` → `git add <arg>`, `git commit -m "fix bug"` → `git commit -m <arg>`).
- **Single-head tools & pipelines:** keep the command head(s) across pipes (e.g., `rg "TODO" src/ | head -n 20` → `rg <arg> | head`).
- **Env-prefixed commands:** strip leading `KEY=val` prefixes when computing `cmd_norm` (e.g., `RUST_LOG=debug cargo test foo` → `cargo test <arg>`).

### 6.2 Incremental Exponential Decay & Scoring Equations

When a command $c_t$ finishes at timestamp $t$ with exit code $e_t$ (where $e_t \neq 127$ for being recorded as a prediction target `next_cmd`), we update each applicable transition key $k = (\text{scope}, \text{order}, \text{mode}, \text{exit\_ok}, \text{ctx})$ lazily using half-life $H$ (default $H = 14\text{ days}$, decay constant $\lambda = \frac{\ln 2}{H}$):

$$w_{\text{new}}(k, c_t) = w_{\text{old}}(k, c_t) \cdot e^{-\lambda (t - t_{\text{last}})} + 1$$

At query time $t_{\text{now}}$ given recent session history $(c_{t-3}, c_{t-2}, c_{t-1})$, last exit class $s = \mathbb{I}[e_{t-1} = 0]$, current directory $d$, optional repo root $r$, and typed prefix $P$:

1. For each candidate command $c$ starting with $P$, compute its lazily-decayed score across scope $g \in \{\text{local}, \text{repo}, \text{global}\}$, Markov order $n \in \{1, 2, 3\}$, and match mode $m \in \{\text{exact}, \text{norm}\}$:

$$W(c \mid g, n, m, s) = w(k_{g,n,m,s}, c) \cdot e^{-\lambda (t_{\text{now}} - t_{\text{last}})}$$

2. Normalize within each bucket $(g, n, m, s)$ into a smoothed conditional probability (Laplace smoothing $\alpha = 0.5$ to prevent single-occurrence noise from dominating):

$$P(c \mid g, n, m, s) = \frac{W(c \mid g, n, m, s)}{\alpha + \sum_{c'} W(c' \mid g, n, m, s)}$$

3. Combine personal signals with the optional **project and global playbook workflow priors** (`FR-14`) into the final candidate score $S(c)$ using configurable hierarchy weights ($\beta_{\text{local}} = 1.0$, $\beta_{\text{repo}} = 0.55$, $\beta_{\text{global}} = 0.25$), order weights ($\gamma_3 = 0.50$, $\gamma_2 = 0.35$, $\gamma_1 = 0.15$), and mode weights ($\mu_{\text{exact}} = 0.65$, $\mu_{\text{norm}} = 0.35$):

$$S(c) = \sum_{g} \sum_{n=1}^{3} \sum_{m \in \{\text{exact}, \text{norm}\}} \beta_g \cdot \gamma_n \cdot \mu_m \cdot P(c \mid g, n, m, s) \;+\; S_{\text{project}}(c \mid \text{ctx}, s) \;+\; S_{\text{playbook}}(c \mid \text{ctx}, s)$$

   where compiled `[[workflows]]` steps (and `on_fail` edges when $s = 0$, plus `[[transitions]]` edges) contribute a fixed, non-decaying virtual observation count $w_0$ (default `prior_weight = 1.5`) scaled by $\beta_{\text{project}} = 0.45$ for repo `.shell/commands.toml` (and $0.55 \times \beta_{\text{project}}$ for user-global `~/.config/shell/playbooks/*.toml`) and smoothed against personal counts—ensuring that on Day 1 (zero personal transitions) curated team workflows rank #1 cleanly, while after a developer repeats a personal alternative $3+$ times their personal transitions smoothly outrank the bundled prior.
   *(If a user toggles scope via `Ctrl+G` to `local`, `project`, `repo`, or `global`, the score restricts strictly to that chosen scope.)*

4. **Explainable Reason Metadata (`FR-7`):** Track the highest-contributing `(g, n, m, ctx)` or workflow term for each candidate $c$, deriving both a normalized display confidence percentage ($\text{conf}(c) = \frac{S(c)}{\sum_{c' \in \text{top}} S(c')}$) and a human-readable hint (e.g., `after git add · 68% · repo`, `after failed cargo test · 54% · local`, `project · pre-commit · 72%`, or `playbook · ops · 50%`).
5. **Cold-Start / Zero-Transition Fallback:** If zero transitions match prefix $P$ (or the session has not run a command yet), surface matching `[[commands]]` and auto-registered workflow entry steps (`steps[0]`, labeled `start <name> (<N> steps)`) from the active project playbook first, followed by recency-decayed personal command frequency in `local → repo → global` order (`freq · local` / `freq · repo` / `freq · global`), and finally user-global playbook commands (`playbook`).

### 6.3 Complexity & Latency Bounds (`NFR-2`)

- **Write path:** At most $3 \text{ scopes} \times 3 \text{ orders} \times 2 \text{ modes} = 18$ keyed `UPSERT` operations inside one SQLite WAL transaction — $O(1)$ per executed command (`< 1 ms`).
- **Query path:** At most 18 indexed prefix lookups returning the top $K = 24$ rows each (bounded at $\le 432$ rows total in memory), blended and sorted in Rust — $O(K \log K)$ memory and CPU (`< 3 ms` typical, well inside the `< 25 ms` p99 budget regardless of total history size).

---

## 7. Inline `ratatui` TUI, Completion & Overlay Architecture

The TUI adopts the exact architectural separation and calm minimalist aesthetic of sibling tools `../agent` and `../source`, adapted specifically to `ratatui::Viewport::Inline` so native terminal scrollback and interactive PTY execution stay unobstructed (`FR-16`–`FR-20`, `NFR-3`).

### 7.1 Pure State Machine & Event Loop (`tui::app` & `tui::inline`)

```mermaid
flowchart LR
    Key["crossterm Input<br/>(Key / Paste / Resize)"] --> App["tui::app::PromptApp<br/>Pure State Machine (zero I/O)"]
    Bg["PromptWorker<br/>(Git branch/dirty, <= 50ms)"] -->|"PromptMetaUpdate"| App
    App -->|"PromptAction<br/>(QueryUp / QueryDown / Complete / Execute)"| Host["Inline Loop Host<br/>(History, Predict, Complete)"]
    Host -->|"CandidateList"| App
    App --> Render["tui::render + tui::layout + tui::theme<br/>(Viewport::Inline / Modal)"]
    Render -->|"ratatui Backend"| TTY["Host Terminal (or TestBackend)"]
```

- **Pure State Boundary:** `PromptApp::handle_key` and `PromptApp::render` perform **zero** SQLite, filesystem, Git, or subprocess I/O. Every external lookup (`QueryUp`, `QueryDown`, `QueryGhost`, `QueryComplete`, `QueryFuzzy`, `Submit`) is returned as a typed `PromptAction` handled by the loop host—allowing full end-to-end headless testing with `ratatui::backend::TestBackend`.
- **Signal-Responsive Bounded Event Polling:** Both the inline prompt loop (`tui::inline`) and playbook editor (`tui::playbook`) poll `crossterm::event::poll` with a short timeout (`15 ms` while an async Git dirty check is in flight, `80 ms` once settled) and handle `EINTR` cleanly so keystrokes wake immediately (`0 ms` added latency) while `SIGHUP`/`SIGTERM` trigger clean RAII terminal restoration within `<= 80 ms`.

### 7.2 Dynamic `Viewport::Inline` Lifecycle & Zero-Artifact Handoff

Handling growing/shrinking drawers inside `Viewport::Inline` without corrupting scrollback is governed by four strict rules:

1. **Compact Resting Height:** In `Editing` mode with no drawer open, the inline viewport occupies only the exact rows needed for the 1-row prompt context strip + `composer_rows.clamp(1, 6)` input lines (typically 2 rows total).
2. **Smooth Drawer Expansion:** Entering `HistoryBrowse`, `PredictionBrowse`, or `CompletionDrawer` expands the inline viewport height downward by `1 + visible_candidates.clamp(1, max_drawer_rows)` (default `max_drawer_rows = 6`, clamped to `terminal_height / 2` on cramped terminals), scrolling the terminal minimally only when near the bottom row.
3. **Clean Pre-Execution Commit (`§3.7`):** On `Enter` (complete command), the inline host:
   - Clears the entire inline viewport region cleanly (`clear()` + cursor-to-origin + erase-to-end-of-screen).
   - Leaves raw mode and disables bracketed paste.
   - Prints one crisp, static committed prompt + command line (e.g., `~/proj main\n$ git status`) directly to native scrollback followed by `\n`.
   - Hands the clean TTY directly to `exec::runner`.
4. **Full-Screen Modals (`Ctrl+R` & `F1`):** Entering `FuzzySearchModal` or `HelpModal` temporarily saves the inline prompt state, enters the alternate screen (`EnterAlternateScreen`), paints a centered borderless `BG_SURFACE` card with a left `┃` accent rail over a dimmed `BG_CANVAS` backdrop, and leaves the alternate screen on `Esc`/`Enter`—immediately redrawing the inline prompt in place with zero scrollback pollution.

### 7.3 Obsidian/Charcoal Surface & Left-Rail Visual Contract (`tui::theme` & `tui::layout`)

Following the exact design language of `../agent/src/theme.rs` and `../source/ARCHITECTURE.md`:

| Role | Token (`tui::theme`) | RGB Value | Usage |
| :--- | :--- | :--- | :--- |
| Native scrollback | `Color::Reset` | Terminal default | Committed prompt lines & user command output (never forces background tint on native output) |
| Elevated drawer / modal | `BG_SURFACE` | `(24, 24, 28)` | Inline Up/Down/Tab candidate drawers and `Ctrl+R`/`F1` floating cards |
| Drawer header strip | `BG_SUBBAR` | `(18, 18, 22)` | 1-row drawer header (`HISTORY · local` / `NEXT · after git add` / `COMPLETE` + `Ctrl+G scope` hint) |
| Focused / idle row | `BG_ROW_FOCUS` / `BG_ROW_IDLE` | `(34, 38, 52)` / `(26, 28, 36)` | Selected candidate row (paired with `┃` left rail) |
| Primary / muted / ghost text | `FG_PRIMARY` / `FG_MUTED` / `FG_DIM` | `(226, 226, 232)` / `(142, 144, 156)` / `(84, 86, 98)` | Command text, right-aligned age/confidence metadata, dimmed inline ghost autosuggestion |
| Semantic accents | `ACCENT_BLUE` / `ACCENT_GREEN` / `ACCENT_HEADING` / `ACCENT_YELLOW` / `ACCENT_RED` | `(110, 168, 254)` / `(110, 215, 130)` / `(167, 139, 250)` / `(240, 180, 90)` / `(240, 108, 118)` | `Up` rail, `project` badge & path/cwd (`BLUE`), valid command & `local` badge (`GREEN`), `Down` prediction rail, `playbook` badge & `$VAR` (`HEADING`), strings / dirty git / `repo` badge (`YELLOW`), invalid command / non-zero exit (`RED`) |

- **Zero Box-Drawing Cages & Shared Text Rail:** Drawers and modals use **no** `Borders::ALL` frames and **no** right-side borders (keeping terminal copy clean). Every drawer row starts with a 2-column left accent rail (`┃ ` for focused row, `▎ ` for unfocused rows), pads 2 columns on the right, and right-aligns scope/age/confidence metadata measured strictly via `unicode-width`.
- **Responsive Breakpoints (`tui::layout`):**
  - `>= 100` cols: full metadata (trigger context + confidence + scope badge).
  - `60..100` cols: compact metadata (confidence + scope badge, truncating long commands with `…`).
  - `< 60` cols: drop secondary metadata column to preserve command readability.
  - `< 40×10`: collapse drawer to 1-line compact cycling / render centered resize guard in modals without panicking.

---

## 8. Configuration Schema, Precedence & Failure Semantics

### 8.1 Configuration Precedence (`FR-21`)

1. **CLI flags** (`--config`, `--no-rc`, `--ephemeral`, `--history-db`, `-c`)
2. **Environment variables** (`SHELL_CONFIG`, `SHELL_HISTORY_DB`, `SHELL_NO_RC`, `SHELL_EPHEMERAL`, `SHELL_GIT_TIMEOUT_MS`, `SHELL_PROJECT_COMMANDS`)
3. **Optional TOML config file** (`--config` > `SHELL_CONFIG` > `$XDG_CONFIG_HOME/shell/config.toml` > `~/.config/shell/config.toml`)
4. **Built-in safe defaults**

### 8.2 `config.toml` Schema (`deny_unknown_fields`)

```toml
[history]
# db_path = "~/.local/state/shell/history.db"  # Default: $XDG_STATE_HOME/shell/history.db
ignorespace = true                              # Leading space skips recording
suppress_exit_127_predictions = true            # Exclude command-not-found typos from Down predictions
redact_mode = "skip"                            # "skip" | "scrub" | "off"
extra_redact_patterns = []                      # Optional additional regexes
max_commands = 100000                           # Max raw command rows retained (0 = unlimited)
max_age_days = 365                              # Max age in days for raw commands (0 = unlimited)
max_transitions = 200000                        # Max Markov transition rows retained (0 = unlimited)
min_transition_weight = 0.01                    # Prune transitions decayed below this floor
auto_prune = true                               # Lazy maintenance every 24h or 1,000 inserts

[project_commands]
enabled = true                                  # Read-only .shell/commands.toml suggestions
max_file_bytes = 65536                          # 64 KiB cap per playbook file
max_entries = 256                               # Max merged commands per directory chain
prior_weight = 1.5                              # Non-decaying virtual transition weight for workflows
global_playbooks_enabled = true                 # Read-only ~/.config/shell/playbooks/*.toml packs
# global_playbooks_dir = "~/.config/shell/playbooks"

[predict]
recency_half_life_days = 14.0                   # Exponential decay half-life (days)
weight_local = 1.0                              # Current canonical directory weight
weight_repo = 0.55                              # Current Git repository root weight
weight_global = 0.25                            # Global history weight
weight_project = 0.45                           # Project workflow prior blend weight
weight_exact = 0.65                             # Exact command chain weight
weight_pattern = 0.35                           # Normalized command-head pattern weight
min_ghost_confidence = 0.25                     # Minimum confidence to display ghost suggestion

[prompt]
git_status = true                               # Show Git branch & dirty indicator
git_timeout_ms = 50                             # Hard latency cap for prompt Git inspection
duration_threshold_ms = 2000                    # Show last command duration when >= threshold
symbol = "$"                                    # Prompt symbol (default "$" for user, "#" for root)

[ui]
max_drawer_rows = 6                             # Max visible rows in inline Up/Down/Tab drawers
syntax_highlighting = true                      # Live command syntax highlighting in composer
ghost_autosuggest = true                        # Dimmed inline ghost suggestion (Right/End accepts)
show_prediction_hints = true                    # Right-aligned trigger/confidence/scope metadata

[startup]
# rc_path = "~/.config/shell/rc"                # Optional interactive startup script
```

### 8.3 Failure & Degradation Semantics

| Failure Scenario | Expected Behavior |
| :--- | :--- |
| **Invalid `config.toml` on startup** | Print actionable file/line parse error to stderr and fall back cleanly to built-in defaults (or fail fast when `--config` was passed explicitly) so the user is never locked out of a shell. |
| **Error in `~/.config/shell/rc`** | Report line number and syntax/runtime diagnostic to stderr, continue remaining valid lines or stop RC execution cleanly, and still launch the interactive prompt (`FR-23`). |
| **Malformed, oversized, or hostile `.shell/commands.toml`** | Skip the offending file/entry cleanly (never executing anything and never stalling prompt render), recording a non-fatal warning inspectable via `history` diagnostics (`FR-14`, `NFR-5`). |
| **SQLite database locked / read-only / corrupt** | Retry up to `busy_timeout = 5000 ms` with `BEGIN IMMEDIATE` write transactions and bounded jittered `SQLITE_BUSY` retry; if still unavailable or unwritable on startup, emit a one-time non-fatal warning and degrade cleanly to in-memory session history without crashing or blocking command execution. |
| **Slow filesystem or huge Git repo** | `PromptWorker` exceeds `git_timeout_ms` (`50 ms`) → omit/defer Git indicator for that prompt cycle without stalling keystrokes (`NFR-2`). |
| **Terminal panic or `SIGTERM`/`SIGHUP`** | Installed panic hook + RAII terminal guard unconditionally disable raw mode, disable bracketed paste, leave alternate screen if active, restore cursor visibility, and restore foreground `termios` (`§3.7`). |
| **Non-UTF-8 paths, env vars, or child output** | Child process output flows raw to the host TTY untouched; filenames and captured substitution output decode safely with lossy UTF-8 where displayed in TUI drawers without panicking. |
