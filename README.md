# `shell`

> **Status:** Early design phase (greenfield — specification, target architecture, and testing strategy authored; implementation not yet started).

`shell` is an interactive UNIX shell written in Rust that pairs classical bash-like command execution on the native host TTY with a calm, inline `ratatui` interface for **per-directory history** (`Up`) and **contextual next-command prediction** (`Down`).

## Planned Highlights (Target v1 Scope)

- **Native TTY + Inline `ratatui` UX:** Runs commands directly on the host terminal with native scrollback and full interactive PTY support (`vim`, `less`, `htop`, `ssh`), rendering inline prompt chrome, live syntax highlighting, ghost autosuggestions, and candidate drawers cleanly at the cursor.
- **Per-Directory Prefix History (`Up`):** Navigates backward through history scoped to the current canonical directory first, honoring any already-typed prefix and seamlessly falling back to repository-bundled project commands, repository history, and global history with clear scope badges (`local` / `project` / `repo` / `global`).
- **Local Next-Command Prediction (`Down`):** Steps forward from the live prompt into the most likely next commands based on recent command sequences, normalized command-head patterns, directory/repository context, optional team-committed project workflows, recency decay, and previous exit status—offline and sub-millisecond.
- **Repository-Bundled Project Playbooks (`.shell/commands.toml`):** Lets teams commit curated, read-only commands and multi-step workflows (with monorepo subdirectory merging and a `history export --project` generator) so newcomers immediately benefit from shared project knowledge without auto-execution risk.
- **Classical Bash-Like Command Language:** Pipelines (`|`, `|&`), redirections (`<`, `>`, `>>`, `2>`, `2>&1`, `&>`, `<<<`), lists (`&&`, `||`, `;`), subshells, quoting, globs, environment/shell variables, `$(...)` command substitution, basic control flow (`if`/`for`/`while`), aliases, builtins, and POSIX job control (`&`, `Ctrl+Z`, `fg`, `bg`, `jobs`).
- **Practical Daily-Driver Ergonomics:** Context-aware inline `Tab` completion, `Ctrl+R` fuzzy history search modal, concurrent SQLite WAL multi-session history, secret redaction, exit-127 typo suppression in predictions, and one-shot `history import` from bash/zsh.

## Documentation

- [`SPECIFICATION.md`](SPECIFICATION.md) — Product motivation, design principles, functional requirements (`FR-1`–`FR-24`), non-functional requirements, and explicit non-goals.
- [`ARCHITECTURE.md`](ARCHITECTURE.md) — Target layered architecture, POSIX execution & job-control pipeline, SQLite WAL schema, repository-bundled playbook discovery & sanitization, multi-signal Markov scoring equations, inline `ratatui` visual contract, and configuration schema.
- [`TESTING.md`](TESTING.md) — Verification pyramid, planned headless & PTY test layers, ten non-negotiable Core Invariants, manual terminal QA checklist, and planned property/benchmark expansion.

## License

[MIT License](LICENSE) — Copyright (c) 2026 Socca Systems.
