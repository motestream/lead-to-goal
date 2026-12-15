//! Project reminders: recurring or one-shot prompts that `ltg_wake` surfaces once they are due.
//!
//! A reminder never runs anything by itself. It stores a schedule and a prompt in the per-repository
//! state database; the next driver wake after `next_due_at` lists it, and the driver completes,
//! delegates, snoozes or edits it. Missed slots collapse into one due notice.

use crate::common::{self, LtgError, LtgResult};
use crate::db;
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value, json};

const MAX_NAME_BYTES: usize = 120;
const MAX_PROMPT_BYTES: usize = 8_000;
const MAX_INTERVAL_SECS: u64 = 366 * 86_400;
/// Due reminders whose full prompt is returned by one wake; the rest are listed by id.
pub const WAKE_PROMPTS: usize = 5;
const KINDS: [&str; 7] = ["read", "run", "edit", "experiment", "view", "review", "design"];
const WEEKDAYS: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
const SCHEDULE_KEYS: [&str; 6] = ["every", "times", "weekdays", "monthdays", "at", "utc_offset"];

fn invalid(what: impl Into<String>) -> LtgError {
    LtgError::new("invalid_arguments", what.into())
}

/// When a reminder becomes due.
#[derive(Debug, Clone, PartialEq)]
pub enum Schedule {
    /// Due this many seconds after the last completion (immediately if never completed).
    Every(u64),
    /// Due at each listed local time (minutes after midnight) on days that match every given filter.
    Calendar { times: Vec<u32>, weekdays: Vec<u8>, monthdays: Vec<u8> },
    /// Due once at this UTC instant.
    Once(u64),
}

/// Offset used to read local times: the machine's current offset, or a fixed one in minutes east of UTC.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Offset {
    Local,
    Fixed(i32),
}

impl Offset {
    pub fn minutes(self) -> i32 {
        match self {
            Offset::Fixed(m) => m,
            Offset::Local => local_offset_minutes(),
        }
    }

    fn label(self) -> String {
        match self {
            Offset::Local => "local".into(),
            Offset::Fixed(m) => format_offset(m),
        }
    }
}

/// Current local UTC offset of this machine. `LTG_UTC_OFFSET=±HH:MM` overrides it.
pub fn local_offset_minutes() -> i32 {
    if let Ok(raw) = std::env::var("LTG_UTC_OFFSET")
        && let Some(m) = parse_offset(&raw)
    {
        return m;
    }
    system_offset_minutes()
}

#[cfg(windows)]
fn system_offset_minutes() -> i32 {
    use windows_sys::Win32::System::Time::{GetTimeZoneInformation, TIME_ZONE_INFORMATION};
    // SAFETY: TIME_ZONE_INFORMATION is plain data and GetTimeZoneInformation only writes into it.
    let mut tz: TIME_ZONE_INFORMATION = unsafe { std::mem::zeroed() };
    let id = unsafe { GetTimeZoneInformation(&mut tz) };
    let bias = match id {
        0 => tz.Bias,
        1 => tz.Bias + tz.StandardBias,
        2 => tz.Bias + tz.DaylightBias,
        _ => return 0,
    };
    -bias
}

#[cfg(not(windows))]
fn system_offset_minutes() -> i32 {
    0
}

pub fn format_offset(minutes: i32) -> String {
    let sign = if minutes < 0 { '-' } else { '+' };
    let m = minutes.unsigned_abs();
    format!("{sign}{:02}:{:02}", m / 60, m % 60)
}

pub fn parse_offset(raw: &str) -> Option<i32> {
    let raw = raw.trim();
    if raw.eq_ignore_ascii_case("z") || raw.eq_ignore_ascii_case("utc") {
        return Some(0);
    }
    let (sign, rest) = match raw.as_bytes().first()? {
        b'+' => (1, &raw[1..]),
        b'-' => (-1, &raw[1..]),
        _ => return None,
    };
    let (h, m) = rest.split_once(':').unwrap_or((rest, "00"));
    if h.len() != 2 || m.len() != 2 {
        return None;
    }
    let (h, m): (i32, i32) = (h.parse().ok()?, m.parse().ok()?);
    (h <= 14 && m < 60 && h * 60 + m <= 14 * 60).then_some(sign * (h * 60 + m))
}

/// Parse `30m`, `12h`, `1d`, `2w` or combinations such as `1d12h`.
pub fn parse_duration(raw: &str) -> Option<u64> {
    let raw = raw.trim().to_ascii_lowercase();
    let (mut total, mut digits, mut any) = (0u64, String::new(), false);
    for c in raw.chars() {
        if c.is_ascii_digit() {
            digits.push(c);
            continue;
        }
        let unit = match c {
            'm' => 60,
            'h' => 3_600,
            'd' => 86_400,
            'w' => 604_800,
            _ => return None,
        };
        let n: u64 = digits.parse().ok()?;
        total = total.checked_add(n.checked_mul(unit)?)?;
        digits.clear();
        any = true;
    }
    (any && digits.is_empty() && (60..=MAX_INTERVAL_SECS).contains(&total)).then_some(total)
}

fn format_duration(mut secs: u64) -> String {
    let mut out = String::new();
    for (unit, label) in [(604_800, "w"), (86_400, "d"), (3_600, "h"), (60, "m")] {
        if secs >= unit {
            out.push_str(&format!("{}{label}", secs / unit));
            secs %= unit;
        }
    }
    out
}

fn parse_hhmm(raw: &str) -> Option<u32> {
    let (h, m) = raw.trim().split_once(':')?;
    if !(1..=2).contains(&h.len()) || m.len() != 2 {
        return None;
    }
    let (h, m): (u32, u32) = (h.parse().ok()?, m.parse().ok()?);
    (h < 24 && m < 60).then_some(h * 60 + m)
}

fn parse_weekday(raw: &str) -> Option<u8> {
    const FULL: [&str; 7] = ["monday", "tuesday", "wednesday", "thursday", "friday", "saturday", "sunday"];
    const JA: [&str; 7] = ["月", "火", "水", "木", "金", "土", "日"];
    let lower = raw.trim().to_lowercase();
    let ja = lower.trim_end_matches("曜日").trim_end_matches('曜');
    WEEKDAYS
        .iter()
        .position(|d| *d == lower)
        .or_else(|| FULL.iter().position(|d| *d == lower))
        .or_else(|| JA.iter().position(|d| *d == ja))
        .map(|i| i as u8)
}

/// Parse `YYYY-MM-DD[T| ]HH:MM[:SS]` with an optional `Z` or `±HH:MM` suffix; bare times use `default`.
pub fn parse_datetime(raw: &str, default: Offset) -> Option<u64> {
    let raw = raw.trim();
    let (body, offset) = if let Some(body) = raw.strip_suffix(['Z', 'z']) {
        (body, 0)
    } else if raw.len() > 16 && matches!(raw.as_bytes()[raw.len() - 6], b'+' | b'-') {
        (&raw[..raw.len() - 6], parse_offset(&raw[raw.len() - 6..])?)
    } else {
        (raw, default.minutes())
    };
    let date = body.get(0..10)?;
    let sep = body.as_bytes().get(10)?;
    if !matches!(sep, b'T' | b't' | b' ') {
        return None;
    }
    let time = body.get(11..)?;
    let (hm, sec) = match time.len() {
        5 => (time, 0),
        8 => (&time[..5], time[6..].parse::<i64>().ok().filter(|s| *s < 60 && &time[5..6] == ":")?),
        _ => return None,
    };
    let minutes = parse_hhmm(hm)? as i64;
    let y: i64 = date.get(0..4)?.parse().ok()?;
    let mo: i64 = date.get(5..7)?.parse().ok()?;
    let d: i64 = date.get(8..10)?.parse().ok()?;
    if &date[4..5] != "-" || &date[7..8] != "-" || !(1..=12).contains(&mo) || !(1..=31).contains(&d) {
        return None;
    }
    let days = common::days_from_civil(y, mo, d);
    if common::civil_from_days(days) != (y, mo as u32, d as u32) {
        return None;
    }
    let secs = days * 86_400 + minutes * 60 + sec - offset as i64 * 60;
    u64::try_from(secs).ok()
}

/// Render a UTC instant as `YYYY-MM-DD HH:MM ±HH:MM` at the given offset.
pub fn local_label(secs: u64, offset_minutes: i32) -> String {
    let local = secs as i64 + offset_minutes as i64 * 60;
    let days = local.div_euclid(86_400);
    let rem = local.rem_euclid(86_400);
    let (y, m, d) = common::civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02} {:02}:{:02} {}", rem / 3600, rem % 3600 / 60, format_offset(offset_minutes))
}

/// Monday = 0.
fn weekday_of(days: i64) -> u8 {
    (days + 3).rem_euclid(7) as u8
}

impl Schedule {
    /// First due instant strictly after `after` (seconds since the Unix epoch).
    pub fn next_after(&self, after: u64, offset_minutes: i32) -> Option<u64> {
        match self {
            Schedule::Every(secs) => after.checked_add(*secs),
            Schedule::Once(at) => (*at > after).then_some(*at),
            Schedule::Calendar { times, weekdays, monthdays } => {
                let shift = offset_minutes as i64 * 60;
                let first_day = (after as i64 + shift).div_euclid(86_400);
                // Eight years covers every weekday and day-of-month combination.
                for day in first_day..first_day + 2_930 {
                    let (_, _, dom) = common::civil_from_days(day);
                    if (!weekdays.is_empty() && !weekdays.contains(&weekday_of(day)))
                        || (!monthdays.is_empty() && !monthdays.contains(&(dom as u8)))
                    {
                        continue;
                    }
                    for t in times {
                        let at = day * 86_400 + *t as i64 * 60 - shift;
                        if at > after as i64 {
                            return u64::try_from(at).ok();
                        }
                    }
                }
                None
            }
        }
    }

    fn describe(&self, offset: Offset) -> String {
        match self {
            Schedule::Every(secs) => format!("every {} after completion", format_duration(*secs)),
            Schedule::Once(at) => format!("once at {}", local_label(*at, offset.minutes())),
            Schedule::Calendar { times, weekdays, monthdays } => {
                let mut parts = Vec::new();
                if !weekdays.is_empty() {
                    parts.push(weekdays.iter().map(|d| WEEKDAYS[*d as usize]).collect::<Vec<_>>().join(","));
                }
                if !monthdays.is_empty() {
                    parts.push(format!("day {}", monthdays.iter().map(u8::to_string).collect::<Vec<_>>().join(",")));
                }
                if parts.is_empty() {
                    parts.push("daily".into());
                }
                let times = times.iter().map(|t| format!("{:02}:{:02}", t / 60, t % 60)).collect::<Vec<_>>();
                format!("{} {} ({})", parts.join(" & "), times.join(","), offset.label())
            }
        }
    }
}

fn str_list(value: &Value, key: &str) -> LtgResult<Vec<String>> {
    match value {
        Value::Null => Ok(Vec::new()),
        Value::String(s) => Ok(s.split(',').map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned).collect()),
        Value::Array(items) => items
            .iter()
            .map(|v| match v {
                Value::String(s) => Ok(s.trim().to_owned()),
                Value::Number(n) => Ok(n.to_string()),
                _ => Err(invalid(format!("{key} entries must be strings"))),
            })
            .collect(),
        _ => Err(invalid(format!("{key} must be a list"))),
    }
}

/// Validate a schedule object and return it with its canonical stored form.
pub fn parse_schedule(raw: &Value) -> LtgResult<(Schedule, Offset, Value)> {
    let obj = raw.as_object().ok_or_else(|| invalid("schedule"))?;
    if let Some(key) = obj.keys().find(|k| !SCHEDULE_KEYS.contains(&k.as_str())) {
        return Err(invalid(format!("unknown schedule field {key}")));
    }
    let offset = match obj.get("utc_offset").and_then(Value::as_str).map(str::trim) {
        None | Some("") => Offset::Local,
        Some(s) if s.eq_ignore_ascii_case("local") => Offset::Local,
        Some(s) => Offset::Fixed(parse_offset(s).ok_or_else(|| invalid("utc_offset (use local or ±HH:MM)"))?),
    };
    let present = |k: &str| obj.get(k).is_some_and(|v| !v.is_null());
    let modes = ["every", "times", "at"].iter().filter(|k| present(k)).count();
    if modes != 1 {
        return Err(invalid("schedule: give exactly one of every, times or at"));
    }
    if !present("times") && (present("weekdays") || present("monthdays")) {
        return Err(invalid("weekdays and monthdays need times"));
    }
    let mut canon = Map::new();
    let schedule = if present("every") {
        let raw = obj["every"].as_str().ok_or_else(|| invalid("every"))?;
        let secs = parse_duration(raw).ok_or_else(|| invalid("every (e.g. 30m, 12h, 1d, 1w, 1d12h; 1m to 366d)"))?;
        canon.insert("every".into(), json!(format_duration(secs)));
        Schedule::Every(secs)
    } else if present("at") {
        let raw = obj["at"].as_str().ok_or_else(|| invalid("at"))?;
        let at = parse_datetime(raw, offset).ok_or_else(|| invalid("at (YYYY-MM-DDTHH:MM with optional Z or ±HH:MM)"))?;
        canon.insert("at".into(), json!(common::epoch_secs_to_iso(at)));
        Schedule::Once(at)
    } else {
        let mut times = str_list(&obj["times"], "times")?
            .iter()
            .map(|t| parse_hhmm(t).ok_or_else(|| invalid(format!("time {t} (use HH:MM)"))))
            .collect::<LtgResult<Vec<_>>>()?;
        times.sort_unstable();
        times.dedup();
        if times.is_empty() || times.len() > 48 {
            return Err(invalid("times needs 1 to 48 entries"));
        }
        let mut weekdays = str_list(obj.get("weekdays").unwrap_or(&Value::Null), "weekdays")?
            .iter()
            .map(|d| parse_weekday(d).ok_or_else(|| invalid(format!("weekday {d} (use mon..sun)"))))
            .collect::<LtgResult<Vec<_>>>()?;
        weekdays.sort_unstable();
        weekdays.dedup();
        let mut monthdays = str_list(obj.get("monthdays").unwrap_or(&Value::Null), "monthdays")?
            .iter()
            .map(|d| d.parse::<u8>().ok().filter(|d| (1..=31).contains(d)).ok_or_else(|| invalid(format!("monthday {d} (use 1..31)"))))
            .collect::<LtgResult<Vec<_>>>()?;
        monthdays.sort_unstable();
        monthdays.dedup();
        canon.insert("times".into(), json!(times.iter().map(|t| format!("{:02}:{:02}", t / 60, t % 60)).collect::<Vec<_>>()));
        if !weekdays.is_empty() {
            canon.insert("weekdays".into(), json!(weekdays.iter().map(|d| WEEKDAYS[*d as usize]).collect::<Vec<_>>()));
        }
        if !monthdays.is_empty() {
            canon.insert("monthdays".into(), json!(monthdays));
        }
        let schedule = Schedule::Calendar { times, weekdays, monthdays };
        if schedule.next_after(common::unix_now_secs(), offset.minutes()).is_none() {
            return Err(invalid("schedule never matches a calendar day"));
        }
        schedule
    };
    canon.insert("utc_offset".into(), json!(offset.label()));
    Ok((schedule, offset, Value::Object(canon)))
}

#[derive(Debug, Clone)]
pub struct Reminder {
    pub id: String,
    pub name: String,
    pub prompt: String,
    pub kind: Option<String>,
    pub schedule: Value,
    pub enabled: bool,
    pub next_due_at: Option<String>,
    pub last_done_at: Option<String>,
    pub last_note: Option<String>,
    pub done_count: i64,
    pub created_at: String,
    pub updated_at: String,
}

const FIELDS: &str =
    "id, name, prompt, kind, schedule_json, enabled, next_due_at, last_done_at, last_note, done_count, created_at, updated_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<Reminder> {
    let schedule: String = row.get(4)?;
    Ok(Reminder {
        id: row.get(0)?,
        name: row.get(1)?,
        prompt: row.get(2)?,
        kind: row.get(3)?,
        schedule: serde_json::from_str(&schedule).unwrap_or(Value::Null),
        enabled: row.get::<_, i64>(5)? != 0,
        next_due_at: row.get(6)?,
        last_done_at: row.get(7)?,
        last_note: row.get(8)?,
        done_count: row.get(9)?,
        created_at: row.get(10)?,
        updated_at: row.get(11)?,
    })
}

pub fn get(conn: &Connection, id: &str) -> LtgResult<Option<Reminder>> {
    Ok(conn
        .query_row(&format!("SELECT {FIELDS} FROM reminders WHERE id = ?1"), [id], from_row)
        .optional()?)
}

pub fn list(conn: &Connection) -> LtgResult<Vec<Reminder>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {FIELDS} FROM reminders ORDER BY enabled DESC, next_due_at IS NULL, next_due_at, id"
    ))?;
    let rows = stmt.query_map([], from_row)?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Enabled reminders whose due time has passed, oldest first.
pub fn due(conn: &Connection, now: u64) -> LtgResult<Vec<Reminder>> {
    let mut stmt = conn.prepare(&format!(
        "SELECT {FIELDS} FROM reminders WHERE enabled = 1 AND next_due_at IS NOT NULL AND next_due_at <= ?1
         ORDER BY next_due_at, id"
    ))?;
    let rows = stmt
        .query_map([common::epoch_secs_to_iso(now)], from_row)?
        .collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

impl Reminder {
    fn parsed(&self) -> Option<(Schedule, Offset)> {
        parse_schedule(&self.schedule).ok().map(|(s, o, _)| (s, o))
    }

    pub fn to_json(&self, now: u64, include_prompt: bool) -> Value {
        let parsed = self.parsed();
        let offset = parsed.as_ref().map_or(0, |(_, o)| o.minutes());
        let next = self.next_due_at.as_deref().and_then(common::parse_iso_to_epoch_secs);
        let mut out = json!({
            "id": self.id, "name": self.name, "kind": self.kind, "enabled": self.enabled,
            "schedule": self.schedule,
            "summary": parsed.as_ref().map_or_else(|| "invalid schedule".into(), |(s, o)| s.describe(*o)),
            "next_due_at": self.next_due_at,
            "next_due_local": next.map(|t| local_label(t, offset)),
            "due": self.enabled && next.is_some_and(|t| t <= now),
            "last_done_at": self.last_done_at, "last_note": self.last_note, "done_count": self.done_count,
            "created_at": self.created_at, "updated_at": self.updated_at,
        });
        if include_prompt {
            out["prompt"] = json!(self.prompt);
        }
        out
    }

    /// One compact line for wake and status text.
    pub fn line(&self, now: u64) -> String {
        let offset = self.parsed().map_or(0, |(_, o)| o.minutes());
        let next = self.next_due_at.as_deref().and_then(common::parse_iso_to_epoch_secs);
        let when = match next {
            Some(t) if !self.enabled => format!("disabled, next {}", local_label(t, offset)),
            Some(t) if t <= now => format!("due since {}", local_label(t, offset)),
            Some(t) => format!("next {}", local_label(t, offset)),
            None => "finished".into(),
        };
        format!("{} {} ({when})", self.id, clip(&self.name, 60))
    }
}

fn clip(text: &str, bytes: usize) -> &str {
    &text[..text.floor_char_boundary(bytes)]
}

fn text_arg(args: &Value, key: &str, max: usize) -> LtgResult<Option<String>> {
    match &args[key] {
        Value::Null => Ok(None),
        Value::String(s) if !s.trim().is_empty() && s.len() <= max => Ok(Some(s.trim().to_owned())),
        _ => Err(invalid(format!("{key} (non-empty, at most {max} bytes)"))),
    }
}

fn kind_arg(args: &Value) -> LtgResult<Option<Option<String>>> {
    match &args["kind"] {
        Value::Null => Ok(None),
        Value::String(s) if s.is_empty() || s == "none" => Ok(Some(None)),
        Value::String(s) if KINDS.contains(&s.as_str()) => Ok(Some(Some(s.clone()))),
        _ => Err(invalid("kind (read|run|edit|experiment|view|review|design, or empty to clear)")),
    }
}

fn instant_arg(args: &Value, key: &str, offset: Offset, now: u64) -> LtgResult<Option<u64>> {
    let Some(raw) = args[key].as_str().map(str::trim).filter(|s| !s.is_empty()) else {
        return if args[key].is_null() { Ok(None) } else { Err(invalid(key)) };
    };
    if raw.eq_ignore_ascii_case("now") {
        return Ok(Some(now));
    }
    parse_duration(raw)
        .map(|d| now + d)
        .or_else(|| parse_datetime(raw, offset))
        .map(Some)
        .ok_or_else(|| invalid(format!("{key} (now, a duration such as 6h, or YYYY-MM-DDTHH:MM[±HH:MM])")))
}

/// Schedule fields of `args`, merged onto `base` so an update can change one part.
fn merged_schedule(base: &Value, args: &Value) -> Option<Value> {
    let given: Vec<_> = SCHEDULE_KEYS.iter().filter(|k| args.get(**k).is_some_and(|v| !v.is_null())).collect();
    if given.is_empty() {
        return None;
    }
    let mut obj = base.as_object().cloned().unwrap_or_default();
    let mut clear = |keys: &[&str]| keys.iter().for_each(|k| {
        obj.remove(*k);
    });
    if given.contains(&&"every") {
        clear(&["times", "weekdays", "monthdays", "at"]);
    } else if given.contains(&&"at") {
        clear(&["times", "weekdays", "monthdays", "every"]);
    } else if given.iter().any(|k| matches!(**k, "times" | "weekdays" | "monthdays")) {
        clear(&["every", "at"]);
    }
    for key in given {
        let value = &args[*key];
        let empty = value.as_array().is_some_and(Vec::is_empty) || value.as_str().is_some_and(|s| s.trim().is_empty());
        if empty {
            obj.remove(*key);
        } else {
            obj.insert((*key).to_owned(), value.clone());
        }
    }
    Some(Value::Object(obj))
}

/// Next due instant for a (re)scheduled reminder that was last completed at `last_done`.
fn initial_due(schedule: &Schedule, offset: Offset, last_done: Option<u64>, now: u64) -> Option<u64> {
    match (schedule, last_done) {
        (Schedule::Every(secs), Some(done)) => Some(done + secs),
        (Schedule::Every(_), None) => Some(now),
        (Schedule::Once(_), Some(_)) => None,
        (Schedule::Once(at), None) => Some(*at),
        (Schedule::Calendar { .. }, done) => schedule.next_after(done.unwrap_or(now).min(now), offset.minutes()),
    }
}

fn require<'a>(args: &'a Value, key: &str) -> LtgResult<&'a str> {
    args[key].as_str().filter(|s| !s.trim().is_empty()).ok_or_else(|| invalid(format!("missing {key}")))
}

fn existing(conn: &Connection, args: &Value) -> LtgResult<Reminder> {
    let id = require(args, "id")?;
    get(conn, id)?.ok_or_else(|| LtgError::new("not_found", format!("no reminder {id}")))
}

/// `ltg_reminder` entry point: list, add, update, remove, done or snooze.
pub fn handle(conn: &mut Connection, args: &Value) -> LtgResult<Value> {
    let action = args["action"].as_str().unwrap_or("list");
    let now = common::unix_now_secs();
    let now_iso = common::epoch_secs_to_iso(now);
    if action == "list" {
        let all = list(conn)?;
        return Ok(json!({
            "ok": true, "now": now_iso, "local_utc_offset": format_offset(local_offset_minutes()),
            "reminders": all.iter().map(|r| r.to_json(now, args["include_prompt"] != false)).collect::<Vec<_>>(),
        }));
    }
    let iso = |t: Option<u64>| t.map(common::epoch_secs_to_iso);
    db::with_immediate_tx(conn, |tx| match action {
        "add" => {
            let id = match args["id"].as_str().filter(|s| !s.is_empty()) {
                Some(id) if common::is_valid_id(id) => {
                    if get(tx, id)?.is_some() {
                        return Err(LtgError::new("already_exists", format!("reminder {id} exists; use update")));
                    }
                    id.to_owned()
                }
                Some(_) => return Err(invalid("id (letters, digits, _ or -, at most 64)")),
                None => loop {
                    // Skip sequence values a caller already took as a custom id.
                    let id = db::next_seq_id(tx, "r")?;
                    if get(tx, &id)?.is_none() {
                        break id;
                    }
                },
            };
            let name = text_arg(args, "name", MAX_NAME_BYTES)?.ok_or_else(|| invalid("missing name"))?;
            let prompt = text_arg(args, "prompt", MAX_PROMPT_BYTES)?.ok_or_else(|| invalid("missing prompt"))?;
            let raw = merged_schedule(&json!({}), args).ok_or_else(|| invalid("schedule: give every, times or at"))?;
            let (schedule, offset, canon) = parse_schedule(&raw)?;
            let next = match instant_arg(args, "first_due_at", offset, now)? {
                Some(t) => Some(t),
                None => initial_due(&schedule, offset, None, now),
            };
            let enabled = args["enabled"].as_bool().unwrap_or(true);
            tx.execute(
                "INSERT INTO reminders(id,name,prompt,kind,schedule_json,enabled,next_due_at,created_at,updated_at)
                 VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?8)",
                params![id, name, prompt, kind_arg(args)?.flatten(), canon.to_string(), enabled as i64, iso(next), now_iso],
            )?;
            let r = get(tx, &id)?.ok_or_else(|| invalid("id"))?;
            Ok(json!({"ok": true, "reminder": r.to_json(now, true)}))
        }
        "update" => {
            let mut r = existing(tx, args)?;
            if let Some(name) = text_arg(args, "name", MAX_NAME_BYTES)? {
                r.name = name;
            }
            if let Some(prompt) = text_arg(args, "prompt", MAX_PROMPT_BYTES)? {
                r.prompt = prompt;
            }
            if let Some(kind) = kind_arg(args)? {
                r.kind = kind;
            }
            if let Some(enabled) = args["enabled"].as_bool() {
                r.enabled = enabled;
            }
            let last_done = r.last_done_at.as_deref().and_then(common::parse_iso_to_epoch_secs);
            let mut next = r.next_due_at.as_deref().and_then(common::parse_iso_to_epoch_secs);
            let offset = match merged_schedule(&r.schedule, args) {
                Some(raw) => {
                    let (schedule, offset, canon) = parse_schedule(&raw)?;
                    r.schedule = canon;
                    // A never-completed interval reminder keeps its pending first due time.
                    if !(matches!(schedule, Schedule::Every(_)) && last_done.is_none() && next.is_some()) {
                        next = initial_due(&schedule, offset, last_done, now);
                    }
                    offset
                }
                None => r.parsed().ok_or_else(|| invalid("stored schedule; pass a new one"))?.1,
            };
            if let Some(t) = instant_arg(args, "next_due_at", offset, now)? {
                next = Some(t);
            }
            tx.execute(
                "UPDATE reminders SET name=?2,prompt=?3,kind=?4,schedule_json=?5,enabled=?6,next_due_at=?7,updated_at=?8 WHERE id=?1",
                params![r.id, r.name, r.prompt, r.kind, r.schedule.to_string(), r.enabled as i64, iso(next), now_iso],
            )?;
            let r = get(tx, &r.id)?.ok_or_else(|| invalid("id"))?;
            Ok(json!({"ok": true, "reminder": r.to_json(now, true)}))
        }
        "remove" => {
            let r = existing(tx, args)?;
            tx.execute("DELETE FROM reminders WHERE id = ?1", [&r.id])?;
            Ok(json!({"ok": true, "removed": r.id}))
        }
        "done" => {
            let r = existing(tx, args)?;
            let (schedule, offset) = r.parsed().ok_or_else(|| invalid("stored schedule; update it first"))?;
            let next = match schedule {
                Schedule::Once(_) => None,
                _ => schedule.next_after(now, offset.minutes()),
            };
            let note = text_arg(args, "note", 1_000)?;
            tx.execute(
                "UPDATE reminders SET last_done_at=?2,last_note=?3,done_count=done_count+1,next_due_at=?4,updated_at=?2 WHERE id=?1",
                params![r.id, now_iso, note, iso(next)],
            )?;
            let r = get(tx, &r.id)?.ok_or_else(|| invalid("id"))?;
            Ok(json!({"ok": true, "reminder": r.to_json(now, false)}))
        }
        "snooze" => {
            let r = existing(tx, args)?;
            let offset = r.parsed().map_or(Offset::Local, |(_, o)| o);
            let until = instant_arg(args, "until", offset, now)?.ok_or_else(|| invalid("missing until"))?;
            tx.execute(
                "UPDATE reminders SET next_due_at=?2,updated_at=?3 WHERE id=?1",
                params![r.id, common::epoch_secs_to_iso(until), now_iso],
            )?;
            let r = get(tx, &r.id)?.ok_or_else(|| invalid("id"))?;
            Ok(json!({"ok": true, "reminder": r.to_json(now, false)}))
        }
        _ => Err(invalid("action (list|add|update|remove|done|snooze)")),
    })
}

/// Text table for `ltg reminder list`.
pub fn format_list(result: &Value) -> String {
    let items = result["reminders"].as_array().cloned().unwrap_or_default();
    if items.is_empty() {
        return "No reminders.".into();
    }
    let mut out = String::new();
    for r in items {
        let state = if r["enabled"] == false {
            "off"
        } else if r["due"] == true {
            "DUE"
        } else if r["next_due_at"].is_null() {
            "fin"
        } else {
            "ok "
        };
        out.push_str(&format!(
            "{state} {} · {} · {} · next {} · done {}{}\n",
            r["id"].as_str().unwrap_or_default(),
            r["name"].as_str().unwrap_or_default(),
            r["summary"].as_str().unwrap_or_default(),
            r["next_due_local"].as_str().unwrap_or("—"),
            r["done_count"],
            r["kind"].as_str().map(|k| format!(" · kind {k}")).unwrap_or_default(),
        ));
        if let Some(prompt) = r["prompt"].as_str() {
            out.push_str(&format!("    {}\n", clip(&prompt.replace('\n', " "), 200)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(s: &str) -> u64 {
        common::parse_iso_to_epoch_secs(s).unwrap()
    }

    #[test]
    fn durations_offsets_and_datetimes() {
        assert_eq!(parse_duration("12h"), Some(43_200));
        assert_eq!(parse_duration("1d12h"), Some(129_600));
        assert_eq!(parse_duration("2W"), Some(1_209_600));
        for bad in ["", "12", "h", "30s", "0m", "400d", "1x"] {
            assert_eq!(parse_duration(bad), None, "{bad}");
        }
        assert_eq!(format_duration(129_600), "1d12h");
        assert_eq!(parse_offset("+09:00"), Some(540));
        assert_eq!(parse_offset("-05:30"), Some(-330));
        assert_eq!(parse_offset("+15:00"), None);
        let jst = Offset::Fixed(540);
        assert_eq!(parse_datetime("2026-12-13T09:00", jst), Some(at("2026-12-13T00:00:00Z")));
        assert_eq!(parse_datetime("2026-12-13 09:00:30Z", jst), Some(at("2026-12-13T09:00:30Z")));
        assert_eq!(parse_datetime("2026-12-13T09:00-05:00", jst), Some(at("2026-12-13T14:00:00Z")));
        assert_eq!(parse_datetime("2026-02-30T09:00", jst), None);
        assert_eq!(local_label(at("2026-12-13T00:00:00Z"), 540), "2026-12-13 09:00 +09:00");
        assert_eq!(parse_weekday("Monday"), Some(0));
        assert_eq!(parse_weekday("日曜"), Some(6));
        assert_eq!(parse_weekday("mo"), None);
        assert_eq!(parse_hhmm("9:05"), Some(545));
        assert_eq!(parse_hhmm("24:00"), None);
    }

    #[test]
    fn calendar_slots_follow_offset_weekdays_and_monthdays() {
        let (twice, _, canon) =
            parse_schedule(&json!({"times":["21:00","09:00"],"utc_offset":"+09:00"})).unwrap();
        assert_eq!(canon, json!({"times":["09:00","21:00"],"utc_offset":"+09:00"}));
        // 2026-12-12 10:00 JST -> 21:00 JST same day, then 09:00 JST next day.
        let t = at("2026-12-12T01:00:00Z");
        assert_eq!(twice.next_after(t, 540), Some(at("2026-12-12T12:00:00Z")));
        assert_eq!(twice.next_after(at("2026-12-12T12:00:00Z"), 540), Some(at("2026-12-13T00:00:00Z")));
        // 2026-12-12 is a Saturday; the next Monday or Thursday at 08:30 JST is Monday 2026-12-14.
        let (weekly, ..) = parse_schedule(&json!({"times":"08:30","weekdays":"thu,月","utc_offset":"+09:00"})).unwrap();
        assert_eq!(weekly.next_after(t, 540), Some(at("2026-12-13T23:30:00Z")));
        // First Monday of the month: monthdays 1..7 and weekday mon must both match.
        let (first_monday, ..) = parse_schedule(
            &json!({"times":["10:00"],"weekdays":["mon"],"monthdays":[1,2,3,4,5,6,7],"utc_offset":"Z"}),
        )
        .unwrap();
        assert_eq!(first_monday.next_after(t, 0), Some(at("2027-01-04T10:00:00Z")));
        let (day31, ..) = parse_schedule(&json!({"times":["00:00"],"monthdays":[31],"utc_offset":"Z"})).unwrap();
        assert_eq!(day31.next_after(at("2027-01-31T00:00:00Z"), 0), Some(at("2027-03-31T00:00:00Z")));
        assert!(parse_schedule(&json!({"times":["00:00"],"weekdays":["sun"],"monthdays":[31],"utc_offset":"Z"})).is_ok());
    }

    #[test]
    fn schedule_validation_rejects_ambiguous_input() {
        for bad in [
            json!({}),
            json!({"every":"12h","times":["09:00"]}),
            json!({"weekdays":["mon"]}),
            json!({"times":[]}),
            json!({"times":["9am"]}),
            json!({"every":"10s"}),
            json!({"at":"tomorrow"}),
            json!({"times":["09:00"],"utc_offset":"JST"}),
            json!({"times":["09:00"],"monthdays":[32]}),
            json!({"times":["09:00"],"cron":"* * * * *"}),
        ] {
            assert!(parse_schedule(&bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn due_times_for_new_completed_and_rescheduled_reminders() {
        let now = at("2026-12-12T03:00:00Z");
        let every = Schedule::Every(86_400);
        assert_eq!(initial_due(&every, Offset::Fixed(0), None, now), Some(now));
        assert_eq!(initial_due(&every, Offset::Fixed(0), Some(now - 3_600), now), Some(now + 82_800));
        let once = Schedule::Once(now + 60);
        assert_eq!(initial_due(&once, Offset::Fixed(0), None, now), Some(now + 60));
        assert_eq!(initial_due(&once, Offset::Fixed(0), Some(now), now), None);
        let (daily, ..) = parse_schedule(&json!({"times":["09:00"],"utc_offset":"+09:00"})).unwrap();
        // Last done yesterday 09:30 JST; today's 09:00 JST slot passed -> due (missed slots collapse to one).
        let done = at("2026-12-11T00:30:00Z");
        assert_eq!(initial_due(&daily, Offset::Fixed(540), Some(done), now), Some(at("2026-12-12T00:00:00Z")));
        assert_eq!(initial_due(&daily, Offset::Fixed(540), None, now), Some(at("2026-12-13T00:00:00Z")));
    }

    #[test]
    fn update_merges_schedule_parts() {
        let base = json!({"times":["09:00"],"weekdays":["mon"],"utc_offset":"+09:00"});
        assert_eq!(merged_schedule(&base, &json!({"name":"x"})), None);
        assert_eq!(
            merged_schedule(&base, &json!({"times":["10:00"]})).unwrap(),
            json!({"times":["10:00"],"weekdays":["mon"],"utc_offset":"+09:00"})
        );
        assert_eq!(
            merged_schedule(&base, &json!({"weekdays":[]})).unwrap(),
            json!({"times":["09:00"],"utc_offset":"+09:00"})
        );
        assert_eq!(merged_schedule(&base, &json!({"every":"1d"})).unwrap(), json!({"every":"1d","utc_offset":"+09:00"}));
    }
}
