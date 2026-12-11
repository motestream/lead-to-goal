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

Instead of forcing high-stakes tasks to start cheap and wait for failure, `ltg_dispatch` takes `stakes` (`routine | high | critical`) and `attempt` (0-based prior confirmed gate failures; never incremented on `infra_stall`):

- `level = base(stakes) + attempt` where `routine = 1`, `high = 2`, `critical = 4`
- `start_rung = min(level, 3)`
- `effort_steps = max(0, level - 3)` (advances within the selected model's `allowed_efforts`, capped at its ceiling)

Thus `stakes = "critical"` on `attempt = 0` starts immediately at **Rung 3 + 1 effort step** (e.g., `xhigh`), requiring a 1-line `stakes_reason`.

## 3. Within-Rung Selection & Specialty Tags

Cost tier is governed by **which rung** a model sits in, not by sorting cheapest-first inside a rung:

1. **Upward fallback:** Search `start_rung..=3` across all hard filters (live availability, `est_ctx_tok <= 0.75 * max_ctx`, `route_ctx_cap`, `exclude_vendors`, pool band). Only `routine` tasks may degrade downward if upward rungs are exhausted.
2. **Per-pool health bands:** Evaluated independently per quota pool using its actual `window_days` (`7` or `30`):
   - `ok`: `remaining > 10%` and pace headroom `h >= 0.75`
   - `tight`: `remaining > 10%` and `h < 0.75` (spills over to an `ok` candidate)
   - `reserve`: `3% < remaining <= 10%` (admits `critical` tasks only)
   - `empty`: `remaining <= 3%` (hard stop)
   Stale readings enforce `reserve`/`empty` conservatively without disabling other fresh pools.
3. **Specialty tags (`need`):** Optional closed-vocabulary soft preference (`cua`, `vision`, `science`, `security`, `video`) that promotes matching specialists inside the rung.
4. **Sort key:** `(reserve, need_miss, tight, rung_group_index, uses_24h, peer_index, instance_index)`. Equal-priority peers (`a@eff | b@eff`) rotate cleanly via `uses_24h`.

## 4. Model Catalog Recalibration Protocol (§7)

When live capabilities report genuinely new or removed models, recalibrate `models.default.toml` deterministically rather than by intuition:

1. **Multi-benchmark evidence (>= 15 credible independent suites + effort-matched sweeps):** Gather official pricing `price = [p_in, p_out, r_cache]`, `max_ctx`, `allowed_efforts`, and independent benchmarks across coding (`FrontierCode 2.0` by effort, `Terminal-Bench 4.1`, `FrontierSWE v2`, `CursorBench 4.1`, `Bug Hunt Bench`, `CWE-bench v2`), reasoning/science (`AA Intelligence Index`, `HLE-Diamond`, `Terminal-Bench-Science`, `FrontierMath v2`, `ARC-AGI`), visual/GUI (`OSWorld 2.1`, `MMMU-Pro`, `Chartography`), and extraction/honesty (`ParseBench-2`, `ExtractBench`, `AA-LCR`, `AA-Omniscience` hallucination rate). Never let a single one-sided/missing-cell benchmark overturn head-to-head evidence.
2. **Effective cost:** `c_eff(effort) = (0.05 + 0.95 * r_cache) * p_in + rho(effort) * p_out` (`rho = 0.02` low/med, `0.06` high, `0.10` xhigh, `0.15` max+).
3. **Pareto hygiene:** Within the same underlying vendor, do not place a strictly dominated higher-cost model ahead of a stronger cheaper model sharing the same quota pool. Use wildcard patterns in `[[ignored_models]]` (e.g., `opencode/*-free`) for excluded free/legacy tiers.
4. **Verify:** Run `cargo test --quiet` and `cargo clippy --all-targets -- -D warnings`, then sync `%LOCALAPPDATA%\ltg\models.toml`.
