# Architecture

`ltg` (Lead-to-Goal) separates **execution** (owned by your AI coding host: T3 Code or Orca) from **durable state and mechanical verification** (owned by `ltg.exe` + per-repository SQLite WAL).

## Design Principles

1. **Gate facts, never shackle thinking:** `ltg` enforces verifiable facts (did the check pass on the exact candidate tree? did the diff avoid modifying `GOAL.md`/`RULES.md`/`ltg.toml`? did an independent vendor review it?) while leaving planning and problem-solving completely to the agent.
2. **Per-repository isolation:** Each trusted repository gets its own directory at `%LOCALAPPDATA%\ltg\repos\<repo-id>\` (`trust.json`, `state.db`, `blobs/`, `briefs/`, `tickets/`, `land.lock`, `wt-integrate/`). The model catalog is global. Projects can opt into shared quota snapshots for the same subscription. Attempts and work products stay local.
3. **Zero extra API keys:** All inference runs through your existing host subscriptions. `ltg` never reads OAuth tokens or provider API keys.
4. **Fresh-context self-rolling:** Instead of maintaining a growing markdown `STATE.md`, `ltg_wake` generates a summary capped at 1,800 estimated tokens with separate structured fields directly from `state.db` and signals `ROLL_NOW` when prompt/turn budgets are reached.

## Data Flow

1. **Contract (`GOAL.md`, `RULES.md`, `AGENTS.md`, `ltg.toml`):** Created by `ltg init` / `ltg_init`. `ltg.toml` is pinned by SHA-256 in `trust.json`; modifying `ltg.toml` requires explicit user `ltg trust`.
2. **Wake (`ltg_wake`):** Reconciles host trace state (T3 `statev2.sqlite` read-only or Orca `orca agent list --json`), updates the `(epoch, generation)` fence on session rolls, checks default-branch drift, and returns open work, the frontier and a session-scoped contract hash. The [operating guide](operations.md) covers full retrieval and acknowledgement.
3. **Dispatch (`ltg_dispatch`):** Runs deterministic 7-verb fitness routing (`src/route.rs`), atomically reserves an attempt in SQLite, writes a self-contained worker brief (`briefs/<id>.md`) and one-shot ticket (`tickets/unspent/<id>.json`), and returns ready-to-run host arguments (`delegate_task_args` on T3 Code, `orca_worker_start` on Orca).
4. **Worker Execution (`ltg x`, `ltg slice`, `ltg close`):** Child workers need no MCP access. `ltg x` executes commands inside a Win32 Job Object, redacts secrets (`src/redact.rs`), spools outputs `> 12 KB` into gzipped blobs, and stamps `blake3` pre/post tree hashes. `ltg close` records status and summary idempotently.
5. **Serialized Landing (`ltg_settle`):** Acquires `land.lock`, checks target cleanliness, rebases in an isolated integration worktree, rejects any diff touching contract/protected paths, re-runs the trusted check, fast-forward merges with `--no-overwrite-ignore`, and removes owned worktrees only after terminal confirmation. Abandon preserves a clean branch under `refs/ltg/attic/<id>` after confirmation.

## Module Map

- `src/maintenance.rs` — contract migration, verified manual baselines and host reconciliation
- `src/quota.rs` — opt-in local subscription profiles and usage collection

- `src/main.rs` — CLI entry point
- `src/mcp.rs` — Synchronous JSON-RPC 2.0 stdio MCP server (5 tools)
- `src/route.rs` — v3 7-verb fitness router, stakes/attempt escalation, per-pool quota bands
- `src/orca.rs` — Native Orca host adapter (`worker-start`, capabilities, live agent reconciliation)
- `src/trace.rs` — Read-only T3 Code trace ingestion
- `src/git.rs` — `blake3` tree hashing, serialized rebase/land queue, attic preservation, worktree GC
- `src/db.rs` — SQLite WAL storage and versioned schema migrations (`PRAGMA user_version`)
- `src/hook.rs` — PreToolUse guardrail hook (`claude`), ticket verification, `install`/`uninstall`
- `src/runner.rs` — `ltg x` check runner, `ltg slice`, `ltg close`
- `src/redact.rs` — Streaming secret redaction and gzip blob spooling
- `src/doctor.rs` — Diagnostics, issue logging, atomic `self-install` with rollback
- `src/win.rs` — Win32 Job Objects, `LockFileEx`, atomic file writes, path normalization
