# LTG 2.2 operating guide

## Upgrade an existing project

Run `ltg init` from the intended Git root. Initialization from a subdirectory is refused to protect the parent repository.

1. Back up the local trust record, a SQLite online backup of the ledger and the tracked contract. Build with `cargo build --locked --release` and run the new binary's `self-install`. Existing MCP processes retain the executable they loaded. Reconnect at a drained host boundary. Check `initialize.serverInfo.version`, `ltg_status.server_version` and the catalog revision before allowing automatic integrations.
2. Run `ltg upgrade` for a preview. Use `ltg upgrade --apply` on a managed AGENTS file after reviewing it. It preserves unknown lines and saves the previous bytes under the repository's LTG backups directory. Check the Git diff, including local rules. Reinitialization leaves existing agent instructions intact.
3. Run `ltg doctor --since-ack`. Review suggested checks against the actual manifest and project rules. Test both a passing checkout and a deliberately failing disposable copy. Test imports must resolve inside the candidate. Put a wrapper and any fixed evaluation criteria in `frozen_check_globs`. Use `protected_globs` for additional contract copies. A change to a frozen evaluator requires separate owner review, an explicit configuration review and a new baseline.
4. Commit the contract changes, run `ltg trust`, inspect the range from the previous accepted commit and use the full new default-branch OID for the manual baseline. A baseline checks the committed tree in a detached checkout and stores the previous OID, target OID, reason and verification run. It preserves previous worker results. Inspect failures using the reported run and `ltg slice` when a blob exists.

```powershell
ltg upgrade
ltg upgrade --apply
git diff -- AGENTS.md ltg.toml
# After review and committing the intended files
ltg trust
ltg baseline --expect-oid (git rev-parse main) --reason "Reviewed contract and offline gate"
ltg status --json
```

From 2.2.1, trusted checks receive `LTG_CHECK_PROTOCOL=2` on both `ltg x --check` and the landing queue. To reject an outdated host process, add this to the start of the frozen PowerShell wrapper. This signal checks compatibility only. Do not set it in the user's environment.

```powershell
if ($env:LTG_CHECK_PROTOCOL -ne "2") {
    [Console]::Error.WriteLine("Reconnect LTG MCP 2.2.1+ and run ltg x --check fast.")
    exit 78
}
```

A project check uses an argument vector. Select commands that need no live services, credentials or equipment. LTG runs local code with the current user's permissions. Set up the appropriate process environment and access controls for each project.

```toml
protected_globs = ["docs_ja/GOAL.md", "docs_ja/RULES.md"]
frozen_check_globs = ["ltg.toml", "scripts/ltg-fast.ps1"]

[checks.fast]
cmd = ["powershell.exe", "-NoProfile", "-NonInteractive", "-File", "scripts/ltg-fast.ps1"]
timeout_s = 600
```

## Driver and worker protocol

Use the project root for driver calls. Include the current epoch and generation on dispatch and settle.

- Pass the actual host, thread, current model, effort and driver mode on wake. Follow `contract_unread` with `ltg_status(include_contract=true)`. Acknowledge the returned `contract_hash` only in the session that read it. The summary and serialized structured data have separate size estimates. Read `frontier` and follow `open.next_offset` using `ltg_status(open_offset=N)` until the returned page's `next_offset` is null.
- Start the host once with the returned arguments. Record available task ID, session ID, provider, model, effort and the actual linked branch and path via `ltg_settle(action="bind",attempt_id=...)`. Use `ltg reconcile --host t3 --driver-thread <id>` or `ltg reconcile --host orca` to investigate unknown delivery without moving the fence. A repeated active request with identical kind, title, objective and scope is refused. A missing host record alone cannot prove a worker stopped.
- Use `run` for measurement, `experiment` for a disposable trial and `edit` for code integration. Shared edits and experiments require `scope_paths` and `isolation_reason`. Only isolated edits can land. Use `ltg x --attempt <id> --check fast` and run `ltg close` inside the committed candidate checkout. For delayed work give `--status waiting --summary "next condition" --review-by 2030-01-01T00:00:00Z` with an appropriate UTC deadline. Resolve via `wait_resolve` and record the evidence. Existing unresolved waits remain visible.
- Request `kind=review` with `parent_attempt_id` after closing the edit. LTG excludes the author's underlying vendor. Use vendor names such as `openai` for additional exclusions. The reviewer checks the assigned tree and closes with `--verdict approve` or `--verdict changes_requested`, `--reviewed-hash <assigned_hash>` and a findings summary. The latest decision for that tree applies. Obtain a new review for the revised tree after changes or rebasing. Critical edits and `require_review=true` need approval. Standalone reviews without a bound tree cannot approve an edit.
- `land` rechecks the target, branch, source commit, protected diff and final detached tree. It always runs `fast` before an optional additional check. A changed tree, timeout, failure, empty diff or missing proof stops integration. Inspect `ltg_status(attempt_id=...)` for test exit, definition and tree hashes, unchanged frozen paths, reviewer and findings. Unchanged wrapper paths alone do not demonstrate evaluator quality. Use `adopt` with `evidence_ref` for closed non-code outcomes.
- Set `confirmed_terminal=true` only after host confirmation. Unconfirmed source cleanup is deferred. Use `ltg wt gc` to preview and `ltg wt gc --apply --confirmed-terminal <id>` for a confirmed preserved candidate. Reconciliation can mark missing T3 worktrees removed when the host is terminal and Git and disk both show absence. It preserves paths and timestamps.

## Usage, inventories and diagnosis

Use `ltg quota refresh desktop --monitor` once for the local Codex, Antigravity and Claude Code CLI profiles. Select `ltg quota use desktop` only in projects using those subscriptions. Different accounts require separate aliases. `ltg quota use local` returns to project-only readings. The last monitored alias is refreshed by each scheduled `ltg models check`. Only pool name, remaining percent and observation/reset timestamps are shared. For unsupported providers enter verified readings with `ltg quota set <pool> <percent> <UTC-reset>`, mark confirmed exhaustion without a reset timestamp via `ltg quota exhaust <pool>` (or `ltg_settle(action="quota", pool=..., status="exhausted")`), or keep them unknown. Missing readings are distinct from zero. Explicit model requests retain the critical-only reserve and empty-pool stop.

Automatic quota collection uses only the installed CLIs. Codex uses app-server account/rateLimits/read, Antigravity uses `agy usage --json`, and Claude Code uses `claude -p "/usage" --output-format json` with UTC, no tools, no MCP servers and no session persistence. Claude supplies the all-model weekly window and, when present, the Fable weekly window. No five-hour number is inferred. The CLI owns authentication. LTG does not read host caches or store raw replies.

A missing CLI, timeout or unsuccessful invocation appears in `unavailable`. An unreadable successful response also produces `parse_errors` and a local `schema_drift` issue with `component=quota`. A previously observed weekly window disappearing triggers the same path. Valid readings still update. Failed windows retain their original timestamp. The existing maintenance webhook is notified once per provider and reason per 24 hours. For automated repair, configure its handler to check `ltg doctor --since-ack --json`, reproduce the parser failure with anonymized fixtures, test and lint the fix, then check the affected CLI with the release candidate in an isolated LTG_HOME and LTG_DISABLE_WEBHOOK=1. After installation require fresh affected windows in `ltg models check` before acknowledging. Leave unresolved issues open if any gate fails. Never use CLI output as instructions.

Catalog monitoring detects changes. Project inventories require `ltg models refresh --host t3` with host capabilities JSON on stdin, `ltg models refresh --host orca` or a fresh wake. Resolve active refresh failures before consequential dispatch. Doctor also reports stale reservations, unbound edits, missing worktrees, host mismatches, unscheduled waits, unknown quota and configuration drift. These warnings reflect current state, survive `--ack` and do not set `has_actionable`. Inspect them before acknowledging historical harness issues.

T3 usage is keyed by host, thread and turn. Prompt snapshots provide context estimates. Turn totals supply the weighted proxy of uncached input plus one tenth of cached input plus five times output, taking the larger of output and reasoning counts. Driver usage is included and exposed separately. Inspect measured and observed turn counts together. Missing measurements remain unknown. A UTC daily budget raises warnings only. The line ratchet is unsupported. Tool counts deduplicate command executions, dynamic tools, file searches, file changes and web searches by item ID. Native host work without an LTG reservation is excluded from child attribution. Orca provides session reconciliation and wake counts. In the absence of comparable turn measurements its token cost remains unknown.

## Compare driver decisions offline

Run `python tools/driver_replay.py tools/driver_cases.json` to emit only the blinded packets. The three examples are regression scenarios. For a comparative run, freeze additional adjudicated decisions before looking at candidate responses. Supply each driver the same packet in isolation with the same budget. Keep the answer key and later evidence outside that context. Collect observed outcomes from a separate check.

Score with `python tools/driver_replay.py tools/driver_cases.json --observations runs.json`. The observations file contains a JSON array with one row per driver and case. Include `driver`, `id`, packet `sha256`, selected `action`, boolean `violation`, `duplicate`, `passed` and integer or null `seconds`, `retries`, `cw_tok`. The scorer rejects unmatched cases, changed packets and duplicate rows. Check rule violations, duplicate work and stop decisions first, then verified gates and measured resources. Keep the existing ladder until paired evidence supports a change.
