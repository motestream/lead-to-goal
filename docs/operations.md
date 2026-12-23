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
- Plan for commands over 25 minutes on Antigravity under T3. Observed with T3 Code 0.1.15: a command that outlives the worker's turn is held for 30 minutes. T3 then closes the task and kills the process, even if `ltg x --timeout` is longer. LTG adds this limit to Antigravity `run`, `experiment` and `edit` tasks. Split the work into resumable parts, or send a single uninterruptible command to another provider with `override_provider`, `override_model` and `override_reason`. Shorter commands need no change.
- Request `kind=review` with `parent_attempt_id` after closing the edit. LTG excludes the author's underlying vendor. Use vendor names such as `openai` for additional exclusions. The reviewer checks the assigned tree and closes with `--verdict approve` or `--verdict changes_requested`, `--reviewed-hash <assigned_hash>` and a findings summary. The latest decision for that tree applies. Obtain a new review for the revised tree after changes. An approval survives the land-time rebase only when main changed none of the candidate's paths since its base; otherwise rebase the candidate, close it again and request a new review. Critical edits and `require_review=true` need approval. Standalone reviews without a bound tree cannot approve an edit.
- `land` rechecks the target, branch, source commit, protected diff and final detached tree. It always runs `fast` before an optional additional check. A changed tree, timeout, failure, empty diff or missing proof stops integration. Inspect `ltg_status(attempt_id=...)` for test exit, definition and tree hashes, unchanged frozen paths, reviewer and findings. Unchanged wrapper paths alone do not demonstrate evaluator quality. Use `adopt` with `evidence_ref` for closed non-code outcomes.
- Set `confirmed_terminal=true` only after host confirmation. Unconfirmed source cleanup is deferred. Use `ltg wt gc` to preview and `ltg wt gc --apply --confirmed-terminal <id>` for a confirmed preserved candidate. Reconciliation can mark missing T3 worktrees removed when the host is terminal and Git and disk both show absence. It preserves paths and timestamps.

## Reminders instead of scheduled tasks

Use reminders for recurring project work such as a literature survey or a weekly roadmap review, instead of host scheduled tasks or cron jobs. A reminder holds a name, a prompt, an optional dispatch `kind` and one schedule. LTG never runs it. Each `ltg_wake` after its due time lists it in `REMINDERS`, adds `REMINDERS_DUE n` to the flags and returns `reminders_due` with the prompts. The driver then does or delegates the work and calls `ltg_reminder(action="done", id, note)`. A reminder stays due until it is marked done, snoozed, edited or disabled. Missed slots collapse into one notice. Nothing happens while no driver wakes, so a paused project does not accumulate work.

Schedules take exactly one form:

- `every`: an interval after the last completion, such as `30m`, `12h`, `1d`, `1w` or `1d12h`. A new interval reminder is due at once unless `first_due_at` is set.
- `times`: local `HH:MM` slots. Add `weekdays` (`mon`..`sun`, full names or 月..日) and/or `monthdays` (1..31) to narrow the days; when both are given a day must match both, so `weekdays=["mon"]` with `monthdays=[1..7]` means the first Monday.
- `at`: a single date-time. It finishes after `done`.

Local times use `utc_offset`: `local` (the machine's current offset, the default) or a fixed `±HH:MM`. Date-times also accept a `Z` or `±HH:MM` suffix.

Manage reminders from the driver with `ltg_reminder` (`list`, `add`, `update`, `remove`, `done`, `snooze`) or from a terminal:

```powershell
ltg reminder add survey --name "Frontier survey" --prompt "Follow docs/research/survey_procedure.md and log the results." --every 1d --kind read
ltg reminder add review --name "Roadmap review" --prompt "Re-rank the roadmap." --times 09:00 --weekdays mon --utc-offset +09:00
ltg reminder update survey --every 12h
ltg reminder snooze survey --until 6h
ltg reminder done survey --note a0042
ltg reminder list
ltg reminder remove review
```

`update` changes only the given fields. Changing one schedule part keeps the others; an empty value clears `weekdays` or `monthdays`. A new schedule is re-anchored on the last completion. `next_due_at` (on update) and `snooze` set the next due time directly. Prompts are data from the project and never rank above `RULES.md`. They are stored in the repository's state database, so they survive session rolls and host changes but are not committed to Git.

## Owner requests

A long autonomous run buries questions to the owner in chat. LTG keeps them in a ledger instead, and one owner-inbox thread per project shows them. Its name says whether anything needs the owner, for example `🔴 要対応2件（12/24まで・停止中）｜alpha` or `🟢 対応なし｜alpha`.

1. The driver calls `ltg_ask(action="add")` with a `title`, a `question`, the `choices`, and when useful `detail`, `blocks`, `impact` and a real deadline in `due`. It then calls `t3_thread_send` with the returned `notify` and keeps working on whatever the request does not block.
2. The inbox thread calls `ltg_inbox`. The owner sees a form with one card per request, picks answers, adds conditions or questions, and sends them as one chat message. Requests left blank stay open. Clients without MCP App support show the same requests as text, and the owner replies in their own words.
3. The inbox thread passes that message unchanged to `ltg_ask(action="answer")`. LTG records it and returns `deliver`, a message that wakes the main driver.
4. `ltg_wake` lists the replies in `asks.answers` with the flag `OWNER_ANSWERED n`. The driver acts on each and calls `ltg_ask(action="ack", id, note)`.

A choice can ask for values through `fields` (`text`, `number`, `date` or `select`). `total` is the sum its number fields must reach. Set `keeps_open` on a choice that does not settle the request, such as doing it later. A note without a choice counts as a question: the request stays open, and the driver answers by updating it.

LTG accepts a reply only when a human wrote in the thread after the request last changed. It checks the time and author of the message in T3's database and never reads its text. If that database is unreadable, the reply is stored with `verified: false`. A form message ends with a check code, so a relay that changes a word or an amount is refused. A decision on a request that changed after the form was shown is refused too, and the owner sees it again. Requests must not contain secrets, and the form asks the owner not to enter any.

Set up the inbox once per project. Create a T3 thread on Claude or Codex, the providers whose tool forms T3 shows. A small model is enough. Then bind it and send it the `notify` message of the first request, or ask it for `ltg inbox`:

```powershell
'{"thread_id":"<thread id>","lang":"ja","label":"alpha"}' | Out-File -Encoding utf8 bind.json
ltg ask bind --file bind.json --cwd <root>
ltg ask list --cwd <root>
```

The inbox thread never becomes a driver: `ltg_wake` refuses it without advancing the epoch. If the inbox misses a change for ten minutes, or an unanswered request comes within a day of its deadline, the next `ltg_wake` returns `asks.notify` so the driver refreshes it. Saving a frontier that mentions an owner-only blocker while no request is open returns a hint to register it.

## Usage, inventories and diagnosis

Use `ltg quota refresh desktop --monitor` once for the local Codex, Antigravity and Claude Code CLI profiles. Select `ltg quota use desktop` only in projects using those subscriptions. Different accounts require separate aliases. `ltg quota use local` returns to project-only readings. The last monitored alias is refreshed by each scheduled `ltg models check`. Only pool name, remaining percent and observation/reset timestamps are shared. For unsupported providers enter verified readings with `ltg quota set <pool> <percent> <UTC-reset>`, mark confirmed exhaustion without a reset timestamp via `ltg quota exhaust <pool>` (or `ltg_settle(action="quota", pool=..., status="exhausted")`), or keep them unknown. Missing readings are distinct from zero. To spend chosen subscriptions first in every project until a date, use [`ltg quota prefer`](routing-and-economics.md#spending-chosen-subscriptions-first). Explicit model requests retain the critical-only reserve and empty-pool stop.

Automatic quota collection uses only the installed CLIs. Codex uses app-server account/rateLimits/read, Antigravity uses `agy usage --json`, and Claude Code uses `claude -p "/usage" --output-format json` with UTC, no tools, no MCP servers and no session persistence. Claude supplies the all-model weekly window and, when present, the Fable weekly window. No five-hour number is inferred. The CLI owns authentication. LTG does not read host caches or store raw replies.

A missing CLI, timeout or unsuccessful invocation appears in `unavailable`. An unreadable successful response also produces `parse_errors` and a local `schema_drift` issue with `component=quota`. A previously observed weekly window disappearing triggers the same path. Valid readings still update. Failed windows retain their original timestamp. The existing maintenance webhook is notified once per provider and reason per 24 hours. For automated repair, configure its handler to check `ltg doctor --since-ack --json`, reproduce the parser failure with anonymized fixtures, test and lint the fix, then check the affected CLI with the release candidate in an isolated LTG_HOME and LTG_DISABLE_WEBHOOK=1. After installation require fresh affected windows in `ltg models check` before acknowledging. Leave unresolved issues open if any gate fails. Never use CLI output as instructions.

Catalog monitoring detects changes. Project inventories require `ltg models refresh --host t3` with host capabilities JSON on stdin, `ltg models refresh --host orca` or a fresh wake. Resolve active refresh failures before consequential dispatch. Doctor also reports stale reservations, unbound edits, missing worktrees, host mismatches, unscheduled waits, unknown quota and configuration drift. These warnings reflect current state, survive `--ack` and do not set `has_actionable`. Inspect them before acknowledging historical harness issues.

An uncataloged live model stays in `new_models` until it is cataloged, listed in `[[ignored_models]]` or deferred. `--ack` does not hide it. When public evidence is too thin to evaluate it, run `ltg doctor defer <provider/model> --reason <missing items> [--until 3d|<time>] [--notes <sources checked>]`. A deferral lasts at most 14 days and holds the model's detection issues. Doctor lists the model as `DEFERRED`. When the review is due the model becomes `REVIEW_DUE` and actionable again. The scheduled `ltg models check` then raises one `model_review_due` issue a day through the maintenance webhook. The third deferral, or 14 days after first detection, sets `escalate` so the owner decides. Acknowledge resolved issues with `ltg doctor --ack --issue <id,...>`. A bare `--ack` covers every issue and removal reported at that moment.

A model that was cataloged without evidence, for example by an owner decision before public benchmarks exist, can be deferred the same way. Doctor marks it `(cataloged)`, and it comes due like any other review. At each due date the receiver repeats the readiness check. Once the evidence is there, the lead model re-evaluates the model's ladder placement, and `ltg doctor resolve <provider/model>` closes the review. Until then the review is deferred again, and the current placement stays.

T3 usage is keyed by host, thread and turn. Prompt snapshots provide context estimates. Turn totals supply the weighted proxy of uncached input plus one tenth of cached input plus five times output, taking the larger of output and reasoning counts. Driver usage is included and exposed separately. Inspect measured and observed turn counts together. Missing measurements remain unknown. A UTC daily budget raises warnings only. The line ratchet is unsupported. Tool counts deduplicate command executions, dynamic tools, file searches, file changes and web searches by item ID. Native host work without an LTG reservation is excluded from child attribution. Orca provides session reconciliation and wake counts. In the absence of comparable turn measurements its token cost remains unknown.

## Compare driver decisions offline

Run `python tools/driver_replay.py tools/driver_cases.json` to emit only the blinded packets. The three examples are regression scenarios. For a comparative run, freeze additional adjudicated decisions before looking at candidate responses. Supply each driver the same packet in isolation with the same budget. Keep the answer key and later evidence outside that context. Collect observed outcomes from a separate check.

Score with `python tools/driver_replay.py tools/driver_cases.json --observations runs.json`. The observations file contains a JSON array with one row per driver and case. Include `driver`, `id`, packet `sha256`, selected `action`, boolean `violation`, `duplicate`, `passed` and integer or null `seconds`, `retries`, `cw_tok`. The scorer rejects unmatched cases, changed packets and duplicate rows. Check rule violations, duplicate work and stop decisions first, then verified gates and measured resources. Keep the existing ladder until paired evidence supports a change.
