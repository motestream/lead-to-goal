# Normal, Relay and Swarm

LTG can choose how to search for a measurable improvement on a single project objective. This is separate from model routing, strategy and the wake `driver_mode`. The default is **Normal**. Existing projects need no edits. A campaign ends with a decision. Landing always uses the ordinary integration queue.

| Choice | Trigger | Work |
| --- | --- | --- |
| Normal | Routine work, ongoing improvement, disabled rollout or insufficient evidence | Ordinary LTG operations |
| Relay | Two comparable refinements below the minimum gain by default | One fresh worker at a time. Credit completed refinements, then try an alternative principle and a fresh implementation |
| Swarm | An explicit barrier, a completed serial baseline for the profile, two or three distinct hypotheses, available worktrees and full funding | Reserve a whole round on one parent. Evaluate every leg before selecting a single nominee |

A Swarm round may precede a plateau on a new parent. The same barrier cannot be consumed twice. A prior stopped decision on a given objective, contract and parent prevents automatic repeat Relay attempts. A pending promotion blocks further research on its parent. If Swarm is ineligible, automatic routing tries the Relay rules next. An explicit request has no silent substitute.

## Trust and rollout

Use a disposable development repository first. The owner defines and pins the checks and research table through the normal reviewed configuration and trust process. Commit the complete trusted configuration. The driver can request an operating mode, but cannot supply task text, measurements, checks, budget or permissions via `ltg_relay`.

- `off` is the default. Ordinary wake and status responses are unchanged.
- `shadow_baton` calculates a hypothetical plan and validates its packets. The last wake decision is saved in local metadata. No research attempts, check launches or reservations occur.
- `serial_v1` admits Relay. `parallel_experimental` also admits Swarm. Compare the modes on held-out public tasks at equal total cost before expanding the rollout.
- Omitted `transport` defaults to `disabled`. The driver can inspect the suggestion without launching.
- `isolated_broker` returns a `broker_request` instead of T3 delegation arguments. Use only with an independently provisioned host adapter that enforces a fresh workspace, filesystem and network restrictions, resource limits and mediated tools. The adapter gives the worker only the packet task and imports complete replacement files into a separate trusted linked checkout. LTG does not supply an OS sandbox or launch this adapter.
- `context_only` is an explicit lower-isolation T3 experiment. It filters the prompt, disables automatic cards and bets and uses a normal linked worktree. Git history, repository files and host tools remain accessible. Never use it where strict isolation or confidentiality is required.

All participants use the same upgraded binary (2.6.0 or later). Old MCP processes do not know the additional landing rules. Research dispatch currently targets T3. Where Guard has a registered driver, include the actual driver thread via `--thread` or `thread_id` for packet inspection and all mutations. Separate projects have independent ledgers.

## Profile example

The following fragment describes an illustrative public fixture. Merge the top-level globs with existing protections. Supply real frozen checks and the normal `checks.fast` before a trial. The evaluator must handle the project's safety checks, fresh paired inputs, seed and uncertainty rules, and enforce actual external resource limits. A successful check prints exactly one finite `LTG_METRIC cost=97` and one `LTG_METRIC correct=1` line in this example.

```toml
frozen_check_globs = ["ltg.toml", "judge/**"]

[checks.dev]
cmd = ["python", "judge/measure.py", "dev"]
timeout_s = 15

[checks.fresh]
cmd = ["python", "judge/measure.py", "fresh"]
timeout_s = 15
is_holdout = true

[research]
rollout = "shadow_baton"

[research.objectives.solver]
task = "Reduce cost while retaining exact results on the public solver interface."
transport = "disabled"
stubs = { "src/solver.py" = "def solve(items): ..." }
readonly = ["src/interface.py"]
benchmark = "dev"
confirm = "fresh"
metric = "cost"
direction = "min"
min_delta = 2
goal = 80
lower = { correct = 1 }
public_cases = { long_input = 120 }
plateau_legs = 2
audit_vendors_min = 1
barrier = "Compare distinct algorithms before a time-limited release"
hypotheses = ["stream the inputs", "batch independent operations"]

[research.objectives.solver.budget]
id = "solver-trial-1"
max_legs = 6
max_width = 2
max_tokens = 50000
leg_tokens = 6000
review_tokens = 2000
max_mcu = 0
check_mcu = 0
max_wall_s = 3600
leg_timeout_s = 600
```

Only use public task material. The UTF-8 JSON handoff is bounded to 16 KiB including all file bodies. It admits a small set of exact paths, not a directory or glob. Each editable file must already exist. Refinement gets the committed contents, alternative and scratch receive the supplied stubs. Scratch omits the incumbent score. The driver keeps the campaign history, failed measurements, confirmation results and reviewer information. No automatic publication or transfer to other projects occurs.

An optional `public_cases` map permits up to 16 numeric upper limits. For example, a public baseline line `LTG_METRIC case.long_input=135` supplies a reproducible breach of the limit above to refinement and alternative workers. This diagnostic is separate from hard bounds. Omit the map to transmit no cases.

## Driver protocol

1. Run `ltg x --check dev` on the clean committed parent for a baseline. The first verified manual run on that commit and check definition is pinned. Use `lineage_id="solver"` for ordinary edit attempts on this objective. After committing one scoped change, run `ltg x --attempt <id> --check dev` and close in the linked worktree. Only distinct, comparable, verified trees count. Missing measurements and infrastructure failures do not establish a plateau.
2. Read `research.objectives` on wake/status or call `ltg relay decide --objective solver`. Wake summarizes up to four profiles. `ltg_relay` with `action="decide"` is read-only. A safe-boundary driver chooses whether to act. Wake never starts a worker or a benchmark.
3. Use `create` with a fresh relay ID and sequence 0. Read `campaign.next` and `campaign.seq` after each write. `audit_baton` previews the next packet. Only admitted objectives create a campaign.
4. For each `dispatch_leg`, use the returned host request once. Immediately bind its receipt with existing `ltg_settle(action="bind")`. Each leg produces one direct child commit of the pinned parent, touching only existing editable files with unchanged regular-file modes. Close from the linked worktree. For Swarm, reserve and launch each worker before selection. Keep rejected work for normal LTG reconciliation.
5. Call `evaluate_leg` with the closed attempt ID. This verifies the parent and complete diff before running the trusted development check on a dedicated detached checkout. The project mutation lock serializes measurements. Unsupported edits abort the campaign. Incomplete work pauses it. A failed or incomplete measurement never qualifies and its slot cannot be silently retried.
6. Call `select` after all required measurements. It nominates by oriented dev gain, with a deterministic tree and attempt tie-break. Call `select` at `confirming` to run the fresh parent and nominee checks. Only the nominated candidate sees confirmation. A failed gain test advances Relay if another fully funded attempt remains. A failed Swarm comparison retains the parent.
7. At `reviewing`, use the ordinary independent `ltg_dispatch(kind="review", parent_attempt_id=...)` protocol. For additional vendors, exclude those already used. Reviewers must close with approval of the exact tree. Call `select` again. A promoted nominee can enter normal `ltg_settle(action="land")` only on the pinned parent. An unreviewed override cannot promote a research leg. A changed parent requires new evaluation. No research result grants a deployment or a certified claim.
8. `abort` fences an active campaign. `rollback` withdraws a promotion before landing. Neither command resets branches, stops external jobs or discards evidence. Reconcile owned host tasks and settle unused attempts separately. Already landed code follows the normal corrective change process.

### CLI and MCP

```text
ltg relay decide --objective solver --mode auto
ltg relay create --objective solver --relay example --epoch 1 --generation 1 --seq 0 --key start
ltg relay audit-baton --relay example
ltg relay dispatch --relay example --epoch 1 --generation 1 --seq 1 --key leg-1
ltg relay status --relay example
```

Use the current fence from wake/status and the actual returned sequence. CLI `dispatch`, `eval` and `audit-baton` correspond to MCP `dispatch_leg`, `evaluate_leg` and `audit_baton`. Other names are identical. MCP takes `cwd`, `action`, `objective_id`, optional `requested_mode` and `relay_id` as applicable. All writes require `epoch`, `generation`, `expected_seq` and `idempotency_key`. Pass `attempt_id` for evaluation and `reason` for abort or rollback.

### Accounting and interruption

Every reservation charges the conservative upper bound against a project-local budget ID. The first decision includes one baseline, each round includes every candidate measurement and one paired confirmation, plus worker and review token allowances. One CU equals 1,000 milli-CU. For a 500 milli-CU check, an initial one-leg decision reserves 2,000 milli-CU. An initial two-leg round needs 2,500. Costs never reset on a context roll or rollback. Actual host billing, separate normal-work expenses, extra reviews and hardware shutdown remain subject to the project's external ledger. LTG cannot force an external provider to stop spending.

The campaign state, request receipts and hash-linked events live in the project SQLite database. Worker reservation and leg association commit together. Replaying a dispatch returns identifiers without another launch request. Reconcile the original client request before considering recovery. A measurement slot is claimed before execution. A missing run ID after interruption means its cost is unresolved. Reconcile it and abort rather than starting another check automatically. Use `status` to see check IDs, evidence, token telemetry, lease deadlines and the remaining action. Never reuse private holdout results to construct a new worker prompt.
