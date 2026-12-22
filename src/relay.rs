//! Per-objective research scheduling. LTG owns the decisions and reservations.
//! Hosts launch workers, enforce isolation and run the project's trusted checks.
use super::{Repo, checked_git, fence_arg, required};
use crate::{
    common::{self, LtgConfig, LtgError, LtgResult},
    db, git,
};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Default, Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Rollout {
    #[default]
    Off,
    ShadowBaton,
    SerialV1,
    ParallelExperimental,
}

#[derive(Default, Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Policy {
    pub rollout: Rollout,
    objectives: BTreeMap<String, Profile>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Profile {
    task: String,
    // Only these files are projected. Stubs replace the entire editable file.
    stubs: BTreeMap<String, String>,
    #[serde(default)]
    readonly: Vec<String>,
    #[serde(default)]
    transport: Transport,
    benchmark: String,
    confirm: String,
    metric: String,
    #[serde(default)]
    public_cases: BTreeMap<String, f64>,
    direction: Direction,
    min_delta: f64,
    goal: f64,
    #[serde(default)]
    lower: BTreeMap<String, f64>,
    #[serde(default)]
    upper: BTreeMap<String, f64>,
    #[serde(default = "two")]
    plateau_legs: usize,
    #[serde(default = "one")]
    audit_vendors_min: usize,
    #[serde(default)]
    barrier: Option<String>,
    #[serde(default)]
    hypotheses: Vec<String>,
    budget: Budget,
}
fn two() -> usize {
    2
}
fn one() -> usize {
    1
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Transport {
    #[default]
    Disabled,
    IsolatedBroker,
    ContextOnly,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Direction {
    Min,
    Max,
}

/// Integer milli-CU. Reservations are charged at their upper bound, including
/// failures. Only a newly trusted budget ID starts a new allowance.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Budget {
    id: String,
    max_legs: usize,
    max_width: usize,
    max_tokens: u64,
    leg_tokens: u64,
    review_tokens: u64,
    max_mcu: u64,
    check_mcu: u64,
    max_wall_s: u64,
    leg_timeout_s: u64,
}
#[derive(Default, Debug, Clone, Serialize, Deserialize)]
struct Cost {
    legs: usize,
    tokens: u64,
    mcu: u64,
}
impl Cost {
    fn add(&mut self, c: &Self) {
        self.legs = self.legs.saturating_add(c.legs);
        self.tokens = self.tokens.saturating_add(c.tokens);
        self.mcu = self.mcu.saturating_add(c.mcu);
    }
}
impl Budget {
    fn reserve(&self, used: &Cost, width: usize, audits: usize) -> Option<Cost> {
        let n = width as u64;
        let c = Cost {
            legs: width,
            tokens: self
                .leg_tokens
                .checked_mul(n)?
                .checked_add(self.review_tokens.checked_mul(audits as u64)?)?,
            // Baseline once, one dev measurement per leg, then a fresh pair.
            mcu: self
                .check_mcu
                .checked_mul(n + 2 + u64::from(used.legs == 0))?,
        };
        (width <= self.max_width
            && used.legs.checked_add(width)? <= self.max_legs
            && used.tokens.checked_add(c.tokens)? <= self.max_tokens
            && used.mcu.checked_add(c.mcu)? <= self.max_mcu)
            .then_some(c)
    }
}

fn err(msg: &str) -> LtgError {
    LtgError::new("research", msg)
}
fn ensure(ok: bool, msg: &str) -> LtgResult<()> {
    if ok { Ok(()) } else { Err(err(msg)) }
}
fn digest(v: &impl Serialize) -> LtgResult<String> {
    Ok(common::sha256_hex(&serde_json::to_vec(v)?))
}
fn id<'a>(a: &'a Value, k: &str) -> LtgResult<&'a str> {
    let s = required(a, k)?;
    ensure(common::is_valid_id(s), "invalid research identifier")?;
    Ok(s)
}
fn profile<'a>(cfg: &'a LtgConfig, key: &str) -> LtgResult<&'a Profile> {
    cfg.research
        .objectives
        .get(key)
        .ok_or_else(|| err("unknown trusted research objective"))
}
fn safe_path(path: &str) -> bool {
    path.len() <= 240
        && path.split('/').all(|p| {
            let name = p.to_ascii_lowercase();
            let stem = name.split('.').next().unwrap_or_default();
            !p.is_empty()
                && !p.starts_with('.')
                && !p.ends_with('.')
                && p.bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c))
                && !matches!(
                    stem,
                    "con"
                        | "prn"
                        | "aux"
                        | "nul"
                        | "com1"
                        | "com2"
                        | "com3"
                        | "com4"
                        | "com5"
                        | "com6"
                        | "com7"
                        | "com8"
                        | "com9"
                        | "lpt1"
                        | "lpt2"
                        | "lpt3"
                        | "lpt4"
                        | "lpt5"
                        | "lpt6"
                        | "lpt7"
                        | "lpt8"
                        | "lpt9"
                )
                && !matches!(
                    name.as_str(),
                    "ltg.toml" | "agents.md" | "goal.md" | "rules.md"
                )
                && ![
                    "secret",
                    "credential",
                    "token",
                    "private_key",
                    ".pem",
                    ".pfx",
                    ".key",
                    ".env",
                ]
                .iter()
                .any(|s| name.contains(s))
        })
}
impl Profile {
    fn validate(&self, cfg: &LtgConfig) -> LtgResult<()> {
        let b = &self.budget;
        ensure(
            !self.task.trim().is_empty()
                && !crate::redact::sensitive_text(&self.task)
                && !self
                    .hypotheses
                    .iter()
                    .any(|h| crate::redact::sensitive_text(h))
                && !self
                    .barrier
                    .as_ref()
                    .is_some_and(|h| crate::redact::sensitive_text(h))
                && self
                    .lower
                    .iter()
                    .all(|(k, v)| self.upper.get(k).is_none_or(|u| v <= u))
                && !self.stubs.is_empty()
                && self.min_delta.is_finite()
                && self.min_delta > 0.0
                && self.goal.is_finite()
                && common::is_valid_id(&b.id)
                && (1..=3).contains(&b.max_width)
                && (1..=32).contains(&b.max_legs)
                && b.leg_tokens > 0
                && b.review_tokens > 0
                && b.leg_timeout_s > 0
                && b.leg_timeout_s <= b.max_wall_s
                && b.max_wall_s <= 604800
                && (1..=8).contains(&self.plateau_legs)
                && (1..=3).contains(&self.audit_vendors_min)
                && self
                    .lower
                    .values()
                    .chain(self.upper.values())
                    .all(|x| x.is_finite()),
            "invalid objective, budget or thresholds",
        )?;
        ensure(
            cfg.checks
                .get(&self.benchmark)
                .is_some_and(|c| !c.is_holdout)
                && cfg.checks.get(&self.confirm).is_some_and(|c| c.is_holdout)
                && cfg
                    .frozen_check_globs
                    .iter()
                    .any(|g| !g.eq_ignore_ascii_case("ltg.toml")),
            "frozen benchmark and separate holdout required",
        )?;
        let frozen = git::protected_matcher(&cfg.frozen_check_globs)?;
        let protected = git::protected_matcher(&cfg.protected_globs)?;
        let mut seen = BTreeSet::new();
        for f in self.stubs.keys().chain(&self.readonly) {
            ensure(
                safe_path(f)
                    && seen.insert(f.to_ascii_lowercase())
                    && !protected.is_match(f)
                    && !frozen.is_match(f),
                "invalid, repeated or protected file in research scope",
            )?;
        }
        ensure(
            self.public_cases.len() <= 16
                && self
                    .public_cases
                    .iter()
                    .all(|(k, v)| common::is_valid_id(k) && v.is_finite()),
            "at most 16 public case identifiers and finite limits",
        )?;
        ensure(
            self.hypotheses.len() <= 3
                && self.hypotheses.iter().all(|h| !h.trim().is_empty())
                && self
                    .hypotheses
                    .iter()
                    .map(|h| h.trim().to_lowercase())
                    .collect::<BTreeSet<_>>()
                    .len()
                    == self.hypotheses.len(),
            "distinct hypotheses required",
        )
    }
    fn gain(&self, x: f64, base: f64) -> f64 {
        match self.direction {
            Direction::Max => x - base,
            Direction::Min => base - x,
        }
    }
    fn hits(&self, x: f64) -> bool {
        self.gain(x, self.goal) >= 0.
    }
    fn contract(&self, cfg: &LtgConfig) -> LtgResult<String> {
        digest(&(
            self,
            &cfg.checks,
            &cfg.frozen_check_globs,
            &cfg.protected_globs,
        ))
    }
    fn packet(
        &self,
        r: &Repo,
        base: &str,
        score: &Score,
        strategy: &str,
        hypothesis: Option<&str>,
    ) -> LtgResult<Value> {
        let mut files = BTreeMap::new();
        let mut available = 16 * 1024usize;
        for path in self.stubs.keys().chain(&self.readonly) {
            let stub = self.stubs.get(path).filter(|_| strategy != "refinement");
            let content = if let Some(stub) = stub {
                stub.clone()
            } else {
                blob(r, base, path)?
            };
            available = available
                .checked_sub(content.len())
                .ok_or_else(|| err("handoff exceeds 16 KiB"))?;
            ensure(
                !crate::redact::sensitive_text(&content),
                "sensitive file rejected by handoff filter",
            )?;
            files.insert(path, content);
        }
        let mut packet = json!({"version":1,"leg_strategy":strategy,"task":self.task,
          "editable":self.stubs.keys().collect::<Vec<_>>(),"readonly":self.readonly,"files":files,
          "metric":self.metric,"direction":self.direction,"goal":self.goal,"min_delta":self.min_delta,
          "lower":self.lower,"upper":self.upper,"timeout_s":self.budget.leg_timeout_s,"token_cap":self.budget.leg_tokens});
        packet["files_digest"] = json!(digest(&packet["files"])?);
        if strategy != "from_scratch" {
            packet["baseline"] = json!(score.value);
            packet["failures"] = json!(score.failures);
        }
        if let Some(h) = hypothesis {
            packet["hypothesis"] = json!(h);
        }
        let wire = serde_json::to_string(&packet)?;
        ensure(
            !crate::redact::sensitive_text(&wire),
            "handoff rejected by content filter",
        )?;
        ensure(
            wire.len() <= 16 * 1024,
            "handoff exceeds 16 KiB; narrow the trusted interface",
        )?;
        Ok(packet)
    }
}

fn blob(repo: &Repo, base: &str, path: &str) -> LtgResult<String> {
    let row = checked_git(&repo.root, &["ls-tree", "-l", base, "--", path])?.stdout;
    let row = std::str::from_utf8(&row).map_err(|_| err("invalid file"))?;
    let (meta, found) = row
        .trim_end()
        .split_once('\t')
        .ok_or_else(|| err("missing file"))?;
    let fields: Vec<_> = meta.split_whitespace().collect();
    ensure(
        found == path
            && fields.len() == 4
            && matches!(fields[0], "100644" | "100755")
            && fields[1] == "blob"
            && fields[3].parse::<usize>().is_ok_and(|n| n <= 16384),
        "only bounded regular files are allowed",
    )?;
    let data = checked_git(&repo.root, &["cat-file", "blob", fields[2]])?.stdout;
    ensure(!data.contains(&0), "binary file in packet")?;
    String::from_utf8(data).map_err(|_| err("invalid UTF-8 in packet"))
}

// Use typed metrics from verified LTG runs, never worker-supplied scores.
#[derive(Debug, Clone, Serialize, Deserialize)]
struct Score {
    run: i64,
    value: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    failures: Vec<Value>,
}

// Only the independently measured public baseline supplies reusable failures.
// No worker output, private confirmation feedback or free text enters the packet.
fn public_failures(raw: &str, p: &Profile) -> LtgResult<Vec<Value>> {
    let m: BTreeMap<String, Vec<f64>> = serde_json::from_str(raw)?;
    let mut failures = Vec::new();
    for (k, limit) in &p.public_cases {
        if let Some([v]) = m.get(&format!("case.{k}")).map(Vec::as_slice)
            && v.is_finite()
            && v > limit
        {
            failures
                .push(json!({"case_id":k,"check_id":p.benchmark,"observed":v,"upper_bound":limit}));
        }
    }
    Ok(failures)
}
fn metric(raw: &str, p: &Profile) -> Option<f64> {
    let m: BTreeMap<String, Vec<f64>> = serde_json::from_str(raw).ok()?;
    let get = |k: &str| match m.get(k)?.as_slice() {
        [v] if v.is_finite() => Some(*v),
        _ => None,
    };
    for (k, v) in &p.lower {
        if get(k)? < *v {
            return None;
        }
    }
    for (k, v) in &p.upper {
        if get(k)? > *v {
            return None;
        }
    }
    get(&p.metric)
}

fn baseline(
    c: &Connection,
    cfg: &LtgConfig,
    p: &Profile,
    oid: &str,
    tree: &str,
) -> LtgResult<Score> {
    let cid = &p.benchmark;
    let def = cfg.checks.get(cid).ok_or_else(|| err("unknown check"))?;
    let row: Option<(i64, Option<String>)> = c
        .query_row(
            "SELECT id,metrics_json FROM runs WHERE phase='manual' AND attempt_id IS NULL
          AND exit_code=0 AND timed_out=0 AND tree_clean_during=1 AND is_independent=1
          AND pre_hash=?1 AND post_hash=?1 AND is_holdout=0 AND base_oid=?2
          AND check_id=?3 AND check_def_sha256=?4 ORDER BY id ASC LIMIT 1",
            params![tree, oid, cid, def.def_sha256()],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()?;
    let (run, raw) = row.ok_or_else(|| {
        err(&format!(
            "awaiting ltg x --check {cid} on clean parent {oid}"
        ))
    })?;
    let raw = raw.ok_or_else(|| err("baseline has no metrics"))?;
    let value = metric(&raw, p).ok_or_else(|| err("invalid baseline or unmet bounds"))?;
    Ok(Score {
        run,
        value,
        failures: public_failures(&raw, p)?,
    })
}

/// All calls are under the project mutation lock, outside any SQL transaction.
/// An empty receipt after a crash requires reconciliation, never another launch.
struct Evaluator<'a> {
    repo: &'a Repo,
    cfg: &'a LtgConfig,
    db: &'a Connection,
    profile: &'a Profile,
    campaign: &'a str,
    attempt: &'a str,
    deadline: u64,
}
impl Evaluator<'_> {
    fn measure(&self, stage: &str, oid: &str, tree: &str) -> LtgResult<Score> {
        let holdout = stage != "dev";
        let p = self.profile;
        let cid = if holdout { &p.confirm } else { &p.benchmark };
        let def = self
            .cfg
            .checks
            .get(cid)
            .ok_or_else(|| err("unknown check"))?;
        let c = self.db;
        let slot = params![self.campaign, self.attempt, stage];
        let prior:Option<(String,Option<i64>)>=c.query_row(
            "SELECT oid,run_id FROM research_checks WHERE campaign=?1 AND attempt_id=?2 AND stage=?3",
            slot,|row|Ok((row.get(0)?,row.get(1)?))).optional()?;
        let run = if let Some((recorded, id)) = prior {
            ensure(recorded == oid, "measurement target changed")?;
            id.ok_or_else(|| {
                err("measurement interrupted; reconcile cost and abort, never relaunch")
            })?
        } else {
            let repo = self.repo;
            let wt = repo.layout.root.join("wt-research");
            git::prepare_integration_worktree(&repo.root, &wt, oid)?;
            ensure(
                git::compute_tree_hash(&wt)? == tree && git::head_oid(&wt)? == oid,
                "verification tree drift",
            )?;
            let pinned = std::fs::read(repo.root.join("ltg.toml"))?;
            ensure(
                std::fs::read(wt.join("ltg.toml"))? == pinned
                    && matches!(repo.trust()?,common::TrustState::Trusted{record,..} if record.ltg_toml_sha256==common::sha256_hex(&pinned)),
                "verification checkout must contain the trusted check definitions",
            )?;
            ensure(
                common::unix_now_secs().saturating_add(def.timeout_s) <= self.deadline,
                "insufficient time for bounded check",
            )?;
            c.execute(
                "INSERT INTO research_checks(campaign,attempt_id,stage,oid) VALUES(?1,?2,?3,?4)",
                params![self.campaign, self.attempt, stage, oid],
            )?;
            let proof = crate::runner::run_trusted_check_for_land(
                &wt,
                &repo.layout,
                Some(self.attempt),
                cid,
                def,
                oid,
                true,
            )?;
            ensure(
                git::head_oid(&wt)? == oid,
                "check moved the verification checkout",
            )?;
            c.execute("UPDATE research_checks SET run_id=?4 WHERE campaign=?1 AND attempt_id=?2 AND stage=?3",
                params![self.campaign,self.attempt,stage,proof.run_id])?;
            proof.run_id
        };
        let raw: Option<String> = c
            .query_row(
                "SELECT metrics_json FROM runs WHERE id=?1 AND phase='land_queue' AND attempt_id=?2
             AND base_oid=?3 AND pre_hash=?4 AND post_hash=?4 AND check_def_sha256=?5
             AND is_holdout=?6 AND check_id=?7 AND tree_clean_during=1 AND exit_code=0
             AND timed_out=0 AND is_independent=1",
                params![run, self.attempt, oid, tree, def.def_sha256(), holdout, cid],
                |r| r.get(0),
            )
            .optional()?
            .flatten();
        let value=raw.and_then(|s|metric(&s,p)).ok_or_else(||err("check failed, evidence missing or bounds exceeded; inspect the recorded run and abort"))?;
        Ok(Score {
            run,
            value,
            failures: vec![],
        })
    }
}

fn flat_count(
    repo: &Repo,
    c: &Connection,
    cfg: &LtgConfig,
    p: &Profile,
    key: &str,
    base: &str,
    baseline: &Score,
) -> LtgResult<usize> {
    let mut stmt=c.prepare("SELECT runs.post_hash,runs.metrics_json,e.closed_oid,a.status FROM attempts a
        JOIN evidence e ON e.attempt_id=a.id JOIN runs ON runs.attempt_id=a.id
        WHERE a.lineage_id=?1 AND a.base_oid=?2 AND a.kind='edit' AND a.status IN ('closed','parked','abandoned')
        AND e.closed_oid=runs.base_oid AND e.closed_oid<>a.base_oid
        AND COALESCE(json_extract(e.receipt_json,'$.mismatch'),0)=0
        AND runs.phase='child' AND runs.id>?3 AND runs.check_id=?4 AND runs.check_def_sha256=?5
        AND runs.exit_code=0 AND runs.timed_out=0 AND runs.tree_clean_during=1 AND runs.is_independent=1
        AND runs.pre_hash=runs.post_hash AND runs.is_holdout=0
        AND NOT EXISTS(SELECT 1 FROM research_legs l WHERE l.attempt_id=a.id)
        ORDER BY runs.id DESC")?;
    let mut seen = BTreeSet::new();
    let rows = stmt.query_map(
        params![
            key,
            base,
            baseline.run,
            p.benchmark,
            cfg.checks[&p.benchmark].def_sha256()
        ],
        |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, Option<String>>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        },
    )?;
    for row in rows {
        let (hash, raw, oid, status) = row?;
        if seen.contains(&hash) {
            continue;
        }
        let Some(v) = raw.and_then(|s| metric(&s, p)) else {
            continue;
        };
        if !git::compute_commit_tree_hash(&repo.root, &oid).is_ok_and(|x| x == hash)
            || !scope(repo, p, base, &oid)?
        {
            continue;
        }
        if p.gain(v, baseline.value) >= p.min_delta {
            ensure(
                status != "closed",
                "a qualifying normal candidate awaits settlement",
            )?;
            break;
        }
        seen.insert(hash);
        if seen.len() >= p.plateau_legs {
            break;
        }
    }
    Ok(seen.len())
}

#[derive(Debug, Serialize, Deserialize)]
struct Leg {
    attempt: String,
    deadline: u64,
    state: String,
    oid: Option<String>,
    tree: Option<String>,
    dev: Option<Score>,
}
#[derive(Debug, Serialize, Deserialize)]
struct Campaign {
    id: String,
    seq: u64,
    objective: String,
    budget_id: String,
    contract: String,
    base: String,
    baseline: Score,
    mode: String,
    trigger: String,
    flat: usize,
    barrier: Option<String>,
    status: String,
    deadline: u64,
    cost: Cost,
    plan: Vec<String>,
    legs: Vec<Leg>,
    nominee: Option<String>,
    confirmation: Option<(Score, Score)>,
    reviews: Vec<String>,
    reason: Option<String>,
}
impl Campaign {
    fn active(&self) -> bool {
        matches!(
            self.status.as_str(),
            "running" | "confirming" | "reviewing" | "paused"
        )
    }
    fn next(&self) -> &str {
        match self.status.as_str() {
            "running" if self.mode == "swarm" && self.legs.len() < self.plan.len() => {
                "dispatch_leg"
            }
            "running" if self.legs.iter().any(|l| l.state == "reserved") => {
                "bind, close and evaluate_leg"
            }
            "running"
                if self.legs.is_empty()
                    || self.legs.last().is_some_and(|l| l.state == "rejected") =>
            {
                "dispatch_leg"
            }
            "running" => "select",
            "confirming" => "select to run the fresh holdout pair",
            "reviewing" => "independent review, then select",
            "improved" | "converged" => "normal: land verified nominee separately",
            "paused" => "reconcile outstanding work before abort",
            _ => "normal: retain incumbent and reconcile unused attempts",
        }
    }
    fn summary(&self) -> Value {
        json!({"relay_id":self.id,"seq":self.seq,"objective_id":self.objective,"research_mode":if self.active(){self.mode.as_str()}else{"normal"},
        "campaign_mode":self.mode,"trigger":self.trigger,"status":self.status,"reason":self.reason,"next":self.next(),"cost_bound":self.cost,
        "nominee":self.nominee,"deadline":self.deadline})
    }
    fn strategy(&self) -> LtgResult<&str> {
        ensure(
            self.status == "running" && (self.mode == "swarm" || self.next() == "dispatch_leg"),
            "finish current research step first",
        )?;
        self.plan
            .get(self.legs.len())
            .map(String::as_str)
            .ok_or_else(|| err("no remaining leg"))
    }
    fn packet(&self, r: &Repo, p: &Profile) -> LtgResult<Value> {
        let h = if self.mode == "swarm" {
            p.hypotheses.get(self.legs.len()).map(String::as_str)
        } else {
            None
        };
        p.packet(r, &self.base, &self.baseline, self.strategy()?, h)
    }
    fn valid(&self, r: &Repo, cfg: &LtgConfig, p: &Profile) -> LtgResult<()> {
        ensure(
            p.contract(cfg)? == self.contract
                && git::branch_oid(&r.root, &r.branch(cfg)?)? == self.base,
            "research contract or parent changed; abort and rebaseline",
        )?;
        ensure(
            matches!(cfg.research.rollout, Rollout::ParallelExperimental)
                || (self.mode == "relay" && cfg.research.rollout == Rollout::SerialV1),
            "research mode disabled",
        )
    }
}

fn load(c: &Connection, rid: &str) -> LtgResult<Campaign> {
    let raw: String = c
        .query_row(
            "SELECT state_json FROM research_campaigns WHERE id=?1",
            [rid],
            |r| r.get(0),
        )
        .optional()?
        .ok_or_else(|| err("unknown campaign"))?;
    Ok(serde_json::from_str(&raw)?)
}
#[derive(Default)]
struct History {
    used: Cost,
    active: Option<Value>,
    stopped: bool,
    serial: bool,
    consumed: bool,
}
fn history(
    c: &Connection,
    key: &str,
    p: &Profile,
    base: &str,
    contract: &str,
) -> LtgResult<History> {
    let mut h = History::default();
    let mut stmt =
        c.prepare("SELECT state_json FROM research_campaigns WHERE objective=?1 OR budget_id=?2")?;
    let rows = stmt.query_map(params![key, p.budget.id], |r| r.get::<_, String>(0))?;
    for row in rows {
        let x: Campaign = serde_json::from_str(&row?)?;
        if x.budget_id == p.budget.id {
            h.used.add(&x.cost);
        }
        if x.objective != key {
            continue;
        }
        if x.active() || (matches!(x.status.as_str(), "improved" | "converged") && x.base == base) {
            h.active = Some(x.summary());
        }
        if x.mode == "relay"
            && matches!(x.status.as_str(), "improved" | "converged" | "stalled")
            && x.contract == contract
        {
            h.serial = true;
        }
        if x.mode == "swarm" && x.barrier == p.barrier {
            h.consumed = true;
        }
        if x.base == base && x.contract == contract {
            h.stopped = true;
        }
    }
    Ok(h)
}

struct Plan {
    mode: &'static str,
    reason: &'static str,
    legs: Vec<String>,
    cost: Cost,
}
fn choose(
    p: &Profile,
    h: &History,
    request: &str,
    flat: usize,
    parallel: bool,
    slots: usize,
) -> Plan {
    let stay = |reason| Plan {
        mode: "normal",
        reason,
        legs: vec![],
        cost: Cost::default(),
    };
    if request == "normal" {
        return stay("normal_pin");
    }
    let n = p.hypotheses.len();
    let barrier = p.barrier.as_ref().is_some_and(|s| !s.trim().is_empty());
    if request != "relay"
        && parallel
        && barrier
        && h.serial
        && !h.consumed
        && (2..=3).contains(&n)
        && slots >= n
        && let Some(cost) = p.budget.reserve(&h.used, n, p.audit_vendors_min)
    {
        return Plan {
            mode: "swarm",
            reason: "independent_hypotheses",
            legs: ["refinement", "alternative_principle", "from_scratch"][..n]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            cost,
        };
    }
    if request == "swarm" {
        return stay("swarm_admission_failed");
    }
    if h.stopped {
        return stay("prior_decision");
    }
    if request != "relay" && flat < p.plateau_legs {
        return stay("normal_progress");
    }
    if slots == 0 {
        return stay("no_worker_slots");
    }
    let Some(cost) = p.budget.reserve(&h.used, 1, p.audit_vendors_min) else {
        return stay("budget_stopped");
    };
    let mut legs = vec!["refinement".into(); p.plateau_legs.saturating_sub(flat)];
    legs.extend(["alternative_principle".into(), "from_scratch".into()]);
    Plan {
        mode: "relay",
        reason: if request == "relay" {
            "explicit_relay"
        } else {
            "plateau"
        },
        legs,
        cost,
    }
}

fn decide(
    r: &Repo,
    cfg: &LtgConfig,
    c: &Connection,
    key: &str,
    request: &str,
    rid: &str,
) -> LtgResult<(Value, Option<Campaign>)> {
    ensure(
        matches!(request, "normal" | "relay" | "swarm" | "auto"),
        "invalid requested_mode",
    )?;
    let normal = |why: &str| {
        Ok((
            json!({"objective_id":key,"research_mode":"normal","reason":why,"admitted":false}),
            None,
        ))
    };
    if cfg.research.rollout == Rollout::Off {
        return normal("off");
    }
    let p = profile(cfg, key)?;
    let base = git::branch_oid(&r.root, &r.branch(cfg)?)?;
    let contract = p.contract(cfg)?;
    let h = history(c, key, p, &base, &contract)?;
    if let Some(mut active) = h.active {
        if shadow_or_blocked(cfg, p, &active) {
            active["next"] = json!("reconcile outstanding work, no new dispatch");
            active["research_mode"] = json!("normal");
        }
        active["admitted"] = json!(false);
        return Ok((active, None));
    }
    if request == "normal" {
        return normal("normal_pin");
    }
    p.validate(cfg)?;
    let tree = git::compute_commit_tree_hash(&r.root, &base)?;
    let baseline = match baseline(c, cfg, p, &base, &tree) {
        Ok(v) => v,
        Err(e) if e.code == "research" => return normal(&e.message),
        Err(e) => return Err(e),
    };
    if p.hits(baseline.value) {
        return normal("target_met");
    }
    let flat = flat_count(r, c, cfg, p, key, &base, &baseline)?;
    let shadow = cfg.research.rollout == Rollout::ShadowBaton;
    let pending:usize=c.query_row("SELECT count(*) FROM attempts WHERE isolation='worktree' AND worktree_state='none' AND status IN ('reserved','running','waiting','closed')",[],|r|r.get(0))?;
    let slots = cfg
        .max_open_worktrees
        .saturating_sub(db::count_open_worktrees(c)? + pending);
    let plan = choose(
        p,
        &h,
        request,
        flat,
        shadow || cfg.research.rollout == Rollout::ParallelExperimental,
        slots,
    );
    let admitted = !shadow && plan.mode != "normal" && p.transport != Transport::Disabled;
    let mut view = json!({"objective_id":key,"research_mode":if admitted{plan.mode}else{"normal"},"suggested_mode":plan.mode,
        "trigger":plan.reason,"rollout":cfg.research.rollout,"transport":p.transport,"flat":flat,"baseline":baseline,"base":base,"admitted":admitted,
        "budget_used_bound":h.used,"reservation":plan.cost,"strategies":plan.legs,"serial_baseline":h.serial,"consumed_barrier":h.consumed});
    if plan.mode == "normal" {
        return Ok((view, None));
    }
    let state = Campaign {
        id: rid.into(),
        seq: 0,
        objective: key.into(),
        budget_id: p.budget.id.clone(),
        contract,
        base,
        baseline,
        mode: plan.mode.into(),
        trigger: plan.reason.into(),
        flat,
        barrier: p.barrier.clone(),
        status: "running".into(),
        deadline: common::unix_now_secs() + p.budget.max_wall_s,
        cost: plan.cost,
        plan: plan.legs,
        legs: vec![],
        nominee: None,
        confirmation: None,
        reviews: vec![],
        reason: None,
    };
    for (i, s) in state.plan.iter().enumerate() {
        let hypothesis = if state.mode == "swarm" {
            p.hypotheses.get(i).map(String::as_str)
        } else {
            None
        };
        p.packet(r, &state.base, &state.baseline, s, hypothesis)?;
    }
    view["next"] = json!(if shadow {
        "shadow only"
    } else if !admitted {
        "host isolation unavailable"
    } else {
        "create"
    });
    Ok((view, admitted.then_some(state)))
}

fn shadow_or_blocked(cfg: &LtgConfig, p: &Profile, active: &Value) -> bool {
    cfg.research.rollout == Rollout::ShadowBaton
        || p.transport == Transport::Disabled
        || (active["campaign_mode"] == "swarm"
            && cfg.research.rollout != Rollout::ParallelExperimental)
}

pub(super) fn annotate(r: &Repo, cfg: &LtgConfig, c: &Connection, out: &mut Value) {
    if cfg.research.rollout == Rollout::Off
        || !out.is_object()
        || out["strategy"]["scope"] == "other_thread"
    {
        return;
    }
    let decisions: Vec<_> = cfg
        .research
        .objectives
        .keys()
        .take(4)
        .map(|key| {
            decide(r, cfg, c, key, "auto", "")
                .map(|(v, _)| v)
                .unwrap_or_else(|e| json!({"objective_id":key,"blocked":e.code}))
        })
        .collect();
    if cfg.research.rollout == Rollout::ShadowBaton
        && out.get("wakeup_text").is_some()
        && let Err(e) = db::set_meta(
            c,
            "research_shadow",
            &json!({"at":common::utc_now_iso(),"decisions":decisions}),
        )
    {
        out["shadow_record_error"] = json!(e.code);
    }
    out["research"] = json!({"rollout":cfg.research.rollout,"objectives":decisions,
        "instruction":"At a safe boundary use ltg_relay(create) for admitted objectives. Continue active campaigns via status. Never auto-launch shadow suggestions."});
    if let Some(text) = out["text"].as_str() {
        out["text"] = json!(format!("{text}\nResearch: {}", out["research"]));
    }
    if out.get("response_estimated_tokens").is_some() {
        out["response_estimated_tokens"] = json!(common::estimate_tokens(
            &serde_json::to_string_pretty(out).unwrap_or_default()
        ));
    }
}

// Compare the complete integrated candidate to the pinned parent. Ignore
// move detection so a rename checks both the deleted and added path.
fn scope(repo: &Repo, p: &Profile, base: &str, oid: &str) -> LtgResult<bool> {
    let parents = checked_git(&repo.root, &["rev-list", "--parents", "-n", "1", oid])?.stdout;
    if String::from_utf8_lossy(&parents)
        .split_whitespace()
        .skip(1)
        .collect::<Vec<_>>()
        != [base]
    {
        return Ok(false);
    }
    let diff = checked_git(
        &repo.root,
        &["diff", "--no-renames", "--raw", "-z", base, oid, "--"],
    )?
    .stdout;
    let raw = std::str::from_utf8(&diff).map_err(|_| err("invalid path encoding"))?;
    let mut items = raw.split_terminator('\0');
    if raw.is_empty() {
        return Ok(false);
    }
    while let Some(meta) = items.next() {
        let Some(path) = items.next() else {
            return Ok(false);
        };
        if !p.stubs.contains_key(path)
            || !meta.starts_with(":100644 100644 ") && !meta.starts_with(":100755 100755 ")
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn reviews(c: &Connection, aid: &str, tree: &str) -> LtgResult<Vec<String>> {
    let mut stmt=c.prepare("SELECT a.underlying_vendor,a.id,e.verdict
       FROM attempts a JOIN evidence e ON e.attempt_id=a.id JOIN attempts author ON author.id=a.parent_attempt_id
       WHERE author.id=?1 AND a.kind='review' AND a.underlying_vendor<>author.underlying_vendor AND a.status='closed'
       AND COALESCE(json_extract(e.receipt_json,'$.mismatch'),0)=0 AND e.reviewed_hash=?2 ORDER BY a.rowid DESC")?;
    let rows = stmt.query_map(params![aid, tree], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, String>(1)?,
            r.get::<_, Option<String>>(2)?,
        ))
    })?;
    let mut by_vendor = BTreeMap::new();
    for row in rows {
        let (v, id, verdict) = row?;
        if by_vendor.contains_key(&v) {
            continue;
        }
        ensure(
            verdict.as_deref() == Some("approve"),
            "independent review blocked this tree",
        )?;
        by_vendor.insert(v, id);
    }
    Ok(by_vendor.into_values().collect())
}

pub(super) fn check_landing(
    r: &Repo,
    cfg: &LtgConfig,
    c: &Connection,
    a: &db::AttemptSummary,
    oid: &str,
) -> LtgResult<()> {
    let cid: Option<String> = c
        .query_row(
            "SELECT campaign FROM research_legs WHERE attempt_id=?1",
            [&a.id],
            |r| r.get(0),
        )
        .optional()?;
    let Some(cid) = cid else { return Ok(()) };
    let x = load(c, &cid)?;
    let p = profile(cfg, &x.objective)?;
    x.valid(r, cfg, p)?;
    ensure(
        matches!(x.status.as_str(), "improved" | "converged")
            && x.nominee.as_ref() == Some(&a.id)
            && x.legs.iter().any(|l| {
                l.attempt == a.id && l.oid.as_deref() == Some(oid) && l.state == "promoted"
            }),
        "research candidate has no current promotion",
    )?;
    let hash = git::compute_commit_tree_hash(&r.root, oid)?;
    ensure(
        reviews(c, &a.id, &hash)?.len() >= p.audit_vendors_min,
        "independent approvals missing",
    )
}

impl Campaign {
    fn stop(&mut self, state: &str, why: &str) {
        self.status = state.into();
        self.reason = Some(why.into());
    }
    fn evaluate(
        &mut self,
        r: &Repo,
        cfg: &LtgConfig,
        c: &Connection,
        p: &Profile,
        aid: &str,
    ) -> LtgResult<()> {
        ensure(self.status == "running", "campaign is not evaluating")?;
        let leg = self
            .legs
            .iter_mut()
            .find(|l| l.attempt == aid && l.state == "reserved")
            .ok_or_else(|| err("leg unavailable"))?;
        let a = db::get_attempt(c, aid)?.ok_or_else(|| err("unknown attempt"))?;
        ensure(
            a.t3_task_id.is_some() || a.t3_thread_id.is_some(),
            "bind host receipt before evaluating",
        )?;
        if a.status != "closed" {
            ensure(
                matches!(
                    a.status.as_str(),
                    "gate_fail" | "abandoned" | "infra_stall" | "cancelled" | "parked"
                ) || common::unix_now_secs() > leg.deadline,
                "wait for terminal host receipt",
            )?;
            leg.state = "incomplete".into();
            self.stop("paused", "incomplete worker, reconcile before continuing");
            return Ok(());
        }
        let (oid,mismatch):(Option<String>,bool)=c.query_row("SELECT closed_oid,COALESCE(json_extract(receipt_json,'$.mismatch'),0) FROM evidence WHERE attempt_id=?1",[aid],|r|Ok((r.get(0)?,r.get(1)?)))?;
        let oid = oid.ok_or_else(|| err("close a committed linked candidate"))?;
        if a.closed_at
            .as_deref()
            .and_then(common::parse_iso_to_epoch_secs)
            .is_none_or(|t| t > leg.deadline)
        {
            leg.state = "discarded_late".into();
            self.stop("paused", "expired lease");
            return Ok(());
        }
        if mismatch || a.base_oid != self.base || !scope(r, p, &self.base, &oid)? {
            leg.state = "audit_failed".into();
            self.stop("aborted", "candidate scope, parent or route mismatch");
            return Ok(());
        }
        let tree = git::compute_commit_tree_hash(&r.root, &oid)?;
        let ev = Evaluator {
            repo: r,
            cfg,
            db: c,
            profile: p,
            campaign: &self.id,
            attempt: aid,
            deadline: self.deadline,
        };
        let dev = match ev.measure("dev", &oid, &tree) {
            Ok(result) => result,
            Err(e) => {
                leg.state = "incomplete".into();
                self.stop("paused", &measurement_error(&e));
                return Ok(());
            }
        };
        leg.oid = Some(oid);
        leg.tree = Some(tree);
        leg.dev = Some(dev);
        leg.state = "measured".into();
        Ok(())
    }
    fn reject(&mut self, c: &Connection, p: &Profile, why: &str) -> LtgResult<()> {
        for leg in &mut self.legs {
            if leg.state != "rejected" {
                leg.state = "rejected".into()
            }
        }
        self.nominee = None;
        self.confirmation = None;
        if self.mode == "relay" && self.legs.len() < self.plan.len() {
            let used = history(c, &self.objective, p, &self.base, &self.contract)?.used;
            if let Some(reserve) = p.budget.reserve(&used, 1, p.audit_vendors_min) {
                self.cost.add(&reserve);
                self.status = "running".into();
                self.reason = Some(why.into());
            } else {
                self.stop(
                    "budget_stopped",
                    "insufficient headroom for next complete decision",
                )
            }
        } else {
            self.stop("stalled", why)
        }
        Ok(())
    }
    fn select(&mut self, r: &Repo, cfg: &LtgConfig, c: &Connection, p: &Profile) -> LtgResult<()> {
        if self.status == "running" {
            ensure(
                self.next() == "select",
                "finish all planned evaluations first",
            )?;
            let mut ready: Vec<_> = self.legs.iter().filter(|l| l.state == "measured").collect();
            let count = if self.mode == "swarm" {
                self.plan.len()
            } else {
                1
            };
            ensure(ready.len() == count, "incomplete comparison")?;
            if ready.iter().map(|l| &l.tree).collect::<BTreeSet<_>>().len() != count {
                self.stop(
                    "paused",
                    "duplicate candidates do not constitute an independent comparison",
                );
                return Ok(());
            }
            let gain = |l: &Leg| p.gain(l.dev.as_ref().unwrap().value, self.baseline.value);
            ready.sort_by(|a, b| {
                gain(b)
                    .total_cmp(&gain(a))
                    .then_with(|| a.tree.cmp(&b.tree))
                    .then_with(|| a.attempt.cmp(&b.attempt))
            });
            let best = ready[0];
            if gain(best) < p.min_delta {
                return self.reject(c, p, "insufficient development gain");
            }
            self.nominee = Some(best.attempt.clone());
            self.status = "confirming".into();
            self.reason = None;
            return Ok(());
        }
        ensure(
            matches!(self.status.as_str(), "confirming" | "reviewing"),
            "no nomination pending",
        )?;
        let i = self
            .legs
            .iter()
            .position(|l| Some(&l.attempt) == self.nominee.as_ref())
            .ok_or_else(|| err("no nominee"))?;
        let l = &self.legs[i];
        let oid = l.oid.as_deref().ok_or_else(|| err("missing candidate"))?;
        let hash = l.tree.as_deref().ok_or_else(|| err("missing tree"))?;
        let current:bool=c.query_row("SELECT EXISTS(SELECT 1 FROM attempts a JOIN evidence e ON e.attempt_id=a.id WHERE a.id=?1 AND a.status='closed' AND e.closed_oid=?2 AND COALESCE(json_extract(e.receipt_json,'$.mismatch'),0)=0)",params![l.attempt,oid],|r|r.get(0))?;
        ensure(current, "candidate changed after measurement")?;
        if self.status == "confirming" {
            let tree = git::compute_commit_tree_hash(&r.root, &self.base)?;
            let ev = Evaluator {
                repo: r,
                cfg,
                db: c,
                profile: p,
                campaign: &self.id,
                attempt: &l.attempt,
                deadline: self.deadline,
            };
            let pair = ev.measure("parent", &self.base, &tree).and_then(|parent| {
                ev.measure("candidate", oid, hash)
                    .map(|candidate| (parent, candidate))
            });
            let (parent, candidate) = match pair {
                Ok(pair) => pair,
                Err(e) => {
                    self.stop("paused", &measurement_error(&e));
                    return Ok(());
                }
            };
            if p.gain(candidate.value, parent.value) < p.min_delta {
                return self.reject(c, p, "fresh pair did not confirm");
            }
            self.confirmation = Some((parent, candidate));
            self.status = "reviewing".into();
            return Ok(());
        }
        self.reviews = reviews(c, &l.attempt, hash)?;
        ensure(
            self.reviews.len() >= p.audit_vendors_min,
            "awaiting independent vendor approvals",
        )?;
        self.status = if p.hits(
            self.confirmation
                .as_ref()
                .ok_or_else(|| err("missing confirmation"))?
                .1
                .value,
        ) {
            "converged"
        } else {
            "improved"
        }
        .into();
        for leg in &mut self.legs {
            leg.state = if Some(&leg.attempt) == self.nominee.as_ref() {
                "promoted"
            } else {
                "rejected"
            }
            .into();
        }
        Ok(())
    }
}

fn measurement_error(e: &LtgError) -> String {
    if e.code == "research" {
        e.message.clone()
    } else {
        format!("measurement error ({}), reconcile before aborting", e.code)
    }
}

struct Write {
    key: String,
    hash: String,
    fence: db::EpochFence,
}
impl Write {
    fn commit(&self, c: &Connection, x: &mut Campaign, mut reply: Value) -> LtgResult<Value> {
        db::assert_fence(c, self.fence)?;
        let prior = x.seq;
        x.seq += 1;
        let raw = serde_json::to_string(x)?;
        let previous: String = if prior == 0 {
            c.execute("INSERT INTO research_campaigns(id,objective,budget_id,seq,state_json) VALUES(?1,?2,?3,?4,?5)",
                params![x.id,x.objective,x.budget_id,x.seq,raw])?;
            String::new()
        } else {
            ensure(
                c.execute(
                    "UPDATE research_campaigns SET seq=?1,state_json=?2 WHERE id=?3 AND seq=?4",
                    params![x.seq, raw, x.id, prior],
                )? == 1,
                "stale campaign revision",
            )?;
            c.query_row(
                "SELECT event_hash FROM research_events WHERE campaign=?1 AND seq=?2",
                params![x.id, prior],
                |r| r.get(0),
            )?
        };
        reply["campaign"] = x.summary();
        reply["ok"] = json!(true);
        let event = json!({"previous":previous,"request":self.hash,"fence":self.fence,"state":x,"reply":reply,"time":common::utc_now_iso()});
        c.execute("INSERT INTO research_events(campaign,seq,request_id,request_hash,event_json,event_hash) VALUES(?1,?2,?3,?4,?5,?6)",
           params![x.id,x.seq,self.key,self.hash,event.to_string(),digest(&event)?])?;
        Ok(reply)
    }
}

pub(super) struct Reservation {
    write: Write,
    x: Campaign,
    deadline: u64,
    transport: Transport,
}
impl Reservation {
    pub(super) fn record(
        &mut self,
        c: &Connection,
        aid: &str,
        base: &str,
        resp: &mut Value,
    ) -> LtgResult<()> {
        ensure(self.x.base == base, "parent advanced")?;
        ensure(
            resp["route"]["isolation"] == "worktree",
            "integration checkout required",
        )?;
        c.execute(
            "INSERT INTO research_legs(attempt_id,campaign) VALUES(?1,?2)",
            params![aid, self.x.id],
        )?;
        self.x.legs.push(Leg {
            attempt: aid.into(),
            deadline: self.deadline,
            state: "reserved".into(),
            oid: None,
            tree: None,
            dev: None,
        });
        if self.transport == Transport::IsolatedBroker {
            let host = resp.as_object_mut().unwrap();
            let request = host
                .remove("delegate_task_args")
                .ok_or_else(|| err("isolated broker requires T3"))?;
            host.insert("broker_request".into(),json!({"packet_task":request["task"],"target":request["target"],"client_request_id":request["clientRequestId"],
                "boundary":"Isolated agent receives packet only. Broker imports complete files into a separate linked checkout and closes the attempt."}));
        }
        resp["transport"] = json!(self.transport);
        resp["after_close"] = json!(
            "Call evaluate_leg to verify the scope and run the independent benchmark. No direct landing."
        );
        *resp = self.write.commit(c, &mut self.x, resp.take())?;
        Ok(())
    }
}

pub(super) fn handle(r: &Repo, cfg: &LtgConfig, c: &mut Connection, a: &Value) -> LtgResult<Value> {
    let action = required(a, "action")?;
    let requested = if a.get("requested_mode").is_some() {
        required(a, "requested_mode")?
    } else {
        "auto"
    };
    if action == "decide" {
        return Ok(decide(r, cfg, c, id(a, "objective_id")?, requested, "")?.0);
    }
    let rid = id(a, "relay_id")?;
    if action == "status" {
        let x = load(c, rid)?;
        let mut stmt=c.prepare("SELECT attempt_id,stage,oid,run_id FROM research_checks WHERE campaign=?1 ORDER BY rowid")?;
        let checks = stmt
            .query_map([rid], |row| {
                Ok(
                    json!({"attempt_id":row.get::<_,String>(0)?,"stage":row.get::<_,String>(1)?,
            "oid":row.get::<_,String>(2)?,"run_id":row.get::<_,Option<i64>>(3)?}),
                )
            })?
            .collect::<Result<Vec<_>, _>>()?;
        let measured_tokens:i64=c.query_row("SELECT COALESCE(SUM(cw_tok),0) FROM attempts
            WHERE id IN (SELECT attempt_id FROM research_legs WHERE campaign=?1)
            OR (kind='review' AND parent_attempt_id IN (SELECT attempt_id FROM research_legs WHERE campaign=?1))",[rid],|row|row.get(0))?;
        return Ok(
            json!({"campaign":x.summary(),"evidence":x,"checks":checks,"observed_cw_tokens":measured_tokens,"current_fence":db::get_fence(c)?}),
        );
    }
    if let Some(owner) = crate::guard::driver_thread(&r.layout)? {
        ensure(
            a["thread_id"].as_str() == Some(&owner),
            "only the registered driver thread may operate research campaigns",
        )?;
    }
    if action == "audit_baton" {
        let x = load(c, rid)?;
        let p = profile(cfg, &x.objective)?;
        x.valid(r, cfg, p)?;
        return Ok(json!({"packet":x.packet(r,p)?,"transport":p.transport}));
    }
    // A driver roll changes the fence, not the operation being reconciled.
    let mut operation = a.clone();
    if let Some(fields) = operation.as_object_mut() {
        fields.retain(|k, _| !matches!(k.as_str(), "cwd" | "epoch" | "generation"));
    }
    let write = Write {
        key: id(a, "idempotency_key")?.into(),
        hash: digest(&operation)?,
        fence: fence_arg(a)?,
    };
    db::assert_fence(c, write.fence)?;
    let replay:Option<(String,String)>=c.query_row("SELECT request_hash,event_json FROM research_events WHERE campaign=?1 AND request_id=?2",
        params![rid,write.key],|r|Ok((r.get(0)?,r.get(1)?))).optional()?;
    if let Some((hash, event)) = replay {
        ensure(hash == write.hash, "idempotency key conflict")?;
        let mut reply = serde_json::from_str::<Value>(&event)?["reply"].take();
        reply["replayed"] = json!(true);
        if action == "dispatch_leg" {
            reply.as_object_mut().unwrap().retain(|k, _| {
                !matches!(
                    k.as_str(),
                    "delegate_task_args" | "broker_request" | "orca_worker_start"
                )
            });
            reply["next"] = json!("Reconcile the original client_request_id. Do not relaunch.");
        }
        return Ok(reply);
    }
    let expected = a["expected_seq"]
        .as_u64()
        .ok_or_else(|| err("expected_seq required"))?;
    if action == "create" {
        ensure(expected == 0, "creation requires seq 0")?;
        let (decision, x) = decide(r, cfg, c, id(a, "objective_id")?, requested, rid)?;
        let Some(mut x) = x else { return Ok(decision) };
        return db::with_immediate_tx(c, |tx| {
            write.commit(tx, &mut x, json!({"decision":decision}))
        });
    }
    let mut x = load(c, rid)?;
    ensure(x.seq == expected, "stale campaign revision")?;
    if matches!(action, "abort" | "rollback") {
        let reason = required(a, "reason")?;
        ensure(
            !reason.trim().is_empty()
                && reason.len() <= 512
                && !crate::redact::sensitive_text(reason),
            "reason required",
        )?;
        if action == "rollback" {
            ensure(
                matches!(x.status.as_str(), "improved" | "converged")
                    && git::branch_oid(&r.root, &r.branch(cfg)?)? == x.base,
                "rollback only before landing",
            )?;
            for leg in &mut x.legs {
                if leg.state == "promoted" {
                    leg.state = "rolled_back".into()
                }
            }
            x.stop("rolled_back", reason);
        } else {
            ensure(x.active(), "not active")?;
            x.stop("aborted", reason);
        }
        return db::with_immediate_tx(c, |tx| {
            write.commit(tx, &mut x, json!({"reconcile_owned_attempts":true}))
        });
    }
    ensure(
        x.active() && x.status != "paused",
        "campaign is stopped or paused",
    )?;
    let p = profile(cfg, &x.objective)?;
    x.valid(r, cfg, p)?;
    let now = common::unix_now_secs();
    if now > x.deadline {
        x.stop("budget_stopped", "campaign wall clock expired");
    } else {
        match action {
            "dispatch_leg" => {
                let packet = x.packet(r, p)?;
                let n = x.legs.len() + 1;
                let deadline = x.deadline.min(now + p.budget.leg_timeout_s);
                let host = a["host"].as_str().unwrap_or("t3");
                ensure(host == "t3", "research dispatch requires T3")?;
                let instructions = if p.transport == Transport::IsolatedBroker {
                    "Return only the complete replacement files to the broker."
                } else {
                    "Context-only trial. Use only the supplied context and editable paths. Do not inspect history, other files or prior attempts. Commit only the requested changes and run ltg close with your attempt ID, status and summary."
                };
                let args = json!({"epoch":write.fence.epoch,"generation":write.fence.generation,"host":host,"kind":"edit",
                  "title":format!("Research {} leg {n}",x.id),"objective":format!("{instructions}\n{packet}"),
                  "isolation":"worktree","require_review":true,"scope_paths":p.stubs.keys().collect::<Vec<_>>()});
                let mut leg = Reservation {
                    write,
                    x,
                    deadline,
                    transport: p.transport,
                };
                return super::reserve(r, cfg, c, &args, Some(&mut leg));
            }
            "evaluate_leg" => x.evaluate(r, cfg, c, p, id(a, "attempt_id")?)?,
            "select" => x.select(r, cfg, c, p)?,
            _ => return Err(err("unknown relay action")),
        }
    }
    db::with_immediate_tx(c, |tx| write.commit(tx, &mut x, json!({})))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn fixture() -> Profile {
        serde_json::from_value(json!({
            "task":"fixture","benchmark":"dev","confirm":"fresh","metric":"cost","min_delta":2,"goal":80,"direction":"min",
            "stubs":{"score.txt":"interface"},"hypotheses":["a","b"],"barrier":"compare independent solutions",
            "budget":{"id":"test","max_legs":6,"max_width":2,"max_tokens":10000,"leg_tokens":2000,"review_tokens":1000,
              "check_mcu":500,"max_mcu":2000,"max_wall_s":300,"leg_timeout_s":50}
        })).unwrap()
    }

    #[test]
    fn plan_credits_comparable_work_and_honors_pins() {
        let p = fixture();
        let mut h = History::default();
        assert_eq!(choose(&p, &h, "auto", 1, true, 3).mode, "normal");
        assert_eq!(choose(&p, &h, "normal", 2, true, 3).mode, "normal");
        assert_eq!(
            choose(&p, &h, "auto", 2, true, 3).legs,
            ["alternative_principle", "from_scratch"]
        );
        assert_eq!(choose(&p, &h, "swarm", 2, true, 3).mode, "normal");
        assert_eq!(
            choose(&p, &h, "relay", 1, true, 3).legs,
            ["refinement", "alternative_principle", "from_scratch"]
        );
        h.stopped = true;
        assert_eq!(choose(&p, &h, "auto", 2, true, 3).reason, "prior_decision");
    }

    #[test]
    fn full_round_budget_and_consumed_barrier() {
        let mut p = fixture();
        let mut h = History {
            serial: true,
            ..History::default()
        };
        assert_eq!(choose(&p, &h, "swarm", 0, true, 2).mode, "normal");
        p.budget.max_mcu = 2500;
        let yes = choose(&p, &h, "auto", 0, true, 2);
        assert_eq!(yes.mode, "swarm");
        assert_eq!(yes.cost.mcu, 2500);
        assert_eq!(yes.cost.tokens, 5000);
        assert_eq!(choose(&p, &h, "auto", 0, false, 2).mode, "normal");
        assert_eq!(choose(&p, &h, "swarm", 0, true, 1).mode, "normal");
        h.consumed = true;
        assert_eq!(choose(&p, &h, "auto", 0, true, 2).mode, "normal");
        h.used.add(&yes.cost);
        assert_eq!(choose(&p, &h, "auto", 2, true, 2).reason, "budget_stopped");
        p.budget.leg_tokens = u64::MAX;
        assert!(p.budget.reserve(&Cost::default(), 2, 1).is_none());
    }

    #[test]
    fn primary_and_constraints_must_be_unambiguous() {
        let mut p = fixture();
        p.lower.insert("correct".into(), 1.);
        p.upper.insert("memory".into(), 10.);
        let measured = |v: Value| metric(&v.to_string(), &p);
        assert_eq!(
            measured(json!({"correct":[1],"memory":[10],"cost":[98]})),
            Some(98.)
        );
        assert_eq!(
            measured(json!({"correct":[0],"memory":[10],"cost":[98]})),
            None
        );
        assert_eq!(
            measured(json!({"correct":[1],"memory":[11],"cost":[98]})),
            None
        );
        assert_eq!(measured(json!({"correct":[1],"cost":[98]})), None);
        assert_eq!(
            measured(json!({"correct":[1],"memory":[8],"cost":[98,90]})),
            None
        );
        assert!(p.hits(79.) && !p.hits(81.));
        assert_eq!(p.gain(98., 100.), 2.);
        p.direction = Direction::Max;
        assert!(!p.hits(79.) && p.hits(81.));
        assert_eq!(p.gain(102., 100.), 2.);
    }

    #[test]
    fn public_failures_only_expose_approved_breaches() {
        let mut p = fixture();
        p.public_cases.insert("a".into(), 4.);
        p.public_cases.insert("b".into(), 7.);
        let raw = json!({"case.a":[5.],"case.b":[7.],"case.other":[123.],"misc":[0.]});
        let cases = public_failures(&raw.to_string(), &p).unwrap();
        assert_eq!(
            cases,
            vec![json!({"case_id":"a","check_id":"dev","observed":5.,"upper_bound":4.})]
        );
    }

    #[test]
    fn positive_scope_only() {
        assert!(safe_path("src/sub/file.rs"));
        for bad in [
            "../file",
            ".git/config",
            "src/./app.rs",
            "C:/repo",
            "x:stream",
            "x\\y",
            "file.",
            "a//b",
            "src/CON.log",
            "rules.md",
            "src/AGENTS.md",
            ".env.example",
            "x.CrEdEnTiAl",
            "a.key",
        ] {
            assert!(!safe_path(bad), "{bad}");
        }
    }
}
