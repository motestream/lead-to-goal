# Strategy consultations in ltg 2.5

Every trusted project has an independent strategy clock. With a T3 guard only the enrolled main driver receives strategy work. A wake with a different thread id leaves that clock alone. The driver owns all decisions. There is no scheduler, automatic host launch, change to pinned models, or change to mandatory reviews.

## Roles and models

| Consultation | Model & effort | Purpose |
|---|---|---|
| Regular evaluation (`regular`) | `gemini-4-carbon@high` | Long-horizon trajectory audit against `GOAL.md`, catching myopic local optimization, silently deferred plans, and verification/metric blind spots |
| Major pre-decision review (`major`) | `gemini-4-carbon@high` | Pre-decision gate before major resource commitments, direction changes, or stopping/demoting a planned design (separating core-concept flaws from initial implementation or verification flaws) |
| Stuck / diagnostic consultation (`stuck`) | `gpt-6.3-astra@xhigh` | Root-cause forensics from code, configs, logs, and verification data, plus the lowest-cost isolating check before abandoning a direction |
| Zero-base strategy planning (`replan`) | `gemini-4-carbon@high` + `gpt-6.3-astra@xhigh` + `claude-fable-5-2@xhigh` | Three independent first-principles blueprints covering current baseline limits, medium/long-term architectural initiatives, and staged progression |

## Driver workflow

- Inspect `strategy` on wake. Treat overdue waits, uncollected results, outstanding review findings, experiments missing records, stagnating experiment streaks without landings, and landings since the frontier as leads. Check the actual receipt before acting.
- Before a roll, put verified facts, progress, protected long-term designs (with revisit conditions for paused bets), active owners, safety obligations and blockers first in `frontier`. Follow with a standalone `NEXT` heading, doubtful assumption, next action and reversal condition. Keep the combined handoff under 1,000 generated tokens. On a provider session change, choose a long-horizon priority directly from `GOAL.md` and facts first, then fetch the full frontier via `ltg_status` and reconcile before acting.
- Use the returned `strategy.dispatch` fields in `ltg_dispatch` with the current epoch, generation, a neutral title, and factual file/data paths only (do not bias advisors with conclusions or hide overall plans). `ltg_dispatch` preserves the canonical read-only charter automatically. Launch asynchronously in separate contexts, bind immediately and adopt closed reports with `evidence_ref`. Skip unavailable routes and never wait just to run a consultation.
- Signal material events **before** committing or abandoning via `ltg strategy event --thread <driver-id> --kind <kind> --ref <stable-id>`:
  - `anomaly` or `stuck` (or `conflict` / 12-hour `blocked` / 3 repeated `gate_fail`s): route initial implementation underperformance or stalls to Astra `6.3 xhigh` for root-cause diagnosis first, rather than immediately abandoning the design.
  - `abandon` or `major`: run Carbon `high` pre-decision review **before** stopping/pausing a planned design, changing acceptance gates, or committing major resources.
  - `result` or `direction`: record material evidence for regular cadence eligibility (`resolved` clears a `blocked` clock).
  - `phase` or `pivot`: trigger three-vendor zero-base replanning (`reuse` records an equivalent completed three-vendor replan and resets clocks).
- Rate each completed consultation via `ltg strategy outcome --thread <driver-id> --ref <attempt-id> --kind useful,changed --wait-seconds 0` (`useful`, `changed`, `unblocked`, `duplicate`, `waited`, or `none`).

## Cadence and quota pacing

- **Regular (`gemini-4-carbon@high`)**: eligible after 8 hours and 20 completed non-advisory tasks or a `result`/`direction` signal, or after 14 hours with activity (at most 2 per rolling 24 hours). If an `experiment` attempt is actively running when `regular` becomes due, it defers up to 2 hours to align with the settlement boundary. Completing `major` or `replan` resets the regular timer.
- **Zero-base replan (`Carbon + Astra + Fable`)**: eligible after 72 hours with meaningful new work (`>= 25` tasks or new signals) or on `phase`/`pivot`, guarded by a **24-hour hard cooldown** between replans (`phase`/`pivot` within 24 hours of a completed replan routes to `major` instead).
- **Pace-relative quota rule**: for each pool window $W$ (`7d` weekly, `30d` monthly), pace deficit is `remaining_pct + 5% < (time_to_reset / W) * 100%`.
  - `remaining_pct >= 5%` and within pace (`remaining_pct + 5% >= remaining_time_pct`): full operation (even near reset at 6–14%).
  - `remaining_pct >= 5%` and behind pace: halve `regular` cadence (16–28 hours, max 1/day) and step `claude-fable-5-2` in `replan` from `xhigh` to `high`; keep `major` and `stuck` active.
  - `remaining_pct < 5%` (conservation mode): pause `regular` and conserve `<5%` replan peers when at least two healthy peers remain; reserve remaining capacity for critical `major`/`stuck` decisions. Exhausted pools (`<=3%`) spill over to a healthy secondary pool endpoint when configured (such as `google-ai-plan-monthly` for `gemini-4-carbon`) or defer cleanly.

## Rolling upgrade

After `self-install`, run `ltg strategy bridge --cwd <root>` once per enrolled project still served by `<2.5` MCP processes. This installs or upgrades the idempotent reminder `ltg-strategy-v1` so older connected MCP sessions invoke `ltg strategy check --thread <driver-id>` (`2.5.0` binary) and seamlessly upgrade any unreserved legacy `2.4` pending tickets in-place. Native `2.5` wakes filter this reminder automatically.
