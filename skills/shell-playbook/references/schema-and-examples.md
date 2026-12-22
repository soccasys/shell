# `shell` Playbook Schema & Examples

## Exact TOML Schema (`deny_unknown_fields`)

All top-level arrays are optional. Unknown keys anywhere in the file cause the playbook to be rejected with a non-fatal load warning.

### `[[commands]]`

| Key | Type | Required | Constraints |
| :--- | :--- | :--- | :--- |
| `cmd` | `string` | Yes | Non-empty, `<= 4096` bytes, no NUL/`\r`/ESC/C0-C1/BiDi controls |
| `desc` | `string` | No | Single-line, `<= 256` bytes, no control/escape/BiDi chars |
| `dir` | `string` | No | Clean relative subpath (no leading `/`, no `..`); restricts entry to that subtree |
| `tags` | `array<string>` | No | Up to 8 single-line tags (`<= 64` bytes each) |

### `[[workflows]]`

| Key | Type | Required | Constraints |
| :--- | :--- | :--- | :--- |
| `name` | `string` | Yes | Single-line, `<= 64` bytes (searchable in `Ctrl+R`!) |
| `steps` | `array<string>` | Yes | At least **2** valid commands; `steps[0]` is auto-registered as `start <name> (<N> steps)` |
| `on_fail` | `array<string>` | No | Up to 8 recovery commands suggested on `Down` if any step exits non-zero |
| `dir` | `string` | No | Clean relative subpath restricting workflow visibility |

### `[[transitions]]`

| Key | Type | Required | Constraints |
| :--- | :--- | :--- | :--- |
| `prev` | `string` | Yes | Trigger command (matched both exact and normalized head/subcommand) |
| `next` | `string` | Yes | Suggested next command on `Down` |
| `weight` | `float` | No | Clamped to `[0.1, 5.0]` (default `1.0`) |
| `on_fail` | `bool` | No | `false` = suggest after exit `0` (default); `true` = suggest after non-zero exit |

### Hard Loader Limits

- Max file size: **`64 KiB`** (`65536` bytes, configurable via `[project_commands] max_file_bytes`)
- Max merged commands: **`256`**
- Max workflows: **`64`**
- Max transitions: **`512`**
- Max user-global playbook files in `~/.config/shell/playbooks/`: **`32`**

---

## Example 1: Rust Workspace (`.shell/commands.toml`)

```toml
# Project command playbook for `shell` (read-only suggestions; never auto-executed)

[[commands]]
cmd = "cargo test --workspace"
desc = "Run full workspace test suite"
tags = ["test", "rust"]

[[commands]]
cmd = "cargo clippy --workspace --all-targets -- -D warnings"
desc = "Strict clippy lint across all targets"
tags = ["lint", "rust"]

[[commands]]
cmd = "cargo build --release"
desc = "Build optimized release binary"
tags = ["build"]

[[workflows]]
name = "pre-commit"
steps = [
  "cargo fmt --check",
  "cargo clippy --workspace --all-targets -- -D warnings",
  "cargo test --workspace",
]
on_fail = ["git diff"]
```

## Example 2: Monorepo With Subdirectory Scoping (`.shell/commands.toml`)

```toml
[[commands]]
cmd = "docker compose up -d db redis"
desc = "Start local Postgres and Redis"
tags = ["dev", "docker"]

[[commands]]
cmd = "pnpm dev"
desc = "Start frontend dev server"
dir = "apps/web"
tags = ["dev", "web"]

[[commands]]
cmd = "uv run pytest -q"
desc = "Run API unit tests"
dir = "services/api"
tags = ["test", "python"]

[[workflows]]
name = "api-check"
dir = "services/api"
steps = [
  "uv run ruff check .",
  "uv run mypy src",
  "uv run pytest -q",
]
on_fail = ["git diff -- services/api"]
```

## Example 3: User-Global Linux Ops Role Pack (`~/.config/shell/playbooks/linux-ops.toml`)

```toml
[[commands]]
cmd = "systemctl --failed"
desc = "List failed systemd units"
tags = ["systemd", "ops"]

[[commands]]
cmd = "ss -tulpn"
desc = "Show listening TCP/UDP sockets and processes"
tags = ["net", "ops"]

[[commands]]
cmd = "journalctl -p err -n 50 --no-pager"
desc = "Last 50 error-level journal entries"
tags = ["logs", "ops"]

[[transitions]]
prev = "systemctl restart <arg>"
next = "journalctl -p err -n 50 --no-pager"
weight = 2.0
on_fail = true
```
