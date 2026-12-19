//! Driver-only advisory policy. The host owns dispatch, receipts and final decisions.
//! Persist only ids/timestamps/labels, never prompts or model reasoning.
use super::*;
use common::{epoch_secs_to_iso as iso, unix_now_secs};
use serde::{Deserialize, Serialize};

const H: u64 = 3600;
const DAY: u64 = 24 * H;
const WEEK: u64 = 7 * DAY;
const MONTH: u64 = 30 * DAY;
const KEY: &str = "strategy_v1";
const BRIDGE: &str = "ltg-strategy-v1";
const LEGACY_PROMPT_V1: &str = "Compatibility for ltg <2.4. Only the registered main driver on old ltg_wake responses without strategy: run ltg strategy check --thread <your actual T3 thread id> once at this wake and follow the returned advisory at a safe boundary. On ROLL_NOW save facts, progress, obstacle, doubtful assumption, next step and reversal condition. No extra wake, no waiting. Mark this reminder done after checking. Other threads ignore it.";
const PROMPT: &str = "Compatibility for ltg <2.5. Only the registered main driver when ltg_wake.server_version is absent or <2.5.0: run ltg strategy check --thread <your actual T3 thread id> once at this wake and follow its returned 2.5 advisory instead of any pre-2.5 wake strategy payload. On ROLL_NOW save verified facts, progress, protected long-term designs (with revisit triggers), owners and obstacle, then NEXT with doubtful assumption, action and reversal condition. No extra wake, no waiting. Mark this reminder done after checking. Other threads ignore it.";

const CARBON: &str = "gemini-4-carbon";
const ASTRA: &str = "gpt-6.3-astra";
const FABLE: &str = "claude-fable-5-2";
const LEGACY_OPUS: &str = "claude-opus-5-5";

const PROMPT_REGULAR: &str = "Read-only independent strategy evaluation (no edits, command side effects, or certifications). Do not take the driver's summary at face value: directly inspect GOAL.md, RULES.md, overall plans, and recent primary artifacts or raw data, then freely evaluate whether current execution is genuinely progressing toward full achievement of GOAL.md rather than drifting into short-term wins or local optimization. Pay particular attention to whether fundamental bottlenecks or long-term designs are being sidelined, whether current verification/evaluation methods truly measure the essence of GOAL.md, and whether any major risk is overlooked. Do not pad with minor or formalistic points; state only the most essential assessment and course-correction advice backed by concrete evidence (file:line or raw measurements), or explicitly state that no course correction is needed.";
const PROMPT_MAJOR: &str = "Read-only pre-decision strategy review before a major resource commitment, direction change, or abandonment/reprioritization of a planned design (no edits, command side effects, or certifications). Directly inspect GOAL.md, RULES.md, overall plans, and primary evidence (code and verification data), and judge from the long-term perspective of reaching GOAL.md—not short-term efficiency or initial results alone—whether the proposed decision is sound. Especially when an existing design or approach is being stopped or demoted, strictly distinguish whether the core concept itself is flawed or whether the initial implementation, configuration, or verification method was simply insufficient. Prevent discarding designs of high long-term value over immature initial checks, and candidly advise with concrete evidence whether to proceed, refine and re-verify, pause with an explicit revisit condition, or definitively retire the approach.";
const PROMPT_STUCK: &str = "Read-only technical diagnosis to break through a stall or unexplained underperformance (no edits, command side effects, or certifications). Rather than prematurely abandoning the direction for another approach, directly cross-check GOAL.md, RULES.md, actual code, configurations, logs, and verification data to pinpoint why it is not working as expected and where the true bottleneck, omission, or faulty assumption lies. Avoid speculative lists: present the highest-confidence root cause and breakthrough remedy backed by concrete evidence (file:line and observed values), and propose the lowest-cost isolating check to settle the cause before any major rework (only advise retiring the approach if concrete evidence shows it is fundamentally unviable under RULES.md).";
const PROMPT_REPLAN: &str = "Read-only independent zero-base strategy design (no edits, command side effects, or certifications). Without referencing the driver's immediate plans (frontier NEXT) or other advisory/strategy reports, start strictly from GOAL.md, RULES.md, current implementation reality, and objective empirical records. Re-examine previously tried approaches from the facts of what was actually tested versus left untested rather than accepting \"failed\" labels at face value. Do not shrink the problem into easy near-term wins or incremental tweaks: think from the big picture about how to genuinely reach the full bar of GOAL.md. Assess the limits of merely extending the current baseline, then freely propose—with concrete evidence—the essential medium-to-long-term architecture and initiatives, a realistic progression to get there, and the first verification to run.";

#[derive(Default, Serialize, Deserialize)]
#[serde(default)]
struct State {
    start: u64,
    last: u64,
    deep: u64,
    last_replan_at: u64,
    running_defer_since: u64,
    weekly: u64,
    session: String,
    pending: Vec<Ticket>,
    signals: Vec<Signal>,
    seen: BTreeMap<String, u64>,
    outcomes: BTreeMap<String, String>,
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

#[derive(Clone, Serialize, Deserialize)]
struct Ticket {
    lineage: String,
    model: String,
    effort: String,
    reason: String,
    created: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum QuotaBand {
    Exhausted = 0,
    Reserve = 1,
    Deficit = 2,
    Normal = 3,
}

pub(super) fn prompt(reason: &str) -> &'static str {
    match reason {
        "replan" => PROMPT_REPLAN,
        "stuck" => PROMPT_STUCK,
        "major" => PROMPT_MAJOR,
        _ => PROMPT_REGULAR,
    }
}

fn logical_model_matches(expected: &str, actual: &str) -> bool {
    actual == expected || actual.strip_prefix("google-ai-plan/") == Some(expected)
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
            s.last_replan_at = now;
            s.signals.retain(|e| e.kind == "blocked");
        }
        "resolved" => s.signals.retain(|e| e.reference != id),
        "result" | "direction" | "major" | "abandon" | "anomaly" | "stuck" | "conflict"
        | "blocked" | "phase" | "pivot" => {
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
                "event: result|direction|major|abandon|anomaly|stuck|conflict|blocked|resolved|phase|pivot|reuse",
            ));
        }
    }
    s.seen.insert(key, now);
    Ok(())
}

// Pace-relative quota check with a 5% buffer; conservation engages only below 5% absolute.
fn pool_band(qs: &[QuotaEntry], pool: &str, window_secs: u64, now: u64) -> QuotaBand {
    let Some(q) = qs.iter().find(|q| q.pool == pool) else {
        return QuotaBand::Normal;
    };
    if q.is_exhausted_until_refresh() {
        return QuotaBand::Exhausted;
    }
    let reset = common::parse_iso_to_epoch_secs(&q.reset_at).unwrap_or(0);
    if reset <= now {
        return QuotaBand::Normal;
    }
    if q.remaining_pct <= 3.0 {
        return QuotaBand::Exhausted;
    }
    if q.remaining_pct < 5.0 {
        return QuotaBand::Reserve;
    }
    let at = common::parse_iso_to_epoch_secs(&q.updated_at).unwrap_or(0);
    if now.saturating_sub(at) > 6 * H {
        return QuotaBand::Deficit;
    }
    let rem_time_pct = 100.0 * ((reset - now) as f64 / window_secs.max(1) as f64).clamp(0.0, 1.0);
    if q.remaining_pct + 5.0 < rem_time_pct {
        QuotaBand::Deficit
    } else {
        QuotaBand::Normal
    }
}

fn carbon_band(qs: &[QuotaEntry], now: u64) -> QuotaBand {
    let mut b = pool_band(qs, "gemini-weekly", WEEK, now);
    if qs.iter().any(|q| q.pool == "google-ai-plan-monthly") {
        b = b.max(pool_band(qs, "google-ai-plan-monthly", MONTH, now));
    }
    b
}

fn astra_band(qs: &[QuotaEntry], now: u64) -> QuotaBand {
    pool_band(qs, "codex-weekly", WEEK, now)
}

fn fable_band(qs: &[QuotaEntry], now: u64) -> QuotaBand {
    let mut b = pool_band(qs, "claude-weekly", WEEK, now);
    if qs.iter().any(|q| q.pool == "claude-fable-weekly") {
        b = b.min(pool_band(qs, "claude-fable-weekly", WEEK, now));
    }
    b
}

fn model_band(model: &str, qs: &[QuotaEntry], now: u64) -> QuotaBand {
    match model {
        CARBON => carbon_band(qs, now),
        ASTRA => astra_band(qs, now),
        FABLE => fable_band(qs, now),
        _ => pool_band(qs, "claude-weekly", WEEK, now),
    }
}

fn host_allows(conn: &Connection, logical: &str) -> bool {
    let Ok(Some(caps)) = db::get_meta(conn, "capabilities") else {
        return true;
    };
    let Some(providers) = caps
        .get("providers")
        .or_else(|| caps.pointer("/result/providers"))
        .and_then(Value::as_array)
    else {
        return true;
    };
    if providers.is_empty() {
        return true;
    }
    let matches_provider = |p: &Value, expected_pid: &str, expected_mid: &str| -> bool {
        if p.get("canRunChildTask").and_then(Value::as_bool) == Some(false)
            || p.get("enabled").and_then(Value::as_bool) == Some(false)
            || p.get("disabled").and_then(Value::as_bool) == Some(true)
        {
            return false;
        }
        let pid = p
            .get("providerInstanceId")
            .or_else(|| p.get("instanceId"))
            .or_else(|| p.get("id"))
            .or_else(|| p.get("driverKind"))
            .and_then(Value::as_str)
            .map(orca::orca_agent_to_provider);
        if pid != Some(expected_pid) {
            return false;
        }
        if p.get("omittedModels")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0)
        {
            return true;
        }
        p.get("models")
            .and_then(Value::as_array)
            .is_some_and(|arr| {
                arr.iter().any(|m| {
                    m.as_str()
                        .or_else(|| {
                            m.get("id")
                                .or_else(|| m.get("model"))
                                .and_then(Value::as_str)
                        })
                        .is_some_and(|id| id == expected_mid)
                })
            })
    };
    match logical {
        CARBON => providers.iter().any(|p| {
            matches_provider(p, "antigravity", CARBON)
                || matches_provider(p, "opencode", "google-ai-plan/gemini-4-carbon")
        }),
        ASTRA => providers.iter().any(|p| matches_provider(p, "codex", ASTRA)),
        FABLE => providers
            .iter()
            .any(|p| matches_provider(p, "claudeAgent", FABLE)),
        _ => true,
    }
}

fn build_tickets(
    conn: &Connection,
    reason: &str,
    created: u64,
    qs: &[QuotaEntry],
    now: u64,
) -> (Vec<Ticket>, &'static str) {
    let key = format!("ltg-strategy-{reason}-{created}");
    let cb = carbon_band(qs, now);
    let ab = astra_band(qs, now);
    let fb = fable_band(qs, now);
    let c_live = host_allows(conn, CARBON);
    let a_live = host_allows(conn, ASTRA);
    let f_live = host_allows(conn, FABLE);
    let mut out = Vec::new();
    let mut push = |model: &str, effort: &str, role: &str| {
        out.push(Ticket {
            lineage: format!("{key}-{role}"),
            model: model.into(),
            effort: effort.into(),
            reason: reason.into(),
            created,
        });
    };
    match reason {
        "regular" => {
            if !c_live {
                return (out, "model_unavailable");
            }
            if cb >= QuotaBand::Deficit {
                push(CARBON, "high", "evaluate");
            }
        }
        "major" => {
            if !c_live {
                return (out, "model_unavailable");
            }
            if cb >= QuotaBand::Reserve {
                push(CARBON, "high", "evaluate");
            }
        }
        "stuck" => {
            if !a_live {
                return (out, "model_unavailable");
            }
            if ab >= QuotaBand::Reserve {
                push(ASTRA, "xhigh", "advise");
            }
        }
        "replan" => {
            if !c_live && !a_live && !f_live {
                return (out, "model_unavailable");
            }
            let non_reserve = usize::from(c_live && cb >= QuotaBand::Deficit)
                + usize::from(a_live && ab >= QuotaBand::Deficit)
                + usize::from(f_live && fb >= QuotaBand::Deficit);
            let min_band = if non_reserve >= 2 {
                QuotaBand::Deficit
            } else {
                QuotaBand::Reserve
            };
            if c_live && cb >= min_band {
                push(CARBON, "high", "carbon");
            }
            if a_live && ab >= min_band {
                push(ASTRA, "xhigh", "astra");
            }
            if f_live && fb >= min_band {
                let eff = if fb == QuotaBand::Normal {
                    "xhigh"
                } else {
                    "high"
                };
                push(FABLE, eff, "fable");
            }
        }
        _ => {}
    }
    (out, "quota")
}

fn is_legacy_pending(pending: &[Ticket]) -> bool {
    !pending.is_empty()
        && pending.iter().any(|t| match t.reason.as_str() {
            "regular" | "major" => t.model != CARBON,
            "stuck" => t.model != ASTRA,
            "replan" => t.model == LEGACY_OPUS,
            _ => false,
        })
}

fn weekly(conn: &Connection, s: &State, now: u64) -> LtgResult<Value> {
    let since = iso(now.saturating_sub(WEEK));
    let total: i64 = conn.query_row(
        "SELECT coalesce(sum(cw_tok),0) FROM turn_usage WHERE finished_at>=?1",
        [&since],
        |r| r.get(0),
    )?;
    let mut q = conn.prepare(
        "SELECT id,cw_tok,round((julianday(closed_at)-julianday(created_at))*86400) FROM attempts WHERE lineage_id GLOB 'ltg-strategy-*' AND created_at>=?1",
    )?;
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

fn checks(conn: &Connection, now: u64, since: u64, last_strategy: u64) -> LtgResult<Value> {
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
    let stag_since = iso(last_strategy.max(now.saturating_sub(12 * H)));
    let running_exp: bool = conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM attempts WHERE kind='experiment' AND status IN ('reserved','running'))",
        [],
        |r| r.get(0),
    )?;
    let landed_recent: i64 = conn.query_row(
        "SELECT count(*) FROM attempts WHERE status='landed' AND settled_at>?1",
        [&stag_since],
        |r| r.get(0),
    )?;
    if !running_exp && landed_recent == 0 {
        let exps = ids(
            "SELECT id FROM attempts WHERE kind='experiment' AND status='closed' AND closed_at>?1 ORDER BY closed_at DESC LIMIT 5",
            stag_since,
        )?;
        if exps.len() >= 3 {
            alerts.insert("stagnating_experiments".into(), json!(exps));
        }
    }
    let newer: i64 = conn.query_row(
        "SELECT count(*) FROM attempts WHERE status='landed' AND settled_at>coalesce((SELECT updated_at FROM meta WHERE key='frontier'),?1)",
        [iso(since)],
        |r| r.get(0),
    )?;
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
    let mut out = json!({"checks":checks(conn,now,s.start,s.last)?});
    if !paused && !session.is_empty() {
        let hash = common::sha256_hex(session.as_bytes());
        if !s.session.is_empty() && s.session != hash {
            out["fresh"] = json!(
                "First choose your long-horizon priority directly from GOAL.md and verified facts without anchoring on prior momentum. Then read ltg_status.frontier, compare against the outgoing NEXT, and decide before acting. Combined handoff <=1000 output tokens."
            );
        }
        s.session = hash;
    }
    if rolling {
        out["handoff"] = json!(
            "Before rolling put verified facts, progress, protected long-term designs (with revisit triggers for paused bets), owners and main obstacle first in frontier, then a standalone NEXT line with the doubtful assumption, action and reversal criterion. Combined handoff <=1000 output tokens. Drain existing work only."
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

    // Seamlessly upgrade unreserved legacy 2.4 tickets produced by an older in-memory MCP session.
    if is_legacy_pending(&s.pending) {
        let any_used = s.pending.iter().any(|t| {
            conn.query_row(
                "SELECT EXISTS(SELECT 1 FROM attempts WHERE lineage_id=?1)",
                [&t.lineage],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(true)
        });
        if !any_used {
            let mut reason = s.pending[0].reason.clone();
            let created = s.pending[0].created;
            if reason == "replan"
                && s.last_replan_at > 0
                && now.saturating_sub(s.last_replan_at) < DAY
            {
                reason = "major".into();
            }
            let (upgraded, _) = build_tickets(conn, &reason, created, qs, now);
            s.pending = upgraded;
        }
    }

    let mut todo = vec![];
    let mut busy = false;
    for t in s.pending.drain(..) {
        let row = conn
            .query_row(
                "SELECT id,status FROM attempts WHERE lineage_id=?1 ORDER BY created_at DESC LIMIT 1",
                [&t.lineage],
                |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)),
            )
            .optional()?;
        match row {
            Some((id, status)) if matches!(status.as_str(), "reserved" | "running" | "waiting") => {
                busy = true;
                out["active"] = json!(id);
                todo.push(t)
            }
            Some((_, status)) if status == "closed" => {
                s.last = s.last.max(t.created);
                if t.reason == "replan" {
                    s.deep = s.deep.max(t.created);
                    s.last_replan_at = s.last_replan_at.max(t.created);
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
            "SELECT count(*) FROM attempts WHERE closed_at>?1 AND status IN ('closed','landed','gate_fail') AND coalesce(lineage_id,'') NOT GLOB 'ltg-strategy-*'",
            [iso(since)],
            |r| r.get(0),
        )?)
    };
    let done = count(s.last)?;
    let age = now.saturating_sub(s.last);
    let regular: i64 = conn.query_row(
        "SELECT count(*) FROM attempts WHERE lineage_id GLOB 'ltg-strategy-regular-*' AND created_at>?1",
        [iso(now.saturating_sub(DAY))],
        |r| r.get(0),
    )?;
    if let Some(failures) = out["checks"]["repeated_failures"].as_array() {
        for id in failures.iter().filter_map(Value::as_str) {
            record(s, "stuck", id, now)?;
        }
    }
    let recent = |kind: &str| s.signals.iter().any(|e| e.kind == kind);
    let replan_cooled = s.last_replan_at == 0 || now.saturating_sub(s.last_replan_at) >= DAY;
    let force_raw = recent("phase") || recent("pivot");
    let force = force_raw && replan_cooled;
    let priority = recent("major") || recent("abandon") || (force_raw && !replan_cooled);
    let stuck = recent("stuck")
        || recent("anomaly")
        || recent("conflict")
        || s.signals
            .iter()
            .any(|e| e.kind == "blocked" && now.saturating_sub(e.at) >= 12 * H);
    let change = recent("direction") || recent("result");
    let active = done > 0 || change;
    let deep = force
        || (replan_cooled
            && now.saturating_sub(s.deep) >= 3 * DAY
            && (count(s.deep)? >= 25 || change)
            && active
            && !over);
    let cb = carbon_band(qs, now);
    let slowdown = if cb == QuotaBand::Deficit || over || s.slow {
        2
    } else {
        1
    };
    let normal_ready = cb >= QuotaBand::Deficit
        && regular < 2 / slowdown
        && active
        && age >= 8 * H * slowdown as u64
        && (done >= 20 || change || age >= 14 * H * slowdown as u64);
    if !busy {
        if force {
            s.pending.retain(|t| t.reason == "replan");
            s.running_defer_since = 0;
        } else if priority {
            s.pending
                .retain(|t| matches!(t.reason.as_str(), "replan" | "major"));
            s.running_defer_since = 0;
        } else if stuck {
            s.pending.retain(|t| t.reason != "regular");
            s.running_defer_since = 0;
        }
    }
    let mut deferred_for_exp = false;
    let normal = if normal_ready && now >= s.retry_after && s.pending.is_empty() && !force && !priority && !stuck && !deep {
        let running_exp: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM attempts WHERE kind='experiment' AND status IN ('reserved','running'))",
            [],
            |r| r.get(0),
        )?;
        if running_exp {
            if s.running_defer_since == 0 {
                s.running_defer_since = now;
            }
            if now.saturating_sub(s.running_defer_since) < 2 * H {
                deferred_for_exp = true;
                false
            } else {
                s.running_defer_since = 0;
                true
            }
        } else {
            s.running_defer_since = 0;
            true
        }
    } else {
        false
    };
    if deferred_for_exp {
        out["defer"] = json!("awaiting_running_experiment");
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
        } else if normal {
            "regular"
        } else {
            ""
        };
        if !reason.is_empty() {
            let (tickets, defer_reason) = build_tickets(conn, reason, now, qs, now);
            s.pending = tickets;
            if s.pending.is_empty() {
                out["defer"] = json!(defer_reason);
            } else {
                let signals = s
                    .signals
                    .iter()
                    .filter(|e| match e.kind.as_str() {
                        "blocked" => now.saturating_sub(e.at) >= 12 * H,
                        "conflict" | "stuck" | "anomaly" => {
                            matches!(reason, "stuck" | "replan")
                        }
                        "major" | "abandon" => matches!(reason, "major" | "replan"),
                        "phase" | "pivot" => matches!(reason, "major" | "replan"),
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
        let band = model_band(&t.model, qs, now);
        if used
            || band == QuotaBand::Exhausted
            || (band == QuotaBand::Reserve && t.reason == "regular")
        {
            continue;
        }
        requests.push(json!({
            "kind": "design",
            "isolation": "shared",
            "lineage_id": t.lineage,
            "stakes": "critical",
            "stakes_reason": format!("ltg strategy {}", t.reason),
            "override_model": t.model,
            "override_effort": t.effort,
            "override_reason": format!("ltg strategy {}", t.reason),
            "objective": prompt(&t.reason),
        }));
    }
    if !requests.is_empty() {
        out["dispatch"] = json!(requests);
        out["action"] = json!(
            "At a safe boundary use ltg_dispatch with these fields, current fence, neutral title, and factual file/data paths only (do not bias advisors with conclusions or hide overall plans). Launch async through host in separate contexts, bind, adopt with evidence_ref. Independent reports, driver decides. Skip unavailable routes, do not block or replace mandatory reviews. Rate each via ltg strategy outcome --thread <id> --ref <attempt> --kind useful,changed,unblocked (or duplicate, waited, or none). Add --wait-seconds N for actual driver blocking."
        );
    }
    Ok(out)
}

const GUIDE: &str = "Signal material events BEFORE committing or abandoning via ltg strategy event --thread <your id> --kind result|direction|major|abandon|anomaly|stuck|conflict|blocked|resolved|pivot|phase|reuse --ref <stable id>. On unexpected initial results or plateaus use anomaly/stuck first for root-cause diagnosis; BEFORE dropping/pausing a planned design or making a large commitment use abandon/major; use pivot/phase for macro transitions (24h replan cooldown), reuse for equivalent completed 3-vendor replans.";

pub(super) fn bridge(r: &reminder::Reminder) -> bool {
    r.id == BRIDGE && (r.prompt == PROMPT || r.prompt == LEGACY_PROMPT_V1)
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
        "bridge":reminder::get(conn,BRIDGE)?.is_some_and(|r|r.id==BRIDGE&&r.prompt==PROMPT&&r.enabled),
        "last_or_start":iso(s.last),"replan_or_start":iso(s.deep),
        "last_replan_at":(s.last_replan_at>0).then(||iso(s.last_replan_at)),
        "weekly_due":iso(s.weekly+WEEK),
        "pending":s.pending.len(),"signals":s.signals.len(),"weekly":weekly(conn,&s,now)?}),
    )
}

pub(super) fn validate(
    conn: &Connection,
    lineage: Option<&str>,
    kind: &str,
    model: &str,
    effort: &str,
) -> LtgResult<Option<&'static str>> {
    if let Some(id) = lineage.filter(|id| id.starts_with("ltg-strategy-")) {
        let now = unix_now_secs();
        let s = state(conn, now)?;
        let ticket = s.pending.iter().find(|t| {
            t.lineage == id
                && logical_model_matches(&t.model, model)
                && t.effort == effort
                && now.saturating_sub(t.created) < 6 * H
        });
        let Some(t) = ticket else {
            return Err(invalid(
                "stale, mismatched or already reserved strategy request",
            ));
        };
        if kind != "design"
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
        return Ok(Some(prompt(&t.reason)));
    }
    Ok(None)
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
                Some(r) if r.prompt != PROMPT => {
                    reminder::handle(
                        &mut conn,
                        &json!({"action":"update","id":BRIDGE,"name":"LTG strategy (legacy wake only)","prompt":PROMPT,"next_due_at":"now"}),
                    )?;
                }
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
            if !labels
                .split(',')
                .all(|x| matches!(x, "useful" | "changed" | "unblocked" | "duplicate" | "none" | "waited"))
                || !tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM attempts WHERE id=?1 AND lineage_id GLOB 'ltg-strategy-*' AND status='closed')",
                    [id],
                    |r| r.get::<_, bool>(0),
                )?
            {
                return Err(invalid("outcome needs closed strategy attempt and valid labels"));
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

    fn pool_quota(pool: &str, at: u64, pct: f64, rem_secs: u64) -> QuotaEntry {
        QuotaEntry {
            pool: pool.into(),
            remaining_pct: pct,
            reset_at: iso(at + rem_secs),
            updated_at: iso(at),
            exhausted_until_refresh: false,
        }
    }

    fn healthy_qs(at: u64) -> Vec<QuotaEntry> {
        vec![
            pool_quota("gemini-weekly", at, 70., 3 * DAY),
            pool_quota("codex-weekly", at, 70., 3 * DAY),
            pool_quota("claude-weekly", at, 70., 3 * DAY),
            pool_quota("claude-fable-weekly", at, 70., 3 * DAY),
        ]
    }

    fn attempt_kind(c: &Connection, id: &str, lineage: &str, kind: &str, status: &str, at: u64) {
        c.execute(
            "INSERT INTO attempts(id,epoch,generation,client_request_id,lineage_id,kind,underlying_vendor,provider_instance,model,effort_key,effort_value,quota_pools_json,isolation,base_oid,objective,status,created_at,closed_at)
            VALUES(?1,1,1,?1,?2,?3,'google','antigravity','x','thought_level','high','[]','shared','base','test',?4,?5,?5)",
            params![id, lineage, kind, status, iso(at)],
        )
        .unwrap();
    }

    fn attempt(c: &Connection, id: &str, lineage: &str, status: &str, at: u64) {
        attempt_kind(c, id, lineage, "design", status, at);
    }

    fn tick(c: &Connection, s: &mut State, dt: u64) -> Value {
        evaluate(c, s, T + dt, &healthy_qs(T + dt), "same", false, false).unwrap()
    }

    #[test]
    fn idle_roll_and_fresh_session_three_vendor_replan() {
        let (c, mut s) = setup();
        assert!(tick(&c, &mut s, 4 * DAY)["dispatch"].is_null());
        record(&mut s, "pivot", "p", T + 4 * DAY).unwrap();
        let r = evaluate(&c, &mut s, T + 4 * DAY, &[], "same", true, false).unwrap();
        assert!(r["handoff"].is_string() && r["dispatch"].is_null());
        let r = evaluate(&c, &mut s, T + 4 * DAY, &[], "new", false, false).unwrap();
        assert!(r["fresh"].is_string());
        let disp = r["dispatch"].as_array().unwrap();
        assert_eq!(disp.len(), 3);
        assert_eq!(disp[0]["override_model"], CARBON);
        assert_eq!(disp[0]["override_effort"], "high");
        assert_eq!(disp[1]["override_model"], ASTRA);
        assert_eq!(disp[1]["override_effort"], "xhigh");
        assert_eq!(disp[2]["override_model"], FABLE);
        assert_eq!(disp[2]["override_effort"], "xhigh");
        assert_eq!(facts(json!("verified\nNEXT\nplan")), "verified");
        assert_eq!(facts(json!("owners\nblockers")), "owners\nblockers");
        assert!(
            evaluate(&c, &mut s, T + 4 * DAY, &[], "new", false, false).unwrap()["fresh"].is_null()
        );
    }

    #[test]
    fn review_windows_experiment_boundary_and_mirror_validation() {
        let (c, mut s) = setup();
        for i in 0..20 {
            attempt(&c, &format!("a{i}"), "work", "closed", T + 3 * H);
        }
        assert!(tick(&c, &mut s, 8 * H - 1)["dispatch"].is_null());

        // Defer regular audit up to 2h while an experiment is actively running.
        attempt_kind(&c, "exp1", "exp", "experiment", "running", T + 7 * H);
        let deferred = tick(&c, &mut s, 8 * H);
        assert!(deferred["dispatch"].is_null());
        assert_eq!(deferred["defer"], "awaiting_running_experiment");
        c.execute("UPDATE attempts SET status='closed' WHERE id='exp1'", [])
            .unwrap();

        let r = tick(&c, &mut s, 8 * H + 60);
        let id = r["dispatch"][0]["lineage_id"].as_str().unwrap();
        assert_eq!(r["dispatch"][0]["override_model"], CARBON);
        assert_eq!(r["dispatch"][0]["override_effort"], "high");
        save(&c, &s).unwrap();
        assert_eq!(
            validate(&c, Some(id), "design", CARBON, "high").unwrap(),
            Some(PROMPT_REGULAR)
        );
        assert_eq!(
            validate(
                &c,
                Some(id),
                "design",
                "google-ai-plan/gemini-4-carbon",
                "high"
            )
            .unwrap(),
            Some(PROMPT_REGULAR)
        );
        assert!(validate(&c, Some(id), "design", ASTRA, "xhigh").is_err());

        let mut restored = state(&c, T).unwrap();
        assert_eq!(
            tick(&c, &mut restored, 8 * H + 61)["dispatch"],
            r["dispatch"]
        );
        attempt(&c, "first", id, "running", T + 8 * H + 60);
        assert!(validate(&c, Some(id), "design", CARBON, "high").is_err());
        assert!(tick(&c, &mut s, 8 * H + 62)["dispatch"].is_null());
        c.execute("UPDATE attempts SET status='closed' WHERE id='first'", [])
            .unwrap();

        attempt(&c, "b", "work", "closed", T + 9 * H);
        assert!(tick(&c, &mut s, 22 * H)["dispatch"].is_null());
        let r = tick(&c, &mut s, 23 * H);
        attempt(
            &c,
            "second",
            r["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "closed",
            T + 23 * H,
        );
        record(&mut s, "result", "x", T + 24 * H).unwrap();
        assert!(tick(&c, &mut s, 31 * H)["dispatch"].is_null());
        assert!(tick(&c, &mut s, 33 * H)["dispatch"].is_array());
    }

    #[test]
    fn events_route_to_carbon_major_astra_stuck_and_enforce_replan_cooldown() {
        let (c, mut s) = setup();
        record(&mut s, "abandon", "track1", T).unwrap();
        let r = tick(&c, &mut s, 1);
        assert_eq!(r["dispatch"][0]["override_model"], CARBON);
        assert_eq!(r["dispatch"][0]["override_effort"], "high");
        assert_eq!(r["dispatch"][0]["objective"], PROMPT_MAJOR);
        attempt(
            &c,
            "m1",
            r["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "closed",
            T + 1,
        );
        record(&mut s, "abandon", "track1", T + 2).unwrap();
        assert!(tick(&c, &mut s, 3)["dispatch"].is_null());

        // Anomaly / 12h blocked routes to Astra 6.3 xhigh diagnostic consultation.
        record(&mut s, "anomaly", "bad_loss", T + 4).unwrap();
        let r_anom = tick(&c, &mut s, 5);
        assert_eq!(r_anom["dispatch"][0]["override_model"], ASTRA);
        assert_eq!(r_anom["dispatch"][0]["override_effort"], "xhigh");
        assert_eq!(r_anom["dispatch"][0]["objective"], PROMPT_STUCK);
        attempt(
            &c,
            "st1",
            r_anom["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "closed",
            T + 5,
        );

        record(&mut s, "blocked", "b", T + 10).unwrap();
        assert!(tick(&c, &mut s, 12 * H)["dispatch"].is_null());
        let r_blk = tick(&c, &mut s, 12 * H + 10);
        assert_eq!(r_blk["dispatch"][0]["override_model"], ASTRA);
        attempt(
            &c,
            "st2",
            r_blk["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "closed",
            T + 12 * H + 10,
        );

        // First pivot runs 3-vendor replan; second pivot within 24h downgrades to Carbon major.
        record(&mut s, "pivot", "p1", T + 13 * H).unwrap();
        let r_rep = tick(&c, &mut s, 13 * H);
        assert_eq!(r_rep["dispatch"].as_array().unwrap().len(), 3);
        for (idx, item) in r_rep["dispatch"].as_array().unwrap().iter().enumerate() {
            attempt(
                &c,
                &format!("rep1_{idx}"),
                item["lineage_id"].as_str().unwrap(),
                "closed",
                T + 13 * H + 60,
            );
        }
        record(&mut s, "pivot", "p2", T + 20 * H).unwrap();
        let r_cool = tick(&c, &mut s, 20 * H);
        assert_eq!(r_cool["dispatch"].as_array().unwrap().len(), 1);
        assert_eq!(r_cool["dispatch"][0]["override_model"], CARBON);
        assert_eq!(r_cool["dispatch"][0]["objective"], PROMPT_MAJOR);
    }

    #[test]
    fn gate_fails_and_stagnating_experiments_are_detected() {
        let (c, mut s) = setup();
        for (id, l) in [("a1", "a"), ("a2", "a"), ("b1", "b")] {
            attempt(&c, id, l, "gate_fail", T + 1);
        }
        assert!(tick(&c, &mut s, 5)["dispatch"].is_null());
        attempt(&c, "a3", "a", "gate_fail", T + 6);
        let r = tick(&c, &mut s, 7);
        assert_eq!(r["dispatch"][0]["override_model"], ASTRA);
        assert_eq!(r["dispatch"][0]["override_effort"], "xhigh");
        attempt(&c, "a4", "a", "closed", T + 8);
        assert!(checks(&c, T + 9, T, T).unwrap()["repeated_failures"].is_null());

        for i in 0..3 {
            attempt_kind(&c, &format!("e{i}"), "exp_l", "experiment", "closed", T + 20 + i);
        }
        assert_eq!(
            checks(&c, T + 30, T, T).unwrap()["stagnating_experiments"]
                .as_array()
                .unwrap()
                .len(),
            3
        );
    }

    #[test]
    fn pace_quota_buffer_and_five_percent_conservation() {
        let now = T + 10 * H;
        // 14% left with 20h remaining (11.9% of week): 14 + 5 >= 11.9 -> Normal!
        assert_eq!(
            pool_band(&[pool_quota("claude-weekly", now, 14.0, 20 * H)], "claude-weekly", WEEK, now),
            QuotaBand::Normal
        );
        // 40% left with 5d remaining (71.4% of week): 40 + 5 < 71.4 -> Deficit!
        assert_eq!(
            pool_band(&[pool_quota("gemini-weekly", now, 40.0, 5 * DAY)], "gemini-weekly", WEEK, now),
            QuotaBand::Deficit
        );
        // 4.5% left (<5% absolute): Reserve (conservation mode)!
        assert_eq!(
            pool_band(&[pool_quota("gemini-weekly", now, 4.5, 6 * H)], "gemini-weekly", WEEK, now),
            QuotaBand::Reserve
        );
        // 2.5% left (<=3% router floor): Exhausted!
        assert_eq!(
            pool_band(&[pool_quota("gemini-weekly", now, 2.5, 6 * H)], "gemini-weekly", WEEK, now),
            QuotaBand::Exhausted
        );

        let (c, mut s) = setup();
        record(&mut s, "result", "r", T + 1).unwrap();
        // Deficit (40% with 5d left) throttles 8h regular to 16h.
        let deficit_qs = [pool_quota("gemini-weekly", T + 8 * H, 40.0, 5 * DAY)];
        assert!(
            evaluate(&c, &mut s, T + 8 * H, &deficit_qs, "same", false, false).unwrap()["dispatch"]
                .is_null()
        );
        // Reserve (4.5%) pauses regular even at 17h, but still admits critical major!
        let reserve_qs = [pool_quota("gemini-weekly", T + 17 * H, 4.5, 6 * H)];
        assert!(
            evaluate(&c, &mut s, T + 17 * H, &reserve_qs, "same", false, false).unwrap()["dispatch"]
                .is_null()
        );
        let normal_near_reset = [pool_quota("gemini-weekly", T + 18 * H, 8.0, 6 * H)];
        assert!(
            evaluate(
                &c,
                &mut s,
                T + 18 * H,
                &normal_near_reset,
                "same",
                false,
                false
            )
            .unwrap()["dispatch"]
                .is_array()
        );

        // Replan under Fable <5% conserves Fable and runs Carbon + Astra; Fable Deficit steps effort to high.
        let mut s2 = state(&c, T).unwrap();
        record(&mut s2, "phase", "ph1", T + H).unwrap();
        let conserve_fable = vec![
            pool_quota("gemini-weekly", T + H, 60.0, 3 * DAY),
            pool_quota("codex-weekly", T + H, 60.0, 3 * DAY),
            pool_quota("claude-weekly", T + H, 4.2, 6 * H),
            pool_quota("claude-fable-weekly", T + H, 40.0, 6 * H),
        ];
        let rep = evaluate(&c, &mut s2, T + H, &conserve_fable, "same", false, false).unwrap();
        assert_eq!(rep["dispatch"].as_array().unwrap().len(), 2);

        let mut s3 = state(&c, T).unwrap();
        for i in 0..25 {
            attempt(&c, &format!("w{i}"), "work", "closed", T + H);
        }
        record(&mut s3, "reuse", "plan", T + 2 * DAY).unwrap();
        assert!(tick(&c, &mut s3, 3 * DAY)["dispatch"].is_null());
        record(&mut s3, "result", "a", T + 5 * DAY).unwrap();
        let deficit_fable = vec![
            pool_quota("gemini-weekly", T + 5 * DAY, 70.0, 3 * DAY),
            pool_quota("codex-weekly", T + 5 * DAY, 70.0, 3 * DAY),
            pool_quota("claude-weekly", T + 5 * DAY, 30.0, 5 * DAY),
            pool_quota("claude-fable-weekly", T + 5 * DAY, 30.0, 5 * DAY),
        ];
        let rep3 = evaluate(&c, &mut s3, T + 5 * DAY, &deficit_fable, "same", false, false).unwrap();
        assert_eq!(rep3["dispatch"].as_array().unwrap().len(), 3);
        assert_eq!(rep3["dispatch"][2]["override_model"], FABLE);
        assert_eq!(rep3["dispatch"][2]["override_effort"], "high");
    }

    #[test]
    fn failure_backoff_and_legacy_ticket_upgrade() {
        let (c, mut s) = setup();
        attempt(&c, "normal", "work", "closed", T + 1);
        let r = tick(&c, &mut s, 14 * H);
        attempt(
            &c,
            "a",
            r["dispatch"][0]["lineage_id"].as_str().unwrap(),
            "gate_fail",
            T + 14 * H,
        );
        assert!(tick(&c, &mut s, 14 * H + 1)["dispatch"].is_null());
        record(&mut s, "major", "d", T + 14 * H + 2).unwrap();
        assert_eq!(
            tick(&c, &mut s, 14 * H + 2)["dispatch"][0]["override_model"],
            CARBON
        );

        // Unreserved legacy 2.4 tickets (e.g. Opus in replan) upgrade seamlessly to 2.5 3-vendor tickets.
        let mut legacy = state(&c, T).unwrap();
        legacy.pending = vec![
            Ticket {
                lineage: "ltg-strategy-replan-1800000100-evaluate".into(),
                model: ASTRA.into(),
                effort: "xhigh".into(),
                reason: "replan".into(),
                created: T + 100,
            },
            Ticket {
                lineage: "ltg-strategy-replan-1800000100-advise".into(),
                model: LEGACY_OPUS.into(),
                effort: "xhigh".into(),
                reason: "replan".into(),
                created: T + 100,
            },
        ];
        let upgraded = tick(&c, &mut legacy, 105);
        assert_eq!(upgraded["dispatch"].as_array().unwrap().len(), 3);
        assert_eq!(upgraded["dispatch"][0]["override_model"], CARBON);
        assert_eq!(upgraded["dispatch"][2]["override_model"], FABLE);
    }

    #[test]
    fn weekly_once() {
        let (c, mut s) = setup();
        assert!(tick(&c, &mut s, WEEK)["weekly"].is_object());
        assert!(tick(&c, &mut s, WEEK + 1)["weekly"].is_null());
    }
}
