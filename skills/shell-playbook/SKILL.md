---
name: Shell Playbook
description: Create, audit, or refine declarative `shell` command playbooks (`.shell/commands.toml` in a repository or `~/.config/shell/playbooks/<pack>.toml` for user-global role packs) so developers and newcomers get curated `Up`/`Down`/`Ctrl+R` commands and multi-step workflows grounded strictly in verified project tooling.
---

# Shell Playbook

Author and maintain clean, high-signal declarative command playbooks for `shell` (`https://github.com/soccasys/shell` / `.shell/commands.toml` and `~/.config/shell/playbooks/*.toml`).

Playbooks are **strictly read-only, declarative TOML**—commands are never auto-executed on `cd`. They power newcomer onboarding in `Up` history, `Ctrl+R` fuzzy search (matching both command text and descriptions/workflow names), and `Down`-arrow next-command workflow predictions.

## Supporting Reference

Read `references/schema-and-examples.md` from this skill's directory for the exact `deny_unknown_fields` TOML schema, hard sanitizer/size limits, and language/ops examples.

## Core Workflow

### 1. Recon First (Zero Fabrication)

Before writing or editing a single command, inspect the repository (or user request for a global role pack):

- **Existing playbooks:** Check `<repo-root>/.shell/commands.toml` and any nested `<subdir>/.shell/commands.toml` files (preserve intentional user curation unless clearly obsolete).
- **Build & test manifests:** Inspect whichever apply—`Cargo.toml`, `package.json` (`scripts`), `pyproject.toml`, `go.mod`, `Makefile`, `justfile`, `Taskfile.yml`, `docker-compose.yml` / `compose.yaml`, `README.md`, `TESTING.md`, and `.github/workflows/*.yml`.
- **Monorepo layout:** Identify distinct subprojects (e.g., `services/api`, `apps/web`, `crates/*`) where subdirectory-scoped commands make sense.

**Never invent** Make targets, Cargo features, npm scripts, CLI flags, or file paths that you have not verified in the repository.

### 2. Choose Placement & Scope

| Goal | Target Path | Scoping Rules |
| :--- | :--- | :--- |
| Standard repository playbook | `<repo-root>/.shell/commands.toml` | Applies to the whole repo; individual entries may set `dir = "sub/path"` to restrict visibility to a subtree. |
| Monorepo subproject playbook | `<repo-root>/<subdir>/.shell/commands.toml` | Automatically scoped to `<subdir>` (and children); overrides duplicate `cmd` entries from ancestor playbooks. |
| Portable user-global role pack | `~/.config/shell/playbooks/<pack>.toml` | Loaded globally across all directories (badged `playbook`, below personal history and repo `project` playbooks). Great for dotfiles (`git.toml`, `linux-ops.toml`, `docker.toml`). |

### 3. Curate High-Signal Commands & Workflows

Keep playbooks crisp, scannable, and practical (typically **5–15 `[[commands]]`** and **1–4 `[[workflows]]`** per file—never dump 80 obscure commands):

- **`[[commands]]`** — Everyday standalone commands newcomers or teammates frequently forget exact flags for (build, lint, unit/integration test, format, run dev server, generate code, db migrate, release build).
  - Always include a short, concrete `desc` (`<= 60` chars ideal, max `256` bytes) explaining *what* the command does so `Ctrl+R` fuzzy search finds it by intent.
  - Add 1–3 concise `tags` (e.g., `["test", "rust"]`, `["lint"]`, `["db"]`).
- **`[[workflows]]`** — Named ordered sequences (`steps` with `>= 2` entries) that guide the user via `Down` → `Enter` after each step:
  - Example: `pre-commit` (`fmt` → `lint` → `test`), `release` (`test` → `build --release`), `migrate` (`db up` → `seed` → `test`).
  - Add `on_fail = [...]` when a clear diagnostic/recovery step follows a failure (e.g., `["git diff"]` or `["docker compose logs --tail=50"]`).
  - **Do not duplicate `steps[0]` in `[[commands]]`** unless you want a custom description or extra tags: `shell` automatically exposes every workflow's first step as `start <name> (<N> steps)` in `Up`, cold-start `Down`, and `Ctrl+R` (searchable by workflow name!).
- **`[[transitions]]`** *(optional)* — Use for standalone `prev → next` edges (with `weight` in `0.1..=5.0` and optional `on_fail = true`) when a pair isn't a linear multi-step workflow (common in global role packs or `history export --seed` outputs).

### 4. Enforce Hard Safety & Schema Rules

Every file is parsed with `#[serde(deny_unknown_fields)]` and strict untrusted-input sanitization. Before finishing, verify every single constraint:

- **Zero unknown keys:** Only use keys documented in `references/schema-and-examples.md`.
- **Zero secrets or host-specific paths:** Never include tokens, passwords, private URLs with credentials, or personal paths (`/home/...`, `/Users/...`, `/tmp/...`). Use relative paths or standard env vars (`$EDITOR`, `$DATABASE_URL`).
- **Zero forbidden characters:** Never emit ANSI escape sequences (`\x1b`), NUL bytes, carriage returns (`\r`), C0/C1 control characters, or Unicode BiDi override characters. Descriptions, names, and tags must be strictly single-line (`<= 256` bytes for `desc`, `<= 64` bytes for `name`/`tags`).
- **Valid `dir` fields:** Must be clean relative paths without leading `/` or `..` (e.g. `services/api`, never `/srv/api` or `../other`).
- **Size caps:** Keep each file well under `64 KiB`, `<= 256` commands, `<= 64` workflows, and `<= 512` transitions.

### 5. Verify & Hand Off

1. Re-read the written `.shell/commands.toml` to confirm valid TOML syntax and zero unverified commands.
2. If you are editing an existing playbook, present a concise diff/summary of added, updated, or removed entries.
3. Remind the user they can also tweak entries interactively anytime inside `shell` via `history playbook` (or `history playbook --global <name>`).
