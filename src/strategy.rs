//! Driver-only advisory policy. The host owns dispatch, receipts and final decisions.
//! Persist only ids/timestamps/labels, never prompts or model reasoning.
use super::*;
use common::{epoch_secs_to_iso as iso, unix_now_secs};
use serde::{Deserialize, Serialize};

const H: u64 = 3600;
const DAY: u64 = 24 * H;
const WEEK: u64 = 7 * DAY;
const KEY: &str = "strategy_v1";
const BRIDGE: &str = "ltg-strategy-v1";
const PROMPT: &str = "Compatibility for ltg <2.4. Only the registered main driver on old ltg_wake responses without strategy: run ltg strategy check --thread <your actual T3 thread id> once at this wake and follow the returned advisory at a safe boundary. On ROLL_NOW save facts, progress, obstacle, doubtful assumption, next step and reversal condition. No extra wake, no waiting. Mark this reminder done after checking. Other threads ignore it.";
const ASTRA: &str = "gpt-6.3-astra";
const OPUS: &str = "claude-opus-5-5";

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    start: u64,
    last: u64,
    deep: u64,
    weekly: u64,
    session: String,
    pending: Vec<Ticket>,
    signals: Vec<Signal>,
    seen: BTreeMap<String, u64>,
    outcomes: BTreeMap<String, String>,
    samples: BTreeMap<String, (u64, f64, u64)>,
    slow: bool,
    retry_after: u64,
    waits: BTreeMap<String, u64>,
}

#[derive(Serialize, Deserialize)]
struct Signal {
    kind: String,
    reference: String,
    at: u64,
}

#[derive(Serialize, Deserialize)]
struct Ticket {
    lineage: String,
    model: String,
    effort: String,
    reason: String,
    created: u64,
}

fn state(conn: &Connection, now: u64) -> LtgResult<State> {
    Ok(match db::get_meta(conn, KEY)? {
        Some(v) => serde_json::from_value(v)?,
        None => State {
            start: now,
            last: now,
            deep: now,
            weekly: now,
            ..Default::default()
        },
    })
}
fn save(conn: &Connection, s: &State) -> LtgResult<()> {
    db::set_meta(conn, KEY, &serde_json::to_value(s)?)
}

fn record(s: &mut State, kind: &str, id: &str, now: u64) -> LtgResult<()> {
    if !common::is_valid_id(id) {
        return Err(invalid("strategy ref: use a short stable event id"));
    }
    let key = format!("{kind}:{id}");
    if s.seen.contains_key(&key) {
        return Ok(());
    }
    match kind {
        "reuse" => {
            s.pending.clear();
            s.last = now;
            s.deep = now;
            s.signals.retain(|e| e.kind == "blocked");
        }
        "resolved" => s.signals.retain(|e| e.reference != id),
        "result" | "direction" | "major" | "conflict" | "blocked" | "phase" | "pivot" | "stuck" => {
            if !s
                .signals
                .iter()
                .any(|e| e.reference == id && e.kind == kind)
            {
                s.signals.push(Signal {
                    kind: kind.into(),
                    reference: id.into(),
                    at: now,
                });
            }
        }
        _ => {
            return Err(invalid(
                "event: result|direction|major|conflict|blocked|resolved|phase|pivot|stuck|reuse",
            ));
        }
    }
    s.seen.insert(key, now);
    Ok(())
}

// A falling balance that projects exhaustion before reset tightens the tier.
// Missing observations never authorize overriding the router's quota checks.
fn tier(s: &mut State, qs: &[QuotaEntry], pool: &str, now: u64) -> u8 {
    let Some(q) = qs.iter().find(|q| q.pool == pool) else {
        return 2;
    };
    if q.is_exhausted_until_refresh() {
        return 0;
    }
    let reset = common::parse_iso_to_epoch_secs(&q.reset_at).unwrap_or(0);
    let at = common::parse_iso_to_epoch_secs(&q.updated_at).unwrap_or(0);
    if reset <= now || now.saturating_sub(at) > 6 * H {
        return 2;
    }
    let pct = q.remaining_pct;
    let sample = s.samples.entry(pool.into()).or_insert((at, pct, reset));
    let dt = at.saturating_sub(sample.0);
    let pressure =
        sample.2 == reset && dt >= H && (sample.1 - pct) * (reset - now) as f64 > pct * dt as f64;
    if sample.2 != reset || dt >= 6 * H {
        *sample = (at, pct, reset)
    }
    if pct <= 0. {
        0
    } else if pct < 10. {
        1
    } else if pct < 20. || pressure {
        2
    } else if pct < 40. {
        3
    } else {
        4
    }
}

fn weekly(conn: &Connection, s: &State, now: u64) -> LtgResult<Value> {
    let since = iso(now.saturating_sub(WEEK));
    let total: i64 = conn.query_row(
        "SELECT coalesce(sum(cw_tok),0) FROM turn_usage WHERE finished_at>=?1",
        [&since],
        |r| r.get(0),
    )?;
    let mut q=conn.prepare("SELECT id,cw_tok,round((julianday(closed_at)-julianday(created_at))*86400) FROM attempts WHERE lineage_id GLOB 'ltg-strategy-*' AND created_at>=?1")?;
    let mut cost = 0i64;
    let mut elapsed = 0.;
    let mut count = 0;
    let mut wait_secs = 0u64;
    let mut rated = 0usize;
    let mut counts = BTreeMap::<String, usize>::new();
    for r in q.query_map([&since], |r| {
        Ok((
            r.get::<_, String>(0)?,
            r.get::<_, i64>(1)?,
            r.get::<_, Option<f64>>(2)?,
        ))
    })? {
        let (id, c, secs) = r?;
        cost += c;
        elapsed += secs.unwrap_or_default();
        count += 1;
        if let Some(labels) = s.outcomes.get(&id) {
            rated += 1;
            wait_secs += s.waits.get(&id).copied().unwrap_or_default();
            for label in labels.split(',') {
                *counts.entry(label.into()).or_default() += 1;
            }
        }
    }
    let share = (total > 0).then(|| 100. * cost as f64 / total as f64);
    Ok(
        json!({"requests":count,"cw_tok":cost,"share_pct":share,"worker_seconds":elapsed,"outcomes":counts,
        "rated":rated,"reported_driver_wait_seconds":wait_secs,"target_pct":[1,2],"coverage":"attempts created and turns finished in trailing 7d; worker time is not driver wait"}),
    )
}

fn checks(conn: &Connection, now: u64, since: u64) -> LtgResult<Value> {
    let ids = |sql: &str, arg: String| -> LtgResult<Vec<String>> {
        Ok(conn
            .prepare(sql)?
            .query_map([arg], |r| r.get(0))?
            .collect::<Result<_, _>>()?)
    };
    let cutoff = iso(now.saturating_sub(DAY));
    let mut alerts = serde_json::Map::new();
    for (name, list) in [
        (
            "overdue",
            ids(
                "SELECT id FROM waits WHERE status='waiting' AND review_by<=?1 ORDER BY review_by LIMIT 5",
                iso(now),
            )?,
        ),
        (
            "uncollected",
            ids(
                "SELECT a.id FROM attempts a LEFT JOIN evidence e ON a.id=e.attempt_id WHERE status='closed' AND settled_at IS NULL AND e.adopted_ref IS NULL AND kind!='review' AND closed_at<=?1 ORDER BY closed_at DESC LIMIT 5",
                iso(now.saturating_sub(H)),
            )?,
        ),
        (
            "reviews",
            ids(
                "SELECT a.id FROM attempts a JOIN evidence e ON a.id=e.attempt_id WHERE a.kind='review' AND a.status='closed' AND a.closed_at<=?1 AND e.verdict='changes_requested' AND NOT EXISTS(SELECT 1 FROM attempts n WHERE n.parent_attempt_id=a.parent_attempt_id AND n.created_at>a.closed_at) AND EXISTS(SELECT 1 FROM attempts p WHERE p.id=a.parent_attempt_id AND p.status='closed') LIMIT 5",
                iso(now.saturating_sub(H)),
            )?,
        ),
        (
            "experiment_without_record",
            ids(
                "SELECT a.id FROM attempts a LEFT JOIN evidence e ON e.attempt_id=a.id WHERE kind='experiment' AND status='closed' AND closed_at<=?1 AND e.adopted_ref IS NULL AND NOT EXISTS(SELECT 1 FROM cards c WHERE c.attempt_id=a.id) ORDER BY closed_at DESC LIMIT 5",
                iso(now.saturating_sub(H)),
            )?,
        ),
        (
            "repeated_failures",
            ids(
                "SELECT max(id) FROM attempts a WHERE lineage_id IS NOT NULL AND lineage_id!='' AND lineage_id NOT GLOB 'ltg-strategy-*' AND status='gate_fail' AND closed_at>=?1 AND NOT EXISTS(SELECT 1 FROM attempts b WHERE b.lineage_id=a.lineage_id AND b.status IN ('landed','closed') AND b.closed_at>=a.closed_at) GROUP BY lineage_id HAVING count(*)>=3 LIMIT 5",
                cutoff,
            )?,
        ),
    ] {
        if !list.is_empty() {
            alerts.insert(name.into(), json!(list));
        }
    }
    let newer:i64=conn.query_row("SELECT count(*) FROM attempts WHERE status='landed' AND settled_at>coalesce((SELECT updated_at FROM meta WHERE key='frontier'),?1)",[iso(since)],|r|r.get(0))?;
    if newer > 0 {
        alerts.insert("lands_since_frontier".into(), json!(newer));
    }
    Ok(Value::Object(alerts))
}

fn evaluate(
    conn: &Connection,
    s: &mut State,
    now: u64,
    qs: &[QuotaEntry],
    session: &str,
    rolling: bool,
    paused: bool,
) -> LtgResult<Value> {
    let mut out = json!({"checks":checks(conn,now,s.start)?});
    if !paused && !session.is_empty() {
        let hash = common::sha256_hex(session.as_bytes());
        if !s.session.is_empty() && s.session != hash {
            out["fresh"] = json!(
                "First choose one priority from goal and facts. Then read ltg_status.frontier, compare and decide before acting. Combined handoff <=1000 output tokens."
            );
        }
        s.session = hash;
    }
    if rolling {
        out["handoff"] = json!(
            "Before rolling put facts, progress, obstacle and owners first in frontier, then a standalone NEXT line with the doubtful assumption, action and reversal criterion. Combined handoff <=1000 output tokens. Drain existing work only."
        );
    }
    if paused || rolling {
        out["defer"] = json!(true);
        return Ok(out);
    }
    let weekly_report = weekly(conn, s, now)?;
    let over = weekly_report["share_pct"].as_f64().is_some_and(|p| p >= 2.);
    if now.saturating_sub(s.weekly) >= WEEK {
        let n = &weekly_report["outcomes"];
        let dup = n["duplicate"].as_i64().unwrap_or_default();
        let useful = n["useful"].as_i64().unwrap_or_default();
        s.slow = over || (dup >= 2 && dup > useful);
        out["weekly"] = weekly_report;
        out["weekly_action"] = json!(
            "Review impact, duplicate findings and delays. Record the adjustment with evidence in a card. No extra worker."
        );
        s.weekly = now;
        s.seen.retain(|_, at| now.saturating_sub(*at) < 2 * WEEK);
        s.outcomes.retain(|id, _| {
            conn.query_row(
                "SELECT created_at>=?2 FROM attempts WHERE id=?1",
                params![id, iso(now.saturating_sub(WEEK))],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(false)
        });
    }
    s.waits.retain(|id, _| s.outcomes.contains_key(id));
    let a = tier(s, qs, "codex-weekly", now);
    let o = tier(s, qs, "claude-weekly", now);
    let mut todo = vec![];
    let mut busy = false;
    for t in s.pending.drain(..) {
        let row=conn.query_row("SELECT id,status FROM attempts WHERE lineage_id=?1 ORDER BY created_at DESC LIMIT 1",[&t.lineage],|r|Ok((r.get::<_,String>(0)?,r.get::<_,String>(1)?))).optional()?;
        match row {
            Some((id, status)) if matches!(status.as_str(), "reserved" | "running" | "waiting") => {
                busy = true;
                out["active"] = json!(id);
                todo.push(t)
            }
            Some((_, status)) if status == "closed" => {
                s.last = s.last.max(t.created);
                if t.reason == "replan" {
                    s.deep = s.deep.max(t.created)
                }
            }
            Some((id, _)) => {
                out["failed"] = json!(id);
                s.retry_after = now + 6 * H;
            }
            None if now.saturating_sub(t.created) < 6 * H => todo.push(t),
            None => {
                out["expired"] = json!(t.lineage);
                s.retry_after = now + 6 * H;
            }
        }
    }
    s.pending = todo;
    let count = |since: u64| -> LtgResult<i64> {
        Ok(conn.query_row(
        "SELECT count(*) FROM attempts WHERE closed_at>?1 AND status IN ('closed','landed','gate_fail') AND coalesce(lineage_id,'') NOT GLOB 'ltg-strategy-*'",[iso(since)],|r|r.get(0))?)
    };
    let done = count(s.last)?;
    let age = now.saturating_sub(s.last);
    let regular:i64=conn.query_row("SELECT count(*) FROM attempts WHERE lineage_id GLOB 'ltg-strategy-regular-*' AND created_at>?1",[iso(now.saturating_sub(DAY))],|r|r.get(0))?;
    let recent = |kind: &str| s.signals.iter().any(|e| e.kind == kind);
    let priority = recent("major");
    let blocked = recent("conflict")
        || recent("stuck")
        || s.signals
            .iter()
            .any(|e| e.kind == "blocked" && now.saturating_sub(e.at) >= 12 * H);
    let change = recent("direction") || recent("result");
    let force = recent("phase") || recent("pivot");
    let active = done > 0 || change;
    let deep = force
        || (now.saturating_sub(s.deep) >= 3 * DAY
            && (count(s.deep)? >= 20 || change)
            && active
            && !over);
    let slowdown = if a == 2 || over || s.slow { 2 } else { 1 };
    let normal = a >= 2
        && regular < 2 / slowdown
        && active
        && age >= 6 * H * slowdown as u64
        && (done >= 20 || change || age >= 12 * H * slowdown as u64);
    if let Some(failures) = out["checks"]["repeated_failures"].as_array() {
        for id in failures.iter().filter_map(Value::as_str) {
            record(s, "stuck", id, now)?;
        }
    }
    let stuck = blocked || s.signals.iter().any(|e| e.kind == "stuck");
    if !busy && (force || priority || stuck) {
        s.pending.retain(|t| t.reason != "regular");
    }
    if s.pending.is_empty() {
        let reason = if force {
            "replan"
        } else if priority {
            "major"
        } else if stuck {
            "stuck"
        } else if deep && now >= s.retry_after {
            "replan"
        } else if normal && now >= s.retry_after {
            "regular"
        } else {
            ""
        };
        if !reason.is_empty() {
            let key = format!("ltg-strategy-{reason}-{now}");
            let mut add = |model: &str, role: &str| {
                s.pending.push(Ticket {
                    lineage: format!("{key}-{role}"),
                    model: model.into(),
                    effort: if reason == "regular" { "high" } else { "xhigh" }.into(),
                    reason: reason.into(),
                    created: now,
                })
            };
            if reason != "stuck" && a > 0 && (a >= 2 || priority || force) {
                add(ASTRA, "evaluate")
            }
            if matches!(reason, "replan" | "stuck") && o > 0 && (o >= 2 || force || stuck) {
                add(OPUS, "advise")
            }
            if s.pending.is_empty() {
                out["defer"] = json!("quota");
            } else {
                let signals = s
                    .signals
                    .iter()
                    .filter(|e| match e.kind.as_str() {
                        "blocked" => now.saturating_sub(e.at) >= 12 * H,
                        "conflict" | "stuck" => reason == "stuck" || reason == "replan",
                        _ => true,
                    })
                    .map(|e| e.reference.clone())
                    .collect::<Vec<_>>();
                s.signals.retain(|e| !signals.contains(&e.reference));
                if !signals.is_empty() {
                    out["events"] = json!(signals);
                }
            }
        }
    }
    let mut requests = vec![];
    for t in &s.pending {
        let used: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts WHERE lineage_id=?1)",
            [&t.lineage],
            |r| r.get(0),
        )?;
        let available = if t.model == ASTRA { a } else { o };
        if used || available == 0 || (available == 1 && t.reason == "regular") {
            continue;
        }
        let focus = match t.reason.as_str() {
            "replan" => {
                "Independently derive a shortest viable path from GOAL, constraints, facts and failed approaches. Do not read prior recommendations."
            }
            "stuck" => {
                "Challenge the blocking assumption. Give one alternative and its cheapest discriminating test."
            }
            _ => {
                "Check alignment, evidence, omissions, stop candidates and priorities independently of the driver's plan."
            }
        };
        requests.push(json!({"kind":"design","isolation":"shared","lineage_id":t.lineage,"stakes":if t.reason=="regular"{"high"}else{"critical"},
            "override_model":t.model,"override_effort":t.effort,"override_reason":format!("ltg strategy {}",t.reason),
            "objective":format!("Read-only advisory. {focus} Cite evidence for up to 3 findings or none. Recommend one next action. No edits or certification.")}));
    }
    if !requests.is_empty() {
        out["dispatch"] = json!(requests);
        out["action"] = json!(
            "At a safe boundary use ltg_dispatch with these fields plus current fence, title and scoped facts. Launch async through host, bind, adopt with evidence. Independent reports, driver decides. Skip unavailable routes, do not block or replace mandatory reviews. Rate each via ltg strategy outcome --thread <id> --ref <attempt> --kind useful,changed,unblocked (or duplicate, waited, or none). Add --wait-seconds N for actual driver blocking."
        );
    }
    Ok(out)
}

const GUIDE: &str = "Signal a material decision immediately via ltg strategy event --thread <your id> --kind result|direction|major|conflict|blocked|resolved|stuck|pivot|phase|reuse --ref <stable id>. Use major for broken premises or large commitments, pivot/phase for independent replanning, reuse for equivalent completed reviews.";
pub(super) fn bridge(r: &reminder::Reminder) -> bool {
    r.id == BRIDGE && r.prompt == PROMPT
}

pub(super) fn run(
    conn: &mut Connection,
    session: &str,
    rolling: bool,
    paused: bool,
    event: Option<(&str, &str)>,
) -> LtgResult<Value> {
    let now = unix_now_secs();
    let qs = quotas(conn)?;
    db::with_immediate_tx(conn, |tx| {
        let mut s = state(tx, now)?;
        if let Some((kind, id)) = event {
            record(&mut s, kind, id, now)?
        }
        let mut result = evaluate(tx, &mut s, now, &qs, session, rolling, paused)?;
        result["signal"] = json!(GUIDE);
        save(tx, &s)?;
        Ok(result)
    })
}

pub(super) fn summary(conn: &Connection) -> LtgResult<Value> {
    let now = unix_now_secs();
    let s = state(conn, now)?;
    Ok(
        json!({"enabled":true,"version":env!("CARGO_PKG_VERSION"),"initialized":db::get_meta(conn,KEY)?.is_some(),
        "bridge":reminder::get(conn,BRIDGE)?.is_some_and(|r|bridge(&r)&&r.enabled),
        "last_or_start":iso(s.last),"replan_or_start":iso(s.deep),"weekly_due":iso(s.weekly+WEEK),
        "pending":s.pending.len(),"signals":s.signals.len(),"weekly":weekly(conn,&s,now)?}),
    )
}

pub(super) fn validate(
    conn: &Connection,
    lineage: Option<&str>,
    kind: &str,
    model: &str,
    effort: &str,
) -> LtgResult<()> {
    if let Some(id) = lineage.filter(|id| id.starts_with("ltg-strategy-")) {
        let s = state(conn, unix_now_secs())?;
        if kind != "design"
            || !s.pending.iter().any(|t| {
                t.lineage == id
                    && t.model == model
                    && t.effort == effort
                    && unix_now_secs().saturating_sub(t.created) < 6 * H
            })
            || conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE lineage_id=?1)",
                [id],
                |r| r.get::<_, bool>(0),
            )?
        {
            return Err(invalid(
                "stale, mismatched or already reserved strategy request",
            ));
        }
    }
    Ok(())
}

pub fn command(
    cwd: &Path,
    action: &str,
    thread: Option<&str>,
    kind: Option<&str>,
    reference: Option<&str>,
    wait: Option<&str>,
) -> LtgResult<Value> {
    let repo = Repo::new(git::compute_repo_id(cwd)?)?;
    let _lock = repo.mutation_lock()?;
    if !matches!(repo.trust()?, TrustState::Trusted { .. }) {
        return Err(LtgError::new("untrusted", DORMANT));
    }
    let mut conn = repo.open()?;
    let owner = guard::driver_thread(&repo.layout)?;
    match action {
        "status" => return summary(&conn),
        "bridge" => {
            if owner.is_none() {
                return Err(invalid("bridge requires enrolled driver"));
            }
            match reminder::get(&conn, BRIDGE)? {
                Some(r) if !bridge(&r) => {
                    return Err(invalid("strategy bridge name already in use"));
                }
                Some(r) if !r.enabled => return Err(invalid("compatibility reminder disabled")),
                Some(_) => {}
                None => {
                    reminder::handle(
                        &mut conn,
                        &json!({"action":"add","id":BRIDGE,"name":"LTG strategy (legacy wake only)","prompt":PROMPT,"every":"1m","first_due_at":"now"}),
                    )?;
                }
            }
            db::with_immediate_tx(&mut conn, |tx| {
                let mut s = state(tx, unix_now_secs())?;
                let current = meta(tx, "contract_session")?;
                if s.session.is_empty()
                    && current[1].as_str() == owner.as_deref()
                    && let Some(id) = current[2].as_str().filter(|id| !id.is_empty())
                {
                    s.session = common::sha256_hex(id.as_bytes());
                }
                save(tx, &s)
            })?;
            return summary(&conn);
        }
        _ => {}
    }
    let current = meta(&conn, "contract_session")?;
    if thread.is_none() || owner.as_deref().or(current[1].as_str()) != thread {
        return Err(invalid("use --thread with the registered main driver id"));
    }
    let session = if current[1].as_str() == thread {
        current[2].as_str().unwrap_or_default()
    } else {
        ""
    };
    let paused = guard::paused_state(&repo.layout).is_some();
    let rolling =
        current[1].as_str() == thread && meta(&conn, "last_wake")?["roll_reason"].is_string();
    match action {
        "check" => run(&mut conn, session, rolling, paused, None),
        "event" => run(
            &mut conn,
            session,
            rolling,
            paused,
            Some((kind.unwrap_or_default(), reference.unwrap_or_default())),
        ),
        "outcome" => db::with_immediate_tx(&mut conn, |tx| {
            let id = reference.unwrap_or_default();
            let labels = kind.unwrap_or_default();
            let unique = labels.split(',').collect::<std::collections::BTreeSet<_>>();
            if unique.len() != labels.split(',').count()
                || (unique.contains("none") && unique.len() != 1)
            {
                return Err(invalid("use distinct labels or none"));
            }
            if !labels.split(',').all(|x|matches!(x,"useful"|"changed"|"unblocked"|"duplicate"|"none"|"waited")) ||
            !tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND lineage_id GLOB 'ltg-strategy-*' AND status='closed')",[id],|r|r.get::<_,bool>(0))?{
                return Err(invalid("outcome needs closed strategy attempt and valid labels"))
            }
            let mut s = state(tx, unix_now_secs())?;
            if let Some(seconds) = wait {
                let n = seconds
                    .parse::<u64>()
                    .ok()
                    .filter(|n| *n <= WEEK)
                    .ok_or_else(|| invalid("wait-seconds"))?;
                s.waits.insert(id.into(), n);
            }
            s.outcomes.insert(id.into(), labels.into());
            save(tx, &s)?;
            Ok(json!({"ok":true}))
        }),
        _ => Err(invalid("strategy check|status|event|outcome|bridge")),
    }
}

pub(super) fn facts(frontier: Value) -> Value {
    if let Some(s) = frontier.as_str() {
        let kept = s
            .lines()
            .take_while(|line| {
                let heading =
                    line.trim_matches(|c: char| c.is_whitespace() || matches!(c, '#' | '*' | ':'));
                !heading.eq_ignore_ascii_case("NEXT")
                    && !heading.to_ascii_uppercase().starts_with("NEXT:")
            })
            .collect::<Vec<_>>();
        if kept.len() != s.lines().count() {
            return json!(kept.join("\n"));
        }
    }
    frontier
}

#[cfg(test)]
mod tests {
    use super::*;
    const T: u64 = 1_800_000_000;
    fn setup() -> (Connection, State) {
        let c = Connection::open_in_memory().unwrap();
        c.execute_batch(common::SCHEMA_SQL).unwrap();
        let s = state(&c, T).unwrap();
        (c, s)
    }
    fn quota(at: u64, p: f64) -> QuotaEntry {
        QuotaEntry {
            pool: "codex-weekly".into(),
            remaining_pct: p,
            reset_at: iso(T + 10 * DAY),
            updated_at: iso(at),
            exhausted_until_refresh: false,
        }
    }
    fn attempt(c: &Connection, id: &str, lineage: &str, status: &str, at: u64) {
        c.execute("INSERT INTO attempts(id,epoch,generation,client_request_id,lineage_id,kind,underlying_vendor,provider_instance,model,effort_key,effort_value,quota_pools_json,isolation,base_oid,objective,status,created_at,closed_at)
        VALUES(?1,1,1,?1,?2,'design','openai','codex','x','effort','high','[]','shared','base','test',?3,?4,?4)",params![id,lineage,status,iso(at)]).unwrap();
    }
    fn tick(c: &Connection, s: &mut State, dt: u64) -> Value {
        evaluate(c, s, T + dt, &[quota(T + dt, 65.)], "same", false, false).unwrap()
    }
    #[test]
    fn idle_roll_and_fresh_session() {
        let (c, mut s) = setup();
        assert!(tick(&c, &mut s, 4 * DAY)["dispatch"].is_null());
        record(&mut s, "pivot", "p", T + 4 * DAY).unwrap();
        let r = evaluate(&c, &mut s, T + 4 * DAY, &[], "same", true, false).unwrap();
        assert!(r["handoff"].is_string() && r["dispatch"].is_null());
        let r = evaluate(&c, &mut s, T + 4 * DAY, &[], "new", false, false).unwrap();
        assert!(r["fresh"].is_string());
        assert_eq!(r["dispatch"].as_array().unwrap().len(), 2);
        assert_eq!(facts(json!("verified\nNEXT\nplan")), "verified");
        assert_eq!(facts(json!("owners\nblockers")), "owners\nblockers");
        assert!(
            evaluate(&c, &mut s, T + 4 * DAY, &[], "new", false, false).unwrap()["fresh"].is_null()
        );
    }
    #[test]
    fn review_windows_replay_and_reservation() {
        let (c, mut s) = setup();
        for i in 0..20 {
            attempt(&c, &format!("a{i}"), "work", "closed", T + 3 * H);
        }
        assert!(tick(&c, &mut s, 6 * H - 1)["dispatch"].is_null());
        let r = tick(&c, &mut s, 6 * H);
        let id = r["dispatch"][0]["lineage_id"].as_str().unwrap();
        save(&c, &s).unwrap();
        validate(&c, Some(id), "design", ASTRA, "high").unwrap();
        assert!(validate(&c, Some(id), "design", OPUS, "xhigh").is_err());
        let mut restored = state(&c, T).unwrap();
        assert_eq!(
            tick(&c, &mut restored, 6 * H + 1)["dispatch"],
            r["dispatch"]
        );
        attempt(&c, "first", id, "running", T + 6 * H);
        assert!(validate(&c, Some(id), "design", ASTRA, "high").is_err());
        assert!(tick(&c, &mut s, 6 * H + 2)["dispatch"].is_null());
        c.execute("UPDATE attempts SET status='closed' WHERE id='first'", [])
            .unwrap();
        attempt(&c, "b", "work", "closed", T + 7 * H);
        assert!(tick(&c, &mut s, 18 * H - 1)["dispatch"].is_null());
        let r = tick(&c, &mut s, 18 * H);
        attempt(
            &c,
            "second",
            r["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "closed",
            T + 18 * H,
        );
        record(&mut s, "result", "x", T + 19 * H).unwrap();
        assert!(tick(&c, &mut s, 25 * H)["dispatch"].is_null());
        assert!(tick(&c, &mut s, 30 * H)["dispatch"].is_array());
    }
    #[test]
    fn immediate_events_deduplicate_and_escalate() {
        let (c, mut s) = setup();
        record(&mut s, "major", "m", T).unwrap();
        let r = tick(&c, &mut s, 1);
        assert_eq!(r["dispatch"][0]["override_effort"], "xhigh");
        attempt(
            &c,
            "m",
            r["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "closed",
            T + 1,
        );
        record(&mut s, "major", "m", T + 2).unwrap();
        assert!(tick(&c, &mut s, 3)["dispatch"].is_null());
        record(&mut s, "blocked", "b", T + 4).unwrap();
        assert!(tick(&c, &mut s, 12 * H)["dispatch"].is_null());
        assert_eq!(
            tick(&c, &mut s, 12 * H + 4)["dispatch"][0]["override_model"],
            OPUS
        );
    }
    #[test]
    fn gate_fails_are_lineage_specific() {
        let (c, mut s) = setup();
        for (id, l) in [("a1", "a"), ("a2", "a"), ("b1", "b")] {
            attempt(&c, id, l, "gate_fail", T + 1);
        }
        assert!(tick(&c, &mut s, 5)["dispatch"].is_null());
        attempt(&c, "a3", "a", "gate_fail", T + 6);
        assert_eq!(tick(&c, &mut s, 7)["dispatch"][0]["override_model"], OPUS);
        attempt(&c, "a4", "a", "closed", T + 8);
        assert!(checks(&c, T + 9, T).unwrap()["repeated_failures"].is_null());
    }
    #[test]
    fn quota_and_reuse() {
        let (c, mut s) = setup();
        record(&mut s, "result", "r", T + 1).unwrap();
        let call = |s: &mut State, h, p| {
            evaluate(
                &c,
                s,
                T + h * H,
                &[quota(T + h * H, p)],
                "same",
                false,
                false,
            )
            .unwrap()
        };
        assert!(call(&mut s, 6, 15.)["dispatch"].is_null());
        assert!(call(&mut s, 12, 9.)["dispatch"].is_null());
        assert!(call(&mut s, 13, 15.)["dispatch"].is_array());
        let mut s = state(&c, T).unwrap();
        for i in 0..20 {
            attempt(&c, &format!("a{i}"), "work", "closed", T + H);
        }
        record(&mut s, "reuse", "plan", T + 2 * DAY).unwrap();
        assert!(tick(&c, &mut s, 3 * DAY)["dispatch"].is_null());
        record(&mut s, "result", "a", T + 5 * DAY).unwrap();
        assert_eq!(
            tick(&c, &mut s, 5 * DAY)["dispatch"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
    }
    #[test]
    fn failure_backoff_does_not_suppress_a_new_decision() {
        let (c, mut s) = setup();
        attempt(&c, "normal", "work", "closed", T + 1);
        let r = tick(&c, &mut s, 12 * H);
        attempt(
            &c,
            "a",
            r["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "gate_fail",
            T + 12 * H,
        );
        assert!(tick(&c, &mut s, 12 * H + 1)["dispatch"].is_null());
        record(&mut s, "major", "d", T + 12 * H + 2).unwrap();
        assert_eq!(
            tick(&c, &mut s, 12 * H + 2)["dispatch"][0]["override_effort"],
            "xhigh"
        );
    }
    #[test]
    fn weekly_once_and_pressure() {
        let (c, mut s) = setup();
        assert_eq!(tier(&mut s, &[quota(T, 70.)], "codex-weekly", T), 4);
        assert_eq!(tier(&mut s, &[quota(T + H, 60.)], "codex-weekly", T + H), 2);
        assert!(tick(&c, &mut s, WEEK)["weekly"].is_object());
        assert!(tick(&c, &mut s, WEEK + 1)["weekly"].is_null());
    }
}
