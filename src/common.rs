use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fmt;
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const DEFAULT_MODELS_TOML: &str = include_str!("../models.default.toml");
pub const SCHEMA_SQL: &str = include_str!("../schemas/ltg.sql");

#[derive(Debug)]
pub struct LtgError {
    pub code: &'static str,
    pub message: String,
}

impl LtgError {
    pub fn new(code: &'static str, msg: impl Into<String>) -> Self {
        Self {
            code,
            message: msg.into(),
        }
    }
}

impl fmt::Display for LtgError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code, self.message)
    }
}

impl std::error::Error for LtgError {}

impl From<std::io::Error> for LtgError {
    fn from(e: std::io::Error) -> Self {
        Self::new("io_error", e.to_string())
    }
}

impl From<rusqlite::Error> for LtgError {
    fn from(e: rusqlite::Error) -> Self {
        Self::new("sqlite_error", e.to_string())
    }
}

impl From<serde_json::Error> for LtgError {
    fn from(e: serde_json::Error) -> Self {
        Self::new("json_error", e.to_string())
    }
}

impl From<toml::de::Error> for LtgError {
    fn from(e: toml::de::Error) -> Self {
        Self::new("toml_error", e.to_string())
    }
}

pub type LtgResult<T> = Result<T, LtgError>;

pub fn is_valid_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

pub fn hex_encode(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(LUT[(b >> 4) as usize] as char);
        out.push(LUT[(b & 0x0f) as usize] as char);
    }
    out
}

pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    hex_encode(&h.finalize())
}

pub fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

pub fn unix_now_ms() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn epoch_secs_to_iso(secs: u64) -> String {
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let h = rem / 3600;
    let m = (rem % 3600) / 60;
    let s = rem % 60;
    let (y, mo, d) = civil_from_days(days);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{m:02}:{s:02}Z")
}

pub fn utc_now_iso() -> String {
    epoch_secs_to_iso(unix_now_secs())
}

pub fn utc_today_ymd() -> String {
    let iso = utc_now_iso();
    iso[..10].to_string()
}

/// Howard Hinnant's algorithm converting Unix epoch days to (year, month, day).
fn civil_from_days(z: i64) -> (i64, u32, u32) {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let m = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let y = y + if m <= 2 { 1 } else { 0 };
    (y, m, d)
}

/// Parse strict RFC3339 subset `YYYY-MM-DDTHH:MM:SSZ` (ignoring fractional seconds) into unix secs.
pub fn parse_iso_to_epoch_secs(s: &str) -> Option<u64> {
    let s = s.trim();
    if s.len() < 19 {
        return None;
    }
    let y: i64 = s.get(0..4)?.parse().ok()?;
    let mo: i64 = s.get(5..7)?.parse().ok()?;
    let d: i64 = s.get(8..10)?.parse().ok()?;
    let h: u64 = s.get(11..13)?.parse().ok()?;
    let mi: u64 = s.get(14..16)?.parse().ok()?;
    let sec: u64 = s.get(17..19)?.parse().ok()?;
    if !(1..=12).contains(&mo) || !(1..=31).contains(&d) || h > 23 || mi > 59 || sec > 60 {
        return None;
    }
    let days = days_from_civil(y, mo, d);
    if days < 0 {
        return None;
    }
    Some((days as u64) * 86_400 + h * 3600 + mi * 60 + sec.min(59))
}

pub fn valid_utc(s: &str) -> bool {
    parse_iso_to_epoch_secs(s).is_some_and(|t| epoch_secs_to_iso(t) == s)
}

fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = y - if m <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = m + if m > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe - 719_468
}

pub fn estimate_tokens(text: &str) -> usize {
    // Conservative byte-weighted heuristic covering ASCII + CJK text.
    let chars = text.chars().count();
    let bytes = text.len();
    bytes.div_ceil(3).max(chars.div_ceil(2))
}

pub fn ltg_home_dir() -> LtgResult<PathBuf> {
    if let Ok(custom) = std::env::var("LTG_HOME")
        && !custom.trim().is_empty()
    {
        return Ok(PathBuf::from(custom));
    }
    if let Ok(local) = std::env::var("LOCALAPPDATA")
        && !local.trim().is_empty()
    {
        return Ok(PathBuf::from(local).join("ltg"));
    }
    if let Ok(home) = std::env::var("USERPROFILE").or_else(|_| std::env::var("HOME"))
        && !home.trim().is_empty()
    {
        return Ok(PathBuf::from(home).join(".ltg"));
    }
    Err(LtgError::new(
        "no_home_dir",
        "Unable to determine LTG_HOME / LOCALAPPDATA / USERPROFILE",
    ))
}

pub fn default_t3_state_db() -> Option<PathBuf> {
    if let Ok(custom) = std::env::var("LTG_T3_STATE_DB")
        && !custom.trim().is_empty()
    {
        return Some(PathBuf::from(custom));
    }
    let home = std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()?;
    Some(PathBuf::from(home).join(".t3").join("userdata").join("statev2.sqlite"))
}

#[derive(Debug, Clone)]
pub struct RepoLayout {
    pub repo_id: String,
    pub root: PathBuf,
    pub trust_json: PathBuf,
    pub state_db: PathBuf,
    pub land_lock: PathBuf,
    pub blobs_dir: PathBuf,
    pub briefs_dir: PathBuf,
    pub tickets_unspent: PathBuf,
    pub tickets_spent: PathBuf,
    pub counters_dir: PathBuf,
    pub wt_integrate: PathBuf,
}

impl RepoLayout {
    pub fn for_repo(ltg_home: &Path, repo_id: &str) -> Self {
        let root = ltg_home.join("repos").join(repo_id);
        Self {
            repo_id: repo_id.to_string(),
            trust_json: root.join("trust.json"),
            state_db: root.join("state.db"),
            land_lock: root.join("land.lock"),
            blobs_dir: root.join("blobs"),
            briefs_dir: root.join("briefs"),
            tickets_unspent: root.join("tickets").join("unspent"),
            tickets_spent: root.join("tickets").join("spent"),
            counters_dir: root.join("counters"),
            wt_integrate: root.join("wt-integrate"),
            root,
        }
    }

    pub fn ensure_dirs(&self) -> LtgResult<()> {
        for d in [
            &self.root,
            &self.blobs_dir,
            &self.briefs_dir,
            &self.tickets_unspent,
            &self.tickets_spent,
            &self.counters_dir,
        ] {
            fs::create_dir_all(d)?;
        }
        Ok(())
    }

    pub fn blob_path(&self, sha256: &str, codec: &str) -> PathBuf {
        let prefix = sha256.get(0..2).unwrap_or("00");
        let ext = if codec == "zstd" { "zst" } else { "gz" };
        self.blobs_dir.join(prefix).join(format!("{sha256}.{ext}"))
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CheckDef {
    pub cmd: Vec<String>,
    #[serde(default = "default_check_timeout")]
    pub timeout_s: u64,
    #[serde(default)]
    pub is_holdout: bool,
}

impl CheckDef {
    pub fn def_sha256(&self) -> String {
        let canonical = serde_json::json!({
            "cmd": self.cmd,
            "timeout_s": self.timeout_s,
            "is_holdout": self.is_holdout,
        });
        sha256_hex(canonical.to_string().as_bytes())
    }
}

fn default_check_timeout() -> u64 {
    300
}
fn default_schema() -> u32 {
    2
}
fn default_max_open_worktrees() -> usize {
    6
}
fn default_roll_prompt_tok() -> i64 {
    140_000
}
fn default_roll_cum_in_tok() -> i64 {
    2_500_000
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LtgConfig {
    #[serde(default = "default_schema")]
    pub schema: u32,
    #[serde(default)]
    pub default_branch: Option<String>,
    #[serde(default)]
    pub protected_globs: Vec<String>,
    #[serde(default)]
    pub frozen_check_globs: Vec<String>,
    #[serde(default)]
    pub daily_cw_tok_budget: Option<i64>,
    #[serde(default)]
    pub stagnation_cw_tok: Option<i64>,
    #[serde(default = "default_max_open_worktrees")]
    pub max_open_worktrees: usize,
    #[serde(default = "default_roll_prompt_tok")]
    pub roll_prompt_tok: i64,
    #[serde(default = "default_roll_cum_in_tok")]
    pub roll_cum_in_tok: i64,
    #[serde(default)]
    pub opt_in_line_ratchet: bool,
    #[serde(default)]
    pub checks: BTreeMap<String, CheckDef>,
}

impl Default for LtgConfig {
    fn default() -> Self {
        Self {
            schema: 2,
            default_branch: Some("main".to_string()),
            protected_globs: vec![],
            frozen_check_globs: vec!["ltg.toml".to_string()],
            daily_cw_tok_budget: Some(80_000_000),
            stagnation_cw_tok: Some(40_000_000),
            max_open_worktrees: 6,
            roll_prompt_tok: 140_000,
            roll_cum_in_tok: 2_500_000,
            opt_in_line_ratchet: false,
            checks: BTreeMap::new(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TrustRecord {
    pub repo_id: String,
    pub canonical_git_common_dir: String,
    pub ltg_toml_sha256: String,
    pub trusted_at: String,
}

#[allow(clippy::large_enum_variant)]
#[derive(Debug, Clone)]
pub enum TrustState {
    Trusted {
        record: TrustRecord,
        config: LtgConfig,
    },
    Untrusted,
    ConfigTampered {
        expected: String,
        actual: String,
    },
}

pub fn load_trust_state(repo_root: &Path, layout: &RepoLayout) -> LtgResult<TrustState> {
    if !layout.trust_json.exists() {
        return Ok(TrustState::Untrusted);
    }
    let trust_bytes = fs::read(&layout.trust_json)?;
    let record: TrustRecord = serde_json::from_slice(&trust_bytes)?;
    let toml_path = repo_root.join("ltg.toml");
    if !toml_path.exists() {
        return Ok(TrustState::ConfigTampered {
            expected: record.ltg_toml_sha256,
            actual: "<missing>".to_string(),
        });
    }
    let toml_bytes = fs::read(&toml_path)?;
    let actual = sha256_hex(&toml_bytes);
    if actual != record.ltg_toml_sha256 {
        return Ok(TrustState::ConfigTampered {
            expected: record.ltg_toml_sha256,
            actual,
        });
    }
    let toml_str = std::str::from_utf8(&toml_bytes)
        .map_err(|e| LtgError::new("toml_utf8", e.to_string()))?;
    let config: LtgConfig = toml::from_str(toml_str)?;
    Ok(TrustState::Trusted { record, config })
}

pub fn render_goal_md(goal: &str) -> String {
    format!("# North Star Goal\n{}\n", goal.trim())
}

pub fn render_rules_md(rules: &str) -> String {
    format!("# Hard Invariants (User-Only)\n{}\n", rules.trim())
}

pub fn render_agents_md() -> &'static str {
    concat!(
        "# Project Agent Contract (managed by ltg)\n",
        "Do NOT edit `GOAL.md`, `RULES.md`, or `ltg.toml`. Do NOT read or print secrets, keys, tokens, or `.env*`.\n",
        "Recursive delete is allowed only on literal subdirectories inside your active workspace/worktree.\n",
        "\n",
        "## If your prompt starts with `[ltg:<id>]` (Child Task)\n",
        "- Work directly without spawning subagents. Read only scoped files (and linked `briefs/<id>.md` if needed).\n",
        "- Run tests, builds, and noisy commands via `ltg x` (checks: `ltg x --attempt <id> --check <check_id>`; compound PS: `ltg x --ps1-b64 <utf16le-b64>`). Read spooled output with `ltg slice <sha12>`.\n",
        "- For reviews report findings and close with --verdict approve|changes_requested --reviewed-hash <assigned_hash>. For waiting set --review-by <UTC> and describe the next check.\n",
        "- Never poll long background jobs. Use English for code comments, commits, and reports unless overridden.\n",
        "- Before exiting, run `ltg close <id> --status done|failed|waiting --summary \"<=10 lines: outcome, file:line, metrics, risks\"`.\n",
        "\n",
        "## Otherwise (Main Driver Thread)\n",
        "- Start each turn with `ltg_wake(cwd, thread_id, current_model, current_effort, driver_mode)`. Use routine for mechanical work, standard by default, strategy for long plans, pivots or difficult decisions. On T3 pass fresh `orchestrator_capabilities` as capabilities_json on startup or refresh_capabilities=true. Orca auto-collects.\n",
        "- Use ltg_status for same-turn checks. Resume from frontier, open receipts and recent_outcomes. Read specific attempts or host items only to fill a gap. Avoid paging through old conversations.\n",
        "- Read the full contract via ltg_status(include_contract=true) when unread. Pass contract_hash only after reading in this session. Follow open pagination before dispatch.\n",
        "- Follow driver.action unless user-pinned. Once work drains, compare and apply driver.t3_thread_configure to self for the next turn, or on Orca handoff use roll_command once, verify delivery and stop. Never interrupt work or launch a second driver on an uncertain result.\n",
        "- Own the final decision. For strategy use design/critical to challenge alternatives, excluding your vendor when available. Record evidence, next gate and revisit condition via ltg_settle(action=frontier).\n",
        "- Pick the highest-leverage move toward `GOAL.md` (first unsupported step or sharpest undecided fork).\n",
        "- Before a long solo step, use driver.delegation to identify work that can finish independently. Batch disjoint investigations, tests and isolated edits when useful. Keep coupled decisions local and avoid competing for the same files or devices.\n",
        "- Reserve every delegation via `ltg_dispatch(kind=read|run|edit|experiment|view|review|design, stakes=routine|high|critical, stakes_reason?, attempt?, need?, exclude_vendors?)`; use `stakes=critical` on attempt 0 for project strategy, initial architecture, eval/reward methodology, or milestone gates (`run` never edits tracked files; for review supply parent_attempt_id or exclude_vendors). Dispatch via `delegate_task(mode=\"async\")` on T3 or `orca_worker_start` on Orca, batching independent calls, and wait reactively.\n",
        "- Bind host receipts immediately via ltg_settle(action=bind), reconcile before retry and record scope and isolation_reason for shared work. Require independent review for critical edits.\n",
        "- For shared tasks omit source_worktree and source_branch when binding. For linked tasks supply both together once known. Cite the actual report or artifact in evidence_ref when adopting.\n",
        "- Land only closed edits from clean linked worktrees with checks.fast via `ltg_settle(action=\"land\")`; adopt non-code outcomes via action=adopt; abandon stalled work with `action=\"abandon\"`. Lock resolved failure modes into regression tests first; save optional `cards` only for lessons code cannot enforce.\n",
        "- Save NEXT, key decisions and rejected paths, evidence references, active owners and blockers in frontier. On T3 use its continuation.roll_now advice at the next needed handoff after work drains. Never queue a turn just to measure usage or repeat a wake.\n",
        "- On ROLL_NOW after work drains, roll once via `t3_thread_send(threadId=self, mode=\"queue\", freshContext=true, message=\"ltg wake\")` on T3 or the returned roll_command on Orca. Respect user pins.\n",
        "- For an autonomous goal, save NEXT and a concrete action first in the frontier. Keep working across milestones. At a T3 turn boundary with actionable work, ensure exactly one continuation to self (ltg wake, mode=queue). Check the queue and callbacks first. No loops on errors. Respect pauses, deadlines, completion and human-only blocks. For a guarded T3 driver run ltg guard hold before intentionally yielding without a continuation, and ltg guard resume only when authorized work resumes.\n",
        "- Escalate to the user ONLY for (a) a two-artifact preference/goal ambiguity choice, (b) an unautomatable judgment, or (c) an irreversible external action or `RULES.md` change.\n",
        "\n",
        "Optional lenses when stuck (never mandatory): Split, Quotient, Substitute, Cold Lens (blind cross-vendor `design` via `exclude_vendors`).\n",
    )
}

pub fn render_default_toml(default_branch: &str, repo_root: &Path) -> String {
    let mut checks = String::new();
    let mut frozen = vec!["\"ltg.toml\""];
    if repo_root.join("Cargo.toml").exists() {
        frozen.push("\"Cargo.toml\"");
        checks.push_str("\n[checks.fast]\ncmd = [\"cargo\", \"test\", \"--quiet\"]\ntimeout_s = 300\n");
    } else if repo_root.join("pyproject.toml").exists() || repo_root.join("pytest.ini").exists() {
        frozen.push("\"pyproject.toml\"");
        checks.push_str("\n[checks.fast]\ncmd = [\"pytest\", \"-q\", \"--tb=short\", \"--maxfail=3\"]\ntimeout_s = 300\n");
    } else if repo_root.join("package.json").exists() {
        frozen.push("\"package.json\"");
        if cfg!(windows) {
            checks.push_str("\n[checks.fast]\ncmd = [\"cmd.exe\", \"/C\", \"npm test\"]\ntimeout_s = 300\n");
        } else {
            checks.push_str("\n[checks.fast]\ncmd = [\"npm\", \"test\"]\ntimeout_s = 300\n");
        }
    }
    format!(
        concat!(
            "schema = 2\n",
            "default_branch = \"{branch}\"\n",
            "protected_globs = []\n",
            "frozen_check_globs = [{frozen}]\n",
            "stagnation_cw_tok = 40_000_000\n",
            "max_open_worktrees = 6\n",
            "roll_prompt_tok = 140_000\n",
            "roll_cum_in_tok = 2_500_000\n",
            "{checks}"
        ),
        branch = default_branch.replace('"', ""),
        frozen = frozen.join(", "),
        checks = checks
    )
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TicketPayload {
    pub attempt_id: String,
    pub epoch: i64,
    pub generation: i64,
    pub client_request_id: String,
    pub provider_instance: String,
    pub model: String,
    pub effort_key: String,
    pub effort_value: String,
    pub isolation: String,
    pub role: String,
    #[serde(default)]
    pub task_sha256: Option<String>,
    pub created_at: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct QuotaEntry {
    pub pool: String,
    pub remaining_pct: f64,
    pub reset_at: String,
    pub updated_at: String,
}
