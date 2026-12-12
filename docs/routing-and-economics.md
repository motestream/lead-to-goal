# Model Routing & Economics (`schema = 3`)

`ltg` routes delegated work deterministically from `%LOCALAPPDATA%\ltg\models.toml` (seeded from `models.default.toml`). Users can edit `models.toml` freely for single-vendor or multi-vendor setups.

## 1. Seven Verb Kinds

| `kind` | Default Isolation | Purpose |
|---|---|---|
| `read` | `shared` | Search, summarize, classify, and triage logs at any context size |
| `run` | `shared` | Execute specified commands/benchmarks and report (**never edits tracked files**) |
| `edit` | `worktree` | Implement or fix code destined to land |
| `experiment` | `worktree` | Hypothesis -> modify -> measure -> report (no merge) |
| `view` | `shared` | Screenshots, video frames, charts, UI/GUI analysis |
| `review` | `shared` | Independent verification (**`exclude_vendors` required**) |
| `design` | `shared` | Strategy, initial architecture, math, root-cause analysis |

## 2. Stakes-Based Starting Tier & Escalation

Instead of forcing high-stakes tasks to start cheap and wait for failure, `ltg_dispatch` takes `stakes` (`routine | high | critical`) and `attempt` (0-based prior confirmed gate failures; never incremented on `infra_stall`). Choose `stakes` along two axes — **required reasoning/output quality** and **error impact/reversibility**:

- **`routine`** (default): well-scoped work where standard model capability suffices and errors are easy to catch or reverse (normal edits, reviews, reads, runs, follow-up fixes, routine experiments).
- **`high`**: complex, subtle, or cross-cutting work where stronger reasoning/output quality materially improves the outcome or misses are costly.
- **`critical`**: project-shaping or hard-to-reverse work where top-tier insight/quality sets the ceiling (strategy, core architecture, evaluation methodology, or final milestone gates). Requires a concise `stakes_reason` stating what higher quality is needed or what makes an error costly/hard to reverse compared with routine work.

`require_review` is orthogonal to `stakes`: any `edit` can request an independent cross-vendor review with `require_review=true` without escalating `stakes` (`critical` edits always require review).

- `level = base(stakes) + attempt` where `routine = 1`, `high = 2`, `critical = 3`
- `start_rung = min(level, 3)`
- `effort_steps = max(0, level - 3)` (advances within the selected model's `allowed_efforts`, capped at its ceiling)

Thus `stakes = "critical"` on `attempt = 0` starts at **Rung 3's configured base effort** (`xhigh` for `design` and `strategy` driver; `high` for execution ladders such as `edit`, `experiment`, `run`, `view`, and `review` peers), and escalates one effort step per confirmed gate failure (`attempt >= 1`).

## 3. Within-Rung Selection & Specialty Tags

Cost tier is governed by **which rung** a model sits in, not by sorting cheapest-first inside a rung:

1. **Upward fallback:** Search `start_rung..=3` across all hard filters (live availability, `est_ctx_tok <= 0.75 * max_ctx`, `route_ctx_cap`, `exclude_vendors`, pool band). Only `routine` tasks may degrade downward if upward rungs are exhausted.
2. **Per-pool health bands:** Evaluated independently per quota pool using its actual `window_days` (`7` or `30`):
   - `ok`: `remaining > 10%` and pace headroom `h >= 0.75`
   - `unknown` means missing, reset or older than six hours. Low readings remain restrictive until reset.
   - `tight`: `remaining > 10%` and `h < 0.75` (spills over to an `ok` candidate)
   - `reserve`: `3% < remaining <= 10%` (admits `critical` tasks only)
   - `empty`: `remaining <= 3%` (hard stop)
   Stale readings enforce `reserve`/`empty` conservatively without disabling other fresh pools.
3. **Specialty tags (`need`):** Optional closed-vocabulary soft preference (`cua`, `vision`, `science`, `security`, `video`) that promotes matching specialists inside the rung.
4. **Sort key:** `(pool_band, need_miss, rung_group_index, uses_24h, peer_index, instance_index)`. Equal-priority peers (`a@eff | b@eff`) rotate cleanly via `uses_24h`.

## 4. Main session and decision ownership

The optional top-level `[driver]` uses the same provider, quota, context and live effort checks as workers. It requires a confirmed live model ID, even on a partial list. Worker rotation cannot churn the driver. Omitting the section leaves the current driver in place.

| Wake input | Main work | First choice | Other pools in order |
| --- | --- | --- | --- |
| `routine` | Report known results, reconcile queues | Neon medium | Astra 6.3 medium, Opus 5.5 medium |
| `standard` (default) | Maintain the goal, prioritize, delegate, check evidence and recover | Neon high | Astra 6.3 high, Fable 5.2 high, Opus 5.5 high |
| `strategy` | Choose milestones, change direction, settle a difficult tradeoff | Neon xhigh | Astra 6.3 xhigh, Fable 5.2 xhigh, Opus 5.5 xhigh |

If Neon is absent, use the next eligible provider. Astra 6.2 shares its price and quota pool and is excluded from routing, including overrides. A stagnation flag also selects strategy; open workers alone do not override the driver's requested `driver_mode`. Quota profiles support [automatic refresh](operations.md). Manual inputs come from `ltg quota set`, `ltg quota exhaust`, or `ltg_settle(action="quota")` (pass `status="exhausted"` without `reset_at` when a host reports exhaustion without a reset timestamp). Missing readings set `quota_stale` and do not imply measured capacity.

The driver owns the final decision. Before settling a long plan, pivot, major evaluation change or contested decision, dispatch an independent `design` challenge (excluding the **actual author's** underlying vendor when available; match `stakes` to required insight quality and decision impact). Compare assumptions, disconfirming evidence and cost of reversal. Save the choice, next measurable gate and trigger for reopening in `ltg_settle(action="frontier")`. Use `review` (or `require_review=true` on any `edit`) for independent verification of a concrete claim regardless of `stakes`. Small, reversible sequencing stays with the driver.

Supply `current_model` and `current_effort` at wake. Respect explicit user choices with `driver_pinned=true`. Reserved or running work defers changes. After it drains, wake again.

- T3 drivers compare and apply the returned `driver.t3_thread_configure` arguments to their own thread for the next turn. Verify the host response. Only use a fresh context when a roll is needed.
- Orca drivers use `roll_command` from the project root on `handoff` or `ROLL_NOW`. Confirm delivery, then stop the old session. Ordinary effort changes wait for a roll. OpenCode launches omit unsupported effort flags.
- A wake is a recommendation and host action payload. The driver calls the host tool. Never assume a running turn changed model. If a host refuses or lacks the tool, retain the current session and report the limitation.

## 5. Keeping the catalog current

Every wake checks a per-project, per-host catalog revision. On T3, refresh `capabilities_json` on a fresh session, a changed catalog or T3 manifest, or after 30 minutes. Honor host limits on capability calls. Orca queries its installed agents on wake. A dispatch returns the revision and refresh flag too. A stale inventory suppresses driver switches and removal reports. High, critical and explicit model requests require a fresh inventory and confirmed model ID. The 75% context check uses the lower of the catalog, live host and recently observed T3 limits. An explicit model must also fit the routing cap and quota reserve. `ltg doctor` shows inventory freshness separately from unresolved issues.

For idle monitoring, optionally schedule `ltg models check` under your own account every five minutes. It compares the local T3 manifest's current model list with the previous observation and checks Orca for live additions/removals. The first T3 check establishes a baseline. A null host is unavailable. Changes produce a deduplicated local issue and use the existing maintenance webhook if configured. This command never starts a driver. The manifest is a hint only. Confirm actual capabilities before changing the catalog. Reports can lag host inventory updates or an offline PC.

Use `ltg models refresh --cwd <repo> --host t3` with the host's capabilities on stdin, or `--host orca` for live discovery, to update one trusted inventory without advancing its driver. `self-install` updates an unmodified bundled catalog, backing up the prior contents as `models.toml.previous`. Merge changes to a custom catalog manually. Existing MCP processes read the shared file for each dispatch. Reconnect those processes to pick up new binary behavior.

## 6. Calibration evidence

See the [December 2026 driver comparison](driver-benchmarks.md). Automatic effort escalation stops before `persistent`. That host-specific setting requires an explicit override and reason.

## 7. Model Catalog Recalibration Protocol

When live capabilities report genuinely new or removed models, recalibrate `models.default.toml` deterministically rather than by intuition:

1. **Multi-benchmark evidence (>= 15 credible independent suites + effort-matched sweeps):** Gather official pricing `price = [p_in, p_out, r_cache]`, `max_ctx`, `allowed_efforts`, and independent benchmarks across coding (`FrontierCode 2.0` by effort, `Terminal-Bench 4.1`, `FrontierSWE v2`, `CursorBench 4.1`, `Bug Hunt Bench`, `CWE-bench v2`), reasoning/science (`AA Intelligence Index`, `HLE-Diamond`, `Terminal-Bench-Science`, `FrontierMath v2`, `ARC-AGI`), visual/GUI (`OSWorld 2.1`, `MMMU-Pro`, `Chartography`), and extraction/honesty (`ParseBench-2`, `ExtractBench`, `AA-LCR`, `AA-Omniscience` hallucination rate). Never let a single one-sided/missing-cell benchmark overturn head-to-head evidence.
2. **Effective cost:** `c_eff(effort) = (0.05 + 0.95 * r_cache) * p_in + rho(effort) * p_out` (`rho = 0.02` low/med, `0.06` high, `0.10` xhigh, `0.15` max+).
3. **Pareto hygiene:** Within the same underlying vendor, do not place a strictly dominated higher-cost model ahead of a stronger cheaper model sharing the same quota pool. Use wildcard patterns in `[[ignored_models]]` (e.g., `opencode/*-free`) for excluded free/legacy tiers.
4. **Verify** all seven worker kinds and the separate driver policy. Run `cargo test --quiet` and `cargo clippy --all-targets -- -D warnings`. Build and run the new binary's `self-install`, then check the deployed revision and inventories. Preserve local customizations.
