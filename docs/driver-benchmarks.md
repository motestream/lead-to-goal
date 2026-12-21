# Driver and worker calibration

The [Claude 5.6 review](#claude-56-recalibration-2026-12-22) updates the [Helium review](#helium-recalibration-2026-12-22) from earlier on December 22. Previous tables and decisions describe their original snapshots.

## Driver calibration, 2026-12-12

A driver must retain the goal across handoffs, choose a falsifiable milestone, delegate to the right specialist, notice contradictory evidence, and stop on a permission boundary. Shell execution alone is a poor proxy. We use several independent suites, compare matched effort where available and keep the choice reversible.

### Evidence for the default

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

### Operational limits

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

## Helium recalibration, 2026-12-22

**Decision.** Use Helium at `xhigh` for routine edits and experiments, `high` for second-rung execution and routine review, and `medium` for second-rung reading, routine commands and video. Keep the ordered Neon driver. The [model card](https://deepmind.google/models/model-cards/gemini-helium/) dates the release to December 18. The December 19 owner placement copied Hydrogen's efforts. The evidence below supersedes that assumption.

### How the decision was made

Compare the actual pair of model and effort against peers in the same rung, using the [§7 equivalence and cost rules](routing-and-economics.md#7-model-catalog-recalibration-protocol). Compare like harnesses within each column. Use the least effort that closes a material gap in the task's core measures within the existing cost tier. Keep split wins and near ties across vendors together. When two candidates draw on the same Google pools, compare their task results and cost directly before giving the pool another primary position. Dashes indicate missing measurements. A missing cell provides no evidence of a loss. No scores are imputed for `ultra`, `ultrathink` or `persistent`.

| Work | Placement and evidence |
| --- | --- |
| Read | Keep R2 `g0` Helium medium with Opus medium. Helium is cheaper and stronger on non-hallucination and GDP.pdf. Opus has direct long-context and extraction evidence. Terra medium is cheaper still but trails Helium by 16.9 on Omniscience and 19.7 on non-hallucination. Helium high costs twice as much for a 4.1 point non-hallucination gain and loses 5.6 on GDP.pdf. Preserve the cheaper R1 and Neon's stronger R3. |
| Run | Keep medium R1 and high R2 in `g0`. At the same estimated cost as low, medium gains 29.8 points on Terminal and 9.1 on Auto. High puts Terminal within 4.6 of Sol medium and 1.5 of Sonnet xhigh, with an automation lead. Xhigh adds only 3.5 and 4.7 on these measures and nearly doubles time to first answer. Neon high leads Helium high on both measures for R3. |
| Edit | Raise R1 Helium high to xhigh in `g0`. Cognition's gap to Sol medium shrinks from 5.4 to 1.3 points. At xhigh the AA code gap is 1.2, the gap to Sonnet xhigh on Cognition is 0.5, and Cursor and Bug Hunt put Helium ahead of or close to Sol medium. The cost proxy rises from 0.59625 to 0.89625, below Sonnet xhigh at 1.195. Neon high still leads Helium xhigh by 9.2 on Cognition and 6.3 on Cursor for R2. Keep R2/R3. |
| Experiment | Replace the R1 `g2` Helium high with `g0` Helium xhigh alongside Sol medium. Science rises from 50.0 to 59.0 against Sol's 60.5. Physics rises from 11.3 to 20.1 against 15.5. Move Neon medium to `g1` alongside Sonnet xhigh. Neon costs less (0.5925 vs 0.89625) and is close on Science, but trails Helium xhigh by 8.1 on Physics and 6.6 on Terminal. Sonnet trails by 6.6 on Science. Retain Neon high in R2 and the stronger science leaders in R3. |
| View | Keep Helium medium in R1 `g1` for native video, Sonnet high for computer use and Terra medium for general images. MKA measures multimodal work at Helium xhigh. It cannot establish medium screenshot accuracy. Keep R2/R3 and the existing vision specialists. |
| Review | Keep high in the three-vendor R1 `g0`. Helium fixes 43.3 bugs against Sol medium's 45.7 and Opus medium's 30.3. Its non-hallucination is 84.2 against 38.9 and 33.1. Xhigh gains 1.7 fixes but loses 2.3 non-hallucination points. Neon high fixes 57.6 and Neon xhigh fixes 60.4. Keep both upper rungs. |
| Design | Keep Neon medium ahead of Helium high at almost identical cost. It leads on HLE by 6.5, Omni by 4.6 and GDP.pdf by 6.8. Helium xhigh improves HLE and Briefcase but costs 51% more than Neon medium, trails it on Omni and GDP.pdf, and trails Neon high on HLE, Omni and terminal science. No evidence to change the upper rungs. |

**Driver.** Retain Neon → Astra 6.3 → Fable 5.2 → Opus 5.5 at each mode's effort. The first pair offers automation and recovery strength respectively. Fable leads on knowledge and Opus remains available independently of the Fable pool. The Google endpoints share the same documented window. Helium halves the price and answers faster, but the following matched comparisons favor Neon for automation, recovery and factual judgment. Briefcase is a counterexample at higher efforts. Neither Briefcase nor Arena directly measures multi-day goal retention. The [offline replay](../tools/driver_replay.py) froze three distinct cases. There were no paired observations to score, so this decision uses public proxies.

| Mode | Effort | Neon / Helium cost proxy | Auto | Terminal | Omni | Non-hall. | Briefcase |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Routine | medium | 0.5925 / 0.29625 | 78.4 / 69.8 | 55.0 / 39.4 | 51.1 / 43.5 | 83.8 / 80.1 | 1517 / 1518 |
| Standard | high | 1.1925 / 0.59625 | 87.3 / 80.5 | 63.6 / 58.1 | 53.8 / 46.5 | 86.1 / 84.2 | 1627 / 1653 |
| Strategy | xhigh | 1.7925 / 0.89625 | 89.3 / 85.2 | 65.2 / 61.6 | 54.8 / 48.0 | 85.6 / 81.9 | 1692 / 1753 |

**Specialties.** Add `security` to Helium on both endpoints. Collinear's high-effort result is within 0.2 points of Neon, supported by independent bug-fixing and factuality results at high. Retain `video` for [native input](https://aistudio.google.com/docs/models/gemini-helium). Google's [video comparison](https://storage.googleapis.com/deepmind-media/gemini/gemini_helium_model_evaluation.pdf) gave some peers frames only. It cannot establish a general vision advantage. Tags apply to the whole model, so the security preference can also affect lower efforts. No matched evidence supports adding `cua` or `vision`. The xhigh Science result is competitive for R1 but below 65.7–78.1 for the high-effort science specialists. Leave `science` off.

**Hydrogen.** Keep Antigravity Hydrogen excluded and replace the unrouted OpenCode Hydrogen endpoint with OpenCode Helium. Both predecessor IDs remain visible on T3 and are explicitly ignored. [Google recommends migration](https://aistudio.google.com/docs/whats-new-gemini-helium). At the same token rates, Helium improves automation at medium/high, terminal science, bug fixes and Omniscience accuracy (53.8% vs 48.2% at high). Hydrogen still leads on non-hallucination and some coding runs. In particular, medium non-hallucination falls from 87.5 to 80.1, while medium Omni rises from 41.9 to 43.5 and PDF is nearly flat. Retain a single successor across both pools and reopen reading if matched extraction or long-context results confirm a material regression.

### Effort-matched evidence

Snapshot taken December 22 JST from the linked model breakdowns. [Artificial Analysis v5.1](https://artificialanalysis.ai/evaluations/artificial-analysis-intelligence-index) changed the mix and versions since the December 13 table. Compare within this snapshot. The index, BenchLM and other aggregates overlap the suites and carry no additional votes. [Artificial Analysis](https://artificialanalysis.ai/models/gemini-helium) confirms the rounded sweep and reports 6.54 / 14.15 / 26.23 seconds to first answer at medium / high / xhigh against [Neon's](https://artificialanalysis.ai/models/gemini-4-neon) 19.49 / 27.28 / 54.70. These API timings are latency proxies. [AA's analysis](https://artificialanalysis.ai/articles/gemini-helium) reports $2.28 per high task and $3.80 per xhigh task.

Terminal, Auto, Code and Science are AA's Terminal-Bench 4.1, AutomationBench-AA 1.5, FrontierCode-AA 2.0 and Terminal-Bench-Science 0.1. Physics, HLE, CritPt and PDF are FrontierPhysics, HLE-Diamond, CritPt v2 hard subset and GDP.pdf 1.1. Omni and non-hallucination are two views of AA-Omniscience 1.1. Non-hallucination is 100 minus hallucination rate. Briefcase 1.1 uses Elo. Index and Omni are scores, other cells are percentages. [Flash-Lite](https://www.benchleader.com/models/gemini-3-5-flash-lite) lacks a labelled low run for these columns and stays the R1 emergency reader.

| Model / source | Effort | Index | Terminal | Auto | Code | Science | Physics | HLE | CritPt | PDF | Omni | Non-hall. | Briefcase |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Helium](https://www.benchleader.com/models/gemini-helium) | minimal | 20.9 | 7.1 | 57.5 | 6.1 | 1.9 | 1.0 | 27.1 | 47.5 | 32.6 | 18.4 | 40.8 | 1133 |
| Helium | low | 25.1 | 9.6 | 60.7 | 9.6 | 2.4 | 1.8 | 33.7 | 56.0 | 38.0 | 36.8 | 70.3 | 1197 |
| Helium | medium | 39.9 | 39.4 | 69.8 | 23.8 | 31.4 | 6.8 | 45.0 | 62.5 | 42.0 | 43.5 | 80.1 | 1518 |
| Helium | high | 49.8 | 58.1 | 80.5 | 37.1 | 50.0 | 11.3 | 57.1 | 63.5 | 36.4 | 46.5 | 84.2 | 1653 |
| Helium | xhigh | 54.8 | 61.6 | 85.2 | 40.2 | 59.0 | 20.1 | 64.7 | 63.0 | 37.4 | 48.0 | 81.9 | 1753 |
| [Hydrogen](https://www.benchleader.com/models/gemini-4-hydrogen) | medium | 36.0 | 28.3 | 68.7 | 31.5 | 15.2 | 6.7 | 47.7 | 61.0 | 41.8 | 41.9 | 87.5 | 1295 |
| Hydrogen | high | 46.8 | 56.1 | 78.6 | 36.3 | 41.4 | 11.4 | 54.9 | 61.5 | 41.8 | 43.7 | 91.3 | 1496 |
| Hydrogen | xhigh | 49.9 | 55.0 | 85.4 | 39.0 | 49.5 | 14.8 | 58.8 | 66.0 | 38.0 | 46.3 | 91.5 | 1563 |
| [Neon](https://www.benchleader.com/models/gemini-4-neon) | medium | 50.5 | 55.0 | 78.4 | 36.9 | 54.8 | 12.0 | 63.6 | 61.5 | 43.2 | 51.1 | 83.8 | 1517 |
| Neon | high | 56.8 | 63.6 | 87.3 | 43.3 | 65.7 | 20.8 | 68.4 | 59.0 | 42.0 | 53.8 | 86.1 | 1627 |
| Neon | xhigh | 59.1 | 65.2 | 89.3 | 44.4 | 70.0 | 24.6 | 71.3 | 60.5 | 41.0 | 54.8 | 85.6 | 1692 |
| [Sol 6.2](https://www.benchleader.com/models/gpt-6-2-sol) | medium | 47.9 | 53.5 | 64.7 | 41.4 | 60.5 | 15.5 | 50.7 | 64.0 | 41.2 | 34.2 | 38.9 | 1492 |
| Sol 6.2 | high | 51.1 | 58.1 | 67.4 | 40.2 | 67.6 | 17.9 | 58.3 | 61.5 | 42.8 | 38.3 | 40.0 | 1536 |
| [Terra 6.1](https://www.benchleader.com/models/gpt-6-1-terra) | medium | 33.7 | 31.8 | 56.8 | 34.5 | 24.8 | 6.1 | 31.3 | 56.5 | 41.8 | 26.6 | 60.4 | 1193 |
| Terra 6.1 | high | 37.9 | 42.9 | 60.3 | 37.5 | 33.3 | 7.6 | 35.4 | 61.5 | 42.0 | 27.8 | 63.0 | 1264 |
| [Sonnet 5.5](https://www.benchleader.com/models/claude-sonnet-5-5) | medium | 27.9 | 30.3 | 45.0 | 11.0 | 16.2 | 4.7 | 23.8 | 33.5 | 27.6 | 18.6 | 50.0 | 1433 |
| Sonnet 5.5 | high | 37.7 | 43.9 | 49.6 | 25.5 | 34.3 | 13.4 | 33.8 | 51.5 | 34.8 | 18.7 | 36.4 | 1628 |
| Sonnet 5.5 | xhigh | 46.4 | 56.6 | 57.2 | 35.6 | 52.4 | 18.4 | 44.1 | 57.5 | 41.6 | 20.6 | 38.3 | 1730 |
| Sonnet 5.5 | max | 52.0 | 65.2 | 69.3 | 41.9 | 53.3 | 23.4 | 53.3 | 59.0 | 44.0 | 30.5 | 56.7 | 1804 |
| [Opus 5.5](https://www.benchleader.com/models/claude-opus-5-5) | medium | 44.7 | 53.0 | 52.9 | 33.1 | 43.3 | 15.5 | 51.4 | 54.0 | 39.8 | 39.8 | 33.1 | 1612 |
| Opus 5.5 | high | 47.6 | 56.1 | 54.7 | 35.9 | 49.0 | 17.7 | 55.6 | 59.5 | 38.0 | 42.4 | 36.1 | 1675 |
| Opus 5.5 | xhigh | 53.6 | 59.6 | 60.4 | 44.2 | 61.9 | 22.7 | 64.0 | 67.5 | 41.8 | 43.1 | 35.0 | 1753 |
| Opus 5.5 | max | 55.1 | 59.1 | 64.7 | 46.9 | 59.0 | 23.9 | 67.9 | 68.0 | 39.4 | 48.1 | 49.7 | 1789 |
| [Fable 5.2](https://www.benchleader.com/models/claude-fable-5-2) | medium | 53.5 | 54.5 | 63.4 | 41.3 | 60.5 | 28.1 | 66.3 | 61.5 | 40.4 | 63.5 | 41.5 | 1617 |
| Fable 5.2 | high | 58.0 | 60.1 | 68.6 | 49.1 | 70.0 | 26.3 | 73.8 | 73.0 | 41.6 | 64.0 | 42.0 | 1672 |
| Fable 5.2 | xhigh | 59.0 | 61.6 | 71.1 | 47.6 | 67.6 | 32.0 | 75.8 | 73.5 | 42.8 | 64.8 | 39.6 | 1731 |
| [Astra 6.3](https://www.benchleader.com/models/gpt-6-3-astra) | medium | 53.7 | 60.6 | 71.3 | 44.8 | 73.3 | 25.0 | 56.2 | 66.5 | 45.2 | 40.6 | 50.0 | 1486 |
| Astra 6.3 | high | 57.6 | 64.1 | 77.7 | 45.0 | 78.1 | 27.7 | 66.0 | 70.5 | 45.8 | 43.1 | 47.0 | 1644 |
| Astra 6.3 | xhigh | 58.9 | 66.7 | 80.0 | 44.6 | 79.0 | 29.1 | 69.1 | 71.0 | 47.0 | 44.9 | 41.8 | 1689 |
| [Carbon](https://www.benchleader.com/models/gemini-4-carbon) | high | 55.1 | 66.2 | 77.5 | 40.6 | 64.8 | 12.7 | 69.1 | 69.0 | 41.2 | 53.5 | 88.6 | 1611 |
| [Haiku 5.5](https://www.benchleader.com/models/claude-haiku-5-5) | low | 17.2 | 12.6 | 26.0 | 8.0 | 1.9 | 2.1 | 14.1 | 21.5 | 18.0 | 2.2 | 59.5 | 1109 |
| Haiku 5.5 | high | 26.3 | 22.7 | 33.7 | 23.2 | 10.0 | 1.7 | 23.7 | 45.0 | 29.6 | 5.3 | 61.1 | 1434 |
| [Luna 6](https://www.benchleader.com/models/gpt-6-luna) | low | 8.9 | 0.0 | 14.0 | 2.2 | 0.9 | 0.0 | 10.2 | 9.5 | 11.2 | -18.1 | 15.2 | 744 |

### Repository work and independent cross-checks

[Cognition FrontierCode 2.0](https://cognition.com/frontiercode), all reasoning levels, weighted rubric score (%) in each model's native agent. The AA code column above uses a different harness. The [BenchLM profile](https://benchlm.ai/models/gemini-helium) now shows five results and an 81.9/100 aggregate (December 21), including the same Helium sweep. The weighted score is distinct from the raw pass rate.

| Model | Low | Medium | High | Xhigh | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Claude Fable 5.2 | 35.3 | 38.8 | 46.2 | 50.2 | 48.2 |
| Claude Haiku 5.5 | 10.6 | 14.1 | 19.3 | 22.9 | 28.9 |
| Claude Opus 5.5 | 14.8 | 31.4 | 36.3 | 44.7 | 47.3 |
| Claude Sonnet 5.5 | 9.7 | 15.0 | 22.9 | 36.5 | 42.2 |
| GPT-6 Luna | 4.0 | 16.1 | 16.5 | 18.4 | 22.7 |
| GPT-6.2 Sol | 33.1 | 38.3 | 39.7 | 39.8 | 43.8 |
| GPT-6.3 Astra | 18.3 | 35.3 | 39.3 | 43.9 | 44.1 |
| Gemini 4 Carbon | 31.5 | 40.9 | 42.6 | — | — |
| Gemini 4 Hydrogen | 10.5 | 28.2 | 38.2 | 38.9 | — |
| Gemini 4 Neon | 27.4 | 38.2 | 46.2 | 44.8 | — |
| Gemini Helium | 7.9 | 22.3 | 32.9 | 37.0 | — |

The following checks cover different tasks and harnesses. Values follow model and effort order within each row. Scores are percentages unless another unit is shown. Counts, Elo and percentages are never combined.

| Suite and source | Model | Effort | Score | Interpretation |
| --- | --- | --- | --- | --- |
| [CursorBench 4.1](https://cursor.com/evals) | Helium | minimal / low / medium / high / xhigh | 25.4 / 29.0 / 45.3 / 54.7 / 57.4 | Independent editing sweep |
| [CursorBench 4.1](https://cursor.com/evals) | Hydrogen / Sol 6.2 / Sonnet 5.5 / Neon / Astra 6.3 | high / medium / xhigh / high / high | 57.3 / 50.5 / 49.9 / 63.7 / 62.1 | Mixed results at R1, stronger upper tiers |
| [Bug Hunt Bench](https://github.com/phuryn/bug-hunt-bench) | Helium | low / medium / high / xhigh | 9.0 / 25.7 / 43.3 / 45.0 | Mean planted fixes out of 105, three runs per setting |
| [Bug Hunt Bench](https://github.com/phuryn/bug-hunt-bench) | Hydrogen / Sol 6.2 / Opus 5.5 / Neon / Neon / Astra 6.3 / Fable 5.2 | high / medium / medium / high / xhigh / high / high | 28.3 / 45.7 / 30.3 / 57.6 / 60.4 / 59.7 / 43.0 | Same unit, excludes extra fixes |
| [CWE-bench v2, Collinear run reported by Google, pp. 79–80](https://storage.googleapis.com/deepmind-media/gemini/gemini_helium_safety_report.pdf#page=79) | Helium / Hydrogen / Neon | high | 70.5 / 68.1 / 70.7 | Pass@1, 250 tasks, four trials each |
| [Collinear leaderboard](https://cwe-bench.com/) | Fable 5.2 / Astra 6.3 / Opus 5.5 / Sol 6.2 / Sonnet 5.5 / Terra 6.1 | high | 75.0 / 72.3 / 67.1 / 66.0 / 61.4 / 60.0 | Leaderboard snapshot lacks Helium, see report above |
| [Terminal-Bench 4.1, Stanford/Laude](https://www.tbench.ai/) | Helium / Neon / Sol 6.2 / Astra 6.3 | xhigh / xhigh / max / max | 60.6 ±3.4 / 61.2 ±2.8 / 61.5 ±2.8 / 68.2 ±2.1 | Native agents, overlapping first three intervals |
| [Terminal-Bench 4.1, Vals](https://www.vals.ai/models/google_gemini-helium) | Helium | high | 46.97 ±5.09 | Different harness. Vals also reports a 19.5 point deficit to Hydrogen on its code migration tasks. |
| [Vibe Code Bench 1.1.1, Finance Agent 2.1, Excel Modeling 1.1, Legal Research Bench v2, Tax Agent Bench](https://www.vals.ai/models/google_gemini-helium) | Helium | high | 74.88 / 65.24 / 73.87 / 62.02 / 44.47 | Five distinct Vals suites in listed order, corroboration only |
| [LiveBench 2.0 via BenchLeader](https://www.benchleader.com/models/gemini-helium) | Helium | xhigh | 80.9 overall, 73.8 coding, 72.0 long agentic | One suite with subtests |
| [Agent Arena Index](https://arena.ai/leaderboard/agent/models/gemini-helium-xhigh-u26j) | Helium | xhigh | 1285 ±23 points | Preference evidence |
| [MKA](https://www.benchleader.com/models/gemini-helium) / [Neon comparison](https://www.benchleader.com/models/gemini-4-neon) | Helium / Neon | xhigh | 53.8 / 56.5 | Multimodal work, Climb WSR |
| [AA-LCR 1.1](https://artificialanalysis.ai/evaluations/artificial-analysis-long-context-reasoning), [Opus](https://www.benchleader.com/models/claude-opus-5-5) / [Terra](https://www.benchleader.com/models/gpt-6-1-terra) | Opus 5.5 / Terra 6.1 | medium | 84.3 / 80.7 | No matched Helium cell |
| [MMMU-Pro, Terra](https://www.benchleader.com/models/gpt-6-1-terra) / [Opus](https://www.benchleader.com/models/claude-opus-5-5) / [Astra](https://www.benchleader.com/models/gpt-6-3-astra) | Terra 6.1 / Opus 5.5 / Astra 6.3 | medium / high / high | 82.8 / 85.8 / 87.2 | No matched Helium cell |
| [Epoch FrontierMath Tier 4 v2](https://epoch.ai/benchmarks/frontiermath-tier-4-v2?tab=leaderboard&view=table) | Astra 6.3 / Fable 5.2 / Neon | max / max / xhigh | 100 / 100 / 97.6 | Near ceiling, excluded from the decision |
| [ARC Prize ARC-AGI-3](https://arcprize.org/results/google-gemini-4-neon) | Neon | xhigh | 98.3 | Public demo with provider adapter, no matched Helium run |

The following results have unreported effort or incompatible configurations. They describe coverage only.

| Suite and source | Model | Effort | Score (%) |
| --- | --- | --- | --- |
| [Proximal FrontierSWE v2](https://www.frontierswe.com/) | Helium / Hydrogen / Neon / Fable 5.2 | unlabelled | 55.2 / 53.1 / 62.4 / 69.9 mean@5 |
| [LlamaIndex ParseBench-1, Kaggle rerun](https://benchlm.ai/benchmarks/parsebench) | Helium / Hydrogen / Neon | unlabelled | 79.9 / 73.1 / 78.0 on task version 5, separate from ParseBench-2 |
| [LlamaIndex ExtractBench](https://www.benchmarkalmanac.com/benchmarks/extractbench/) | Helium / Opus 5.5 | unlabelled / medium | 90.32 / 95.98, different pipelines |
| [Gert Labs composite](https://benchlm.ai/benchmarks/gert-labs) | Neon / Sol 6.2 / Fable 5.2 | unlabelled | 83.67 / 86.66 / 87.58 |
| [OSWorld 2.1](https://benchlm.ai/benchmarks/osworld-2-1) | Opus 5.5 / Sonnet 5.5 | unlabelled | 81.8 / 80.1 on 108 tasks, vendor reports |
| [GraphWalks](https://blog.google/innovation-and-ai/models-and-research/gemini-models/introducing-gemini-helium/) | Helium / Hydrogen | vendor best settings | 86.8 / 58.5 on 256k–1M contexts |

### Live options and economics

T3 `orchestrator_capabilities` plus targeted searches on December 22 returned the exact IDs and effort menus in the [bundled catalog](../models.default.toml). All 47 runnable endpoint IDs were accounted for, 15 active and 32 matching exclusions. The short list omitted OpenCode Helium. `t3:default` is a selector sentinel. T3 supplied no context values in these responses. Use vendor limits with the existing lower live/observed cap when available.

- `antigravity` uses `thought_level` with low, medium, high and xhigh for Helium and Neon. Carbon stops at high. Helium defaults to high.
- `opencode` uses `variant` with the same ranges on the corresponding `google-ai-plan/` IDs, plus minimal on Helium. Flash-Lite supports minimal through high.
- `codex` uses `reasoningEffort` with low, medium, high, xhigh and max. Terra, Sol and Astra also expose ultra. Only Astra exposes persistent, by explicit opt-in.
- `claudeAgent` uses `effort` with low, medium, high, xhigh, max and ultrathink on all four active models.

Prices use standard short-context USD per million tokens. The third catalog field is cached read price divided by input price. [OpenAI pricing](https://developers.openai.com/api/docs/pricing) and [Anthropic pricing](https://platform.claude.com/docs/en/about-claude/pricing) distinguish cache writes. The proxy excludes write and storage charges, long-context surcharges and subscription limits. Costs below use the router's output assumptions for minimal/low/medium, high and xhigh. A dash means the effort is unavailable.

| Model and specifications | Tokens | Input / output / cached read | Cache ratio | Cost, low–medium / high / xhigh |
| --- | ---: | --- | ---: | --- |
| [Helium](https://aistudio.google.com/docs/models/gemini-helium) and [Hydrogen](https://aistudio.google.com/docs/models/gemini-4-hydrogen) | 1,048,576 | 1.50 / 7.50 / 0.075 | 0.05 | 0.29625 / 0.59625 / 0.89625 |
| [Neon](https://aistudio.google.com/docs/models/gemini-4-neon) | 1,048,576 | 3 / 15 / 0.15 | 0.05 | 0.5925 / 1.1925 / 1.7925 |
| [Carbon](https://aistudio.google.com/docs/models/gemini-4-carbon) | 1,048,576 | 4 / 20 / 0.20 | 0.05 | 0.79 / 1.59 / — |
| [Flash-Lite 3.5](https://aistudio.google.com/docs/models/gemini-3.5-flash-lite) | 1,048,576 | 0.30 / 2.50 / 0.03 | 0.10 | 0.0935 / 0.1935 / — |
| [Luna 6](https://developers.openai.com/api/docs/models/gpt-6-luna) | 1,050,000 | 0.10 / 0.50 / 0.01 | 0.10 | 0.0245 / 0.0445 / 0.0645 |
| [Terra 6.1](https://developers.openai.com/api/docs/models/gpt-6.1-terra) | 1,050,000 | 1 / 5 / 0.05 | 0.05 | 0.1975 / 0.3975 / 0.5975 |
| [Sol 6.2](https://developers.openai.com/api/docs/models/gpt-6.2-sol) | 1,050,000 | 2 / 10 / 0.10 | 0.05 | 0.395 / 0.795 / 1.195 |
| [Astra 6.3](https://developers.openai.com/api/docs/models/gpt-6.3-astra) | 1,050,000 | 8 / 40 / 0.40 | 0.05 | 1.58 / 3.18 / 4.78 |
| [Haiku 5.5](https://platform.claude.com/docs/en/models/overview) | 1,000,000 | 0.10 / 0.50 / 0.01 | 0.10 | 0.0245 / 0.0445 / 0.0645, capped at 100k for routing |
| [Sonnet 5.5](https://platform.claude.com/docs/en/models/overview) | 1,000,000 | 2 / 10 / 0.10 | 0.05 | 0.395 / 0.795 / 1.195 |
| [Opus 5.5](https://platform.claude.com/docs/en/models/overview) | 1,000,000 | 4 / 20 / 0.20 | 0.05 | 0.79 / 1.59 / 2.39 |
| [Fable 5.2](https://platform.claude.com/docs/en/models/overview) | 1,000,000 | 8 / 40 / 0.20 | 0.025 | 1.39 / 2.99 / 4.59 |

## Claude 5.6 recalibration, 2026-12-22

**Decision for `iss-5707702cf1`.** Replace both 5.5 endpoints in `claude-weekly`. Keep Neon first and move Opus 5.6 to second in each driver mode. Sonnet 5.6 covers economical tool use and edits, plus visual work. Opus joins the primary group in every critical worker rung. Fable 5.2 keeps four primary R3 positions because of its separate pool and evidence on science, visual issues, security and reasoning.

### Inventory and cost

On December 22 JST, a refreshed T3 `orchestrator_capabilities` returned both IDs under `claudeAgent`. Each exposes `effort` with low, medium (default), high, xhigh, max and ultrathink. The separate `ultracode` boolean is unset by routing. Neither entry offered `fastMode`. T3 supplied no window size. Both linked model pages specify 1M context and 128K output. The [standard prices](https://platform.claude.com/docs/en/about-claude/pricing) match the corresponding 5.5 rates, including cache hits.

| Endpoint / specification | Input / output / cache hit ($/MTok) | Catalog price | Cost proxy low or medium / high / xhigh / max+ |
| --- | --- | --- | --- |
| [claude-opus-5-6](https://platform.claude.com/docs/en/models/opus-5-6/overview) | 4 / 20 / 0.20 | `[4, 20, 0.05]` | 0.79 / 1.59 / 2.39 / 3.39 |
| [claude-sonnet-5-6](https://platform.claude.com/docs/en/models/sonnet-5-6/overview) | 2 / 10 / 0.10 | `[2, 10, 0.05]` | 0.395 / 0.795 / 1.195 / 1.695 |
| [claude-fable-5-2](https://platform.claude.com/docs/en/models/overview) | 8 / 40 / 0.20 | `[8, 40, 0.025]` | 1.39 / 2.99 / 4.59 / 6.59 |

Use the [§7 cost proxy](routing-and-economics.md#7-model-catalog-recalibration-protocol) for tier comparisons. Actual output and tool use vary. Artificial Analysis (AA) reports **$1.58 / $2.12 / $3.35 / $11.37** per index task for Opus and **$0.73 / $1.40 / $2.80 / $7.82** for Sonnet at medium through max. The [December 21 announcement](https://www.anthropic.com/claude-opus-5-6-and-sonnet-5-6) estimates about 10% higher Sonnet cost in Claude Code at default settings. It also describes provider-side fallback, including Opus 5.6 pretraining research requests sent to 5.5 (estimated below 0.1% of sessions). AA labels the 5.6 runs “Default Fallback”. The catalog excludes both 5.5 IDs on Claude and retains the two existing Antigravity exclusions. No override is rewritten.

### Driver order

All three lists use **Neon → Opus 5.6 → Astra 6.3 → Fable 5.2 → Sonnet 5.6**. Compare workflow completion and hallucination rates first, then terminal recovery, judgment and cost. Keep the incumbent on split results without paired project evidence. The [offline replay](../tools/driver_replay.py) froze D1–D3 from [driver_cases.json](../tools/driver_cases.json). There were no paired observations to score. These benchmarks leave multi-day goal retention and correct handoff decisions open.

| Mode | Evidence at the configured effort |
| --- | --- |
| Routine, medium | Opus beats Neon on Auto (82.1 vs 78.4), Terminal (66.2 vs 55.1) and Omni (65.1 vs 51.1). Neon has a lower hallucination rate (16.2 vs 35.2), higher PDF and a lower cost proxy (0.5925 vs 0.79). Sonnet costs 0.395 but trails Neon on Terminal, Auto and PDF and has a 42.7 hallucination rate. |
| Standard, high | Neon leads on Auto (87.3) and has the lowest hallucination rate (13.9). Opus leads Astra and Fable on three proxies for recovery and judgment with 67.7 Terminal, 83.7 Auto and 66.2 Omni, at 1.59 against 3.18 and 2.99. Sonnet's 79.0 Auto is competitive but its 57.1 Terminal and 60.5 HLE trail Opus. |
| Strategy, xhigh | Neon leads on Auto (89.3) and has the lowest hallucination rate (14.4). Opus combines 85.7 Auto, 68.7 Terminal and 74.8 HLE. Astra leads on terminal science and PDF, Fable on HLE and physics within this list. Sonnet ties Fable on Terminal and improves Auto, but trails Fable by 11.9 on HLE and 10 on CritPt. |

Opus improves on Astra in Auto, Terminal and Omni at all three efforts. When Opus is absent, Astra offers a 1,050,000-token window and stronger Terminal and Sci results than Fable. Fable precedes Sonnet for stronger reasoning and factual recall across modes. Sonnet supplies a final confirmed ID for hosts lacking the others. Both 5.6 models silently used a leaked coding answer in 3.3% of Anthropic's trials versus 17.3% for Opus 5.5 and 11.7% for Sonnet 5.5 ([announcement](https://www.anthropic.com/claude-opus-5-6-and-sonnet-5-6)). This is a narrow honesty test. Keep independent checks and the 75% context gate.

### Worker decisions

Compare peers within each cost tier on the work named in §7. Preserve split wins or gaps within about five points in `g0`. For the same pool, prefer the cheaper effort that closes the relevant gaps. A second Claude in `g1` can cover an unavailable endpoint, but cannot bypass a shared pool brake. Here Opus and Sonnet mean 5.6.

| Kind | Decision and tradeoffs |
| --- | --- |
| Read | Keep cheap R1. At R2 Opus medium leads Sonnet medium by 8.3 Omni points and has 7.5 points less hallucination. Helium medium costs 0.29625 and has a lower hallucination rate and a higher PDF score. Keep both primary. At R3 Opus high improves PDF and Omni slightly, while Neon medium has much lower hallucination. No 5.6 LCR or matched extraction result justifies a window advantage. |
| Run | Sonnet medium gains 6 Terminal points over low at the same proxy cost. Helium and Terra medium are cheaper R1 peers. At R2 Opus medium beats even Sonnet xhigh on both Terminal and Auto for less. At R3 Opus high beats Sonnet max by 5.1 on Terminal and is within 0.3 on Auto at lower cost. Keep Sonnet high and xhigh as R2 and R3 secondaries. Sonnet xhigh beats Fable high on both measures at 1.195 vs 2.99. No matched T3 timing is available. |
| Edit | At R1 Sonnet medium matches Sol medium on Cursor, leads on both FrontierCode runs and costs the same. Helium xhigh leads both on Cursor. At R2 Opus medium beats Sonnet high by 6.5 on native FrontierCode and 4.9 on Cursor for 0.79 vs 0.795. It also beats Sonnet max on native and AA code with a 0.3 Cursor gap. Keep Sonnet high in `g1`. At R3 Opus xhigh peaks on native code, leads Fable high on all three coding measures and costs less. Move Fable high to `g1`. Neon xhigh and Astra high lead Opus xhigh on Cursor. |
| Experiment | At R1 Opus low scores 65.7 Sci and 23.3 Phys against Sonnet xhigh's 65.2 and 24.6 at 0.79 vs 1.195. It also improves Terminal, HLE and CritPt. Use it with Sol medium and Helium xhigh. At R2 high gains 6.2 Sci over low and is within 1 point of xhigh. At R3 max gains 9.1 Phys over xhigh and comes within 0.5 Sci of Astra high. Keep Fable high for its CritPt result and lower cost than Opus max. Neon xhigh trails Astra high by 8.1 Sci and Opus max by 9.8 Phys. |
| View | Sonnet high gains 4.6 MKA over medium and has direct chart, drawing and GUI evidence. Promote it alongside the much cheaper Terra medium. Keep Helium medium for video. Opus high and Neon high are within 0.8 MKA at R2. Promote Opus max at R3 alongside Fable high and Astra high on dense visual files, charts and computer use. Fable high still edges it on screenshot-based issue resolution. Neon xhigh is close on MKA but trails by 17.5 on Vals CUA and remains the video alternative. |
| Review | Keep Opus medium at R1 for factual accuracy and patching. At R2 Opus high already matches xhigh on AA code and has lower hallucination. Sonnet xhigh is secondary, 6.3 behind Opus high on Omni. At R3 Opus xhigh beats Fable high on native patching and hallucination rate. Keep Fable's direct security evidence and Neon and Astra's bug results. All three vendors are primary at every rung. |
| Design | Promote Opus medium at R1 for HLE, CritPt, Omni and automation. It beats Sonnet high on all four at slightly lower cost. Use high at R2, within 3 points of xhigh on each. Promote xhigh at R3 with Astra, Fable and Neon. Max improves physics. Xhigh ties Fable xhigh on CritPt, beats Opus max on that measure and saves 1.00. Fable scores 32.0 Phys against 25.3 for Opus xhigh, Astra leads on scientific execution and Neon on workflow completion and hallucination rate. |

### Independent measurements

December 22 JST snapshot. Each model name links to its effort breakdown. Compare within a column and harness. Dashes denote missing cells. Leave ultrathink, ultra and persistent unscored for placement. The [AA Intelligence Index v5.1](https://artificialanalysis.ai/methodology/intelligence-benchmarking) overlaps the individual suites. It carries no additional vote. Exclude Elo and estimated scores. Missing cells give neither model an advantage.

- Term, Auto, Code and Sci are Terminal-Bench 4.1, [AutomationBench-AA 1.5](https://artificialanalysis.ai/evaluations/automationbench-aa) objective credit, FrontierCode-AA 2.0 and Terminal-Bench-Science 0.1.
- Phys, HLE and CritPt are FrontierPhysics, HLE-Diamond and CritPt v2 hard. Omni and Hall are the net score and hallucination rate from the **same** [Omniscience 1.1](https://artificialanalysis.ai/evaluations/omniscience) run. Hall measures the share of incorrect guesses among questions the model did not answer correctly. Lower is better.
- PDF, MKA, LCR and MMMU are [GDP.pdf 1.1](https://artificialanalysis.ai/evaluations/gdp-pdf), [Multimodal Knowledge Agent](https://artificialanalysis.ai/evaluations/mka) Climb WSR, [AA-LCR 1.1](https://artificialanalysis.ai/evaluations/artificial-analysis-long-context-reasoning) and MMMU-Pro. Index and Omni are scores. Other cells are percentages rounded to one decimal.

| Model / AA source | Effort | Index | Term | Auto | Code | Sci | Phys | HLE | CritPt | Omni | Hall ↓ | PDF | MKA | LCR | MMMU |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Opus 5.6](https://artificialanalysis.ai/models/claude-opus-5-6) | low | 58.7 | 64.6 | 79.4 | 54.3 | 65.7 | 23.3 | 68.6 | 72.5 | 64.8 | 36.3 | 42.0 | 53.0 | — | — |
| Opus 5.6 | medium | 58.9 | 66.2 | 82.1 | 52.9 | 62.4 | 25.0 | 70.9 | 72.0 | 65.1 | 35.2 | 41.0 | 52.0 | — | — |
| Opus 5.6 | high | 61.2 | 67.7 | 83.7 | 53.2 | 71.9 | 24.4 | 73.4 | 70.5 | 66.2 | 34.7 | 42.2 | 53.8 | — | — |
| Opus 5.6 | xhigh | 62.0 | 68.7 | 85.7 | 53.2 | 72.9 | 25.3 | 74.8 | 73.5 | 67.5 | 36.1 | 41.8 | 55.6 | — | — |
| Opus 5.6 | max | 64.8 | 73.2 | 91.8 | 50.9 | 77.6 | 34.4 | 75.9 | 70.5 | 68.8 | 31.0 | 42.0 | 57.5 | — | — |
| [Sonnet 5.6](https://artificialanalysis.ai/models/claude-sonnet-5-6) | low | 45.9 | 46.0 | 73.6 | 44.6 | 38.1 | 13.9 | 51.0 | 57.5 | 56.2 | 41.7 | 39.6 | 47.6 | — | — |
| Sonnet 5.6 | medium | 49.1 | 52.0 | 74.1 | 48.2 | 43.3 | 17.2 | 53.8 | 60.0 | 56.8 | 42.7 | 40.2 | 47.5 | — | — |
| Sonnet 5.6 | high | 54.2 | 57.1 | 79.0 | 52.4 | 55.2 | 20.7 | 60.5 | 62.5 | 59.0 | 39.2 | 38.8 | 52.1 | — | — |
| Sonnet 5.6 | xhigh | 57.4 | 61.6 | 80.0 | 51.1 | 65.2 | 24.6 | 63.9 | 63.5 | 59.9 | 38.9 | 40.2 | 52.9 | — | — |
| Sonnet 5.6 | max | 59.1 | 62.6 | 83.4 | 48.9 | 70.5 | 26.0 | 65.7 | 66.0 | 61.8 | 34.6 | 39.2 | 53.5 | — | — |
| [Fable 5.2](https://artificialanalysis.ai/models/claude-fable-5-2) | medium | 53.5 | 54.5 | 63.4 | 41.3 | 60.5 | 28.1 | 66.3 | 61.5 | 63.5 | 58.5 | 40.4 | — | 80.0 | — |
| Fable 5.2 | high | 58.1 | 60.1 | 68.6 | 49.1 | 70.0 | 26.3 | 73.8 | 73.0 | 64.0 | 58.0 | 41.6 | — | 83.3 | — |
| Fable 5.2 | xhigh | 59.0 | 61.6 | 71.1 | 47.6 | 67.6 | 32.0 | 75.8 | 73.5 | 64.8 | 60.4 | 42.8 | — | 82.7 | — |
| Fable 5.2 | max | 61.6 | 61.6 | 81.3 | 48.8 | 73.3 | 32.9 | 80.2 | 76.5 | 66.8 | 59.3 | 43.6 | 56.6 | 83.3 | — |
| [Opus 5.5](https://artificialanalysis.ai/models/claude-opus-5-5) | medium | 44.7 | 53.0 | 52.9 | 33.1 | 43.3 | 15.5 | 51.4 | 54.0 | 39.8 | 66.9 | 39.8 | — | 84.3 | 85.7 |
| Opus 5.5 | high | 47.6 | 56.1 | 54.7 | 35.9 | 49.0 | 17.7 | 55.6 | 59.5 | 42.4 | 63.9 | 38.0 | — | 82.7 | 85.8 |
| Opus 5.5 | xhigh | 53.6 | 59.6 | 60.4 | 44.2 | 61.9 | 22.7 | 64.0 | 67.5 | 43.1 | 65.0 | 41.8 | — | 84.7 | 86.6 |
| Opus 5.5 | max | 55.1 | 59.1 | 64.7 | 46.9 | 59.0 | 23.9 | 67.9 | 68.0 | 48.1 | 50.3 | 39.4 | 53.0 | 84.7 | 87.7 |
| [Sonnet 5.5](https://artificialanalysis.ai/models/claude-sonnet-5-5) | medium | 27.9 | 30.3 | 45.0 | 11.0 | 16.2 | 4.7 | 23.8 | 33.5 | 18.6 | 50.0 | 27.6 | — | 76.3 | — |
| Sonnet 5.5 | high | 37.7 | 43.9 | 49.6 | 25.5 | 34.3 | 13.4 | 33.8 | 51.5 | 18.7 | 63.6 | 34.8 | — | 78.0 | — |
| Sonnet 5.5 | xhigh | 46.4 | 56.6 | 57.2 | 35.6 | 52.4 | 18.4 | 44.1 | 57.5 | 20.6 | 61.7 | 41.6 | — | 79.7 | — |
| Sonnet 5.5 | max | 52.0 | 65.2 | 69.3 | 41.9 | 53.3 | 23.4 | 53.3 | 59.0 | 30.5 | 43.3 | 44.0 | 52.0 | 82.7 | — |
| [Astra 6.3](https://artificialanalysis.ai/models/gpt-6-3-astra) | medium | 53.7 | 60.6 | 71.3 | 44.8 | 73.3 | 25.0 | 56.2 | 66.5 | 40.6 | 50.0 | 45.2 | — | — | 85.7 |
| Astra 6.3 | high | 57.6 | 64.1 | 77.7 | 45.0 | 78.1 | 27.7 | 66.0 | 70.5 | 43.1 | 53.0 | 45.8 | — | — | 87.2 |
| Astra 6.3 | xhigh | 58.9 | 66.7 | 80.0 | 44.6 | 79.0 | 29.1 | 69.1 | 71.0 | 44.9 | 58.2 | 47.0 | — | — | 87.7 |
| Astra 6.3 | max | 61.5 | 66.2 | 82.4 | 48.4 | 82.9 | 35.2 | 73.9 | 72.0 | 43.2 | 64.0 | 47.6 | 55.8 | — | 88.5 |
| [Sol 6.2](https://artificialanalysis.ai/models/gpt-6-2-sol) | medium | 47.9 | 53.5 | 64.7 | 41.4 | 60.5 | 15.5 | 50.7 | 64.0 | 34.2 | 61.1 | 41.2 | — | — | — |
| Sol 6.2 | high | 51.1 | 58.1 | 67.4 | 40.2 | 67.6 | 17.9 | 58.3 | 61.5 | 38.3 | 60.0 | 42.8 | — | — | — |
| [Neon](https://artificialanalysis.ai/models/gemini-4-neon) | medium | 50.5 | 55.1 | 78.4 | 36.9 | 54.8 | 12.0 | 63.6 | 61.5 | 51.1 | 16.2 | 43.2 | 50.9 | — | — |
| Neon | high | 56.8 | 63.6 | 87.3 | 43.3 | 65.7 | 20.8 | 68.4 | 59.0 | 53.8 | 13.9 | 42.0 | 54.6 | — | — |
| Neon | xhigh | 59.1 | 65.2 | 89.3 | 44.4 | 70.0 | 24.6 | 71.3 | 60.5 | 54.8 | 14.4 | 41.0 | 56.5 | — | — |
| [Helium](https://artificialanalysis.ai/models/gemini-helium) | medium | 39.9 | 39.4 | 69.8 | 23.8 | 31.4 | 6.7 | 45.0 | 62.5 | 43.5 | 19.9 | 42.0 | — | — | — |
| Helium | high | 49.8 | 58.1 | 80.5 | 37.1 | 50.0 | 11.3 | 57.1 | 63.5 | 46.5 | 15.8 | 36.4 | — | — | — |
| Helium | xhigh | 54.8 | 61.6 | 85.2 | 40.2 | 59.0 | 20.1 | 64.7 | 63.0 | 48.0 | 18.1 | 37.4 | 53.8 | — | — |
| [Terra 6.1](https://artificialanalysis.ai/models/gpt-6-1-terra) | medium | 33.7 | 31.8 | 56.8 | 34.5 | 24.8 | 6.1 | 31.3 | 56.5 | 26.6 | 39.6 | 41.8 | — | 80.7 | 82.8 |
| Terra 6.1 | high | 37.9 | 42.9 | 60.3 | 37.5 | 33.3 | 7.6 | 35.4 | 61.5 | 27.8 | 37.0 | 42.0 | — | 82.3 | 83.8 |
| [Carbon](https://artificialanalysis.ai/models/gemini-4-carbon) | high | 55.1 | 66.2 | 77.5 | 40.6 | 64.8 | 12.7 | 69.1 | 69.0 | 53.5 | 11.4 | 41.2 | 54.3 | — | — |
| [Haiku 5.5](https://artificialanalysis.ai/models/claude-haiku-5-5) | low | 17.2 | 12.6 | 26.0 | 8.0 | 1.9 | 2.1 | 14.1 | 21.5 | 2.2 | 40.5 | 18.0 | — | 72.0 | — |
| Haiku 5.5 | high | 26.3 | 22.7 | 33.7 | 23.2 | 10.0 | 1.7 | 23.7 | 45.0 | 5.3 | 38.9 | 29.6 | — | 77.3 | — |
| [Luna 6](https://artificialanalysis.ai/models/gpt-6-luna) | low | 8.9 | 0.0 | 14.0 | 2.2 | 1.0 | 0.0 | 10.2 | 9.5 | -18.1 | 84.8 | 11.2 | — | 74.0 | 76.0 |

#### Repository edits

Each cell gives **native weighted score / raw pass rate / Cursor score** in percent. [Cognition FrontierCode 2.0 Main](https://cognition.com/frontiercode) uses each model's native agent across 132 tasks. Treat its two statistics and the AA harness as one benchmark family. [CursorBench 4.1](https://cursor.com/evals) separately tests ambiguous multi-file edits. Native Opus xhigh costs $3.12 per task against $12.68 at max. Native Sonnet xhigh is $1.61.

| Model | Low | Medium | High | Xhigh | Max |
| --- | ---: | ---: | ---: | ---: | ---: |
| Opus 5.6 | 56.2 / 61.1 / 58.9 | 56.0 / 61.1 / 58.6 | 55.7 / 60.9 / 61.0 | 57.6 / 62.3 / 60.9 | 56.0 / 61.1 / 63.9 |
| Sonnet 5.6 | 42.1 / 46.2 / 48.5 | 46.6 / 50.8 / 51.1 | 49.5 / 53.8 / 53.7 | 52.1 / 56.5 / 57.0 | 52.0 / 56.6 / 58.9 |
| Fable 5.2 | 35.3 / 38.6 / 53.4 | 38.8 / 42.4 / 54.2 | 46.2 / 50.4 / 56.5 | 50.2 / 54.7 / 58.8 | 48.2 / 52.7 / 61.3 |
| Opus 5.5 | 14.8 / 16.5 / 42.7 | 31.4 / 34.5 / 50.0 | 36.3 / 39.9 / 54.5 | 44.7 / 48.8 / 56.7 | 47.3 / 51.8 / 58.1 |
| Sonnet 5.5 | 9.7 / 10.9 / 31.8 | 15.0 / 16.7 / 34.3 | 22.9 / 25.4 / 43.8 | 36.5 / 40.0 / 49.9 | 42.2 / 46.4 / 54.4 |
| Astra 6.3 | 18.3 / 20.6 / 44.5 | 35.3 / 39.1 / 56.5 | 39.3 / 43.5 / 62.1 | 43.9 / 48.0 / 64.4 | 44.1 / 48.4 / 67.7 |
| Sol 6.2 | 33.1 / 36.6 / 38.4 | 38.3 / 42.2 / 50.5 | 39.7 / 43.9 / 53.0 | 39.8 / 43.9 / 53.8 | 43.8 / 48.2 / 57.3 |
| Neon | 27.4 / 30.6 / 45.5 | 38.2 / 42.2 / 57.7 | 46.2 / 50.8 / 63.7 | 44.8 / 49.2 / 65.4 | — |
| Helium | 7.9 / 8.9 / 29.0 | 22.3 / 24.9 / 45.3 | 32.9 / 36.4 / 54.7 | 37.0 / 40.9 / 57.4 | — |

#### Independent task checks

Percentages from Vals AI. The first effort applies to [Vals Index 2.3 components](https://www.vals.ai/benchmarks/vals_index) through Tax. The second applies from CUA onward. Both new models ran at **high** for the index and **max** elsewhere. Keep the Vals and AA terminal harnesses separate. The linked model notes describe the evaluation settings.

- Index components here are Terminal-Bench 4.1, Vibe Code Bench 1.1.1, Finance Agent 2.1, Excel Modeling Bench 1.1, Legal Research Bench v2 and Tax Agent Bench.
- Other checks are [CUA-bench Work](https://www.vals.ai/benchmarks/cua_work), [SWE-bench Multimodal](https://www.vals.ai/benchmarks/swebench-multimodal), [MysteryMechanism](https://www.vals.ai/benchmarks/mysterymechanism), Autoform-Hard, [ProgramBench](https://www.vals.ai/benchmarks/programbench), SkillsBench and Terminal-Bench-Science.

| Model / Vals source | Index / other | Term | Vibe | Finance | Excel | Legal | Tax | CUA | SWE-MM | Mystery | Form | Program | Skills | Sci |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| [Opus 5.6](https://www.vals.ai/models/anthropic_claude-opus-5-6) | high / max | 67.17 | 80.47 | 67.90 | 76.48 | 58.65 | 38.29 | 45.00 | 61.67 | 59.46 | 73.21 | 22.00 | 61.15 | 71.43 |
| [Sonnet 5.6](https://www.vals.ai/models/anthropic_claude-sonnet-5-6) | high / max | 62.63 | 83.29 | 65.01 | 76.00 | 51.92 | 30.99 | 42.10 | 50.00 | 63.06 | 76.79 | 17.00 | 55.55 | 55.71 |
| [Opus 5.5](https://www.vals.ai/models/anthropic_claude-opus-5-5) | max / max | 62.12 | 78.49 | 67.85 | 75.84 | 57.21 | 44.54 | 43.59 | 70.21 | 49.55 | — | 18.50 | — | 50.00 |
| [Sonnet 5.5](https://www.vals.ai/models/anthropic_claude-sonnet-5-5) | max / max | 63.64 | 80.88 | 67.28 | 75.90 | 55.29 | 41.96 | — | 58.33 | 49.10 | — | 6.50 | — | 50.00 |
| [Fable 5.2](https://www.vals.ai/models/anthropic_claude-fable-5-2) | high / high | 66.16 | 83.52 | 69.47 | 77.38 | 50.48 | 32.09 | — | 62.29 | 51.80 | 85.71 | 19.00 | — | 60.00 |
| [Astra 6.3](https://www.vals.ai/models/openai_gpt-6.3-astra) | max / max | 71.72 | 85.22 | 65.95 | 78.23 | 58.17 | 31.03 | — | 43.13 | 60.81 | 91.07 | 18.50 | — | 81.43 |
| [Sol 6.2](https://www.vals.ai/models/openai_gpt-6.2-sol) | max / max | 58.08 | 79.48 | 58.91 | 74.29 | 43.27 | 24.84 | 25.00 | — | 36.94 | 85.71 | — | — | 67.14 |
| [Neon](https://www.vals.ai/models/google_gemini-4-neon) | xhigh / xhigh | 63.64 | 80.23 | 68.56 | 76.46 | 63.46 | 54.89 | 27.50 | — | 45.05 | — | — | — | 68.57 |
| [Helium](https://www.vals.ai/models/google_gemini-helium) | high / high | 46.97 | 74.88 | 65.24 | 73.87 | 62.02 | 44.47 | — | — | — | — | — | — | — |
| [Carbon](https://www.vals.ai/models/google_gemini-4-carbon) | high / high | 64.14 | 75.77 | 67.16 | 76.47 | 63.94 | 51.78 | 30.00 | — | — | 71.43 | — | — | — |

**Predecessor checks.** Both 5.6 models improve native FrontierCode, Cursor, Omni and Auto at the efforts previously routed for their predecessors. Both lose about eight points on Vals SWE-MM at max. Sonnet max also loses 2.6 Terminal and 4.8 PDF on AA, and Vals shows a tax regression at different efforts. The gains on Vals ProgramBench and MysteryMechanism, independent coding runs and factual reliability support replacing both predecessors in the same pool at unchanged rates. Reopen if matched extraction or screenshot work reproduces material losses in the harness.

**Review coverage.** [Bug Hunt Bench](https://github.com/phuryn/bug-hunt-bench) shows 59.7 and 60.4 fixes out of 105 for Astra high and Neon xhigh. [Collinear CWE-bench v2](https://cwe-bench.com/) gives 75.0 / 72.3 / 70.7 pass@1 for Fable, Astra and Neon at high. Neither board had a 5.6 row. [FrontierSWE v2](https://www.frontierswe.com/), [ParseBench](https://benchlm.ai/benchmarks/parsebench), [ExtractBench](https://www.benchmarkalmanac.com/benchmarks/extractbench/) and [BenchLM](https://benchlm.ai/) supplied no verified matched 5.6 comparison. Preserve existing security specialists. The vendor's internal result with safeguards disabled cannot qualify a deployed specialist.

### Visual and context checks from Anthropic

The [system card, §§8.10 and 8.13](https://assets.claude.com/7996e9381a207d0a7254bfc3aa6d8a39cb4f5fa9.pdf#page=230) gives the following **vendor runs** at max (%) on independently designed tasks. These supplement the independent runs above. OSWorld used 82 offline tasks, with training overlap reported for at least 22. Keep those scores separate from full-set runs.

| Model | Chartography without / with tools | BenchCAD 2.1 with tools | OSWorld 2.1 partial / strict |
| --- | ---: | ---: | ---: |
| Opus 5.6 | 77.8 / 92.0 | 91.4 | 89.9 / 57.6 |
| Sonnet 5.6 | 78.2 / 89.4 | 82.0 | 89.1 / 56.1 |
| Opus 5.5 | 64.4 / 89.0 | 65.3 | 87.2 / 54.1 |
| Sonnet 5.5 | 61.6 / 90.2 | 60.9 | 84.0 / 48.8 |
| Fable 5.2 | 73.4 / 91.6 | 83.5 | 89.6 / 56.3 |

**Tags.** Retain `cua` and add `vision` on both. The card's effort sweeps (pp. 238–245) support the chart and GUI gains below max. Sonnet high beats both 5.5 models at max on BenchCAD. MKA and Vals CUA corroborate the specialties. Add `science` to Opus for its low and high terminal science and physics results plus max performance on both science harnesses. Sonnet high trails Opus high by 16.7 on AA terminal science, and its max results diverge across harnesses. Leave `science` off Sonnet. Neither model accepts native video or has matched evidence to add `security`. Tags are model-wide soft preferences.

**Context caveat.** On Anthropic's filtered 166-task ProgramBench run (pp. 230–231), Opus 5.6 exhausted context before submission on 52% of tasks against 39% for Opus 5.5 when remaining space was hidden. Sonnet 5.6 did so on 60%. Displaying remaining tokens raised hidden-test pass rates from 78.6 to 95.4 for Opus and 80.5 to 92.6 for Sonnet. These are different metrics from Vals. Keep context headroom and verify completion on long runs.
