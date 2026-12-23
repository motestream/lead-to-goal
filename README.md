# `ltg` (Lead-to-Goal)

**Gate facts, never shackle thinking.**

`ltg` is a single-binary Rust harness (MCP server + CLI) that helps AI coding agents pursue a single long-term goal (`GOAL.md`) under minimal user-owned invariants (`RULES.md`) across long-horizon projects—without losing context across sessions, repeating ruled-out approaches, or burning quota on unnecessary high-effort calls.

It works natively with **[T3 Code](https://t3.codes)** and **[Orca](https://orca.dev)** on **Windows** (MSVC, Rust 1.91+).

---

## Core Ideas

- **Zero extra API keys:** All LLM inference runs through your existing T3 Code or Orca subscriptions. `ltg` never reads OAuth tokens or provider API keys.
- **Per-project isolation:** All durable state lives outside the git working tree in `%LOCALAPPDATA%\ltg\repos\<repo-id>\` (`state.db`, compressed output blobs, worker briefs, one-shot dispatch tickets). No cross-project shared memory DB.
- **Fresh-context self-rolling:** Instead of letting a main driver thread degrade over hundreds of turns, `ltg_wake` renders a compact state summary (up to 1,800 estimated tokens) from SQLite and signals `ROLL_NOW` so the driver cleanly hands off to a fresh session.
- **0-LLM serialized landing:** `ltg_settle(action="land")` rebases a candidate branch inside an isolated integration worktree, verifies it did not modify `GOAL.md`/`RULES.md`/`AGENTS.md`/`ltg.toml` or `protected_globs`, re-runs the trusted check, and fast-forward merges with `--no-overwrite-ignore`.
- **7-verb fitness routing (`models.toml`):** Tasks route by `kind` (`read | run | edit | experiment | view | review | design`), `stakes` (`routine | high | critical`), `attempt` (failure escalation), optional specialty `need` (`cua | vision | science | security | video`), and `exclude_vendors` (enforced on `review` for cross-vendor independence).

---

## Platform & Threat Model

- **Supported OS:** **Windows 10/11 (x86_64 MSVC)** today. Process sandboxing (Win32 Job Objects), file locking (`LockFileEx`), and MCP stdio isolation currently target Windows; non-Windows targets reject `ltg x` and `ltg mcp`.
- **Supported Hosts:** **T3 Code** (via `delegate_task` + `t3_thread_send`) and **Orca** (via `orca orchestration worker-start` + `orca agent launch`, auto-detected via `ORCA_*` environment variables or explicit `host="orca"`).
- **Guardrail scope:** PreToolUse hooks (`ltg hook --harness claude`) and merge-gate checks (`ltg_settle`) are **defense-in-depth against accidental agent mistakes** (secret reads, contract edits, unsafe recursive deletes, unrouted delegations). Currently, PreToolUse hook enforcement is implemented for **Claude Code**; Codex/Antigravity/OpenCode hooks operate in advisory log-only mode while merge-gate contract checks apply to all hosts.

---

## Quickstart (Windows)

### 1. Build and install the binary

```powershell
git clone https://github.com/motestream/lead-to-goal.git
cd lead-to-goal
cargo build --release
.\target\release\ltg.exe self-install --from .\target\release\ltg.exe
```

This installs `%LOCALAPPDATA%\ltg\bin\ltg.exe`. Add `%LOCALAPPDATA%\ltg\bin` to your `PATH` (or invoke by full path).

### 2. Register the MCP server

Add `ltg` as a stdio MCP server in your host:

- **Name:** `ltg`
- **Command:** `C:\Users\<you>\AppData\Local\ltg\bin\ltg.exe`
- **Args:** `["mcp"]`

`ltg mcp` stays dormant (`{"dormant": true}`) in repositories that have not opted in via `ltg init` / `ltg trust`.

### 3. (Optional) Install Claude Code PreToolUse hooks

```powershell
ltg install --harness claude
# Use --shadow first to observe without blocking; --no-trigger to skip CLAUDE.md bootstrap lines.
# Remove later with:
ltg uninstall --harness claude
```

### 4. Initialize a project

Either tell your agent your long-term goal and hard rules in a new repository (it will call `ltg_init`), or initialize from the CLI:

```powershell
ltg init --cwd C:\path\to\my-project `
  --goal "Achieve <clear, verifiable end-state>." `
  --rules "1. Never read or transmit credentials. 2. Keep all tests green."
```

`ltg init` creates four contract files in your repository and pins `ltg.toml` by SHA-256 in `%LOCALAPPDATA%\ltg\repos\<repo-id>\trust.json`:

```text
my-project/
  GOAL.md      # Single North Star goal (user-owned, protected)
  RULES.md     # Minimal hard invariants (user-owned, protected)
  AGENTS.md    # <=25-line static agent contract (cache-prefix friendly)
  ltg.toml     # Trusted checks, protected_globs, roll thresholds
```

Before the first edit, configure a deterministic offline `[checks.fast]` in `ltg.toml`. Freeze the verification wrapper and any evaluator files used as fixed criteria. Commit the reviewed settings and run `ltg trust`. See the [2.2 migration and operating guide](docs/operations.md) for approval, recovery, shared quotas and diagnostics.

### 5. Customize routing (optional)

On first run, `ltg` writes `%LOCALAPPDATA%\ltg\models.toml` from `models.default.toml`. Edit it freely to match the providers and models you subscribe to (single-vendor or multi-vendor catalogs are both supported).

### 6. Upgrade safely

```powershell
cargo build --release
.\target\release\ltg.exe self-install --from .\target\release\ltg.exe
```

`self-install` swaps the executable atomically with rollback on failure. Reconnect or roll active MCP sessions so they pick up the updated binary. For already running drivers, see [strategy checks and rolling upgrades](docs/strategy.md).

---

## MCP Tools (Main Driver)

| Tool | Purpose |
|---|---|
| `ltg_init` | Initialize `GOAL.md`, `RULES.md`, `AGENTS.md`, `ltg.toml`, and trust the repository |
| `ltg_wake` | Reconcile host state (T3 or Orca), update generation fence, and return a compact summary with paged open work and a separate contract hash |
| `ltg_dispatch` | Select model/effort via `kind` + `stakes` + `attempt` + `need` + `exclude_vendors`, reserve an attempt, write `briefs/<id>.md` & ticket, and return ready-to-run host args (`delegate_task_args` on T3 / `orca_worker_start` on Orca) |
| `ltg_settle` | `bind`, `adopt`, `land` (rebase -> contract diff check -> trusted reverify -> fast-forward merge), `abandon` (preserve in `refs/ltg/attic/<id>`), `park`, `card`, `frontier`, `wait_resolve`, `quota`, `report_issue` |
| `ltg_status` | Summarize verification rate, overrides, worktrees, cards, and quotas |
| `ltg_relay` | [Normal, Relay and Swarm](docs/research-modes.md) for opt-in, budgeted optimization. Read the decision, reserve isolated or explicitly context-only legs, measure and confirm one candidate, then require independent review before landing |
| `ltg_reminder` | List, add, update, remove, complete or snooze project reminders: prompts on an interval, local weekday/day-of-month/time slots, or a single time, listed by `ltg_wake` once due (replaces host scheduled tasks; see [operations](docs/operations.md#reminders-instead-of-scheduled-tasks)) |
| `ltg_ask` | Register what only the owner can settle (decisions, approvals, money, accounts, hands-on steps), record the owner's own replies and hand them back to the driver (see [owner requests](docs/operations.md#owner-requests)) |
| `ltg_inbox` | Show the open requests as a form in the project's owner-inbox thread, with plain text for clients that cannot show it |

## CLI Commands (Workers & Operators)

```text
ltg mcp                                     # Run stdio MCP server
ltg init --cwd <dir> --goal ... --rules ... # Initialize contract & trust repo
ltg trust [--cwd <dir>]                     # Re-pin trusted ltg.toml SHA-256 after manual edits
ltg status [--cwd <dir>] [--days 14] [--json]
ltg x [--attempt <id>] [--check <id>] -- <exe> <args...>
                                            # Redacted, spooled command execution (Job Object + blake3 hash)
ltg slice <sha_prefix> [--lines A:B] [--grep RE]
                                            # Read excerpts from compressed output blobs
ltg close <attempt_id> --status done|failed|waiting --summary "..."
ltg wt gc [--cwd <dir>] [--apply --confirmed-terminal <attempt_id>]           # Garbage-collect pending worktrees
ltg reminder list|add|update|remove|done|snooze [id] [--every 12h | --times 09:00 [--weekdays mon] [--monthdays 1] | --at <time>] ...
                                            # Manage reminders surfaced by ltg_wake once due
ltg ask list [--all] [--json]               # What is waiting on the owner
ltg ask add|update|answer|ack|withdraw|bind [id] --file <args.json>
                                            # Same arguments as the ltg_ask tool
ltg relay decide --objective <id>           # Read-only recommendation for a trusted research objective
ltg relay status --relay <id>               # Campaign state, evidence and next action
ltg upgrade [--cwd <dir>] [--apply]
ltg strategy status [--cwd <dir>]          # Driver consultation cadence and costs
ltg baseline --expect-oid <full_oid> --reason "reviewed manual changes"
ltg reconcile --host t3|orca [--driver-thread <id>]
ltg guard enable --project <id> --thread <id> [--cwd <dir>]
ltg guard hold|resume|alert [--cwd <dir>]
ltg guard receiver [--cwd <dir>]
ltg guard status|scan|pending
ltg quota refresh <alias> [--monitor]
ltg quota use <alias|local>
ltg quota set <pool> <rem_pct> <reset_iso>  # Update non-secret quota snapshot
ltg quota prefer <pool> --until <date>      # Spend a subscription first in every project until a date; repeat for more
ltg doctor [--since-ack] [--ack [--issue <id,...>]] [--json]   # Inspect harness health & catalog drift
ltg doctor defer <provider/model> --reason <text> [--until 3d]  # Schedule a review of a thinly documented model
ltg doctor resolve <provider/model>                           # Close a review after the lead model re-evaluated it
ltg models check                           # Check T3 manifest & live Orca, notify on changes
ltg models refresh --cwd <dir> --host t3   # Read live capabilities JSON from stdin
ltg models refresh --cwd <dir> --host orca # Update Orca inventory without a driver turn
ltg orca capabilities [--json]              # Inspect live Orca installed models
ltg install / uninstall [--harness claude]  # Manage global Claude Code hook
ltg self-install [--from <path>]            # Atomic binary upgrade
```

---

## Autonomous continuation

For an autonomous goal, the driver keeps the next actionable step in its frontier and continues across milestones. On T3, the optional [local recovery guard](docs/driver-recovery.md) detects a lost continuation after the run ends. It needs an enrolled thread, a local monitor and a trusted webhook receiver. It leaves active work alone. Use `ltg guard hold` for an intentional pause.

## Routing Overview (`models.toml`, `schema = 3`)

The main session has a separate optional `[driver]` policy. Pass `driver_mode` to `ltg_wake` for routine coordination, normal work (`standard`), or `strategy`. The driver applies the returned host settings at a safe turn boundary and owns the final decision. Use `driver_pinned=true` to keep an explicit user choice. See [routing, updates and benchmark evidence](docs/routing-and-economics.md).

- **7 verb kinds:**
  - `read` (`shared`): search, summarize, triage logs at any context size
  - `run` (`shared`): execute specified commands/benchmarks and report (**never edits tracked files**)
  - `edit` (`worktree`): implement or fix code destined to land
  - `experiment` (`worktree`): hypothesis -> modify -> measure -> report (no merge)
  - `view` (`shared`): screenshots, video frames, charts, UI/GUI analysis
  - `review` (`shared`): independent verification (use `parent_attempt_id` to derive the excluded vendor or supply `exclude_vendors` for a standalone review)
  - `design` (`shared`): strategy, initial architecture, math, root-cause analysis
- **Stakes-based starting tier:** `routine` starts at Rung 1, `high` at Rung 2, and `critical` starts immediately at Rung 3 + 1 effort step (with required `stakes_reason`). Confirmed gate failures escalate via `attempt`; infrastructure stalls retry at the same level on another vendor.
- **Within-rung selection:** Pool health band (`ok` / `tight` / `reserve` / `empty`, evaluated per pool) -> optional `need` specialty tag (`cua` / `vision` / `science` / `security` / `video`) -> written fitness priority -> 24h peer rotation.

---

## License

MIT — see [LICENSE](LICENSE).
