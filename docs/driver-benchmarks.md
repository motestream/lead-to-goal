# Driver calibration, 2026-12-12

A driver must retain the goal across handoffs, choose a falsifiable milestone, delegate to the right specialist, notice contradictory evidence, and stop on a permission boundary. Shell execution alone is a poor proxy. We use several independent suites, compare matched effort where available and keep the choice reversible.

## Evidence for the default

Public results below are from the Artificial Analysis runs indexed by BenchLeader. Each linked row opens the model's effort breakdown. Terminal-Bench 4.1, Science 0.1, FrontierCode 2.0 and AutomationBench use percentages. Briefcase 1.1 and Omniscience 1.1 use their own scales. Compare values within a column. There is no composite score here.

| Model | Effort | Terminal | Science | FrontierCode | Automation | Briefcase | Omniscience |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| [Astra 6.3](https://www.benchleader.com/models/gpt-6-3-astra) | low | 48.5 | 41.9 | 23.3 | 64.8 | 1169 | 37.5 |
| Astra 6.3 | medium | 60.6 | 73.3 | 44.8 | 72.3 | 1489 | 40.6 |
| Astra 6.3 | high | 64.1 | 78.1 | 45.0 | 74.1 | 1646 | 43.1 |
| Astra 6.3 | xhigh | 66.7 | 79.0 | 44.6 | 74.7 | 1691 | 44.9 |
| Astra 6.3 | max | 66.2 | 82.9 | 48.4 | 76.2 | 1755 | 43.2 |
| [Astra 6.2](https://www.benchleader.com/models/gpt-6-2-astra) | high | 62.1 | 75.2 | 47.1 | 76.0 | 1566 | 46.8 |
| [Fable 5.2](https://www.benchleader.com/models/claude-fable-5-2) | high | 60.1 | 70.0 | 49.1 | 71.4 | 1672 | 64.0 |
| Fable 5.2 | xhigh | 61.6 | 67.6 | 47.6 | 74.2 | 1733 | 64.8 |
| [Neon](https://www.benchleader.com/models/gemini-4-neon) | high | 63.6 | 65.7 | 43.3 | 79.2 | 1632 | 53.8 |
| Neon | xhigh | 65.2 | 70.0 | 44.4 | 79.3 | 1695 | 54.8 |
| [Opus 5.5](https://www.benchleader.com/models/claude-opus-5-5) | high | 56.1 | 49.0 | 35.9 | 63.2 | 1677 | 42.4 |
| [Carbon](https://www.benchleader.com/models/gemini-4-carbon) | high | 66.2 | 64.8 | 40.6 | 77.8 | 1611 | 53.5 |
| [Sol 6.2](https://www.benchleader.com/models/gpt-6-2-sol) | high | 58.1 | 67.6 | 40.2 | 69.8 | 1537 | 38.3 |

- **Routine** uses medium to keep the same session and reduce effort. **Standard** prioritizes scientific experimentation, terminal recovery and multi-step work. High improves those three measures over medium. **Strategy** uses xhigh for better terminal and knowledge results with diminishing gains elsewhere. Max still merits consideration for isolated research problems. The [terminal leaderboard](https://www.benchleader.com/benchmarks/aa_terminalbench_41) does not show monotonic improvement from xhigh to max or persistent.
- **Counterevidence** matters. Neon leads on automation. Fable has stronger knowledge and coding results at high. Keep both as alternatives, especially for challenging a plan. The prior Astra also wins some comparisons. These differences do not measure a week-long project directly and small gaps may be noise.
- Additional checks in the [Astra breakdown](https://www.benchleader.com/models/gpt-6-3-astra) include HLE-Diamond, CritPt v2, GDP.pdf, MMMU-Pro, IOI, Code Migration v1.1, ProgramBench, SWE-bench Multimodal, Finance Agent v2.1, SREBench, MysteryMechanism and Vibe Code Bench. Several only report max for Astra. For example, its multimodal SWE result trails the published Fable run at a different effort. Retain specialist vision routes. These suites overlap in subject matter and do not count as independent votes.
- [Hydrogen](https://www.benchleader.com/models/gemini-4-hydrogen), [Sonnet](https://www.benchleader.com/models/claude-sonnet-5-5), [Terra](https://www.benchleader.com/models/gpt-6-1-terra), [Haiku](https://www.benchleader.com/models/claude-haiku-5-5), [Luna](https://www.benchleader.com/models/gpt-6-luna) and [Flash Lite](https://www.benchleader.com/models/gemini-3-5-flash-lite) remain specialist or economical worker choices. Their available terminal and science runs did not justify promotion to default driver. Keep cheap read/triage unchanged, add Astra 6.3 to upper run, edit, experiment, view, review and design routes.

## Operational limits

[OpenAI's announcement](https://openai.com/index/introducing-gpt-6-3-astra/) gives $8 input, $0.40 cached input and $40 output per million tokens, and reports cases of continuing past warnings. [Model specifications](https://developers.openai.com/api/docs/models/gpt-6.3-astra) list a 1,050,000-token window. Both host menus exposed low through ultra plus persistent. Host options are distinct from API parameters. No matched ultra sweep was available. Persistent can run for hours and is opt-in.

With the router's cache assumptions, the cost proxy is 1.58 at medium, 3.18 at high and 4.78 at xhigh. These are estimates per million input tokens with assumed output ratios, not subscription consumption. Keep explicit gates on irreversible actions and independently verify consequential claims.

The comparisons above use published runs. Local tests cover routing and switching mechanics. A future task-level evaluation should replay the same frozen project checkpoints for each driver, hide the subsequent evidence, then compare goal retention, correct stop decisions, duplicate work, next-gate success, time and measured tokens. Revisit the default if those outcomes contradict these proxies.

## Worker ladder recalibration, 2026-12-14

Using the capability-dimension recalibration rules in [routing-and-economics.md](routing-and-economics.md) Section 7, all seven worker ladders were recalibrated from effort-matched BenchLeader runs (`2026-12-13` snapshot, `c_eff` per 1M tokens under the router's cache proxy):

| Model@Effort | `c_eff` | AA-Int5 | TB 4.1 | TB-Sci | FC 2.0 | AutoB | Omni | NoHalluc | Briefcase | HLE-D | CritPt |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| `claude-haiku-5-5@low` | 0.02 | 18.6 | 12.6 | — | 8.0 | 22.9 | 2.2 | 59.5 | 1110 | — | — |
| `gpt-6-luna@low` | 0.02 | 9.7 | 0.0 | — | 2.2 | 12.1 | -18.1 | 15.2 | 744 | — | — |
| `gpt-6.1-terra@medium` | 0.20 | 38.1 | 31.8 | 24.8 | 34.5 | 57.8 | 26.6 | 60.4 | 1191 | 31.3 | 56.5 |
| `gemini-4-hydrogen@medium` | 0.30 | 41.1 | 28.3 | 15.2 | 31.5 | 72.0 | 41.9 | 87.5 | 1295 | 47.7 | 61.0 |
| `gemini-4-hydrogen@high` | 0.60 | 51.0 | 56.1 | 41.4 | 36.3 | 74.4 | 43.7 | 91.3 | 1494 | 54.9 | 61.5 |
| `gpt-6.2-sol@medium` | 0.40 | 52.4 | 53.5 | 60.5 | 41.4 | 70.3 | 34.2 | 38.9 | 1493 | 50.7 | 64.0 |
| `gpt-6.2-sol@high` | 0.79 | 54.8 | 58.1 | 67.6 | 40.2 | 69.8 | 38.3 | 40.0 | 1535 | 58.3 | 61.5 |
| `claude-sonnet-5-5@medium` | 0.40 | 30.9 | 30.3 | — | 11.0 | 54.9 | 18.6 | 50.0 | 1434 | — | — |
| `claude-sonnet-5-5@xhigh` | 1.20 | 49.9 | 56.6 | 52.4 | 35.6 | 65.5 | 20.6 | 38.3 | 1731 | 44.1 | 57.5 |
| `claude-sonnet-5-5@max` | 1.70 | 54.7 | 65.2 | 53.3 | 41.9 | 71.8 | 30.5 | 56.7 | 1805 | 53.3 | 59.0 |
| `claude-opus-5-5@medium` | 0.79 | 48.3 | 53.0 | — | 33.1 | 61.2 | 39.8 | 33.1 | 1612 | 51.4 | — |
| `claude-opus-5-5@xhigh` | 2.39 | 57.5 | 59.6 | 61.9 | 44.2 | 65.0 | 43.1 | 35.0 | 1753 | 64.0 | 67.5 |
| `gemini-4-neon@medium` | 0.59 | 54.9 | 55.0 | 54.8 | 36.9 | 77.8 | 51.1 | 83.8 | 1517 | 63.6 | 61.5 |
| `gemini-4-neon@high` | 1.19 | 59.8 | 63.6 | 65.7 | 43.3 | 79.2 | 53.8 | 86.1 | 1632 | 68.4 | 59.0 |
| `gemini-4-neon@xhigh` | 1.79 | 61.5 | 65.2 | 70.0 | 44.4 | 79.3 | 54.8 | 85.6 | 1692 | 71.3 | 60.5 |
| `gpt-6.3-astra@medium` | 1.58 | 57.2 | 60.6 | 73.3 | 44.8 | 72.3 | 40.6 | 50.0 | 1486 | 56.2 | 66.5 |
| `gpt-6.3-astra@high` | 3.18 | 61.0 | 64.1 | 78.1 | 45.0 | 74.1 | 43.1 | 47.0 | 1643 | 66.0 | 70.5 |
| `gpt-6.3-astra@xhigh` | 4.78 | 62.2 | 66.7 | 79.0 | 44.6 | 74.7 | 44.9 | 41.8 | 1690 | 69.1 | 71.0 |
| `claude-fable-5-2@medium` | 1.39 | 56.3 | 54.5 | 60.5 | 41.3 | 68.8 | 63.5 | 41.5 | 1620 | 66.3 | 61.5 |
| `claude-fable-5-2@high` | 2.99 | 61.9 | 60.1 | 70.0 | 49.1 | 71.4 | 64.0 | 42.0 | 1672 | 73.8 | 73.0 |
| `claude-fable-5-2@xhigh` | 4.59 | 62.2 | 61.6 | 67.6 | 47.6 | 74.2 | 64.8 | 39.6 | 1733 | 75.8 | 73.5 |

Key recalibration findings applied to `models.default.toml`:
- **Effort compensation restores three-vendor `g0` parity:** `claude-sonnet-5-5` jumps sharply from `@high` (TB 4.1 43.9, FC 2.0 25.5) to `@xhigh` (56.6 / 35.6) and `@max` (65.2 / 41.9), while `gemini-4-hydrogen` jumps from `@medium` (TB 4.1 28.3) to `@high` (56.1). Pairing effort-compensated models puts all three vendors into Pareto non-dominated `g0` peer groups on `run`, `edit`, `review`, `experiment R2`, and `design R2/R3`.
- **Same-vendor Pareto hygiene:** At identical `c_eff = 0.79` within `claude-weekly`, `claude-opus-5-5@medium` strictly dominates `claude-sonnet-5-5@high` on knowledge and review suites (Omni 39.8 vs 18.7, TB 4.1 53.0 vs 43.9, FC 2.0 33.1 vs 25.5, HLE-D 51.4 vs 33.8), so `review R1` and `read R2` use `opus@medium`. On `run R1`, `hydrogen@medium` and `terra@medium` match `@low`'s `c_eff` while more than doubling TB 4.1 (28.3/31.8 vs 6.6/15.2). On `experiment R1`, `neon@medium` (`c_eff=0.59`, TB-Sci 54.8) dominates `hydrogen@high` (`0.60`, TB-Sci 41.4).
- **Dedicated pool fallback:** Rung 3 coding/review/design/view ladders pair `claude-fable-5-2` in `g0` with `claude-opus-5-5@max` (SWE-MM 70.2, FC 2.0 46.9, SWE Atlas 77.5) in `g1` so Anthropic remains available if `claude-fable-weekly` drains ahead of `claude-weekly`.

## Helium replaces Hydrogen, 2026-12-19

The owner reported that `antigravity/gemini-helium` has the same token price as Hydrogen and is a strict successor. Every Antigravity `gemini-4-hydrogen` rung position now uses `gemini-helium` at the same effort, and Hydrogen is listed in `[[ignored_models]]`. The OpenCode `google-ai-plan/gemini-4-hydrogen` endpoint is unchanged because OpenCode does not serve Helium yet. This is an owner decision, not a benchmark recalibration. No independent effort-matched results for Helium were available, and its effort options are assumed to match Hydrogen. Recalibrate from evidence once public results appear.
