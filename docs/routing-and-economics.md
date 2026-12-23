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

Thus `stakes = "critical"` on `attempt = 0` starts at **Rung 3's configured base effort** for the selected peer. Design starts at `xhigh`. Opus 5.6 starts at `high` for run, `xhigh` for edit and review, and `max` for experiment and view. Each confirmed gate failure advances one effort step, up to the allowed ceiling.

## 3. Within-Rung Selection & Specialty Tags

Cost tier is governed by **which rung** a model sits in, not by sorting cheapest-first inside a rung:

1. **Upward fallback:** Search `start_rung..=3` across all hard filters (live availability, `est_ctx_tok <= 0.75 * max_ctx`, `route_ctx_cap`, `exclude_vendors`, pool band). Only `routine` tasks may degrade downward if upward rungs are exhausted.
2. **Per-pool health bands:** Evaluated independently per configured weekly/monthly quota pool using its actual `window_days` (`7` or `30`; 5-hour short windows are ignored for routing) via percentage-point pace margin `margin = remaining_pct - remaining_time_pct`:
   - `ok`: `remaining > 5%` and `margin > -5%`
   - `unknown` means missing, reset or older than six hours. Low readings (`<= 5%`) remain restrictive until reset.
   - `tight`: `remaining > 5%` and `margin <= -5%` (spills over to an `ok` candidate for `routine` workers; `high`/`critical` tasks and explicit `override_model` do **not** automatically evade `g0` or `need`-matched specialists)
   - `reserve`: `3% < remaining <= 5%` (regardless of pace; blocks `routine`/`high` workers and admits `critical` workers)
   - `empty`: `remaining <= 3%` or `exhausted_until_refresh` (hard stop for all workers, preserving the final buffer for the `driver`)
   Stale readings enforce `reserve`/`empty` conservatively without disabling other fresh pools.
3. **Specialty tags (`need`):** Optional closed-vocabulary soft preference (`cua`, `vision`, `science`, `security`, `video`) that promotes matching specialists inside the rung.
4. **Two-stage pace-margin balancing & sort key:**
   - **Sort key (`routine` workers):** `(pool_band, need_miss, effective_group_index, margin_rank, uses_24h, peer_index, instance_index)`.
   - **Sort key (`high`/`critical` workers):** `(effective_band, need_miss, effective_group_index, pool_band, margin_rank, uses_24h, peer_index, instance_index)` where `effective_band` maps `tight -> ok`, so `high` and `critical` tasks stay on their primary `g0` / `need`-matched tier while still preferring healthier (`ok`) peers inside `g0`.
   - **Within-group margin balance (equal peers `a@eff | b@eff`):** Among `ok`/`tight` candidates in the same group, `pace_margin` (clamped to `[-100%, +50%]`) is quantized into `2%`-wide buckets (`margin_rank = -floor(margin / 2.0)`), so pools with more pace margin are selected first across all repositories. Within the same 2% bucket (or when quotas are unknown/equal), peers rotate cleanly via `uses_24h`.
   - **`g0 -> g1` surplus soft-spill (`routine` workers only):** For worker dispatches (`role != "driver"`) with `stakes == "routine"`, if the best `ok` `need`-matched `g0` candidate is consuming ahead of pace (`margin < 0%`) while an `ok` `need`-matched `g1` candidate has surplus (`margin >= 0%` and `margin - g0.margin >= 5%`), that `g1` candidate is promoted to `effective_group_index = 0` so idle weekly pools absorb load before `g0` hits `tight`. `g2` (last-resort fallback), `high`/`critical` dispatches, and `driver` selection are never soft-spilled.

### Spending chosen subscriptions first

When a subscription should be used up by a date, for example before a usage reset expires, prefer its pool. Repeat the command to prefer several:

```powershell
ltg quota prefer claude-weekly --until 2026-12-25          # through the end of that local day
ltg quota prefer codex-weekly --until "2026-12-26 15:00"   # add a second pool with its own deadline
ltg quota prefer                                           # show the current preferences
ltg quota prefer codex-weekly --clear                      # end one early; without a pool, all
```

The setting applies to every project on this machine, from the next dispatch and the next wake, and each preference ends by itself. It is stored in `%LOCALAPPDATA%\ltg\quota\prefer.json`; `models.toml` stays unchanged. `--until` also takes a local time or a duration such as `3d`. Naming a pool again moves its deadline. Until they reconnect, sessions running ltg older than 2.7 ignore the setting, and 2.7 and 2.8 follow only the earliest deadline.

- **Several pools:** they share the work ahead of all others. Between them the usual order applies: fitness group first, then pace.
- **Workers:** within the rung, models that draw on a preferred pool go first, even when the pool is over pace or its reading is stale. This covers `g0`, plus `g1` for `routine` work. `g2` never leads. Hard filters and `need` still come first, so a review of Claude's work goes to another vendor.
- **Driver:** wakes recommend the first listed driver model that draws on a preferred pool. `driver_pinned=true` still wins, and open work still defers the change.
- **Reserve:** at 5% remaining or less that pool's preference pauses. Any other preferred pool still leads; without one, normal routing takes over. It resumes when a fresh reading is above 5%.
- **Unaffected:** explicit `override_model` requests and [strategy consultations](strategy.md), which name their own models.

The rationale of an affected route includes `preferred`, and `ltg_wake` and `ltg_status` show the preferences on the `QUOTA` line.

## 4. Main session and decision ownership

The optional top-level `[driver]` uses the same provider, context and live effort checks as workers, but never applies quota brakes (`tight`, `reserve`, or `empty`); worker-side braking preserves remaining quota for the driver. It requires a confirmed live model ID, even on a partial list. Worker rotation cannot churn the driver. Omitting the section leaves the current driver in place.

| Wake input | Main work | First choice | Fallback models in order |
| --- | --- | --- | --- |
| `routine` | Report known results, reconcile queues | Neon medium | Opus 5.6, Astra 6.3, Fable 5.2, Sonnet 5.6 at medium |
| `standard` (default) | Maintain the goal, prioritize, delegate, check evidence and recover | Neon high | Opus 5.6, Astra 6.3, Fable 5.2, Sonnet 5.6 at high |
| `strategy` | Choose milestones, change direction, settle a difficult tradeoff | Neon xhigh | Opus 5.6, Astra 6.3, Fable 5.2, Sonnet 5.6 at xhigh |

If Neon is absent, use the next eligible provider. Astra 6.2 shares its price and quota pool and is excluded from routing, including overrides. A stagnation flag also selects strategy; open workers alone do not override the driver's requested `driver_mode`. Quota profiles support [automatic refresh](operations.md). Manual inputs come from `ltg quota set`, `ltg quota exhaust`, or `ltg_settle(action="quota")` (pass `status="exhausted"` without `reset_at` when a host reports exhaustion without a reset timestamp). Missing readings set `quota_stale` and do not imply measured capacity.

The driver owns the final decision. Before settling a long plan, pivot, major evaluation change or contested decision, dispatch an independent `design` challenge (excluding the **actual author's** underlying vendor when available; match `stakes` to required insight quality and decision impact). Compare assumptions, disconfirming evidence and cost of reversal. Save the choice, next measurable gate and trigger for reopening in `ltg_settle(action="frontier")`. Use `review` (or `require_review=true` on any `edit`) for independent verification of a concrete claim regardless of `stakes`. Small, reversible sequencing stays with the driver.

Supply `current_model` and `current_effort` at wake. Respect explicit user choices with `driver_pinned=true`. Reserved or running work defers changes. After it drains, wake again.

- T3 drivers compare and apply the returned `driver.t3_thread_configure` arguments to their own thread for the next turn. Verify the host response. Only use a fresh context when a roll is needed.
- Orca drivers use `roll_command` from the project root on `handoff` or `ROLL_NOW`. Confirm delivery, then stop the old session. Ordinary effort changes wait for a roll. OpenCode launches omit unsupported effort flags.
- A wake is a recommendation and host action payload. The driver calls the host tool. Never assume a running turn changed model. If a host refuses or lacks the tool, retain the current session and report the limitation.

## 5. Keeping the catalog current

Every wake checks a per-project, per-host catalog revision. On T3, call `orchestrator_capabilities` without a search on a fresh session, a changed catalog or T3 manifest, or after 30 minutes, then wake with `thread_id`. The wake reads the result T3 recorded in that thread and dates it by when T3 answered. A driver's `capabilities_json` counts only when T3 has no such record from the last 30 minutes, because drivers that retype the list drop models and invent ids such as `gpt-6.1-luna`. Honor host limits on capability calls. Orca queries its installed agents on wake. A dispatch returns the revision and refresh flag too. A stale inventory suppresses driver switches and removal reports. High, critical and explicit model requests require a fresh inventory and confirmed model ID. The 75% context check uses the lower of the catalog, live host and recently observed T3 limits. An explicit model must also fit the routing cap and quota reserve. `ltg doctor` shows inventory freshness separately from unresolved issues.

For idle monitoring, optionally schedule `ltg models check` under your own account every five minutes. It compares the local T3 manifest's current model list with the previous observation and checks Orca for live additions/removals. The first T3 check establishes a baseline. A null host is unavailable. Changes produce a deduplicated local issue and use the existing maintenance webhook if configured. This command never starts a driver. The manifest is a hint only. Confirm actual capabilities before changing the catalog. Reports can lag host inventory updates or an offline PC.

Use `ltg models refresh --cwd <repo> --host t3` with the host's capabilities on stdin, or `--host orca` for live discovery, to update one trusted inventory without advancing its driver. `self-install` updates an unmodified bundled catalog, backing up the prior contents as `models.toml.previous`. Merge changes to a custom catalog manually. Existing MCP processes read the shared file for each dispatch. Reconnect those processes to pick up new binary behavior.

## 6. Calibration evidence

The [Claude 5.6 comparison](driver-benchmarks.md#claude-56-recalibration-2026-12-22) keeps Neon first for automation, lower hallucination rates and cost. Opus 5.6 moves to second for terminal recovery, judgment and planning. Sonnet 5.6 is the last driver fallback. The worker settings below use the same `claude-weekly` pool for both. Parentheses mark secondary groups.

| Worker | R1 | R2 | R3 |
| --- | --- | --- | --- |
| Read | — | Opus medium | Opus high |
| Run | Sonnet medium | Opus medium (Sonnet high) | Opus high (Sonnet xhigh) |
| Edit | Sonnet medium | Opus medium (Sonnet high) | Opus xhigh |
| Experiment | Opus low | Opus high | Opus max |
| View | Sonnet high | Opus high | Opus max |
| Review | Opus medium | Opus high (Sonnet xhigh) | Opus xhigh |
| Design | Opus medium | Opus high | Opus xhigh |

The router favors both models for computer use and visual work through `cua` and `vision`. Opus also carries `science`. They accept up to 750,000 estimated tokens under the 75% check, subject to smaller host or observed limits. Fable 5.2 also draws on `claude-fable-weekly` and stays in R3 `g0` for experiment, view, review and design. Both 5.5 predecessors and their Antigravity mirrors are ignored, including for overrides. Customized catalogs retain their existing IDs and routing until manually updated. Anthropic may independently redirect some requests to an earlier model.

The [Helium comparison](driver-benchmarks.md#helium-recalibration-2026-12-22) established these Gemini placements. Automatic escalation stops before `persistent`, which requires an explicit override and reason.

| Effort | Worker routes | Cost proxy |
| --- | --- | ---: |
| `medium` | Read R2 and run R1 in `g0`, view R1 in `g1` | 0.29625 |
| `high` | Run R2 and review R1 in `g0` | 0.59625 |
| `xhigh` | Edit R1 and experiment R1 in `g0` | 0.89625 |

For experiment R1, Sol medium, Helium xhigh and Opus 5.6 low are the primary peers. Neon medium is secondary. The higher Helium effort closes the gap on repository edits and scientific execution. Review stays at high for its balance of bug fixes, non-hallucination and cost. The `security` and `video` tags are soft preferences subject to the filters in §3.

Antigravity `gemini-helium` draws on the weekly pool. OpenCode `google-ai-plan/gemini-helium` draws on the monthly pool and also offers `minimal`. Both count as Google for exclusions. Both Hydrogen IDs are ignored, including for overrides. For a customized catalog, merge the new endpoint, efforts and ladder changes manually if desired. No Hydrogen request is rewritten.

The bundled Gemini entries use the documented 1,048,576-token limit. The 75% check admits at most 786,432 estimated tokens, subject to smaller host or observed limits. On Helium, Neon and Carbon the window includes both input and output.

## 7. Model Catalog Recalibration Protocol

When live capabilities report genuinely new or removed models, recalibrate `models.default.toml` deterministically from benchmark evidence without hard-coding a frozen benchmark list or creating winner-take-all vendor monopolies:

**Who recalibrates.** A catalog change reroutes every project, so treat it as `critical`. The strongest available model does the evidence search, the evaluation and the ladder edits. The catalog has no composite score, so take a live model from the first (`g0`) group of `[ladders.design] rung3` in the deployed catalog. Prefer a vendor other than the one whose model is under evaluation, otherwise take the first listed. Run it at the highest effort the live host offers for that model, excluding persistent or background modes. An agent on any other model or effort, such as the maintenance receiver, may only compare the flagged models with the live list. It delegates everything else, passes the result on unchanged and leaves the issue open when no such model is available. Before delegating a new model, that agent makes a light readiness check: official pricing, context and effort options, an official announcement or model card, and effort-matched results from a major independent aggregator. If any is missing, it defers the model with `ltg doctor defer` and records the sources it checked, without calling the lead model. Removals skip this check. The lead model may also defer when its full evaluation finds the evidence insufficient. A cataloged model placed without evidence keeps its review open the same way, and once the evidence appears the lead model re-evaluates its placement and runs `ltg doctor resolve <provider/model>`.

1. **Multi-benchmark evidence by capability dimension (never freeze benchmark names):** Gather official pricing `price = [p_in, p_out, r_cache]`, `max_ctx`, `allowed_efforts`, and the best currently available credible independent, effort-matched suites (>= 15 suites overall; retire saturated suites and adopt strong new ones as the ecosystem evolves). Evaluate each `kind` against its invariant capability dimensions rather than a single composite score:
   - `read`: long-context extraction, structured parsing, faithfulness / low hallucination, and effective cost.
   - `run`: command/tool execution reliability, environment handling, and low cost/latency.
   - `edit`: real-repository coding, multi-step patching, and test-passing accuracy.
   - `experiment`: scientific/quantitative reasoning, experimental environment execution, and reproducible measurement.
   - `view`: image, chart, diagram, and GUI/screenshot comprehension.
   - `review`: defect/security bug hunting, factual accuracy / low hallucination, and adversarial verification.
   - `design`: deep reasoning, tradeoff analysis, long-horizon planning, and factual accuracy.
   - `driver`: goal retention, automation, anomaly recovery, and judgment accuracy (paired with `tools/driver_replay.py` when revisiting the default).
   Never let a single one-sided or missing-cell benchmark overturn head-to-head evidence.
2. **Effective cost & effort compensation.** Set `r_cache` to the cached read price divided by the input price. Compute `c_eff(effort) = (0.05 + 0.95 * r_cache) * p_in + rho(effort) * p_out` (`rho = 0.02` minimal/low/medium, `0.06` high, `0.10` xhigh, `0.15` max+). Under flat-rate multi-vendor subscriptions, evaluate equivalence on `(model, effort)` pairs within the rung's cost tier. A vendor may use a higher effort step (or a lower effort of a higher-tier model when supported by matched evidence) to reach equivalence in a rung.
3. **Equivalence band & group semantics (`g0` / `g1` / `g2`):**
   - **`g0` (Primary):** Top `(model, effort)` peer group (`a@eff | b@eff`). Place cross-vendor candidates in the same `g0` peer group whenever they are **Pareto non-dominated** across the kind's primary capability dimensions (split wins across dimensions) or within a **near-tie band (~<= 5 pt head-to-head)**. Use a **singleton `g0`** only when one candidate clearly beats all cross-vendor rung peers by > 5 pt across the majority of primary dimensions without a material deficit on another primary dimension.
   - **`g1` (Qualified Secondary):** Cross-vendor candidates with a real benchmark gap (~5–10 pt) that still satisfy the rung's quality bar; serves vendor-exclusion, `tight` spill, and non-critical `g0 -> g1` surplus soft-spill.
   - **`g2` (Last-Resort Fallback):** Emergency fallback only (excluded from surplus soft-spill).
   - **`review` anti-monopoly rule:** Because `review` always excludes one vendor via `exclude_vendors`, never place two vendors in `g0` with a third vendor stranded alone in `g1` (that leaves the third vendor mathematically unreachable at 0% under healthy quotas). Each `review` rung must either put all three active vendors as `g0` peers, or put a clearly dominant singleton in `g0` with the remaining two vendors as `g1` peers.
   - **`driver` stability:** `[driver]` stays an ordered non-peer list to avoid session churn; active-pool balance is achieved through worker ladders and headroom balancing.
4. **Portfolio & Pareto hygiene:**
   - **Same-vendor Pareto hygiene:** Within the same underlying vendor and quota pool, do not place a strictly dominated higher-cost model ahead of a stronger cheaper model. Use wildcard patterns in `[[ignored_models]]` (e.g., `opencode/*-free`) for excluded free/legacy tiers.
   - **Active-pool coverage (verified in `cargo test` for `models.default.toml`):** Every active weekly subscription pool must have healthy-quota `g0` reachability in core work ladders (`edit`/`review`/`design`/`experiment`, not confined only to `read`/`view`); dedicated high-tier pools (e.g., `claude-fable-weekly`) must appear in `g0` of at least two Rung 3 ladders; and every active vendor must be reachable in `review` under healthy quotas.
5. **Verify** all seven worker kinds and the separate driver policy. Run `cargo test --quiet` and `cargo clippy --all-targets -- -D warnings`. Build and run the new binary's `self-install`, then check the deployed revision and inventories. Preserve local customizations.
