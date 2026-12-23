//! Owner requests: decisions, approvals and hands-on steps that only the human owner can settle.
//!
//! Drivers register each request here instead of leaving it in chat. One "owner inbox" thread per
//! project shows the open requests as a form (an MCP App) and hands the answers back to the driver.
//! ltg stores the owner's words as written; it never answers, guesses or acts on a request itself.

use crate::common::{self, LtgError, LtgResult};
use crate::{db, guard, redact, reminder};
use rusqlite::{Connection, OptionalExtension, Row, params};
use serde_json::{Map, Value, json};
use std::path::Path;

pub const FORM_URI: &str = "ui://ltg/asks";
pub const FORM_MIME: &str = "text/html;profile=mcp-app";
pub const FORM_HTML: &str = include_str!("asks.html");

const MAX_CHOICES: usize = 6;
const MAX_FIELDS: usize = 12;
const MAX_REPLIES: usize = 20;
const INBOX: &str = "owner_inbox";
const CHANGED: &str = "asks_changed";
const SHOWN: &str = "asks_shown";
/// How long the inbox may lag behind a change before `ltg_wake` asks for another refresh.
const REFRESH_SLACK: u64 = 600;
/// An unanswered request is shown once more this long before it is due.
const DUE_SOON: u64 = 86_400;

pub const ADVICE: &str = "asks.answers holds the owner's own replies: act on each within RULES.md, then ltg_ask(action=ack, id, note=<what you did>). kind=question or later leaves the request open: answer a question by updating the request (ltg_ask action=update). asks.open is still waiting on the owner; keep working on everything it does not block. If you held the guard for an answered request, resume it. When asks.notify is present, call t3_thread_send with it once.";

fn invalid(what: impl Into<String>) -> LtgError {
    LtgError::new("invalid_arguments", what.into())
}

#[derive(Debug, Clone)]
pub struct Ask {
    pub id: String,
    pub title: String,
    pub question: String,
    pub detail: Option<String>,
    pub blocks: Option<String>,
    pub impact: String,
    pub choices: Vec<Value>,
    pub due_at: Option<String>,
    pub thread_id: Option<String>,
    pub status: String,
    pub unread: bool,
    pub rev: i64,
    pub replies: Vec<Value>,
    pub note: Option<String>,
    pub asked_at: String,
    pub created_at: String,
    pub updated_at: String,
}

const FIELDS: &str = "id, title, question, detail, blocks, impact, choices_json, due_at, thread_id, status, unread, rev, replies_json, note, asked_at, created_at, updated_at";

fn from_row(row: &Row<'_>) -> rusqlite::Result<Ask> {
    let list = |raw: String| serde_json::from_str::<Vec<Value>>(&raw).unwrap_or_default();
    Ok(Ask {
        id: row.get(0)?,
        title: row.get(1)?,
        question: row.get(2)?,
        detail: row.get(3)?,
        blocks: row.get(4)?,
        impact: row.get(5)?,
        choices: list(row.get(6)?),
        due_at: row.get(7)?,
        thread_id: row.get(8)?,
        status: row.get(9)?,
        unread: row.get::<_, i64>(10)? != 0,
        rev: row.get(11)?,
        replies: list(row.get(12)?),
        note: row.get(13)?,
        asked_at: row.get(14)?,
        created_at: row.get(15)?,
        updated_at: row.get(16)?,
    })
}

fn get(conn: &Connection, id: &str) -> LtgResult<Option<Ask>> {
    Ok(conn.query_row(&format!("SELECT {FIELDS} FROM asks WHERE id = ?1"), [id], from_row).optional()?)
}

fn existing(conn: &Connection, id: &str) -> LtgResult<Ask> {
    get(conn, id)?.ok_or_else(|| LtgError::new("not_found", format!("no request {id}")))
}

fn select(conn: &Connection, filter: &str) -> LtgResult<Vec<Ask>> {
    let mut stmt = conn.prepare(&format!("SELECT {FIELDS} FROM asks {filter}"))?;
    let rows = stmt.query_map([], from_row)?.collect::<Result<Vec<_>, _>>()?;
    Ok(rows)
}

/// Requests still waiting on the owner: dated ones first, then whatever stops the most work.
fn open(conn: &Connection) -> LtgResult<Vec<Ask>> {
    select(
        conn,
        "WHERE status = 'open' ORDER BY due_at IS NULL, due_at,
         CASE impact WHEN 'all' THEN 0 WHEN 'part' THEN 1 ELSE 2 END, id",
    )
}

fn unread(conn: &Connection) -> LtgResult<Vec<Ask>> {
    select(conn, "WHERE unread = 1 ORDER BY updated_at, id")
}

fn save(conn: &Connection, a: &Ask) -> LtgResult<()> {
    conn.execute(
        "INSERT OR REPLACE INTO asks(id,title,question,detail,blocks,impact,choices_json,due_at,thread_id,status,
             unread,rev,replies_json,note,asked_at,created_at,updated_at)
         VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17)",
        params![
            a.id, a.title, a.question, a.detail, a.blocks, a.impact, serde_json::to_string(&a.choices)?, a.due_at,
            a.thread_id, a.status, a.unread as i64, a.rev, serde_json::to_string(&a.replies)?, a.note, a.asked_at,
            a.created_at, a.updated_at
        ],
    )?;
    Ok(())
}

// ---- Validation of what a driver registers --------------------------------------------------

/// Text the owner will read. Secrets must not reach the ledger or a chat form.
fn owner_text(value: &Value, key: &str, max_chars: usize, one_line: bool) -> LtgResult<Option<String>> {
    let raw = match value {
        Value::Null => return Ok(None),
        Value::String(s) => s.replace("\r\n", "\n"),
        _ => return Err(invalid(format!("{key} must be text"))),
    };
    let text = if one_line { raw.split_whitespace().collect::<Vec<_>>().join(" ") } else { raw.trim().to_owned() };
    if text.chars().count() > max_chars || text.chars().any(|c| c.is_control() && c != '\n' && c != '\t') {
        return Err(invalid(format!("{key} (plain text, at most {max_chars} characters)")));
    }
    if redact::sensitive_text(&text) {
        return Err(invalid(format!("{key} looks like it contains a secret; never put one in an owner request")));
    }
    Ok(Some(text))
}

fn need(value: &Value, key: &str, max_chars: usize) -> LtgResult<String> {
    owner_text(value, key, max_chars, true)?.filter(|s| !s.is_empty()).ok_or_else(|| invalid(format!("missing {key}")))
}

fn note_arg(args: &Value, what: &str) -> LtgResult<String> {
    let note = owner_text(&args["note"], "note", 1_000, false)?.filter(|s| !s.is_empty());
    note.ok_or_else(|| invalid(format!("missing note ({what})")))
}

fn known_keys(value: &Value, what: &str, keys: &[&str]) -> LtgResult<()> {
    let obj = value.as_object().ok_or_else(|| invalid(format!("{what} must be an object")))?;
    match obj.keys().find(|k| !keys.contains(&k.as_str())) {
        Some(k) => Err(invalid(format!("unknown {what} key {k} (use {})", keys.join(", ")))),
        None => Ok(()),
    }
}

fn parse_field(raw: &Value) -> LtgResult<Value> {
    known_keys(raw, "field", &["name", "type", "unit", "default", "options", "optional"])?;
    let name = need(&raw["name"], "field name", 40)?;
    if name.contains(['：', ':']) {
        return Err(invalid("field name must not contain a colon"));
    }
    let kind = raw["type"].as_str().unwrap_or("text");
    let mut out = json!({"name": name, "type": kind});
    match kind {
        "number" => {
            if let Some(unit) = owner_text(&raw["unit"], "unit", 12, true)?.filter(|u| !u.is_empty()) {
                out["unit"] = json!(unit);
            }
        }
        "select" => {
            let options = raw["options"].as_array().filter(|o| (2..=20).contains(&o.len()));
            let options = options.ok_or_else(|| invalid("select fields need 2 to 20 options"))?;
            out["options"] = json!(options.iter().map(|o| need(o, "option", 60)).collect::<LtgResult<Vec<_>>>()?);
        }
        "text" | "date" => {}
        _ => return Err(invalid("field type (text|number|date|select)")),
    }
    if raw["optional"] == true {
        out["optional"] = json!(true);
    }
    let default = match &raw["default"] {
        Value::Number(n) => Some(n.to_string()),
        other => owner_text(other, "default", 200, true)?.filter(|s| !s.is_empty()),
    };
    if let Some(default) = default {
        out["default"] = json!(field_value(&out, &default)?);
    }
    Ok(out)
}

fn parse_choices(raw: &Value) -> LtgResult<Vec<Value>> {
    let list = raw.as_array().filter(|c| (1..=MAX_CHOICES).contains(&c.len()));
    let list = list.ok_or_else(|| invalid(format!("choices (1 to {MAX_CHOICES}, each a label or an object with label)")))?;
    let mut out: Vec<Value> = Vec::new();
    for raw in list {
        let raw = if raw.is_string() { json!({"label": raw}) } else { raw.clone() };
        known_keys(&raw, "choice", &["label", "recommended", "keeps_open", "fields", "total"])?;
        let label = need(&raw["label"], "choice label", 40)?;
        if out.iter().any(|c| c["label"] == label.as_str()) {
            return Err(invalid(format!("duplicate choice {label}")));
        }
        let mut choice = json!({"label": label});
        for key in ["recommended", "keeps_open"] {
            if raw[key] == true {
                choice[key] = json!(true);
            }
        }
        if let Some(fields) = raw["fields"].as_array().filter(|f| !f.is_empty()) {
            if fields.len() > MAX_FIELDS {
                return Err(invalid(format!("at most {MAX_FIELDS} fields")));
            }
            let fields = fields.iter().map(parse_field).collect::<LtgResult<Vec<_>>>()?;
            for (i, f) in fields.iter().enumerate() {
                if fields[..i].iter().any(|g| g["name"] == f["name"]) {
                    return Err(invalid(format!("duplicate field {}", f["name"])));
                }
            }
            choice["fields"] = json!(fields);
        }
        if !raw["total"].is_null() {
            let numbers = choice["fields"].as_array().is_some_and(|f| f.iter().any(|f| f["type"] == "number"));
            if !raw["total"].is_number() || !numbers {
                return Err(invalid("total must be a number and needs number fields to add up"));
            }
            choice["total"] = raw["total"].clone();
        }
        out.push(choice);
    }
    if out.iter().filter(|c| c["recommended"] == true).count() > 1 {
        return Err(invalid("recommend at most one choice"));
    }
    Ok(out)
}

/// `raw` as a number: accepts full-width digits, thousands separators and a trailing unit.
fn number(raw: &str, unit: &str) -> Option<f64> {
    let narrow: String = raw
        .chars()
        .filter_map(|c| match c {
            '０'..='９' => char::from_digit(c as u32 - '０' as u32, 10),
            '．' => Some('.'),
            '－' | '−' => Some('-'),
            ',' | '，' => None,
            _ if c.is_whitespace() => None,
            _ => Some(c),
        })
        .collect();
    let digits = narrow.strip_suffix(unit).unwrap_or(&narrow);
    let body = digits.strip_prefix('-').unwrap_or(digits);
    if body.is_empty() || !body.bytes().all(|b| b.is_ascii_digit() || b == b'.') {
        return None;
    }
    digits.parse::<f64>().ok().filter(|n| n.is_finite())
}

/// Canonical form of one entered value.
fn field_value(field: &Value, raw: &str) -> LtgResult<String> {
    let (name, raw) = (field["name"].as_str().unwrap_or_default(), raw.trim());
    let bad = |what: &str| invalid(format!("{name}: {what}"));
    if raw.is_empty() {
        return if field["optional"] == true { Ok(String::new()) } else { Err(bad("empty")) };
    }
    match field["type"].as_str() {
        Some("number") => {
            let n = number(raw, field["unit"].as_str().unwrap_or_default()).ok_or_else(|| bad("not a number"))?;
            Ok(n.to_string())
        }
        Some("select") if !field["options"].as_array().is_some_and(|o| o.iter().any(|o| o == raw)) => {
            Err(bad("not one of the options"))
        }
        Some("date") if reminder::parse_datetime(&format!("{raw}T00:00"), reminder::Offset::Fixed(0)).is_none() => {
            Err(bad("use YYYY-MM-DD"))
        }
        _ if raw.chars().count() > 1_000 => Err(bad("too long")),
        _ => Ok(raw.to_owned()),
    }
}

/// Local date or date-time, or a duration from now. A bare date means the end of that day.
fn due_arg(args: &Value, now: u64) -> LtgResult<Option<Option<String>>> {
    let raw = match &args["due"] {
        Value::Null => return Ok(None),
        Value::String(s) => s.trim(),
        _ => return Err(invalid("due")),
    };
    if raw.is_empty() || raw == "none" {
        return Ok(Some(None));
    }
    let local = reminder::Offset::Local;
    let at = if raw.len() == 10 {
        reminder::parse_datetime(&format!("{raw}T23:59"), local)
    } else {
        reminder::parse_duration(raw).map(|d| now + d).or_else(|| reminder::parse_datetime(raw, local))
    };
    let at = at.ok_or_else(|| invalid("due (YYYY-MM-DD, YYYY-MM-DDTHH:MM[±HH:MM] or a duration such as 6h)"))?;
    Ok(Some(Some(common::epoch_secs_to_iso(at))))
}

/// Apply the content arguments of add/update. Returns whether anything the owner sees changed.
fn fill(a: &mut Ask, args: &Value, now: u64) -> LtgResult<bool> {
    let content = |a: &Ask| json!([a.title, a.question, a.detail, a.blocks, a.impact, a.choices, a.due_at]);
    let before = content(a);
    if !args["title"].is_null() {
        a.title = need(&args["title"], "title", 40)?;
    }
    if !args["question"].is_null() {
        a.question = need(&args["question"], "question", 200)?;
    }
    if let Some(detail) = owner_text(&args["detail"], "detail", 1_500, false)? {
        a.detail = Some(detail).filter(|s| !s.is_empty());
    }
    if let Some(blocks) = owner_text(&args["blocks"], "blocks", 200, true)? {
        a.blocks = Some(blocks).filter(|s| !s.is_empty());
    }
    match args["impact"].as_str() {
        Some(i @ ("none" | "part" | "all")) => a.impact = i.to_owned(),
        None if args["impact"].is_null() => {}
        _ => return Err(invalid("impact (none|part|all)")),
    }
    if !args["choices"].is_null() {
        a.choices = parse_choices(&args["choices"])?;
    }
    if let Some(due) = due_arg(args, now)? {
        a.due_at = due;
    }
    Ok(before != content(a))
}

// ---- Reading what the owner sent -------------------------------------------------------------

/// One answered request inside a form message.
#[derive(Debug, PartialEq)]
struct Item {
    id: String,
    rev: Option<i64>,
    head: String,
    lines: Vec<String>,
}

impl Item {
    fn undecided(&self) -> bool {
        UNDECIDED.iter().any(|m| self.head.ends_with(m))
    }
}

const NOTE_MARKS: [&str; 2] = ["補足：", "Note:"];
const UNDECIDED: [&str; 2] = ["（未選択）", "(no choice)"];
const CHECK_MARKS: [&str; 2] = ["確認番号 ", "Check "];

/// Split a form message into `[q0001/2] title：choice` items and its trailing check code.
fn parse_form(text: &str) -> (Vec<Item>, Option<String>) {
    let mut items: Vec<Item> = Vec::new();
    let mut check = None;
    for line in text.lines() {
        // Note lines are indented, so only a line that starts with the tag opens an item.
        if let Some((tag, head)) = line.strip_prefix("[q").and_then(|rest| rest.split_once("] ")) {
            let (digits, rev) = tag.split_once('/').map_or((tag, None), |(d, r)| (d, r.parse().ok()));
            if !digits.is_empty() && digits.bytes().all(|b| b.is_ascii_digit()) {
                items.push(Item { id: format!("q{digits}"), rev, head: head.trim().to_owned(), lines: Vec::new() });
                continue;
            }
        }
        if let Some(code) = CHECK_MARKS.iter().find_map(|m| line.strip_prefix(m)) {
            check = Some(code.trim().to_ascii_lowercase());
        } else if let Some(item) = items.last_mut() {
            item.lines.push(line.to_owned());
        }
    }
    (items, check)
}

/// FNV-1a over the message without whitespace or its check line. It catches a relay that altered
/// the owner's words or amounts; `asks.html` computes the same code.
fn check_code(text: &str) -> String {
    let mut hash = 0x811c_9dc5_u32;
    for line in text.lines().filter(|l| !CHECK_MARKS.iter().any(|m| l.starts_with(m))) {
        for unit in line.encode_utf16() {
            let blank = char::from_u32(unit as u32).is_some_and(|c| c.is_whitespace() || c == '\u{feff}');
            if !blank {
                hash = (hash ^ unit as u32).wrapping_mul(0x0100_0193);
            }
        }
    }
    format!("{hash:08x}")
}

struct Reply {
    choice: Option<String>,
    values: Map<String, Value>,
    note: Option<String>,
}

fn check_values(choice: &Value, entered: impl Fn(&str) -> Option<String>) -> LtgResult<Map<String, Value>> {
    let mut values = Map::new();
    let mut sum = 0.0;
    for field in choice["fields"].as_array().into_iter().flatten() {
        let name = field["name"].as_str().unwrap_or_default();
        let value = field_value(field, &entered(name).unwrap_or_default())?;
        if field["type"] == "number" {
            sum += value.parse::<f64>().unwrap_or_default();
        }
        if !value.is_empty() {
            values.insert(name.to_owned(), json!(value));
        }
    }
    if let Some(total) = choice["total"].as_f64().filter(|t| (t - sum).abs() > 1e-6) {
        return Err(invalid(format!("the amounts add up to {sum}, not {total}")));
    }
    Ok(values)
}

fn read_item(ask: &Ask, item: &Item) -> LtgResult<Reply> {
    let choice = ask
        .choices
        .iter()
        .filter(|c| {
            let before = item.head.strip_suffix(c["label"].as_str().unwrap_or_default());
            before.is_some_and(|h| h.ends_with('：') || h.ends_with(": "))
        })
        .max_by_key(|c| c["label"].as_str().map_or(0, str::len));
    if choice.is_none() && !item.undecided() {
        return Err(invalid("unknown choice"));
    }
    let start = item.lines.iter().position(|l| NOTE_MARKS.iter().any(|m| l.trim_start().starts_with(m)));
    let note = start.map(|i| {
        let text = item.lines[i..].iter().map(|l| l.trim()).collect::<Vec<_>>().join("\n");
        NOTE_MARKS.iter().find_map(|m| text.strip_prefix(m)).unwrap_or(&text).trim().to_owned()
    });
    let body = &item.lines[..start.unwrap_or(item.lines.len())];
    let values = match choice {
        Some(c) => check_values(c, |name| {
            body.iter().find_map(|l| {
                let rest = l.trim().strip_prefix(name)?;
                rest.strip_prefix('：').or_else(|| rest.strip_prefix(':')).map(|v| v.trim().to_owned())
            })
        })?,
        None => Map::new(),
    };
    let choice = choice.and_then(|c| c["label"].as_str()).map(str::to_owned);
    Ok(Reply { choice, values, note: note.filter(|n| !n.is_empty()) })
}

/// One entry of `answers`: the relay's reading of a message the owner typed freely.
fn read_answer(ask: &Ask, raw: &Value) -> LtgResult<Reply> {
    let label = raw["choice"].as_str().map(str::trim).filter(|s| !s.is_empty());
    let mut values = Map::new();
    if let Some(label) = label {
        let choice = ask.choices.iter().find(|c| c["label"] == label).ok_or_else(|| {
            let labels: Vec<_> = ask.choices.iter().filter_map(|c| c["label"].as_str()).collect();
            invalid(format!("choice must be one of: {}", labels.join(" | ")))
        })?;
        values = check_values(choice, |name| match &raw["values"][name] {
            Value::String(s) => Some(s.clone()),
            Value::Number(n) => Some(n.to_string()),
            _ => None,
        })?;
    }
    let note = raw["note"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned);
    Ok(Reply { choice: label.map(str::to_owned), values, note })
}

// ---- What the inbox thread and the driver see -------------------------------------------------

struct Inbox {
    thread: Option<String>,
    ja: bool,
    label: String,
}

fn has_japanese(text: &str) -> bool {
    text.chars().any(|c| matches!(c, '\u{3040}'..='\u{30ff}' | '\u{4e00}'..='\u{9fff}'))
}

fn inbox(conn: &Connection, root: &Path) -> LtgResult<Inbox> {
    let bound = db::get_meta(conn, INBOX)?.unwrap_or_default();
    let ja = match bound["lang"].as_str() {
        Some(lang) => lang == "ja",
        None => select(conn, "ORDER BY created_at DESC, id DESC LIMIT 1")?.first().is_some_and(|a| has_japanese(&a.question)),
    };
    let label = bound["label"].as_str().map(str::to_owned);
    let label = label.unwrap_or_else(|| root.file_name().unwrap_or_default().to_string_lossy().into_owned());
    Ok(Inbox { thread: bound["thread_id"].as_str().map(str::to_owned), ja, label })
}

/// Whether `thread` is the bound owner inbox, which must never act as a driver.
pub fn is_inbox(conn: &Connection, thread: Option<&str>) -> LtgResult<bool> {
    let bound = db::get_meta(conn, INBOX)?.unwrap_or_default();
    Ok(thread.is_some() && bound["thread_id"].as_str() == thread)
}

/// Local month/day of a stored UTC time.
fn short_date(iso: &str) -> String {
    let Some(at) = common::parse_iso_to_epoch_secs(iso) else { return "?".into() };
    let local = at as i64 + reminder::local_offset_minutes() as i64 * 60;
    let (_, month, day) = common::civil_from_days(local.div_euclid(86_400));
    format!("{month}/{day}")
}

impl Inbox {
    fn say(&self, ja: impl Into<String>, en: impl Into<String>) -> String {
        if self.ja { ja.into() } else { en.into() }
    }

    /// Thread name with the status first, because phone lists cut long titles from the end.
    fn title(&self, open: &[Ask]) -> String {
        let (n, label) = (open.len(), &self.label);
        if n == 0 {
            return self.say(format!("🟢 対応なし｜{label}"), format!("🟢 Nothing needed | {label}"));
        }
        let mut facts = Vec::new();
        if let Some(due) = open.iter().filter_map(|a| a.due_at.as_deref()).min() {
            let day = short_date(due);
            facts.push(self.say(format!("{day}まで"), format!("by {day}")));
        }
        if open.iter().any(|a| a.impact == "all") {
            facts.push(self.say("停止中", "stopped"));
        }
        let facts = if facts.is_empty() {
            String::new()
        } else {
            self.say(format!("（{}）", facts.join("・")), format!(" ({})", facts.join(", ")))
        };
        self.say(format!("🔴 要対応{n}件{facts}｜{label}"), format!("🔴 {n} need you{facts} | {label}"))
    }

    /// The same requests as plain text, for notifications and clients that cannot show the form.
    fn message(&self, open: &[Ask]) -> String {
        let Some(first) = open.first().and_then(|a| a.choices[0]["label"].as_str()) else {
            return self.say("対応が必要な依頼はありません。", "Nothing needs you right now.");
        };
        let lines = open.iter().enumerate().map(|(i, a)| {
            let labels = a.choices.iter().filter_map(|c| {
                let label = c["label"].as_str()?;
                Some(if c["recommended"] == true { self.say(format!("{label}（推奨）"), format!("{label} (recommended)")) } else { label.to_owned() })
            });
            let labels = labels.collect::<Vec<_>>().join(if self.ja { "／" } else { " / " });
            let due = a.due_at.as_deref().map(short_date);
            let due = due.map(|d| self.say(format!("（{d}まで）"), format!(" (by {d})"))).unwrap_or_default();
            format!("{}. {}{due}\n   {labels}", i + 1, a.question)
        });
        let (n, lines) = (open.len(), lines.collect::<Vec<_>>().join("\n"));
        self.say(
            format!("対応が必要な依頼が{n}件あります。上の画面で回答できます。\n\n{lines}\n\n画面が出ないときは「1は{first}」のように返信してください。"),
            format!("{n} request(s) need you. Answer in the form above.\n\n{lines}\n\nIf no form appears, reply like \"1: {first}\"."),
        )
    }

    /// Arguments of the `t3_thread_send` that makes the inbox thread show the current requests.
    fn refresh(&self) -> Option<Value> {
        // Name the thread: an agent does not know its own id and would pass the sender's.
        self.thread.as_ref().map(|t| {
            json!({"threadId": t, "mode": "queue", "freshContext": true, "message": format!(
                "ltg inbox: call ltg_inbox with cwd=<this checkout> and thread_id={t}, then follow its next. Do no project work here.")})
        })
    }
}

impl Ask {
    fn last_reply(&self) -> Value {
        self.replies.last().cloned().unwrap_or_default()
    }

    /// Everything the form needs to show one request.
    fn form_json(&self) -> Value {
        json!({"id": self.id, "rev": self.rev, "title": self.title, "question": self.question, "detail": self.detail,
            "blocks": self.blocks, "impact": self.impact, "choices": self.choices, "due_at": self.due_at,
            "asked_at": self.created_at, "last_reply": self.last_reply()})
    }

    fn full_json(&self) -> Value {
        let mut out = self.form_json();
        out["status"] = json!(self.status);
        out["unread"] = json!(self.unread);
        out["note"] = json!(self.note);
        out["thread_id"] = json!(self.thread_id);
        out["updated_at"] = json!(self.updated_at);
        out
    }

    fn summary(&self) -> String {
        let due = self.due_at.as_deref().map(|d| format!(" · due {}", short_date(d))).unwrap_or_default();
        format!("{} {}{due}", self.id, self.title)
    }
}

fn stamp(conn: &Connection, key: &str) -> LtgResult<u64> {
    Ok(db::get_meta(conn, key)?.and_then(|v| v.as_u64()).unwrap_or_default())
}

/// Whether the inbox thread needs another refresh: a change it never showed, or a deadline coming up.
fn needs_refresh(open: &[Ask], changed: u64, shown: u64, now: u64) -> bool {
    let missed = changed > shown && now.saturating_sub(changed) > REFRESH_SLACK;
    missed
        || open
            .iter()
            .filter_map(|a| common::parse_iso_to_epoch_secs(a.due_at.as_deref()?))
            .any(|due| due <= now + DUE_SOON && shown + DUE_SOON < due)
}

#[derive(Default)]
pub struct WakeView {
    pub lines: Vec<String>,
    pub flags: Vec<String>,
    /// None when there is nothing to report.
    pub json: Option<Value>,
}

pub fn wake_view(conn: &Connection, root: &Path, now: u64) -> LtgResult<WakeView> {
    let (open, answers) = (open(conn)?, unread(conn)?);
    let mut view = WakeView::default();
    if open.is_empty() && answers.is_empty() {
        return Ok(view);
    }
    for a in &answers {
        let reply = a.last_reply();
        view.lines.push(format!("ANSWERED {} {}: {}", a.id, a.title, reply["choice"].as_str().unwrap_or("(see note)")));
    }
    view.lines.extend(open.iter().filter(|a| !a.unread).map(Ask::summary));
    if !answers.is_empty() {
        view.flags.push(format!("OWNER_ANSWERED {}", answers.len()));
    }
    if !open.is_empty() {
        view.flags.push(format!("ASKS_OPEN {}", open.len()));
    }
    let inbox = inbox(conn, root)?;
    let mut out = json!({
        "answers": answers.iter().map(|a| json!({"id": a.id, "title": a.title, "question": a.question, "detail": a.detail, "reply": a.last_reply()})).collect::<Vec<_>>(),
        "open": open.iter().map(|a| json!({"id": a.id, "title": a.title, "impact": a.impact, "due_at": a.due_at, "asked_at": a.created_at})).collect::<Vec<_>>(),
        "inbox_thread": inbox.thread,
    });
    if needs_refresh(&open, stamp(conn, CHANGED)?, stamp(conn, SHOWN)?, now)
        && let Some(args) = inbox.refresh()
    {
        out["notify"] = args;
    }
    view.json = Some(out);
    Ok(view)
}

/// A blocker named only in the frontier is one the owner never sees.
pub fn frontier_hint(conn: &Connection, text: &str) -> LtgResult<Option<&'static str>> {
    const SIGNS: [&str; 12] = [
        "human-only", "human only", "owner decision", "owner approval", "owner action", "user decision", "user approval",
        "waiting on owner", "waiting for owner", "人間", "ユーザー", "オーナー",
    ];
    let lower = text.to_lowercase();
    if !SIGNS.iter().any(|s| lower.contains(s)) || !open(conn)?.is_empty() {
        return Ok(None);
    }
    Ok(Some("This frontier seems to name something only the owner can do, but no owner request is open. If so, register it with ltg_ask(action=add) so the owner sees it."))
}

// ---- Tools -----------------------------------------------------------------------------------

/// `ltg_inbox`: the open requests, shown to the owner as a form.
pub fn show(conn: &Connection, root: &Path, args: &Value) -> LtgResult<Value> {
    let (open, inbox, now) = (open(conn)?, inbox(conn, root)?, common::unix_now_secs());
    let thread = args["thread_id"].as_str();
    if thread.is_some() && thread == inbox.thread.as_deref() {
        db::set_meta(conn, SHOWN, &json!(now))?;
    }
    let recent = select(conn, "WHERE status IN ('answered','done') AND replies_json <> '[]' ORDER BY updated_at DESC, id DESC LIMIT 3")?;
    let next = match inbox.thread.as_deref() {
        None => "No owner inbox is bound. If the owner wants this thread to be it, call ltg_ask(action=bind, thread_id=<this thread>, lang=ja|en), then ltg_inbox again.".into(),
        Some(id) if thread.is_none_or(|t| t == id) => format!("1. t3_thread_update(action=rename, title=<thread_title>). 2. Reply with `message` exactly as written and end the turn. Do no project work here and never answer for the owner. When the owner replies, call ltg_ask(action=answer, cwd=<the same cwd>, thread_id={id}, text=<their whole message, copied exactly>) and follow its next."),
        Some(id) => format!("The owner inbox is thread {id}, not the thread_id you passed. If you are in the inbox, call ltg_inbox again with thread_id={id}. Otherwise the owner can answer here too: record it with ltg_ask(action=answer, cwd=<the same cwd>, thread_id=<the thread where they wrote>, text=<their whole message, copied exactly>)."),
    };
    Ok(json!({"ok": true, "cwd": args["cwd"], "project": inbox.label, "lang": if inbox.ja { "ja" } else { "en" },
        "generated_at": common::epoch_secs_to_iso(now), "open": open.iter().map(Ask::form_json).collect::<Vec<_>>(),
        "recent": recent.iter().map(|a| json!({"id": a.id, "title": a.title, "reply": a.last_reply(), "handled": a.status == "done"})).collect::<Vec<_>>(),
        "thread_title": inbox.title(&open), "message": inbox.message(&open), "next": next}))
}

fn ids_arg(args: &Value) -> LtgResult<Vec<String>> {
    let ids: Vec<String> = match (&args["id"], &args["ids"]) {
        (Value::String(id), _) => vec![id.clone()],
        (_, Value::Array(ids)) => ids.iter().filter_map(Value::as_str).map(str::to_owned).collect(),
        _ => Vec::new(),
    };
    if ids.is_empty() { Err(invalid("missing id")) } else { Ok(ids) }
}

/// Result of a change the owner has to see.
fn changed(tx: &Connection, root: &Path, asks: &[Ask], now: u64) -> LtgResult<Value> {
    db::set_meta(tx, CHANGED, &json!(now))?;
    let mut out = json!({"ok": true, "asks": asks.iter().map(Ask::full_json).collect::<Vec<_>>()});
    if let Some(args) = inbox(tx, root)?.refresh() {
        out["notify"] = args;
        out["next"] = json!("After your last ltg_ask change this turn, call t3_thread_send once with notify so the owner sees it. Then keep working on everything this does not block.");
    } else {
        out["next"] = json!("No owner inbox thread is bound, so the owner will not see this yet. State the request in your reply too, and suggest setting one up: a separate thread in this project where they ask for `ltg inbox`.");
    }
    Ok(out)
}

/// Where and when the owner wrote a reply.
struct Source<'a> {
    text: &'a str,
    thread: &'a str,
    /// Newest human message in that thread; None when T3's database cannot be read.
    message: Option<(String, u64)>,
}

/// Record what the owner decided on one request.
fn record(tx: &Connection, ask: &mut Ask, reply: Reply, from: &Source<'_>, now: &str) -> LtgResult<()> {
    if reply.choice.is_none() && reply.note.is_none() {
        return Err(invalid("neither a choice nor a note"));
    }
    if ask.status == "withdrawn" {
        return Err(invalid("this request was withdrawn"));
    }
    if let Some((id, at)) = &from.message {
        if ask.last_reply()["message_id"] == id.as_str() {
            return Ok(()); // A retried relay of the same message.
        }
        if common::parse_iso_to_epoch_secs(&ask.asked_at).is_some_and(|asked| *at < asked) {
            return Err(invalid("the owner has not written since this request last changed; show it again and wait for their reply"));
        }
    }
    let keeps_open = reply.choice.as_ref().is_some_and(|l| ask.choices.iter().any(|c| c["label"] == l.as_str() && c["keeps_open"] == true));
    let kind = match reply.choice {
        None => "question",
        Some(_) if keeps_open => "later",
        Some(_) => "answer",
    };
    let clean = redact::redact_text;
    let values: Map<String, Value> =
        reply.values.into_iter().map(|(k, v)| (k, json!(clean(v.as_str().unwrap_or_default())))).collect();
    ask.replies.push(json!({"at": now, "kind": kind, "choice": reply.choice, "values": values,
        "note": reply.note.as_deref().map(clean), "text": clean(from.text), "thread_id": from.thread,
        "message_id": from.message.as_ref().map(|m| &m.0), "verified": from.message.is_some()}));
    let extra = ask.replies.len().saturating_sub(MAX_REPLIES);
    ask.replies.drain(..extra);
    ask.status = if kind == "answer" { "answered" } else { "open" }.into();
    ask.unread = true;
    ask.updated_at = now.to_owned();
    save(tx, ask)
}

fn answer(tx: &Connection, root: &Path, driver: Option<&str>, args: &Value, now: u64) -> LtgResult<Value> {
    let text = args["text"].as_str().filter(|s| !s.trim().is_empty() && s.len() <= 20_000);
    let text = text.ok_or_else(|| invalid("text (the owner's whole message, copied exactly)"))?;
    let thread = args["thread_id"].as_str().filter(|s| guard::valid(s));
    let thread = thread.ok_or_else(|| invalid("thread_id (the thread where the owner wrote it)"))?;
    // Relays mix up thread ids, so also look in the inbox and take the thread where the owner wrote last.
    let inbox_thread = inbox(tx, root)?.thread;
    let threads = [Some(thread), inbox_thread.as_deref()];
    let written: Result<Vec<_>, _> = threads.into_iter().flatten().map(|t| guard::last_human_message(t).map(|m| (t, m))).collect();
    let (thread, message) = match written {
        Err(_) => (thread, None),
        Ok(found) => {
            let newest = found.into_iter().filter_map(|(t, m)| m.map(|m| (t, m))).max_by_key(|(_, m)| m.1);
            let (t, m) = newest.ok_or_else(|| LtgError::new("no_owner_message", "the owner has not written in this thread; never answer for them"))?;
            (t, Some(m))
        }
    };
    let (items, check) = parse_form(text);
    if !items.is_empty() && check.as_deref() != Some(check_code(text).as_str()) {
        return Err(LtgError::new("altered_text", "text differs from what the owner sent; copy their message again character for character, including its last line"));
    }
    let answers = args["answers"].as_array().map(Vec::as_slice).unwrap_or_default();
    if items.is_empty() && answers.is_empty() {
        return Err(invalid("this message did not come from the form, so also pass answers=[{id, choice, values, note}] for what the owner clearly meant. If it is ambiguous, ask them instead of guessing"));
    }
    let iso = common::epoch_secs_to_iso(now);
    let from = Source { text, thread, message };
    let mut results: Vec<(String, LtgResult<Ask>)> = Vec::new();
    for item in &items {
        let result = existing(tx, &item.id).and_then(|mut ask| {
            // A question still makes sense after the request changed; a decision does not.
            if item.rev != Some(ask.rev) && !item.undecided() {
                return Err(invalid("this request changed after the form was shown; the owner needs to see it again"));
            }
            let reply = read_item(&ask, item)?;
            let words = std::iter::once(&item.head).chain(&item.lines).map(|l| l.trim_end()).collect::<Vec<_>>().join("\n");
            record(tx, &mut ask, reply, &Source { text: &words, thread, message: from.message.clone() }, &iso)?;
            Ok(ask)
        });
        results.push((item.id.clone(), result));
    }
    for raw in answers.iter().filter(|_| items.is_empty()) {
        let id = raw["id"].as_str().unwrap_or_default();
        let result = existing(tx, id).and_then(|mut ask| {
            let reply = read_answer(&ask, raw)?;
            record(tx, &mut ask, reply, &from, &iso)?;
            Ok(ask)
        });
        results.push((id.to_owned(), result));
    }
    let (mut recorded, mut rejected) = (Vec::new(), Vec::new());
    for (id, result) in results {
        match result {
            Ok(ask) => recorded.push(ask),
            Err(e) if matches!(e.code, "invalid_arguments" | "not_found") => rejected.push(json!({"id": id, "reason": e.message})),
            Err(e) => return Err(e),
        }
    }
    after_answer(tx, root, driver, thread, &recorded, rejected, now)
}

/// Tell the relay how to hand the answers over and what to show next.
fn after_answer(tx: &Connection, root: &Path, driver: Option<&str>, thread: &str, recorded: &[Ask], rejected: Vec<Value>, now: u64) -> LtgResult<Value> {
    let (left, inbox) = (open(tx)?, inbox(tx, root)?);
    let mut steps = Vec::new();
    let mut out = json!({"ok": rejected.is_empty(), "open": left.len(), "thread_title": inbox.title(&left),
        "recorded": recorded.iter().map(|a| json!({"id": a.id, "title": a.title, "status": a.status, "reply": a.last_reply()})).collect::<Vec<_>>()});
    if !recorded.is_empty() {
        db::set_meta(tx, CHANGED, &json!(now))?;
    }
    let target = driver.or_else(|| recorded.first()?.thread_id.as_deref()).filter(|t| *t != thread && !recorded.is_empty());
    if let Some(target) = target {
        let ids = recorded.iter().map(|a| a.id.as_str()).collect::<Vec<_>>().join(", ");
        out["deliver"] = json!({"threadId": target, "mode": "auto",
            "message": format!("ltg wake: the owner replied to {ids}. Their words are in ltg_wake asks.answers. Act on them, then ltg_ask(action=ack). If ltg_wake returns no asks, this session still runs an ltg older than 2.8: read them with `ltg ask list --json` and close each with `ltg ask ack <id> --file <json with note>`.")});
        steps.push("Call t3_thread_send with deliver.");
    }
    if !rejected.is_empty() {
        out["rejected"] = json!(rejected);
        steps.push("Tell the owner in one line which replies were not accepted and why.");
    }
    if inbox.thread.as_deref() != Some(thread) {
        steps.push("Act on the recorded replies, then ltg_ask(action=ack, id, note).");
        if let Some(args) = inbox.refresh() {
            out["notify"] = args;
            steps.push("Call t3_thread_send once with notify to refresh the owner inbox.");
        }
    } else if left.is_empty() && rejected.is_empty() {
        db::set_meta(tx, SHOWN, &json!(now))?;
        out["message"] = json!(inbox.say(
            "回答を受け取り、担当のスレッドへ渡しました。ほかに対応が必要な依頼はありません。",
            "Your answers are recorded and passed on. Nothing else needs you.",
        ));
        steps.push("t3_thread_update(action=rename, title=<thread_title>). Then reply with `message` exactly and end the turn.");
    } else {
        steps.push("Call ltg_inbox with the same cwd and thread_id to show what is still open and follow its next.");
    }
    out["next"] = json!(steps.join(" "));
    Ok(out)
}

/// `ltg_ask` entry point. `driver` is the enrolled main thread, if any.
pub fn handle(conn: &mut Connection, root: &Path, driver: Option<&str>, args: &Value) -> LtgResult<Value> {
    let action = args["action"].as_str().unwrap_or("list");
    let now = common::unix_now_secs();
    let iso = common::epoch_secs_to_iso(now);
    if action == "list" {
        let asks = if args["include_closed"] == true {
            select(conn, "ORDER BY created_at DESC, id DESC LIMIT 50")?
        } else {
            select(conn, "WHERE status = 'open' OR unread = 1 ORDER BY due_at IS NULL, due_at, id")?
        };
        let inbox = inbox(conn, root)?;
        return Ok(json!({"ok": true, "inbox_thread": inbox.thread, "thread_title": inbox.title(&open(conn)?),
            "asks": asks.iter().map(Ask::full_json).collect::<Vec<_>>()}));
    }
    db::with_immediate_tx(conn, |tx| match action {
        "add" => {
            let mut ask = Ask {
                id: String::new(), title: String::new(), question: String::new(), detail: None, blocks: None,
                impact: "part".into(), choices: Vec::new(), due_at: None,
                thread_id: args["thread_id"].as_str().filter(|s| guard::valid(s)).map(str::to_owned),
                status: "open".into(), unread: false, rev: 1, replies: Vec::new(), note: None,
                asked_at: iso.clone(), created_at: iso.clone(), updated_at: iso.clone(),
            };
            for key in ["title", "question", "choices"] {
                if args[key].is_null() {
                    return Err(invalid(format!("missing {key}")));
                }
            }
            fill(&mut ask, args, now)?;
            if let Some(same) = open(tx)?.iter().find(|a| a.title == ask.title) {
                return Err(LtgError::new("already_exists", format!("{} already asks this; use action=update", same.id)));
            }
            ask.id = db::next_seq_id(tx, "q")?;
            save(tx, &ask)?;
            changed(tx, root, &[ask], now)
        }
        "update" => {
            let mut ask = existing(tx, &ids_arg(args)?[0])?;
            let different = fill(&mut ask, args, now)?;
            if !different && ask.status == "open" && !ask.unread {
                return Ok(json!({"ok": true, "unchanged": true, "asks": [ask.full_json()]}));
            }
            if different {
                ask.rev += 1;
                ask.asked_at = iso.clone();
            }
            (ask.status, ask.unread, ask.updated_at) = ("open".into(), false, iso.clone());
            save(tx, &ask)?;
            changed(tx, root, &[ask], now)
        }
        "ack" => {
            let note = note_arg(args, "what you did with the reply")?;
            let mut asks = Vec::new();
            for id in ids_arg(args)? {
                let mut ask = existing(tx, &id)?;
                if !ask.unread {
                    return Err(invalid(format!("{id} has no unread reply")));
                }
                if ask.status == "answered" {
                    ask.status = "done".into();
                }
                (ask.unread, ask.note, ask.updated_at) = (false, Some(note.clone()), iso.clone());
                save(tx, &ask)?;
                asks.push(ask.full_json());
            }
            Ok(json!({"ok": true, "asks": asks}))
        }
        "withdraw" => {
            let note = note_arg(args, "why the owner no longer needs to answer")?;
            let mut asks = Vec::new();
            for id in ids_arg(args)? {
                let mut ask = existing(tx, &id)?;
                (ask.status, ask.unread, ask.note, ask.updated_at) = ("withdrawn".into(), false, Some(note.clone()), iso.clone());
                save(tx, &ask)?;
                asks.push(ask);
            }
            changed(tx, root, &asks, now)
        }
        "answer" => answer(tx, root, driver, args, now),
        "bind" => {
            let thread = args["thread_id"].as_str().filter(|s| guard::valid(s)).ok_or_else(|| invalid("thread_id"))?;
            if driver == Some(thread) {
                return Err(invalid("the main driver thread cannot be the owner inbox"));
            }
            let mut bound = db::get_meta(tx, INBOX)?.filter(Value::is_object).unwrap_or_else(|| json!({}));
            bound["thread_id"] = json!(thread);
            match args["lang"].as_str() {
                Some(lang @ ("ja" | "en")) => bound["lang"] = json!(lang),
                None if args["lang"].is_null() => {}
                _ => return Err(invalid("lang (ja|en)")),
            }
            if let Some(label) = owner_text(&args["label"], "label", 40, true)?.filter(|s| !s.is_empty()) {
                bound["label"] = json!(label);
            }
            db::set_meta(tx, INBOX, &bound)?;
            Ok(json!({"ok": true, "owner_inbox": bound, "thread_title": inbox(tx, root)?.title(&open(tx)?)}))
        }
        _ => Err(invalid("action (list|add|update|answer|ack|withdraw|bind)")),
    })
}

/// Text table for `ltg ask list`.
pub fn format_list(result: &Value) -> String {
    let mut out = format!("{}\n", result["thread_title"].as_str().unwrap_or_default());
    for a in result["asks"].as_array().into_iter().flatten() {
        let text = |key: &str| a[key].as_str().unwrap_or_default();
        let unread = if a["unread"] == true { ", unread reply" } else { "" };
        let due = a["due_at"].as_str().map(|d| format!(" · due {}", short_date(d))).unwrap_or_default();
        out.push_str(&format!("{} [{}{unread}] {}{due}\n    {}\n", text("id"), text("status"), text("title"), text("question")));
        let last = &a["last_reply"];
        if last.is_object() {
            let (choice, note) = (last["choice"].as_str().unwrap_or("-"), last["note"].as_str().unwrap_or_default());
            out.push_str(&format!("    last reply: {choice} {note}\n"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask(id: &str, choices: Value) -> Ask {
        let at = "2026-12-22T00:00:00Z".to_owned();
        Ask {
            id: id.into(), title: "予算の配分".into(), question: "推奨案どおりにしますか".into(), detail: None, blocks: None,
            impact: "part".into(), choices: parse_choices(&choices).unwrap(), due_at: None, thread_id: None, status: "open".into(),
            unread: false, rev: 1, replies: Vec::new(), note: None, asked_at: at.clone(), created_at: at.clone(), updated_at: at,
        }
    }

    fn split() -> Value {
        json!([{"label":"承認","recommended":true},
            {"label":"金額を変える","total":300_000,"fields":[
                {"name":"口座A","type":"number","unit":"円","default":250_000},{"name":"口座B","type":"number","unit":"円"}]},
            {"label":"後でやる","keeps_open":true,"fields":[{"name":"時期","type":"select","options":["今夜","明日"]}]}])
    }

    // Produced by asks.html; the same text must give the same code on both sides.
    const FORM: &str = "回答（ltg）\n[q0001/1] 予算の配分：金額を変える\n  口座A：290,000円\n  口座B：10,000円\n  補足：来週また見直す。\n    [q0009/1] は別件\n[q0002/3] 本体1：承認：（未選択）\n  補足：どの本体ですか\n確認番号 ";

    #[test]
    fn form_messages_round_trip_with_amounts_and_notes() {
        let text = format!("{FORM}{}", check_code(FORM));
        let (items, check) = parse_form(&text);
        assert_eq!(items.len(), 2);
        assert_eq!(check.as_deref(), Some(check_code(&text).as_str()));
        assert_eq!((items[0].id.as_str(), items[0].rev), ("q0001", Some(1)));
        let reply = read_item(&ask("q0001", split()), &items[0]).unwrap();
        assert_eq!(reply.choice.as_deref(), Some("金額を変える"));
        assert_eq!(Value::Object(reply.values), json!({"口座A":"290000","口座B":"10000"}));
        assert_eq!(reply.note.as_deref(), Some("来週また見直す。\n[q0009/1] は別件"));
        assert!(items[1].undecided());
        let question = read_item(&ask("q0002", split()), &items[1]).unwrap();
        assert_eq!((question.choice, question.note.as_deref()), (None, Some("どの本体ですか")));
        // Whitespace may change on the way; words and amounts may not.
        assert_eq!(check_code(&text), check_code(&text.replace("  ", "\t")));
        assert_ne!(check_code(&text), check_code(&text.replace("10,000", "100,000")));
    }

    #[test]
    fn check_code_matches_the_form_script() {
        // Values from checkCode() in asks.html.
        assert_eq!(check_code("回答（ltg）\n[q0001/1] 予算の配分：承認"), "e9ed1859");
        assert_eq!(check_code(""), "811c9dc5");
    }

    #[test]
    fn values_are_validated_like_the_form() {
        let a = ask("q0001", split());
        let read = |raw: Value| read_answer(&a, &raw).map(|r| Value::Object(r.values)).map_err(|e| e.message);
        assert_eq!(read(json!({"choice":"承認"})).unwrap(), json!({}));
        assert_eq!(read(json!({"choice":"金額を変える","values":{"口座A":"２８０，０００円","口座B":20_000}})).unwrap(), json!({"口座A":"280000","口座B":"20000"}));
        assert!(read(json!({"choice":"金額を変える","values":{"口座A":1,"口座B":2}})).unwrap_err().contains("add up to 3"));
        assert!(read(json!({"choice":"金額を変える","values":{"口座A":300_000}})).unwrap_err().contains("口座B"));
        assert!(read(json!({"choice":"後でやる","values":{"時期":"来年"}})).is_err());
        assert!(read(json!({"choice":"承認します"})).unwrap_err().contains("承認 | 金額を変える"));
        for (raw, want) in [("-1.5", Some(-1.5)), ("１２", Some(12.0)), ("3円", Some(3.0)), ("", None), ("12a", None), ("1.2.3", None), ("inf", None)] {
            assert_eq!(number(raw, "円"), want, "{raw}");
        }
    }

    #[test]
    fn choices_reject_unusable_forms() {
        for bad in [
            json!([]),
            json!(["a", "a"]),
            json!(["1", "2", "3", "4", "5", "6", "7"]),
            json!([{"label":"a","recommended":true},{"label":"b","recommended":true}]),
            json!([{"label":"a","total":3}]),
            json!([{"label":"a","fields":[{"name":"x：y"}]}]),
            json!([{"label":"a","fields":[{"name":"x","type":"select"}]}]),
            json!([{"label":"a","fields":[{"name":"x","type":"number","default":"many"}]}]),
            json!([{"label":"a","colour":"red"}]),
        ] {
            assert!(parse_choices(&bad).is_err(), "{bad}");
        }
        assert_eq!(parse_choices(&json!(["済んだ"])).unwrap(), [json!({"label":"済んだ"})]);
    }

    #[test]
    fn thread_names_lead_with_whether_action_is_needed() {
        let mut inbox = Inbox { thread: None, ja: true, label: "alpha".into() };
        assert_eq!(inbox.title(&[]), "🟢 対応なし｜alpha");
        let mut a = ask("q0001", split());
        assert_eq!(inbox.title(&[a.clone()]), "🔴 要対応1件｜alpha");
        a.impact = "all".into();
        a.due_at = Some("2026-12-24T12:00:00Z".into());
        let day = short_date("2026-12-24T12:00:00Z");
        assert_eq!(inbox.title(&[a.clone(), a.clone()]), format!("🔴 要対応2件（{day}まで・停止中）｜alpha"));
        assert!(inbox.message(&[a.clone()]).contains("承認（推奨）／金額を変える／後でやる"));
        inbox.ja = false;
        assert_eq!(inbox.title(&[a]), format!("🔴 1 need you (by {day}, stopped) | alpha"));
    }

    #[test]
    fn inbox_is_refreshed_for_missed_changes_and_once_near_a_deadline() {
        let now = 1_000_000;
        assert!(!needs_refresh(&[], now - 60, 0, now), "the send may still be in flight");
        assert!(needs_refresh(&[], now - 3_600, 0, now));
        assert!(!needs_refresh(&[], now - 3_600, now - 3_500, now));
        let mut a = ask("q0001", split());
        a.due_at = Some(common::epoch_secs_to_iso(now + 3_600));
        assert!(needs_refresh(&[a.clone()], 1, now - 2 * DUE_SOON, now));
        assert!(!needs_refresh(&[a], 1, now - 7_200, now));
    }

    #[test]
    fn secrets_are_kept_out_of_requests() {
        assert!(owner_text(&json!("api_key=abcdef123456"), "detail", 100, false).is_err());
        assert_eq!(owner_text(&json!(" a\r\nb "), "detail", 100, false).unwrap().as_deref(), Some("a\nb"));
        assert!(owner_text(&json!("長".repeat(41)), "title", 40, true).is_err());
    }
}
