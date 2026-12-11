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
