use crate::common::{
    DEFAULT_MODELS_TOML, LtgError, LtgResult, QuotaEntry, parse_iso_to_epoch_secs,
};
use crate::win::atomic_write_bytes;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

const STALE_QUOTA_SECS: u64 = 6 * 3600;
const SECS_PER_DAY: f64 = 86_400.0;
const EXPECTED_SCHEMA: u32 = 3;
const EMPTY_REMAINING_PCT: f64 = 3.0;
const RESERVE_REMAINING_PCT: f64 = 5.0;
const PACE_TIGHT_MARGIN_PCT: f64 = -5.0;
const MARGIN_BUCKET_WIDTH_PCT: f64 = 2.0;
const MARGIN_BUCKET_MIN_PCT: f64 = -100.0;
const MARGIN_BUCKET_MAX_PCT: f64 = 50.0;
const SURPLUS_G0_MAX_MARGIN_PCT: f64 = 0.0;
const SURPLUS_G1_MIN_MARGIN_PCT: f64 = 0.0;
const SURPLUS_MIN_MARGIN_GAP_PCT: f64 = 5.0;

/// Exact supported task kinds: `(kind, role, default_isolation)`.
/// Clean-break v3 taxonomy — no legacy aliases.
pub const KINDS: &[(&str, &str, &str)] = &[
    ("read", "research", "shared"),
    ("run", "implementation", "shared"),
    ("edit", "implementation", "worktree"),
    ("experiment", "implementation", "worktree"),
    ("view", "research", "shared"),
    ("review", "review", "shared"),
    ("design", "design", "shared"),
];

pub const VALID_NEEDS: &[&str] = &["cua", "vision", "science", "security", "video"];

const KNOWN_EFFORTS: &[&str] = &[
    "minimal",
    "low",
    "medium",
    "high",
    "xhigh",
    "max",
    "ultra",
    "ultrathink",
    "persistent",
    "top",
];

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Stakes {
    #[default]
    Routine,
    High,
    Critical,
}

impl Stakes {
    pub fn parse(s: &str) -> LtgResult<Self> {
        match s {
            "routine" => Ok(Self::Routine),
            "high" => Ok(Self::High),
            "critical" => Ok(Self::Critical),
            _ => Err(LtgError::new(
                "invalid_stakes",
                format!("unknown stakes '{s}'; expected routine, high, or critical"),
            )),
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Routine => "routine",
            Self::High => "high",
            Self::Critical => "critical",
        }
    }

    pub fn base_level(self) -> usize {
        match self {
            Self::Routine => 1,
            Self::High => 2,
            Self::Critical => 3, // Starts at Rung 3's configured effort; retries escalate effort
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteRequest {
    pub kind: String,
    #[serde(default)]
    pub stakes: Stakes,
    pub stakes_reason: Option<String>,
    #[serde(default)]
    pub attempt: usize,
    pub est_ctx_tok: usize,
    pub need: Option<String>,
    #[serde(default)]
    pub exclude_vendors: Vec<String>,
    pub override_model: Option<String>,
    pub override_provider: Option<String>,
    pub override_effort: Option<String>,
    pub override_reason: Option<String>,
    pub requested_isolation: Option<String>,
    /// Pools the owner wants spent first (`ltg quota prefer`).
    #[serde(default)]
    pub prefer_pools: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RouteDecision {
    pub provider_instance: String,
    pub underlying_vendor: String,
    pub model: String,
    pub effort_key: String,
    pub effort_value: String,
    pub effort_capped: bool,
    pub options_json: Value,
    pub quota_pools: Vec<String>,
    pub isolation: String,
    pub role: String,
    pub stakes: Stakes,
    pub level: usize,
    pub rung: usize,
    pub degraded: bool,
    pub c_eff_est: f64,
    pub is_override: bool,
    pub override_reason: Option<String>,
    pub quota_stale: bool,
    pub rationale: String,
}

#[derive(Debug, Deserialize)]
struct PoolSpec {
    #[serde(default = "default_window_days")]
    window_days: u64,
}

fn default_window_days() -> u64 {
    7
}

#[derive(Debug, Deserialize)]
struct IgnoredModel {
    provider_instance: String,
    model: String,
}

#[derive(Debug, Deserialize)]
struct ModelsCatalog {
    schema: u32,
    #[serde(default)]
    pools: BTreeMap<String, PoolSpec>,
    models: Vec<ModelSpec>,
    ladders: BTreeMap<String, LadderSpec>,
    driver: Option<LadderSpec>,
    #[serde(default)]
    ignored_models: Vec<IgnoredModel>,
}

#[derive(Debug, Deserialize)]
struct ModelSpec {
    id: String,
    #[serde(default)]
    logical_id: Option<String>,
    provider_instance: String,
    underlying_vendor: String,
    #[serde(default)]
    quota_pools: Vec<String>,
    effort_key: String,
    allowed_efforts: Vec<String>,
    max_ctx: usize,
    #[serde(default)]
    route_ctx_cap: Option<usize>,
    price: [f64; 3], // [p_in, p_out, r_cache]
    #[serde(default)]
    tags: Vec<String>,
}

impl ModelSpec {
    fn key(&self) -> &str {
        self.logical_id.as_deref().unwrap_or(&self.id)
    }
}

#[derive(Debug, Deserialize)]
struct LadderSpec {
    #[serde(default)]
    rung1: Vec<String>,
    #[serde(default)]
    rung2: Vec<String>,
    #[serde(default)]
    rung3: Vec<String>,
}

impl LadderSpec {
    fn rung(&self, r: usize) -> &[String] {
        match r {
            1 => &self.rung1,
            2 => &self.rung2,
            _ => &self.rung3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PoolBand {
    Ok = 0,
    Unknown = 1,
    Tight = 2,
    Reserve = 3,
    Empty = 4,
}

impl PoolBand {
    fn as_str(self) -> &'static str {
        match self {
            Self::Ok => "ok",
            Self::Unknown => "unknown",
            Self::Tight => "tight",
            Self::Reserve => "reserve",
            Self::Empty => "empty",
        }
    }
}

fn kind_spec(kind: &str) -> LtgResult<(&'static str, &'static str)> {
    KINDS
        .iter()
        .find(|(k, _, _)| *k == kind)
        .map(|(_, role, iso)| (*role, *iso))
        .ok_or_else(|| {
            let valid: Vec<&str> = KINDS.iter().map(|(k, _, _)| *k).collect();
            LtgError::new(
                "invalid_kind",
                format!("unknown task kind '{kind}'; valid kinds: {}", valid.join(", ")),
            )
        })
}

fn parse_group(group: &str) -> LtgResult<Vec<(&str, &str)>> {
    let mut peers = Vec::new();
    for raw in group.split('|') {
        let trimmed = raw.trim();
        let (model, effort) = trimmed.split_once('@').ok_or_else(|| {
            LtgError::new(
                "invalid_catalog",
                format!("ladder entry '{trimmed}' must be 'model@effort'"),
            )
        })?;
        let model = model.trim();
        let effort = effort.trim();
        if model.is_empty() || effort.is_empty() {
            return Err(LtgError::new(
                "invalid_catalog",
                format!("invalid ladder entry '{trimmed}'"),
            ));
        }
        peers.push((model, effort));
    }
    if peers.is_empty() {
        return Err(LtgError::new("invalid_catalog", "empty ladder peer group"));
    }
    Ok(peers)
}

pub fn validate_catalog(models_toml: &str) -> LtgResult<()> {
    load_catalog(models_toml).map(|_| ())
}

fn load_catalog(models_toml: &str) -> LtgResult<ModelsCatalog> {
    let catalog: ModelsCatalog = toml::from_str(models_toml)?;
    if catalog.schema != EXPECTED_SCHEMA {
        return Err(LtgError::new(
            "invalid_catalog",
            format!(
                "models.toml schema {} is unsupported; expected schema {}",
                catalog.schema, EXPECTED_SCHEMA
            ),
        ));
    }
    let expected_kinds: HashSet<&str> = KINDS.iter().map(|(k, _, _)| *k).collect();
    let actual_kinds: HashSet<&str> = catalog.ladders.keys().map(String::as_str).collect();
    if expected_kinds != actual_kinds {
        return Err(LtgError::new(
            "invalid_catalog",
            format!(
                "ladders keys {:?} must match exact v3 kinds {:?}",
                actual_kinds, expected_kinds
            ),
        ));
    }
    for (kind, ladder) in catalog.ladders.iter().map(|(k,v)| (k.as_str(),v))
        .chain(catalog.driver.iter().map(|v| ("driver", v))) {
        for r in 1..=3 {
            let groups = ladder.rung(r);
            if groups.is_empty() {
                return Err(LtgError::new(
                    "invalid_catalog",
                    format!("ladders.{kind}.rung{r} must not be empty"),
                ));
            }
            let mut vendors = HashSet::new();
            for group in groups {
                for (logical, effort) in parse_group(group)? {
                    let matching: Vec<&ModelSpec> = catalog
                        .models
                        .iter()
                        .filter(|m| m.key() == logical || m.id == logical)
                        .collect();
                    if matching.is_empty() {
                        return Err(LtgError::new(
                            "invalid_catalog",
                            format!("ladders.{kind}.rung{r} references unknown model '{logical}'"),
                        ));
                    }
                    for spec in matching {
                        if effort == "persistent" || spec.allowed_efforts.iter()
                            .position(|e| e == "persistent")
                            .is_some_and(|i| i + 1 != spec.allowed_efforts.len()) {
                            return Err(LtgError::new("invalid_catalog",
                                "persistent must be last in allowed_efforts and cannot be a ladder default"));
                        }
                        if !spec.allowed_efforts.iter().any(|e| e == effort) {
                            return Err(LtgError::new(
                                "invalid_catalog",
                                format!(
                                    "ladders.{kind}.rung{r} effort '{effort}' not allowed for {}:{}",
                                    spec.provider_instance, spec.id
                                ),
                            ));
                        }
                        vendors.insert(spec.underlying_vendor.as_str());
                    }
                }
            }
            // Note: single-vendor user catalogs are allowed for OSS portability;
            // the bundled models.default.toml is verified multi-vendor in tests.
            let _ = vendors;
        }
    }
    Ok(catalog)
}

pub fn ensure_models_toml(ltg_home: &Path) -> LtgResult<PathBuf> {
    let path = ltg_home.join("models.toml");
    if !path.exists() {
        atomic_write_bytes(&path, DEFAULT_MODELS_TOML.as_bytes())?;
        return Ok(path);
    }
    // Never silently overwrite a user's custom file on parse error; only auto-upgrade
    // valid legacy schema (< EXPECTED_SCHEMA) after saving a recoverable backup.
    let raw = std::fs::read_to_string(&path)?;
    if let Ok(header) = toml::from_str::<toml::Value>(&raw)
        && let Some(schema) = header.get("schema").and_then(|v| v.as_integer())
        && schema < EXPECTED_SCHEMA as i64
    {
        let backup = ltg_home.join(format!("models.toml.v{schema}.bak"));
        let _ = std::fs::copy(&path, &backup);
        atomic_write_bytes(&path, DEFAULT_MODELS_TOML.as_bytes())?;
    }
    Ok(path)
}

/// Percentage-point pace margin: `remaining_pct - remaining_time_pct`.
/// Positive means ahead of budget (surplus); `<= -5.0` means >= 5% over pace.
pub fn pace_margin(
    remaining_pct: f64,
    reset_epoch_secs: u64,
    now_epoch_secs: u64,
    window_days: u64,
) -> f64 {
    let window_secs = (window_days.max(1) as f64) * SECS_PER_DAY;
    let rem_secs = reset_epoch_secs.saturating_sub(now_epoch_secs) as f64;
    let rem_time_pct = (100.0 * rem_secs / window_secs).clamp(0.0, 100.0);
    remaining_pct.clamp(0.0, 100.0) - rem_time_pct
}

fn margin_priority_rank(band: PoolBand, margin: f64) -> i32 {
    if !matches!(band, PoolBand::Ok | PoolBand::Tight) || !margin.is_finite() {
        return 0;
    }
    let clamped = margin.clamp(MARGIN_BUCKET_MIN_PCT, MARGIN_BUCKET_MAX_PCT);
    -(((clamped + 1e-9) / MARGIN_BUCKET_WIDTH_PCT).floor() as i32)
}

pub fn c_eff_for_effort(price: [f64; 3], effort: &str) -> f64 {
    let [p_in, p_out, r_cache] = price;
    let rho = match effort {
        "minimal" | "low" | "medium" => 0.02,
        "high" => 0.06,
        "xhigh" => 0.10,
        _ => 0.15, // max / ultra / ultrathink
    };
    (0.05 + 0.95 * r_cache) * p_in + rho * p_out
}

fn validate_effort_name(effort: &str) -> LtgResult<()> {
    if KNOWN_EFFORTS.contains(&effort) {
        Ok(())
    } else {
        Err(LtgError::new(
            "invalid_effort",
            format!("unknown effort '{effort}'"),
        ))
    }
}

fn resolve_effort_with_steps(
    spec: &ModelSpec,
    base_effort: &str,
    effort_steps: usize,
) -> LtgResult<(String, bool)> {
    let base_idx = spec
        .allowed_efforts
        .iter()
        .position(|e| e == base_effort)
        .ok_or_else(|| {
            LtgError::new(
                "invalid_effort",
                format!(
                    "effort '{base_effort}' not allowed for {}:{}",
                    spec.provider_instance, spec.id
                ),
            )
        })?;
    let target = base_idx.saturating_add(effort_steps);
    // Persistent can run for hours. Neither retries nor "top" opt in.
    let max_idx = spec.allowed_efforts.iter().rposition(|v| v != "persistent")
        .ok_or_else(|| LtgError::new("invalid_effort", "no automatic effort"))?;
    let capped = target > max_idx;
    Ok((spec.allowed_efforts[target.min(max_idx)].clone(), capped))
}

fn clamp_effort_to_allowed(
    spec: &ModelSpec,
    desired: &str,
    allowed: &[String],
) -> LtgResult<(String, bool)> {
    if allowed.iter().any(|e| e == desired) {
        return Ok((desired.to_string(), false));
    }
    let idx = KNOWN_EFFORTS
        .iter()
        .position(|&e| e == desired)
        .unwrap_or(0);
    for r in (0..=idx).rev() {
        if let Some(found) = allowed.iter().find(|e| e.as_str() == KNOWN_EFFORTS[r]) {
            return Ok((found.clone(), true));
        }
    }
    if let Some(first) = allowed.iter().find(|v| v.as_str() != "persistent") {
        return Ok((first.clone(), true));
    }
    Err(LtgError::new(
        "invalid_effort",
        format!(
            "effort '{desired}' incompatible with {}:{}",
            spec.provider_instance, spec.id
        ),
    ))
}

fn resolve_explicit_effort(
    spec: &ModelSpec,
    desired: &str,
    allowed: &[String],
) -> LtgResult<(String, bool)> {
    validate_effort_name(desired)?;
    if desired == "top" {
        let top = allowed
            .iter().rfind(|v| v.as_str() != "persistent")
            .cloned()
            .ok_or_else(|| LtgError::new("invalid_catalog", "model has empty allowed_efforts"))?;
        return Ok((top, false));
    }
    clamp_effort_to_allowed(spec, desired, allowed)
}

fn is_provider_disabled(p: &Value) -> bool {
    if p.get("canRunChildTask").and_then(|v| v.as_bool()) == Some(false)
        || p.get("enabled").and_then(|v| v.as_bool()) == Some(false)
        || p.get("disabled").and_then(|v| v.as_bool()) == Some(true)
    {
        return true;
    }
    p.get("constraints")
        .and_then(|v| v.as_array())
        .is_some_and(|arr| {
            arr.iter().any(|c| {
                c.as_str().is_some_and(|s| {
                    let lower = s.to_ascii_lowercase();
                    lower.contains("provider") && lower.contains("disabled")
                })
            })
        })
}

struct LiveCapabilities {
    available: HashSet<(String, String)>,
    /// Providers whose snapshot explicitly reported `omittedModels > 0` (partial list).
    partial_providers: HashSet<String>,
    /// Per-(provider_instance, model) live effort values advertised by the host
    /// (Orca `models[].efforts` or T3 `models[].options[].values`).
    model_efforts: HashMap<(String, String), Vec<String>>,
    limits: HashMap<(String, String), usize>,
}

impl LiveCapabilities {
    fn exceeds(&self, spec: &ModelSpec, context: usize) -> bool {
        self.limits
            .get(&(spec.provider_instance.clone(), spec.id.clone()))
            .is_some_and(|cap| context > cap.saturating_mul(3) / 4)
    }

    fn allows(&self, provider: &str, model: &str) -> bool {
        self.available.contains(&(provider.to_string(), model.to_string()))
            || self.partial_providers.contains(provider)
    }

    fn efforts_for(&self, provider: &str, model: &str) -> Option<&[String]> {
        self.model_efforts
            .get(&(provider.to_string(), model.to_string()))
            .map(Vec::as_slice)
            .filter(|v| !v.is_empty())
    }
}

fn effective_allowed_efforts(spec: &ModelSpec, live: Option<&LiveCapabilities>) -> Vec<String> {
    if let Some(live_efforts) = live.and_then(|l| l.efforts_for(&spec.provider_instance, &spec.id)) {
        let filtered: Vec<String> = spec
            .allowed_efforts
            .iter()
            .filter(|e| live_efforts.iter().any(|le| le == *e))
            .cloned()
            .collect();
        return filtered;
    }
    spec.allowed_efforts.clone()
}

fn extract_model_efforts(m: &Value) -> Vec<String> {
    if m.get("effortsKnown").and_then(Value::as_bool) == Some(false) {
        return Vec::new();
    }
    fn push_unique(out: &mut Vec<String>, val: &str) {
        if !val.is_empty() && !out.iter().any(|x| x == val) {
            out.push(val.to_string());
        }
    }
    let mut out = Vec::new();
    if let Some(eff_arr) = m.get("efforts").and_then(Value::as_array) {
        for item in eff_arr {
            if let Some(val) = item
                .as_str()
                .or_else(|| item.get("value").and_then(Value::as_str))
            {
                push_unique(&mut out, val);
            }
        }
        return out;
    }
    if let Some(opts) = m.get("options").and_then(Value::as_array) {
        for opt in opts {
            let id = opt.get("id").and_then(Value::as_str).unwrap_or("");
            if matches!(id, "effort" | "reasoningEffort" | "thought_level" | "variant")
                && let Some(vals) = opt.get("values").and_then(Value::as_array)
            {
                for v in vals {
                    if let Some(s) = v.as_str() {
                        push_unique(&mut out, s);
                    }
                }
                if !out.is_empty() {
                    break;
                }
            }
        }
    }
    out
}

fn wildcard_matches(pattern: &str, text: &str) -> bool {
    if !pattern.contains('*') {
        return pattern == text;
    }
    let parts: Vec<&str> = pattern.split('*').collect();
    let mut rem = text;
    if !parts[0].is_empty() {
        let Some(rest) = rem.strip_prefix(parts[0]) else {
            return false;
        };
        rem = rest;
    }
    let last = *parts.last().unwrap_or(&"");
    if !last.is_empty() {
        let Some(rest) = rem.strip_suffix(last) else {
            return false;
        };
        rem = rest;
    }
    for mid in &parts[1..parts.len() - 1] {
        if mid.is_empty() {
            continue;
        }
        let Some(pos) = rem.find(mid) else {
            return false;
        };
        rem = &rem[pos + mid.len()..];
    }
    true
}

fn extract_live_capabilities(val: &Value) -> Option<LiveCapabilities> {
    let mut available = HashSet::new();
    let mut partial_providers = HashSet::new();
    let mut model_efforts = HashMap::new();
    let mut limits = HashMap::new();
    let providers = val
        .get("providers")
        .or_else(|| val.pointer("/result/providers"))
        .and_then(|v| v.as_array());
    if let Some(arr) = providers {
        for p in arr {
            if is_provider_disabled(p) {
                continue;
            }
            let pid = p
                .get("providerInstanceId")
                .or_else(|| p.get("instanceId"))
                .or_else(|| p.get("id"))
                .or_else(|| p.get("driverKind"))
                .and_then(|v| v.as_str());
            if let Some(pid) = pid {
                let norm_pid = crate::orca::orca_agent_to_provider(pid);
                if p.get("omittedModels")
                    .and_then(Value::as_u64)
                    .is_some_and(|n| n > 0)
                {
                    partial_providers.insert(norm_pid.to_string());
                }
                if let Some(models) = p.get("models").and_then(|v| v.as_array()) {
                    for m in models {
                        let mid = m
                            .as_str()
                            .or_else(|| m.get("id").or_else(|| m.get("model")).and_then(|v| v.as_str()));
                        if let Some(mid) = mid {
                            available.insert((norm_pid.to_string(), mid.to_string()));
                            if let Some(n) = m["contextWindow"]
                                .as_u64()
                                .or_else(|| m["maxContextTokens"].as_u64())
                                .filter(|v| *v > 0)
                            {
                                limits.insert((norm_pid.to_string(), mid.to_string()), n as usize);
                            }
                            let effs = extract_model_efforts(m);
                            if !effs.is_empty() {
                                model_efforts.insert((norm_pid.to_string(), mid.to_string()), effs);
                            }
                        }
                    }
                }
            }
        }
        return Some(LiveCapabilities {
            available,
            partial_providers,
            model_efforts,
            limits,
        });
    }
    if let Some(arr) = val.as_array() {
        for item in arr {
            if is_provider_disabled(item) {
                continue;
            }
            let pid = item
                .get("providerInstanceId")
                .or_else(|| item.get("provider_instance"))
                .or_else(|| item.get("provider"))
                .and_then(|v| v.as_str());
            let mid = item
                .get("model")
                .or_else(|| item.get("id"))
                .and_then(|v| v.as_str());
            if let (Some(pid), Some(mid)) = (pid, mid) {
                let norm_pid = crate::orca::orca_agent_to_provider(pid);
                available.insert((norm_pid.to_string(), mid.to_string()));
                let effs = extract_model_efforts(item);
                if !effs.is_empty() {
                    model_efforts.insert((norm_pid.to_string(), mid.to_string()), effs);
                }
            }
        }
        return Some(LiveCapabilities {
            available,
            partial_providers,
            model_efforts,
            limits,
        });
    }
    None
}

/// Return sorted `(provider_instance, model)` pairs present in live `capabilities_json`
/// that are neither cataloged in `models` nor matched by `ignored_models` (supports `*` globs).
pub fn detect_new_models(models_toml: &str, capabilities_json: &Value) -> Vec<(String, String)> {
    let Ok(catalog) = toml::from_str::<ModelsCatalog>(models_toml) else {
        return Vec::new();
    };
    let Some(live) = extract_live_capabilities(capabilities_json) else {
        return Vec::new();
    };
    let known: HashSet<(String, String)> = catalog
        .models
        .iter()
        .map(|m| (m.provider_instance.clone(), m.id.clone()))
        .collect();
    let mut novel: Vec<(String, String)> = live
        .available
        .into_iter()
        .filter(|(prov, model)| {
            !known.contains(&(prov.clone(), model.clone()))
                && !catalog
                    .ignored_models
                    .iter()
                    .any(|ig| ig.provider_instance == *prov && wildcard_matches(&ig.model, model))
        })
        .collect();
    novel.sort();
    novel
}

/// Every quota pool that a cataloged model draws on.
pub fn routed_pools(models_toml: &str) -> LtgResult<BTreeSet<String>> {
    let catalog = load_catalog(models_toml)?;
    Ok(catalog.models.into_iter().flat_map(|m| m.quota_pools).collect())
}

/// Every cataloged model as `provider_instance/id`.
pub fn cataloged_models(models_toml: &str) -> Vec<String> {
    toml::from_str::<ModelsCatalog>(models_toml)
        .map(|c| {
            c.models
                .into_iter()
                .map(|m| format!("{}/{}", m.provider_instance, m.id))
                .collect()
        })
        .unwrap_or_default()
}

/// Return sorted `(provider_instance, model)` pairs cataloged in `models` that are no longer
/// present in live `capabilities_json` (skipping providers with `omittedModels > 0`).
pub fn detect_removed_models(models_toml: &str, capabilities_json: &Value) -> Vec<(String, String)> {
    let Ok(catalog) = toml::from_str::<ModelsCatalog>(models_toml) else {
        return Vec::new();
    };
    let Some(live) = extract_live_capabilities(capabilities_json) else {
        return Vec::new();
    };
    let live_providers: HashSet<&str> = live.available.iter().map(|(p, _)| p.as_str()).collect();
    let mut removed: Vec<(String, String)> = catalog
        .models
        .into_iter()
        .filter(|m| {
            live_providers.contains(m.provider_instance.as_str())
                && !live.partial_providers.contains(&m.provider_instance)
                && !live
                    .available
                    .contains(&(m.provider_instance.clone(), m.id.clone()))
        })
        .map(|m| (m.provider_instance, m.id))
        .collect();
    removed.sort();
    removed
}

/// Per-pool conservative health evaluation (weekly/monthly pools only; 5h windows ignored):
/// - Within a window, `remaining_pct` only decreases, so a stale reading at <= 3% (`Empty`)
///   or <= 5% (`Reserve`) is still enforced conservatively.
/// - Missing, reset and stale healthy readings are unknown. Low readings stay restrictive until reset.
fn evaluate_model_pools(
    catalog: &ModelsCatalog,
    spec: &ModelSpec,
    quotas: &[QuotaEntry],
    now_epoch_secs: u64,
) -> (PoolBand, f64, bool) {
    let mut worst_band = PoolBand::Ok;
    let mut min_margin = f64::INFINITY;
    let mut any_stale = false;

    if spec.quota_pools.is_empty() {
        return (PoolBand::Ok, f64::INFINITY, false);
    }

    for pool_name in &spec.quota_pools {
        let Some(q) = quotas.iter().find(|entry| &entry.pool == pool_name) else {
            any_stale = true;
            worst_band = worst_band.max(PoolBand::Unknown);
            continue;
        };
        if q.is_exhausted_until_refresh() {
            min_margin = min_margin.min(-100.0);
            worst_band = worst_band.max(PoolBand::Empty);
            continue;
        }
        let window_days = catalog
            .pools
            .get(pool_name)
            .map(|p| p.window_days)
            .unwrap_or(7);
        let updated_stale = match parse_iso_to_epoch_secs(&q.updated_at) {
            Some(ts) => now_epoch_secs.saturating_sub(ts) > STALE_QUOTA_SECS,
            None => true,
        };
        let reset_ts = parse_iso_to_epoch_secs(&q.reset_at);
        if reset_ts.is_some_and(|r| now_epoch_secs >= r) {
            worst_band = worst_band.max(PoolBand::Unknown);
            any_stale = true;
            min_margin = min_margin.min(0.0);
            continue;
        }
        if updated_stale || reset_ts.is_none() {
            any_stale = true;
        }
        let margin = match reset_ts {
            Some(r) => pace_margin(q.remaining_pct, r, now_epoch_secs, window_days),
            None => f64::NEG_INFINITY,
        };
        if margin.is_finite() {
            min_margin = min_margin.min(margin);
        }
        let band = if q.remaining_pct <= EMPTY_REMAINING_PCT {
            PoolBand::Empty
        } else if q.remaining_pct <= RESERVE_REMAINING_PCT {
            PoolBand::Reserve
        } else if updated_stale || reset_ts.is_none() {
            PoolBand::Unknown
        } else if margin <= PACE_TIGHT_MARGIN_PCT + 1e-9 {
            PoolBand::Tight
        } else {
            PoolBand::Ok
        };
        if band > worst_band {
            worst_band = band;
        }
    }

    (worst_band, min_margin, any_stale)
}

#[allow(clippy::too_many_arguments)]
fn build_decision(
    spec: &ModelSpec,
    effort: String,
    effort_capped: bool,
    isolation: String,
    role: &str,
    stakes: Stakes,
    level: usize,
    rung: usize,
    degraded: bool,
    is_override: bool,
    override_reason: Option<String>,
    quota_stale: bool,
    rationale: String,
) -> RouteDecision {
    let options_json = json!({ &spec.effort_key: &effort });
    let c_eff_est = c_eff_for_effort(spec.price, &effort);
    RouteDecision {
        provider_instance: spec.provider_instance.clone(),
        underlying_vendor: spec.underlying_vendor.clone(),
        model: spec.id.clone(),
        effort_key: spec.effort_key.clone(),
        effort_value: effort,
        effort_capped,
        options_json,
        quota_pools: spec.quota_pools.clone(),
        isolation,
        role: role.to_string(),
        stakes,
        level,
        rung,
        degraded,
        c_eff_est,
        is_override,
        override_reason,
        quota_stale,
        rationale,
    }
}

pub fn select_route(
    models_toml: &str,
    req: &RouteRequest,
    capabilities_json: Option<&Value>,
    quotas: &[QuotaEntry],
    uses_24h: &HashMap<String, usize>,
    now_epoch_secs: u64,
) -> LtgResult<RouteDecision> {
    let (role, default_isolation) = kind_spec(&req.kind)?;
    select(
        models_toml,
        req,
        capabilities_json,
        quotas,
        uses_24h,
        now_epoch_secs,
        (role, default_isolation),
    )
}

/// A driver is a host session, never an eighth dispatch verb or an attempt.
pub fn select_driver(
    models: &str,
    stakes: Stakes,
    context: usize,
    caps: &Value,
    quotas: &[QuotaEntry],
    now: u64,
    prefer_pools: Vec<String>,
) -> LtgResult<RouteDecision> {
    let req = RouteRequest {
        kind: "driver".into(),
        stakes,
        stakes_reason: Some("driver workload".into()),
        attempt: 0,
        est_ctx_tok: context,
        need: None,
        exclude_vendors: vec![],
        override_model: None,
        override_provider: None,
        override_effort: None,
        override_reason: None,
        requested_isolation: None,
        prefer_pools,
    };
    select(
        models,
        &req,
        Some(caps),
        quotas,
        &HashMap::new(),
        now,
        ("driver", "shared"),
    )
}

fn select(
    models_toml: &str, req: &RouteRequest, capabilities_json: Option<&Value>,
    quotas: &[QuotaEntry], uses_24h: &HashMap<String, usize>, now_epoch_secs: u64,
    (role, default_isolation): (&str, &str),
) -> LtgResult<RouteDecision> {
    if let Some(ref tag) = req.need
        && !VALID_NEEDS.contains(&tag.as_str())
    {
        return Err(LtgError::new(
            "invalid_need",
            format!("unknown need tag '{tag}'; valid tags: {}", VALID_NEEDS.join(", ")),
        ));
    }
    if req.kind == "review" && req.exclude_vendors.is_empty() {
        return Err(LtgError::new(
            "missing_exclude_vendors",
            "review requires exclude_vendors with the author's underlying_vendor",
        ));
    }

    let catalog = load_catalog(models_toml)?;
    if req.exclude_vendors.iter().any(|v| {
        !catalog.models.iter().any(|m| &m.underlying_vendor == v)
            && !matches!(v.as_str(), "openai" | "anthropic" | "google")
    }) {
        return Err(LtgError::new(
            "invalid_vendor",
            "exclude_vendors requires underlying vendor names",
        ));
    }
    let ladder = if role == "driver" {
        catalog.driver.as_ref()
    } else {
        catalog.ladders.get(&req.kind)
    }
        .ok_or_else(|| LtgError::new("invalid_kind", format!("missing ladder for {}", req.kind)))?;
    let available = capabilities_json.and_then(extract_live_capabilities);
    if role == "driver" && available.is_none() {
        return Err(LtgError::new("missing_capabilities", "refresh host capabilities first"));
    }
    let isolation = req
        .requested_isolation
        .clone()
        .unwrap_or_else(|| default_isolation.to_string());

    let level = req.stakes.base_level().saturating_add(req.attempt);
    let start_rung = level.min(3);
    let effort_steps = level.saturating_sub(3);

    let excluded: HashSet<&str> = req.exclude_vendors.iter().map(String::as_str).collect();

    if let Some(ref ov_model) = req.override_model {
        let matching: Vec<(usize, &ModelSpec)> = catalog
            .models
            .iter()
            .filter(|m| {
                (m.id == *ov_model || m.key() == *ov_model)
                    && req
                        .override_provider
                        .as_ref()
                        .is_none_or(|p| m.provider_instance == *p)
            })
            .enumerate()
            .collect();
        if matching.is_empty() {
            return Err(LtgError::new(
                "unknown_model",
                format!("unknown override model: {ov_model}"),
            ));
        }
        let mut eligible_overrides: Vec<(PoolBand, usize, &ModelSpec, bool)> = Vec::new();
        let mut best_err: Option<(u8, LtgError)> = None;
        let mut record_err = |rank: u8, err: LtgError| {
            if best_err.as_ref().is_none_or(|(r, _)| rank > *r) {
                best_err = Some((rank, err));
            }
        };
        for (inst_idx, spec) in matching {
            if excluded.contains(spec.underlying_vendor.as_str()) {
                record_err(
                    1,
                    LtgError::new(
                        "blocked_no_independent_vendor",
                        "override model shares an excluded underlying_vendor",
                    ),
                );
                continue;
            }
            if let Some(ref avail) = available
                && !avail
                    .available
                    .contains(&(spec.provider_instance.clone(), spec.id.clone()))
            {
                record_err(
                    2,
                    LtgError::new(
                        "model_unavailable",
                        format!(
                            "override model {}:{} not in capabilities",
                            spec.provider_instance, spec.id
                        ),
                    ),
                );
                continue;
            }
            if req.est_ctx_tok > spec.max_ctx.saturating_mul(3) / 4
                || spec.route_ctx_cap.is_some_and(|c| req.est_ctx_tok > c)
                || available
                    .as_ref()
                    .is_some_and(|a| a.exceeds(spec, req.est_ctx_tok))
            {
                record_err(
                    3,
                    LtgError::new(
                        "context_limit_exceeded",
                        format!(
                            "est_ctx_tok {} exceeds 75% of {} max_ctx {}",
                            req.est_ctx_tok, spec.id, spec.max_ctx
                        ),
                    ),
                );
                continue;
            }
            let (band, _, stale) = evaluate_model_pools(&catalog, spec, quotas, now_epoch_secs);
            if band == PoolBand::Empty
                || (band == PoolBand::Reserve && req.stakes != Stakes::Critical)
            {
                record_err(
                    4,
                    LtgError::new(
                        "quota_exhausted",
                        format!(
                            "override model {}:{} pool is empty or reserved",
                            spec.provider_instance, spec.id
                        ),
                    ),
                );
                continue;
            }
            eligible_overrides.push((band, inst_idx, spec, stale));
        }
        if eligible_overrides.is_empty() {
            return Err(best_err
                .map(|(_, e)| e)
                .unwrap_or_else(|| LtgError::new("unknown_model", ov_model.clone())));
        }
        eligible_overrides.sort_by_key(|(band, idx, _, _)| (*band, *idx));
        let (band, _, spec, stale) = eligible_overrides[0];
        let desired = req.override_effort.as_deref().unwrap_or("medium");
        let effective = effective_allowed_efforts(spec, available.as_ref());
        let (effort, capped) = resolve_explicit_effort(spec, desired, &effective)?;
        return Ok(build_decision(
            spec,
            effort,
            capped,
            isolation,
            role,
            req.stakes,
            level,
            start_rung,
            false,
            true,
            req.override_reason.clone(),
            stale,
            format!(
                "{} L{}/R{} stakes={} | override {}:{} [{}]",
                req.kind,
                level,
                start_rung,
                req.stakes.as_str(),
                spec.provider_instance,
                spec.id,
                band.as_str()
            ),
        ));
    }

    if let Some(ref ov_eff) = req.override_effort {
        validate_effort_name(ov_eff)?;
    }

    // Search upward from start_rung first. Only Routine tasks may degrade downward if upward rungs fail.
    let mut search_order: Vec<(usize, bool)> = (start_rung..=3).map(|r| (r, false)).collect();
    if req.stakes == Stakes::Routine && start_rung > 1 {
        for r in (1..start_rung).rev() {
            search_order.push((r, true));
        }
    }

    let mut any_vendor_block = false;
    let mut any_quota_block = false;
    let mut skip_notes: Vec<String> = Vec::new();

    for (rung_num, degraded) in search_order {
        let groups = ladder.rung(rung_num);
        struct Candidate<'a> {
            spec: &'a ModelSpec,
            effort: String,
            effort_capped: bool,
            band: PoolBand,
            margin: f64,
            margin_rank: i32,
            stale: bool,
            need_miss: bool,
            group_index: usize,
            effective_group_index: usize,
            surplus_promoted: bool,
            preferred: bool,
            uses_24h: usize,
            peer_index: usize,
            instance_index: usize,
        }
        let mut eligible: Vec<Candidate<'_>> = Vec::new();

        for (group_index, group) in groups.iter().enumerate() {
            let peers = parse_group(group)?;
            for (peer_index, (logical, base_effort)) in peers.into_iter().enumerate() {
                let mut instance_index = 0usize;
                for spec in &catalog.models {
                    if spec.key() != logical && spec.id != logical {
                        continue;
                    }
                    let cur_inst = instance_index;
                    instance_index += 1;

                    if let Some(ref avail) = available
                        && (!avail.allows(&spec.provider_instance, &spec.id)
                            || avail.exceeds(spec, req.est_ctx_tok)
                            || ((role == "driver" || req.stakes != Stakes::Routine)
                                && !avail
                                    .available
                                    .contains(&(spec.provider_instance.clone(), spec.id.clone()))))
                    {
                        skip_notes.push(format!("{}:{}[unavail]", spec.provider_instance, spec.id));
                        continue;
                    }
                    if req.est_ctx_tok > (spec.max_ctx * 3) / 4
                        || spec.route_ctx_cap.is_some_and(|cap| req.est_ctx_tok > cap)
                    {
                        skip_notes.push(format!("{}[ctx]", spec.id));
                        continue;
                    }
                    if excluded.contains(spec.underlying_vendor.as_str()) {
                        any_vendor_block = true;
                        skip_notes.push(format!("{}[vendor]", spec.id));
                        continue;
                    }
                    let (band, margin, stale) =
                        evaluate_model_pools(&catalog, spec, quotas, now_epoch_secs);
                    if role != "driver"
                        && (band == PoolBand::Empty
                            || (band == PoolBand::Reserve && req.stakes != Stakes::Critical))
                    {
                        any_quota_block = true;
                        skip_notes.push(format!("{}:{}[{}]", spec.provider_instance, spec.id, band.as_str()));
                        continue;
                    }
                    let effective = effective_allowed_efforts(spec, available.as_ref());
                    if effective.is_empty() || (req.override_effort.as_deref() != Some("persistent")
                        && effective.iter().all(|v| v == "persistent")) {
                        continue;
                    }
                    let (effort, effort_capped) = match req.override_effort.as_deref() {
                        Some(ov) => resolve_explicit_effort(spec, ov, &effective)?,
                        None => {
                            let (desired, step_capped) =
                                resolve_effort_with_steps(spec, base_effort, effort_steps)?;
                            let (clamped, live_capped) =
                                clamp_effort_to_allowed(spec, &desired, &effective)?;
                            (clamped, step_capped || live_capped)
                        }
                    };
                    let need_miss = req
                        .need
                        .as_deref()
                        .is_some_and(|tag| !spec.tags.iter().any(|t| t == tag));
                    let model_uses = uses_24h
                        .get(&spec.id)
                        .copied()
                        .unwrap_or(0)
                        + if spec.key() != spec.id {
                            uses_24h.get(spec.key()).copied().unwrap_or(0)
                        } else {
                            0
                        };
                    // The owner's preference outranks pace and vendor balance, but not fitness:
                    // last-resort workers never qualify, and backups only for routine work.
                    // Once only the 5% reserve is left, the pool no longer attracts work.
                    // Several preferred pools share the work by the usual fitness and pace order.
                    let preferred = req
                        .prefer_pools
                        .iter()
                        .any(|pool| spec.quota_pools.contains(pool))
                        && band < PoolBand::Reserve
                        && (role == "driver"
                            || group_index == 0
                            || (group_index == 1 && req.stakes == Stakes::Routine));
                    eligible.push(Candidate {
                        spec,
                        effort,
                        effort_capped,
                        band,
                        margin,
                        margin_rank: margin_priority_rank(band, margin),
                        stale,
                        need_miss,
                        group_index,
                        effective_group_index: group_index,
                        surplus_promoted: false,
                        preferred,
                        uses_24h: model_uses,
                        peer_index,
                        instance_index: cur_inst,
                    });
                }
            }
        }

        if eligible.is_empty() {
            continue;
        }

        if role != "driver" && req.stakes == Stakes::Routine {
            let best_g0_margin = eligible
                .iter()
                .filter(|c| {
                    c.band == PoolBand::Ok
                        && !c.need_miss
                        && c.group_index == 0
                        && c.margin.is_finite()
                })
                .map(|c| c.margin)
                .reduce(f64::max);
            if let Some(g0_m) = best_g0_margin
                && g0_m < SURPLUS_G0_MAX_MARGIN_PCT
            {
                for cand in &mut eligible {
                    if cand.group_index == 1
                        && cand.band == PoolBand::Ok
                        && !cand.need_miss
                        && cand.margin.is_finite()
                        && cand.margin >= SURPLUS_G1_MIN_MARGIN_PCT
                        && cand.margin - g0_m >= SURPLUS_MIN_MARGIN_GAP_PCT - 1e-9
                    {
                        cand.effective_group_index = 0;
                        cand.surplus_promoted = true;
                    }
                }
            }
        }

        if role == "driver" {
            // Driver never applies quota brakes (tight/reserve/empty) or peer rotation;
            // worker braking preserves remaining quota for the driver.
            eligible.sort_by_key(|c| {
                (!c.preferred, c.effective_group_index, c.peer_index, c.instance_index)
            });
        } else if matches!(req.stakes, Stakes::High | Stakes::Critical) {
            // High and Critical tasks never evade g0 or need-matched specialists due to Tight;
            // within the same group, prefer healthier peers by actual band and margin bucket.
            eligible.sort_by_key(|c| {
                let effective_band = if c.preferred || c.band == PoolBand::Tight {
                    PoolBand::Ok
                } else {
                    c.band
                };
                (
                    effective_band,
                    c.need_miss,
                    !c.preferred,
                    c.effective_group_index,
                    c.band,
                    c.margin_rank,
                    c.uses_24h,
                    c.peer_index,
                    c.instance_index,
                )
            });
        } else {
            eligible.sort_by_key(|c| {
                (
                    if c.preferred { PoolBand::Ok } else { c.band },
                    c.need_miss,
                    !c.preferred,
                    c.effective_group_index,
                    c.band,
                    c.margin_rank,
                    c.uses_24h,
                    c.peer_index,
                    c.instance_index,
                )
            });
        }

        let best = &eligible[0];
        let need_note = match &req.need {
            Some(tag) if best.need_miss => format!(" need={tag}(unmatched)"),
            Some(tag) => format!(" need={tag}"),
            None => String::new(),
        };
        let margin_str = if best.margin.is_finite() {
            format!(" m={:+.1}%", best.margin)
        } else {
            String::new()
        };
        let group_str = if best.surplus_promoted {
            format!("g{}->g0", best.group_index)
        } else {
            format!("g{}", best.group_index)
        };
        let preferred_str = if best.preferred { ", preferred" } else { "" };
        let mut rationale = format!(
            "{} L{}/R{} stakes={}{} | pick {}:{}@{} [{}{}, {}{}, uses24h={}]",
            req.kind,
            level,
            rung_num,
            req.stakes.as_str(),
            need_note,
            best.spec.provider_instance,
            best.spec.id,
            best.effort,
            best.band.as_str(),
            margin_str,
            group_str,
            preferred_str,
            best.uses_24h,
        );
        if degraded {
            rationale.push_str(" DEGRADED");
        }
        if !skip_notes.is_empty() {
            let preview: Vec<&str> = skip_notes.iter().take(4).map(String::as_str).collect();
            rationale.push_str(&format!(" | skip {}", preview.join(", ")));
        }

        return Ok(build_decision(
            best.spec,
            best.effort.clone(),
            best.effort_capped,
            isolation,
            role,
            req.stakes,
            level,
            rung_num,
            degraded,
            req.override_effort.is_some(),
            req.override_reason.clone(),
            best.stale,
            rationale,
        ));
    }

    if any_vendor_block && !any_quota_block {
        return Err(LtgError::new(
            "blocked_no_independent_vendor",
            format!(
                "no eligible candidate for {} outside excluded vendors {:?} (skips: {})",
                req.kind,
                req.exclude_vendors,
                skip_notes.join(", ")
            ),
        ));
    }
    if any_quota_block {
        return Err(LtgError::new(
            "quota_exhausted",
            format!(
                "all eligible candidates for {} shed by quota (skips: {})",
                req.kind,
                skip_notes.join(", ")
            ),
        ));
    }
    Err(LtgError::new(
        "no_eligible_route",
        format!(
            "no eligible candidate for {} L{}/R{} (skips: {})",
            req.kind,
            level,
            start_rung,
            skip_notes.join(", ")
        ),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::epoch_secs_to_iso;
    use std::fs;

    fn base_req(kind: &str) -> RouteRequest {
        RouteRequest {
            kind: kind.to_string(),
            stakes: Stakes::Routine,
            stakes_reason: None,
            attempt: 0,
            est_ctx_tok: 20_000,
            need: None,
            exclude_vendors: Vec::new(),
            override_model: None,
            override_provider: None,
            override_effort: None,
            override_reason: None,
            requested_isolation: None,
            prefer_pools: vec![],
        }
    }

    fn make_quota(pool: &str, pct: f64, reset: u64, updated: u64) -> QuotaEntry {
        QuotaEntry {
            pool: pool.to_string(),
            remaining_pct: pct,
            reset_at: epoch_secs_to_iso(reset),
            updated_at: epoch_secs_to_iso(updated),
            exhausted_until_refresh: false,
        }
    }

    fn healthy_quotas(now: u64) -> Vec<QuotaEntry> {
        let week_reset = now + 302_400; // 3.5 days left (50% of week)
        let month_reset = now + 1_296_000; // 15 days left (50% of month)
        vec![
            make_quota("codex-weekly", 80.0, week_reset, now),
            make_quota("claude-weekly", 80.0, week_reset, now),
            make_quota("claude-fable-weekly", 80.0, week_reset, now),
            make_quota("gemini-weekly", 80.0, week_reset, now),
            make_quota("google-ai-plan-monthly", 80.0, month_reset, now),
        ]
    }

    #[test]
    fn default_catalog_validates_and_includes_carbon() {
        let cat = load_catalog(DEFAULT_MODELS_TOML).unwrap();
        assert_eq!(cat.schema, 3);
        assert!(cat.models.iter().any(|m| m.id == "gemini-4-carbon"));
        assert!(!cat.ignored_models.iter().any(|m| m.model.contains("gemini-4-carbon")));
        assert_eq!(cat.ladders.len(), 7);
    }

    #[test]
    fn ensure_models_toml_upgrades_legacy_schema() {
        let dir = std::env::temp_dir().join(format!("ltg_route_test_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("models.toml"), "schema = 2\n").unwrap();
        let path = ensure_models_toml(&dir).unwrap();
        let content = fs::read_to_string(&path).unwrap();
        assert_eq!(content, DEFAULT_MODELS_TOML);
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn legacy_kinds_are_rejected_with_no_backward_compat() {
        let now = 1_800_000_000;
        for old in ["sweep", "council", "code", "visual"] {
            let err = select_route(DEFAULT_MODELS_TOML, &base_req(old), None, &[], &HashMap::new(), now)
                .unwrap_err();
            assert_eq!(err.code, "invalid_kind");
        }
    }

    #[test]
    fn within_rung_fitness_and_peer_rotation_fix_helium_monopoly() {
        let now = 1_800_000_000;
        // Even with empty/stale quotas, edit R1 uses the configured medium-effort worker.
        let d1 = select_route(DEFAULT_MODELS_TOML, &base_req("edit"), None, &[], &HashMap::new(), now).unwrap();
        assert_eq!(d1.model, "gpt-6.2-sol");
        assert_eq!(d1.effort_key, "reasoningEffort");
        assert_eq!(d1.effort_value, "medium");
        assert_eq!(d1.isolation, "worktree");

        // Review R1 alternates peers gpt-6.2-sol and gemini-helium via 24h usage count.
        let mut rev = base_req("review");
        rev.exclude_vendors = vec!["anthropic".into()];
        let mut uses = HashMap::new();
        let r1 = select_route(DEFAULT_MODELS_TOML, &rev, None, &[], &uses, now).unwrap();
        assert_eq!(r1.model, "gpt-6.2-sol");
        uses.insert("gpt-6.2-sol".to_string(), 1);
        let r2 = select_route(DEFAULT_MODELS_TOML, &rev, None, &[], &uses, now).unwrap();
        assert_eq!(r2.model, "gemini-helium");
        assert_eq!(r2.effort_value, "high");

        let exp = select_route(DEFAULT_MODELS_TOML, &base_req("experiment"), None, &[], &HashMap::new(), now).unwrap();
        assert_eq!(exp.model, "gpt-6.2-sol");

        // After one Sol use, both R1 ladders rotate to Helium at xhigh.
        for kind in ["edit", "experiment"] {
            let d = select_route(DEFAULT_MODELS_TOML, &base_req(kind), None, &[], &uses, now).unwrap();
            assert_eq!(d.model, "gemini-helium");
            assert_eq!(d.options_json, json!({"thought_level": "xhigh"}));
        }

        // Run R1 uses shared isolation and reliable medium-effort fast tier (helium/terra/sonnet at medium).
        let run = select_route(DEFAULT_MODELS_TOML, &base_req("run"), None, &[], &HashMap::new(), now).unwrap();
        assert_eq!(run.isolation, "shared");
        assert_eq!(run.model, "gemini-helium");
        assert_eq!(run.effort_value, "medium");
    }

    #[test]
    fn helium_endpoints_share_vendor_but_have_distinct_efforts_and_pools() {
        let now = 1_800_000_000;
        let mut quotas = healthy_quotas(now);
        let pick = |q: &RouteRequest, pools: &[QuotaEntry]| {
            select_route(DEFAULT_MODELS_TOML, q, None, pools, &HashMap::new(), now)
        };
        let mut req = base_req("review");
        req.exclude_vendors = vec!["anthropic".into()];
        req.need = Some("security".into());
        req.est_ctx_tok = 786_432; // 75% of the unified window
        let weekly = pick(&req, &quotas).unwrap();
        assert_eq!(weekly.model, "gemini-helium");
        assert_eq!(weekly.options_json, json!({"thought_level": "high"}));

        let google = quotas.iter_mut().find(|q| q.pool == "gemini-weekly").unwrap();
        google.remaining_pct = 2.0;
        let monthly = pick(&req, &quotas).unwrap();
        assert_eq!(monthly.model, "google-ai-plan/gemini-helium");
        assert_eq!(monthly.options_json, json!({"variant": "high"}));
        assert_eq!(monthly.quota_pools, ["google-ai-plan-monthly"]);
        req.override_model = Some(monthly.model);
        req.override_reason = Some("check monthly endpoint".into());
        req.override_effort = Some("minimal".into());
        assert_eq!(pick(&req, &quotas).unwrap().effort_value, "minimal");
        req.est_ctx_tok += 1;
        assert_eq!(pick(&req, &quotas).unwrap_err().code, "context_limit_exceeded");
        req.est_ctx_tok -= 1;
        req.exclude_vendors = vec!["google".into()];
        assert_eq!(pick(&req, &quotas).unwrap_err().code, "blocked_no_independent_vendor");

        req.override_model = Some("google-ai-plan/gemini-4-hydrogen".into());
        assert_eq!(pick(&req, &quotas).unwrap_err().code, "unknown_model");
    }

    #[test]
    fn critical_stakes_starts_at_rung3_plus_effort_step_immediately() {
        let now = 1_800_000_000;
        let quotas = healthy_quotas(now);

        // stakes_reason is optional so frontier models are not bogged down in boilerplate.
        let mut bare = base_req("design");
        bare.stakes = Stakes::Critical;
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &bare, None, &quotas, &HashMap::new(), now)
                .unwrap()
                .rung,
            3
        );

        // With reason, attempt 0 starts at L3 -> Rung 3's configured effort (design R3 = xhigh).
        let mut req = base_req("design");
        req.stakes = Stakes::Critical;
        req.stakes_reason = Some("initial project architecture".to_string());
        let d = select_route(DEFAULT_MODELS_TOML, &req, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d.rung, 3);
        assert_eq!(d.level, 3);
        assert_eq!(d.model, "gpt-6.3-astra");
        assert_eq!(d.effort_value, "xhigh");
        assert!(!d.effort_capped);

        // Retrying a critical design advances one effort step (xhigh -> max).
        req.attempt = 1;
        let d_retry = select_route(DEFAULT_MODELS_TOML, &req, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_retry.level, 4);
        assert_eq!(d_retry.effort_value, "max");

        // Critical edit starts at Rung 3's configured high effort on attempt 0 and escalates on retry.
        let mut edit_req = base_req("edit");
        edit_req.stakes = Stakes::Critical;
        edit_req.stakes_reason = Some("irreversible schema migration".to_string());
        let d_edit = select_route(DEFAULT_MODELS_TOML, &edit_req, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_edit.rung, 3);
        assert_eq!(d_edit.level, 3);
        assert_eq!(d_edit.effort_value, "high");
        edit_req.attempt = 1;
        let d_edit_retry = select_route(DEFAULT_MODELS_TOML, &edit_req, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_edit_retry.effort_value, "xhigh");

        // Excluding anthropic and openai on critical design selects Google's neon at xhigh (capped on retry).
        req.attempt = 1;
        req.exclude_vendors = vec!["anthropic".into(), "openai".into()];
        let d_g = select_route(DEFAULT_MODELS_TOML, &req, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_g.model, "gemini-4-neon");
        assert_eq!(d_g.effort_value, "xhigh");
        assert!(d_g.effort_capped);
    }

    #[test]
    fn preferred_pool_leads_every_rung_without_overriding_fitness_or_reserves() {
        let now = 1_800_000_000;
        let pick = |req: &RouteRequest, pools: &[QuotaEntry]| {
            select_route(DEFAULT_MODELS_TOML, req, None, pools, &HashMap::new(), now).unwrap()
        };
        let with_claude = |pct: f64| {
            let mut quotas = healthy_quotas(now);
            for q in quotas.iter_mut().filter(|q| q.pool.starts_with("claude")) {
                q.remaining_pct = pct;
            }
            quotas
        };
        let prefer = |kind: &str| RouteRequest {
            prefer_pools: vec!["claude-weekly".into()],
            ..base_req(kind)
        };

        // Far over pace (10% left, half the week to go), Claude would normally be avoided.
        let over_pace = with_claude(10.0);
        assert_ne!(pick(&base_req("edit"), &over_pace).underlying_vendor, "anthropic");
        // An unknown reading must not cancel the preference either.
        for pools in [&over_pace[..], &[]] {
            for (kind, _, _) in KINDS {
                for stakes in [Stakes::Routine, Stakes::High, Stakes::Critical] {
                    let mut req = prefer(kind);
                    req.stakes = stakes;
                    if *kind == "review" {
                        req.exclude_vendors = vec!["openai".into()];
                    }
                    let d = pick(&req, pools);
                    assert_eq!(d.underlying_vendor, "anthropic", "{}", d.rationale);
                    assert_eq!(d.rung, stakes.base_level(), "{}", d.rationale);
                    assert!(d.rationale.contains("g0, preferred"), "{}", d.rationale);
                }
            }
        }

        // Independence and specialty needs still win.
        let mut review = prefer("review");
        review.exclude_vendors = vec!["anthropic".into()];
        assert_ne!(pick(&review, &over_pace).underlying_vendor, "anthropic");
        let mut video = prefer("view");
        video.need = Some("video".into());
        assert_eq!(pick(&video, &over_pace).model, "gemini-helium");

        // The reserve ends it, and a last-resort worker never leads.
        let reserve = with_claude(4.0);
        assert_ne!(pick(&prefer("edit"), &reserve).underlying_vendor, "anthropic");
        let mut read = prefer("read");
        read.prefer_pools = vec!["google-ai-plan-monthly".into()];
        assert_eq!(pick(&read, &healthy_quotas(now)).model, "claude-haiku-5-5");

        // Drivers follow the preference and return to the usual order at the reserve.
        let caps = json!({"providers":[
            {"providerInstanceId":"antigravity","models":["gemini-4-neon"]},
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-opus-5-6","claude-fable-5-2"]}
        ]});
        let driver = |pools: &[QuotaEntry], prefer: &[&str]| {
            let prefer = prefer.iter().map(|p| p.to_string()).collect();
            select_driver(DEFAULT_MODELS_TOML, Stakes::High, 2000, &caps, pools, now, prefer)
                .unwrap()
                .model
        };
        assert_eq!(driver(&over_pace, &[]), "gemini-4-neon");
        assert_eq!(driver(&over_pace, &["claude-weekly"]), "claude-opus-5-6");
        assert_eq!(driver(&reserve, &["claude-weekly"]), "gemini-4-neon");

        // With two preferred pools the driver keeps the listed order between them.
        let both = ["claude-weekly", "codex-weekly"];
        assert_eq!(driver(&over_pace, &both), "claude-opus-5-6");
        assert_eq!(driver(&reserve, &both), "gpt-6.3-astra");
    }

    #[test]
    fn two_preferred_pools_share_work_ahead_of_every_other_pool() {
        let now = 1_800_000_000;
        // Remaining share at half the week. The unpreferred Gemini pools are untouched.
        let vendor = |kind: &str, stakes: Stakes, claude: f64, codex: f64| {
            let mut quotas = healthy_quotas(now);
            for q in &mut quotas {
                q.remaining_pct = match q.pool.split('-').next() {
                    Some("claude") => claude,
                    Some("codex") => codex,
                    _ => 100.0,
                };
            }
            let req = RouteRequest {
                stakes,
                prefer_pools: vec!["claude-weekly".into(), "codex-weekly".into()],
                ..base_req(kind)
            };
            select_route(DEFAULT_MODELS_TOML, &req, None, &quotas, &HashMap::new(), now)
                .unwrap()
                .underlying_vendor
        };
        for kind in ["run", "edit", "experiment", "design"] {
            for stakes in [Stakes::Routine, Stakes::High, Stakes::Critical] {
                // Both far over pace: still one of the two, never Gemini.
                assert_ne!(vendor(kind, stakes, 12.0, 10.0), "google", "{kind}");
                // One at its reserve: the other takes over.
                assert_eq!(vendor(kind, stakes, 4.0, 10.0), "openai", "{kind}");
                assert_eq!(vendor(kind, stakes, 10.0, 4.0), "anthropic", "{kind}");
            }
        }
        // Codex is only a backup for harder reads, so there it leads for routine work alone.
        assert_eq!(vendor("read", Stakes::Routine, 4.0, 10.0), "openai");
        assert_eq!(vendor("read", Stakes::High, 4.0, 10.0), "google");
        // Between equal peers, the pool with more headroom goes first.
        assert_eq!(vendor("edit", Stakes::Routine, 40.0, 20.0), "anthropic");
        assert_eq!(vendor("edit", Stakes::Routine, 20.0, 40.0), "openai");
    }

    #[test]
    fn need_tags_and_neon_vs_carbon_specialties_route_accurately() {
        let now = 1_800_000_000;
        let quotas = healthy_quotas(now);

        // Review requires exclude_vendors.
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &base_req("review"), None, &quotas, &HashMap::new(), now)
                .unwrap_err()
                .code,
            "missing_exclude_vendors"
        );

        // High-stakes review selects gemini-4-neon ahead of carbon (31-7 head-to-head, Bug Hunt 60.4 vs 57.3, 25% cheaper).
        let mut rev = base_req("review");
        rev.stakes = Stakes::High;
        rev.stakes_reason = Some("backtest audit".into());
        rev.exclude_vendors = vec!["openai".into()];
        let d_rev = select_route(DEFAULT_MODELS_TOML, &rev, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_rev.model, "gemini-4-neon");
        assert_eq!(d_rev.effort_value, "high");

        // View R2 prefers the primary vision specialist over the secondary one.
        let mut view_vis = base_req("view");
        view_vis.stakes = Stakes::High;
        view_vis.stakes_reason = Some("pixel-accurate visual check".into());
        view_vis.need = Some("vision".into());
        let d_vis = select_route(DEFAULT_MODELS_TOML, &view_vis, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_vis.model, "claude-opus-5-6");

        // View R1 with need=cua picks claude-sonnet-5-6; need=video picks gemini-helium.
        let mut vis_cua = base_req("view");
        vis_cua.need = Some("cua".into());
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &vis_cua, None, &quotas, &HashMap::new(), now)
                .unwrap()
                .model,
            "claude-sonnet-5-6"
        );
        let mut vis_vid = base_req("view");
        vis_vid.need = Some("video".into());
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &vis_vid, None, &quotas, &HashMap::new(), now)
                .unwrap()
                .model,
            "gemini-helium"
        );
    }

    #[test]
    fn override_honors_live_context_and_reserves() {
        let mut req = base_req("edit");
        req.override_model = Some("gpt-6.2-sol".into());
        req.override_reason = Some("explicit choice".into());
        let caps = serde_json::json!({"providers":[{"providerInstanceId":"codex","models":[{"id":"gpt-6.2-sol","contextWindow":475000}]}]});
        let now = 1_800_000_000;
        let low = [make_quota("codex-weekly", 5., now + 600, now)];
        let select = |q: &RouteRequest| {
            select_route(
                DEFAULT_MODELS_TOML,
                q,
                Some(&caps),
                &low,
                &HashMap::new(),
                now,
            )
        };
        assert_eq!(select(&req).unwrap_err().code, "quota_exhausted");
        req.est_ctx_tok = 360000;
        assert_eq!(select(&req).unwrap_err().code, "context_limit_exceeded");
    }

    #[test]
    fn per_pool_staleness_and_stakes_reserve_and_mirror_spillover() {
        let now = 1_800_000_000;
        let week_reset = now + 302_400;
        let month_reset = now + 1_296_000;
        let stale_ts = now - 8 * 3600;

        // Even if google-ai-plan-monthly is stale, a 2% claude-fable-weekly STILL blocks Fable!
        let quotas = vec![
            make_quota("claude-weekly", 80.0, week_reset, now),
            make_quota("claude-fable-weekly", 2.0, week_reset, now),
            make_quota("codex-weekly", 80.0, week_reset, now),
            make_quota("gemini-weekly", 80.0, week_reset, now),
            make_quota("google-ai-plan-monthly", 50.0, month_reset, stale_ts),
        ];
        let mut req = base_req("design");
        req.stakes = Stakes::Critical;
        req.stakes_reason = Some("major strategy".into());
        // Simulate an independent challenge to the OpenAI driver.
        req.exclude_vendors = vec!["openai".into()];
        let d = select_route(DEFAULT_MODELS_TOML, &req, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d.model, "gemini-4-neon");

        // At 4.5% remaining (Reserve band, <= 5%), routine/high are shed, but critical is admitted.
        let reserve_quotas = vec![
            make_quota("codex-weekly", 4.5, week_reset, now),
            make_quota("claude-weekly", 4.5, week_reset, now),
            make_quota("claude-fable-weekly", 4.5, week_reset, now),
            make_quota("gemini-weekly", 4.5, week_reset, now),
            make_quota("google-ai-plan-monthly", 4.5, month_reset, now),
        ];
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &base_req("edit"), None, &reserve_quotas, &HashMap::new(), now)
                .unwrap_err()
                .code,
            "quota_exhausted"
        );
        let d_crit = select_route(DEFAULT_MODELS_TOML, &req, None, &reserve_quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_crit.model, "claude-fable-5-2");

        // Antigravity gemini-weekly tight/empty spills cleanly to opencode google-ai-plan mirror!
        let spill_quotas = vec![
            make_quota("claude-weekly", 80.0, week_reset, now),
            make_quota("codex-weekly", 80.0, week_reset, now),
            make_quota("gemini-weekly", 2.0, week_reset, now),
            make_quota("google-ai-plan-monthly", 80.0, month_reset, now),
        ];
        let mut rev = base_req("review");
        rev.stakes = Stakes::High;
        rev.stakes_reason = Some("audit".into());
        rev.exclude_vendors = vec!["openai".into(), "anthropic".into()];
        let d_spill = select_route(DEFAULT_MODELS_TOML, &rev, None, &spill_quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_spill.provider_instance, "opencode");
        assert_eq!(d_spill.model, "google-ai-plan/gemini-4-neon");
        assert_eq!(d_spill.underlying_vendor, "google");

        // Logical model override (e.g. gemini-4-carbon) also spills to opencode mirror when gemini-weekly is empty.
        let mut ov_spill = base_req("design");
        ov_spill.stakes = Stakes::Critical;
        ov_spill.stakes_reason = Some("ltg strategy regular".into());
        ov_spill.override_model = Some("gemini-4-carbon".into());
        ov_spill.override_effort = Some("high".into());
        ov_spill.override_reason = Some("ltg strategy regular".into());
        let d_ov_spill = select_route(DEFAULT_MODELS_TOML, &ov_spill, None, &spill_quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_ov_spill.provider_instance, "opencode");
        assert_eq!(d_ov_spill.model, "google-ai-plan/gemini-4-carbon");
        assert_eq!(d_ov_spill.effort_value, "high");
    }

    #[test]
    fn upward_fallback_recovers_when_starting_rung_is_emptied() {
        let now = 1_800_000_000;
        let quotas = healthy_quotas(now);
        // Capabilities only contain Rung 2 models for read -> R1 is emptied, must search upward to R2.
        let caps = json!({
            "providers": [
                {"providerInstanceId": "codex", "canRunChildTask": true, "models": [{"id": "gpt-6.1-terra"}]},
                {"providerInstanceId": "antigravity", "canRunChildTask": true, "models": [{"id": "gemini-helium"}]}
            ]
        });
        let d = select_route(DEFAULT_MODELS_TOML, &base_req("read"), Some(&caps), &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d.rung, 2);
        assert!(!d.degraded);
        assert!(matches!(d.model.as_str(), "gemini-helium" | "gpt-6.1-terra"));
    }

    #[test]
    fn haiku_100k_cap_and_top_override_and_empty_caps() {
        let now = 1_800_000_000;
        let quotas = healthy_quotas(now);
        let mut big_read = base_req("read");
        big_read.est_ctx_tok = 150_000;
        let d = select_route(DEFAULT_MODELS_TOML, &big_read, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d.model, "gpt-6-luna");

        // Override with pseudo-effort "top" resolves to model's max allowed effort.
        let mut ov = base_req("edit");
        ov.override_model = Some("gemini-4-carbon".into());
        ov.override_effort = Some("top".into());
        ov.override_reason = Some("deep defensive audit".into());
        let d_ov = select_route(DEFAULT_MODELS_TOML, &ov, None, &quotas, &HashMap::new(), now).unwrap();
        assert_eq!(d_ov.effort_value, "high");

        // Unknown effort string is rejected (never silently mapped to medium).
        ov.override_effort = Some("mega".into());
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &ov, None, &quotas, &HashMap::new(), now)
                .unwrap_err()
                .code,
            "invalid_effort"
        );

        // Explicitly empty live providers list means 0 available models (not disabled filter).
        let empty_caps = json!({"providers": []});
        assert_eq!(
            select_route(DEFAULT_MODELS_TOML, &base_req("edit"), Some(&empty_caps), &quotas, &HashMap::new(), now)
                .unwrap_err()
                .code,
            "no_eligible_route"
        );
    }

    #[test]
    fn live_catalog_detection_ignores_disabled_and_tracks_all_models() {
        let caps = json!({
            "providers": [
                {
                    "providerInstanceId": "codex", "canRunChildTask": true,
                    "models": [
                        {"id": "gpt-6.2-sol"}, {"id": "gpt-6.2-astra"}, {"id": "gpt-6.3-astra"}, {"id": "gpt-6.1-terra"},
                        {"id": "gpt-6.1-sol"}, {"id": "gpt-6-astra"}, {"id": "gpt-6-sol"},
                        {"id": "gpt-6-luna"}, {"id": "gpt-5.6-luna"}
                    ]
                },
                {
                    "providerInstanceId": "claudeAgent", "canRunChildTask": true,
                    "models": [
                        {"id": "claude-opus-5-6"}, {"id": "claude-sonnet-5-6"},
                        {"id": "claude-opus-5-5"}, {"id": "claude-sonnet-5-5"}, {"id": "claude-fable-5-2"},
                        {"id": "claude-haiku-5-5"}, {"id": "claude-fable-5-1"}, {"id": "claude-fable-5"},
                        {"id": "claude-opus-5"}, {"id": "claude-opus-4-8"}, {"id": "claude-opus-4-7"},
                        {"id": "claude-opus-4-6"}, {"id": "claude-opus-4-5"}, {"id": "claude-sonnet-5"},
                        {"id": "claude-sonnet-4-6"}, {"id": "claude-haiku-4-5"}
                    ]
                },
                {
                    "providerInstanceId": "antigravity", "canRunChildTask": true,
                    "models": [
                        {"id": "gemini-4-neon"}, {"id": "gemini-4-carbon"}, {"id": "gemini-4-hydrogen"}, {"id": "gemini-helium"},
                        {"id": "gemini-pro-orchestrator-neon"}, {"id": "gemini-pro-orchestrator"},
                        {"id": "gemini-pro-orchestrator-argon"}, {"id": "claude-opus-5-5"}, {"id": "claude-sonnet-5-5"}
                    ]
                },
                {
                    "providerInstanceId": "opencode", "canRunChildTask": true,
                    "models": [
                        {"id": "google-ai-plan/gemini-3.5-flash-lite"}, {"id": "google-ai-plan/gemini-4-carbon"},
                        {"id": "google-ai-plan/gemini-helium"},
                        {"id": "google-ai-plan/gemini-4-hydrogen"}, {"id": "google-ai-plan/gemini-4-neon"},
                        {"id": "google-ai-plan/gemini-flash-lite-latest"}, {"id": "opencode/big-pickle"},
                        {"id": "opencode/deepseek-v4.1-flash-free"}, {"id": "opencode/flint-v1.1-free"},
                        {"id": "opencode/nemotron-3.5-lightning-free"}, {"id": "opencode/nemotron-3.5-super-vl-free"},
                        {"id": "opencode/hy4-flash-free"}, {"id": "opencode/subq-savant-1.4-free"},
                        {"id": "opencode/mimo-v2.6-flash-free"}, {"id": "opencode/iceman-free"}
                    ]
                },
                {
                    "providerInstanceId": "fx", "canRunChildTask": false,
                    "constraints": ["Provider instance is disabled."],
                    "models": [{"id": "default"}]
                }
            ]
        });
        assert!(detect_new_models(DEFAULT_MODELS_TOML, &caps).is_empty());
        assert!(detect_removed_models(DEFAULT_MODELS_TOML, &caps).is_empty());
        for id in ["claude-opus-5-5", "claude-sonnet-5-5"] {
            let mut req = base_req("edit");
            req.override_model = Some(id.into());
            req.override_reason = Some("check retired Claude ID".into());
            let err = select_route(DEFAULT_MODELS_TOML, &req, Some(&caps), &[], &HashMap::new(), 0)
                .unwrap_err();
            assert_eq!(err.code, "unknown_model");
        }
    }

    #[test]
    fn driver_uses_confirmed_models_and_respects_quota_and_effort() {
        let now = 1_800_000_000;
        let caps = json!({"providers":[
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-fable-5-2"]},
            {"providerInstanceId":"antigravity","models":["gemini-4-neon"]}
        ]});
        for (stakes, effort) in [
            (Stakes::Routine, "medium"),
            (Stakes::High, "high"),
            (Stakes::Critical, "xhigh"),
        ] {
            let d = select_driver(DEFAULT_MODELS_TOML, stakes, 2000, &caps, &[], now, vec![]).unwrap();
            assert_eq!(d.model, "gemini-4-neon");
            assert_eq!(d.options_json["thought_level"], effort);
        }
        // Driver stays on its primary model even when quotas are Empty (<= 3%);
        // worker braking preserves capacity for the driver.
        let spent = [make_quota("gemini-weekly", 2., now + 86400, now)];
        for stakes in [Stakes::High, Stakes::Critical] {
            let d = select_driver(DEFAULT_MODELS_TOML, stakes, 2000, &caps, &spent, now, vec![]).unwrap();
            assert_eq!(d.model, "gemini-4-neon");
        }
        let spent_both = [
            make_quota("gemini-weekly", 2., now + 86400, now),
            make_quota("codex-weekly", 2., now + 86400, now),
        ];
        for stakes in [Stakes::High, Stakes::Critical] {
            let d =
                select_driver(DEFAULT_MODELS_TOML, stakes, 2000, &caps, &spent_both, now, vec![]).unwrap();
            assert_eq!(d.model, "gemini-4-neon");
        }
        // When the primary driver model is unavailable in live capabilities, driver falls back to the next provider.
        let no_gemini = json!({"providers":[
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-fable-5-2"]}
        ]});
        let d_fallback =
            select_driver(DEFAULT_MODELS_TOML, Stakes::High, 2000, &no_gemini, &spent, now, vec![]).unwrap();
        assert_eq!(d_fallback.model, "gpt-6.3-astra");
        let with_opus = json!({"providers":[
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-opus-5-6","claude-fable-5-2","claude-sonnet-5-6"]}
        ]});
        for (stakes, effort) in [
            (Stakes::Routine, "medium"),
            (Stakes::High, "high"),
            (Stakes::Critical, "xhigh"),
        ] {
            let d = select_driver(DEFAULT_MODELS_TOML, stakes, 750_000, &with_opus, &[], now, vec![]).unwrap();
            assert_eq!(d.model, "claude-opus-5-6");
            assert_eq!(d.options_json, json!({"effort": effort}));
        }
        let larger = select_driver(DEFAULT_MODELS_TOML, Stakes::High, 750_001, &with_opus, &[], now, vec![]).unwrap();
        assert_eq!(larger.model, "gpt-6.3-astra");
        let partial = json!({"providers":[{"providerInstanceId":"codex","omittedModels":4,
            "models":[{"id":"gpt-6.3-astra", "efforts":["medium"]}]}]});
        let d = select_driver(
            DEFAULT_MODELS_TOML,
            Stakes::Critical,
            10,
            &partial,
            &[],
            now,
            vec![],
        )
        .unwrap();
        assert_eq!(d.model, "gpt-6.3-astra");
        assert_eq!(d.effort_value, "medium");
        assert!(d.effort_capped);
        assert!(
            select_driver(DEFAULT_MODELS_TOML, Stakes::High, 900_000, &caps, &[], now, vec![]).is_err()
        );
        assert!(
            select_route(
                DEFAULT_MODELS_TOML,
                &base_req("driver"),
                None,
                &[],
                &HashMap::new(),
                now
            )
            .is_err()
        );
    }

    #[test]
    fn retired_astra_is_ignored_and_cannot_be_selected() {
        let caps = json!({"providers":[
            {"providerInstanceId":"codex","models":["gpt-6.2-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-fable-5-2"]}
        ]});
        assert!(detect_new_models(DEFAULT_MODELS_TOML, &caps).is_empty());
        let driver = select_driver(DEFAULT_MODELS_TOML, Stakes::Critical, 0, &caps, &[], 0, vec![]).unwrap();
        assert_eq!(driver.model, "claude-fable-5-2");
        let mut req = base_req("design");
        req.override_model = Some("gpt-6.2-astra".into());
        req.override_reason = Some("test legacy override".into());
        let err = select_route(DEFAULT_MODELS_TOML, &req, Some(&caps), &[], &HashMap::new(), 0)
            .unwrap_err();
        assert_eq!(err.code, "unknown_model");
    }

    #[test]
    fn astra_persistent_is_opt_in() {
        let mut req = base_req("design");
        req.attempt = usize::MAX;
        let pick = |req: &RouteRequest| {
            select_route(DEFAULT_MODELS_TOML, req, None, &[], &HashMap::new(), 0).unwrap()
        };
        assert_eq!(pick(&req).effort_value, "ultra");
        req.override_model = Some("gpt-6.3-astra".into());
        req.override_reason = Some("explicit test".into());
        req.override_effort = Some("top".into());
        assert_eq!(pick(&req).effort_value, "ultra");
        req.override_effort = Some("persistent".into());
        assert_eq!(pick(&req).effort_value, "persistent");
    }

    #[test]
    fn clamps_effort_to_live_orca_and_t3_capabilities() {
        let now = 1_796_000_000u64;
        let quotas = healthy_quotas(now);

        // Orca advertises antigravity:gemini-4-neon with only low/medium/high (no xhigh)
        // and claude-fable-5-2 without ultrathink.
        let orca_caps = json!({
            "host": "orca",
            "providers": [
                {
                    "providerInstanceId": "antigravity",
                    "canRunChildTask": true,
                    "models": [
                        {"id": "gemini-4-neon", "efforts": ["low", "medium", "high"]}
                    ]
                },
                {
                    "providerInstanceId": "claudeAgent",
                    "canRunChildTask": true,
                    "models": [
                        {"id": "claude-fable-5-2", "efforts": ["low", "medium", "high", "xhigh", "max"]}
                    ]
                }
            ]
        });

        // review R3 has gemini-4-neon@xhigh; with anthropic+openai excluded, neon is chosen
        // and must clamp xhigh -> high to match Orca's live capabilities.
        let mut rev = base_req("review");
        rev.stakes = Stakes::Critical;
        rev.stakes_reason = Some("architecture audit".into());
        rev.exclude_vendors = vec!["anthropic".into(), "openai".into()];
        let d = select_route(
            DEFAULT_MODELS_TOML,
            &rev,
            Some(&orca_caps),
            &quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d.model, "gemini-4-neon");
        assert_eq!(d.effort_value, "high");
        assert!(d.effort_capped);

        // Override requesting ultrathink on Orca claude-fable-5-2 clamps to max.
        let mut ov = base_req("design");
        ov.override_model = Some("claude-fable-5-2".into());
        ov.override_effort = Some("ultrathink".into());
        ov.override_reason = Some("deep verification".into());
        let d_ov = select_route(
            DEFAULT_MODELS_TOML,
            &ov,
            Some(&orca_caps),
            &quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_ov.effort_value, "max");
        assert!(d_ov.effort_capped);

        // T3 capabilities format (options[].values) also clamps cleanly.
        let t3_caps = json!({
            "providers": [
                {
                    "providerInstanceId": "antigravity",
                    "canRunChildTask": true,
                    "models": [
                        {
                            "id": "gemini-4-neon",
                            "options": [{"id": "thought_level", "values": ["low", "medium", "high"]}]
                        }
                    ]
                }
            ]
        });
        let d_t3 = select_route(
            DEFAULT_MODELS_TOML,
            &rev,
            Some(&t3_caps),
            &quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_t3.effort_value, "high");
        assert!(d_t3.effort_capped);
    }

    #[test]
    fn exhausted_until_refresh_blocks_pool_without_reset_timestamp() {
        let now = 1_800_000_000;
        let caps = json!({
            "providers": [
                {
                    "providerInstanceId": "opencode",
                    "models": [
                        "google-ai-plan/gemini-4-neon",
                        "google-ai-plan/gemini-3.5-flash-lite"
                    ]
                },
                {
                    "providerInstanceId": "codex",
                    "models": ["gpt-6.3-astra", "gpt-6.2-sol"]
                }
            ]
        });
        let exhausted = vec![
            QuotaEntry {
                pool: "google-ai-plan-monthly".into(),
                remaining_pct: 0.0,
                reset_at: String::new(),
                // Even well beyond 6h staleness, explicit exhausted_until_refresh remains Empty.
                updated_at: epoch_secs_to_iso(now - 48 * 3600),
                exhausted_until_refresh: true,
            },
            make_quota("codex-weekly", 80.0, now + 302_400, now),
        ];

        let mut req = base_req("edit");
        req.stakes = Stakes::High;
        req.stakes_reason = Some("monthly allowance exhaustion test".into());
        let d = select_route(
            DEFAULT_MODELS_TOML,
            &req,
            Some(&caps),
            &exhausted,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_ne!(d.provider_instance, "opencode");
        assert_eq!(d.provider_instance, "codex");

        // Explicit override on the exhausted pool is also rejected.
        let mut ov = base_req("edit");
        ov.override_model = Some("google-ai-plan/gemini-4-neon".into());
        ov.override_provider = Some("opencode".into());
        ov.override_reason = Some("explicit check".into());
        assert_eq!(
            select_route(
                DEFAULT_MODELS_TOML,
                &ov,
                Some(&caps),
                &exhausted,
                &HashMap::new(),
                now,
            )
            .unwrap_err()
            .code,
            "quota_exhausted"
        );

        // Once refreshed with a fresh valid reading, the pool becomes eligible again.
        let refreshed = vec![
            make_quota("google-ai-plan-monthly", 90.0, now + 1_296_000, now),
            make_quota("codex-weekly", 80.0, now + 302_400, now),
        ];
        let d_refreshed = select_route(
            DEFAULT_MODELS_TOML,
            &ov,
            Some(&caps),
            &refreshed,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_refreshed.model, "google-ai-plan/gemini-4-neon");
    }

    #[test]
    fn within_group_margin_bucket_prefers_surplus_peer_and_rotates_within_bucket() {
        let now = 1_800_000_000;
        let full_week = now + 7 * 86_400; // rem_time_pct = 100.0 -> margin == remaining_pct - 100.0

        // In design R3 g0, both Claude peers have margin
        // 0.0% (bucket 0) while codex and gemini have -3.0% (bucket +2). Claude wins even with higher uses.
        let skewed_quotas = vec![
            make_quota("codex-weekly", 97.0, full_week, now),
            make_quota("claude-weekly", 100.0, full_week, now),
            make_quota("claude-fable-weekly", 100.0, full_week, now),
            make_quota("gemini-weekly", 97.0, full_week, now),
        ];
        let mut req = base_req("design");
        req.stakes = Stakes::Critical;
        let mut uses = HashMap::new();
        uses.insert("claude-fable-5-2".to_string(), 5);
        uses.insert("claude-opus-5-6".to_string(), 6);
        let d = select_route(DEFAULT_MODELS_TOML, &req, None, &skewed_quotas, &uses, now).unwrap();
        assert_eq!(d.model, "claude-fable-5-2");

        // When codex and claude are in the same 2% margin bucket (-1.5% vs -0.5% -> both [-2%, 0%))
        // while gemini is in a worse bucket (-3.5%), local 24h uses rotates cleanly back to gpt-6.3-astra.
        let near_equal_quotas = vec![
            make_quota("codex-weekly", 98.5, full_week, now),
            make_quota("claude-weekly", 99.5, full_week, now),
            make_quota("claude-fable-weekly", 99.5, full_week, now),
            make_quota("gemini-weekly", 96.5, full_week, now),
        ];
        let d_rot =
            select_route(DEFAULT_MODELS_TOML, &req, None, &near_equal_quotas, &uses, now).unwrap();
        assert_eq!(d_rot.model, "gpt-6.3-astra");
    }

    #[test]
    fn non_critical_surplus_soft_spill_promotes_g1_without_affecting_critical_driver_or_g2() {
        let now = 1_800_000_000;
        let half_week = now + 302_400; // rem_time_pct = 50.0 -> margin = remaining_pct - 50.0

        // codex m = -3.0% (< 0%, Ok), claude m = -2.0% (< 0%, Ok), gemini m = +10.0% (>= 0%, gap >= 5%).
        let surplus_quotas = vec![
            make_quota("codex-weekly", 47.0, half_week, now),
            make_quota("gemini-weekly", 60.0, half_week, now),
            make_quota("claude-weekly", 48.0, half_week, now),
            make_quota("claude-fable-weekly", 60.0, half_week, now),
            make_quota("google-ai-plan-monthly", 48.0, now + 1_296_000, now),
        ];

        // view R1 (routine): g0=(gpt-6.1-terra | claude-sonnet-5-6, max m=-2.0% < 0%) soft-spills
        // to g1 gemini-helium (m=+10.0%, gap=12.0% >= 5.0%).
        let d_view = select_route(
            DEFAULT_MODELS_TOML,
            &base_req("view"),
            None,
            &surplus_quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_view.model, "gemini-helium");
        assert!(d_view.rationale.contains("g1->g0"), "rationale={}", d_view.rationale);

        // If g0 is at or above pace (m >= 0.0%), g0 stays primary even if g1 has much higher margin.
        let on_pace_quotas = vec![
            make_quota("codex-weekly", 51.0, half_week, now),  // m = +1.0%
            make_quota("claude-weekly", 51.0, half_week, now), // m = +1.0%
            make_quota("gemini-weekly", 90.0, half_week, now), // m = +40.0%
            make_quota("claude-fable-weekly", 90.0, half_week, now),
        ];
        let d_keep = select_route(
            DEFAULT_MODELS_TOML,
            &base_req("view"),
            None,
            &on_pace_quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_keep.model, "gpt-6.1-terra");

        // g2 (last-resort) must NOT be soft-promoted ahead of g0/g1 even when g2 has large surplus.
        let gemini_surplus = vec![
            make_quota("codex-weekly", 47.0, half_week, now),   // m = -3.0%
            make_quota("gemini-weekly", 80.0, half_week, now),  // m = +30.0%
            make_quota("claude-weekly", 47.0, half_week, now),  // m = -3.0%
            make_quota("claude-fable-weekly", 47.0, half_week, now),
        ];
        let mut read_g2 = base_req("read");
        read_g2.est_ctx_tok = 150_000; // skips Haiku (100k cap), leaving g1=luna (m=-3%) and g2=flash-lite
        let g2_quotas = vec![
            make_quota("codex-weekly", 47.0, half_week, now), // m = -3.0%
            make_quota("google-ai-plan-monthly", 90.0, now + 1_296_000, now), // m = +40.0%
        ];
        let d_g2 = select_route(
            DEFAULT_MODELS_TOML,
            &read_g2,
            None,
            &g2_quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_g2.model, "gpt-6-luna");

        // experiment R3 (critical): g0=(Astra | Fable | Opus, max m=-3%) must NOT
        // soft-spill to g1 gemini-4-neon (m=+30%) because critical stakes never soft-spill.
        let mut crit_exp = base_req("experiment");
        crit_exp.stakes = Stakes::Critical;
        let d_crit = select_route(
            DEFAULT_MODELS_TOML,
            &crit_exp,
            None,
            &gemini_surplus,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_crit.model, "gpt-6.3-astra");

        // driver must NOT soft-spill from g0 (gemini-4-neon) to g1 (claude-opus-5-6).
        let caps = json!({"providers":[
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-fable-5-2", "claude-opus-5-6"]},
            {"providerInstanceId":"antigravity","models":["gemini-4-neon"]}
        ]});
        let driver_quotas = [
            make_quota("gemini-weekly", 48.0, half_week, now),
            make_quota("claude-weekly", 60.0, half_week, now),
        ];
        let d_drv = select_driver(
            DEFAULT_MODELS_TOML,
            Stakes::Routine,
            2_000,
            &caps,
            &driver_quotas,
            now,
            vec![],
        )
        .unwrap();
        assert_eq!(d_drv.model, "gemini-4-neon");
    }

    #[test]
    fn pace_margin_brakes_ignore_5h_skip_driver_and_preserve_critical_models() {
        let now = 1_800_000_000;
        let early_week = now + 165 * 3600; // rem_time_pct ~= 98.21% (3h after reset)
        let near_reset = now + 17 * 3600;  // rem_time_pct ~= 10.12% (17h before reset)
        let very_near = now + 3 * 3600;    // rem_time_pct ~= 1.79% (3h before reset)

        // 1. 5% pace-excess brake (Tight) works immediately even early in the week,
        //    and 10% remaining near reset is Ok (not falsely blocked as Reserve).
        let early_quotas = vec![
            make_quota("gemini-weekly", 93.0, early_week, now), // m = -5.2% -> Tight
            make_quota("codex-weekly", 96.0, early_week, now),  // m = -2.2% -> Ok (bucket +2)
            make_quota("claude-weekly", 10.0, near_reset, now), // m = -0.1% -> Ok (bucket +1)
            make_quota("claude-fable-weekly", 39.0, near_reset, now),
        ];
        // edit R1 g0 = sol | helium | sonnet: Claude (-0.1%) beats Codex (-2.2%) and Tight Gemini (-5.2%).
        let d_edit = select_route(
            DEFAULT_MODELS_TOML,
            &base_req("edit"),
            None,
            &early_quotas,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_edit.model, "claude-sonnet-5-6");
        assert_eq!(d_edit.effort_value, "medium");

        // Excluding anthropic: Codex (-2.2%, Ok) beats Gemini (-5.2%, Tight) even with higher uses_24h.
        let mut edit_no_claude = base_req("edit");
        edit_no_claude.exclude_vendors = vec!["anthropic".into()];
        let mut uses = HashMap::new();
        uses.insert("gpt-6.2-sol".to_string(), 30);
        let d_codex = select_route(
            DEFAULT_MODELS_TOML,
            &edit_no_claude,
            None,
            &early_quotas,
            &uses,
            now,
        )
        .unwrap();
        assert_eq!(d_codex.model, "gpt-6.2-sol");

        // 2. Remaining <= 5% triggers Reserve regardless of positive pace margin!
        let reserve_ahead_of_pace = vec![
            make_quota("codex-weekly", 5.0, very_near, now), // m = +3.2%, but remaining <= 5% -> Reserve
            make_quota("claude-weekly", 5.0, very_near, now),
            make_quota("claude-fable-weekly", 5.0, very_near, now),
            make_quota("gemini-weekly", 5.0, very_near, now),
            make_quota("google-ai-plan-monthly", 5.0, now + 86_400, now),
        ];
        assert_eq!(
            select_route(
                DEFAULT_MODELS_TOML,
                &base_req("edit"),
                None,
                &reserve_ahead_of_pace,
                &HashMap::new(),
                now
            )
            .unwrap_err()
            .code,
            "quota_exhausted"
        );
        let mut crit_edit = base_req("edit");
        crit_edit.stakes = Stakes::Critical;
        assert!(
            select_route(
                DEFAULT_MODELS_TOML,
                &crit_edit,
                None,
                &reserve_ahead_of_pace,
                &HashMap::new(),
                now
            )
            .is_ok()
        );

        // 3. Driver never applies Tight, Reserve, or Empty brakes.
        let caps = json!({"providers":[
            {"providerInstanceId":"codex","models":["gpt-6.3-astra"]},
            {"providerInstanceId":"claudeAgent","models":["claude-fable-5-2"]},
            {"providerInstanceId":"antigravity","models":["gemini-4-neon"]}
        ]});
        let driver_tight = vec![
            make_quota("gemini-weekly", 70.0, early_week, now), // m = -28.2% (Tight)
            make_quota("codex-weekly", 98.0, early_week, now),  // m = -0.2% (Ok)
        ];
        assert_eq!(
            select_driver(DEFAULT_MODELS_TOML, Stakes::High, 2000, &caps, &driver_tight, now, vec![])
                .unwrap()
                .model,
            "gemini-4-neon"
        );
        let driver_reserve = vec![
            make_quota("gemini-weekly", 4.0, near_reset, now), // remaining = 4% (Reserve)
            make_quota("codex-weekly", 98.0, early_week, now),
        ];
        assert_eq!(
            select_driver(DEFAULT_MODELS_TOML, Stakes::Routine, 2000, &caps, &driver_reserve, now, vec![])
                .unwrap()
                .model,
            "gemini-4-neon"
        );
        let driver_empty = vec![
            make_quota("gemini-weekly", 2.0, near_reset, now), // remaining = 2% (Empty)
            make_quota("codex-weekly", 98.0, early_week, now),
        ];
        assert_eq!(
            select_driver(DEFAULT_MODELS_TOML, Stakes::High, 2000, &caps, &driver_empty, now, vec![])
                .unwrap()
                .model,
            "gemini-4-neon"
        );

        // 4. High and Critical tasks do NOT evade g0 or need-matched specialists to g1 when g0 is Tight.
        // experiment R3 (critical): g0 = (Astra | Fable | Opus), g1 = gemini-4-neon.
        let half_week = now + 302_400;
        let g0_tight_g1_ok = vec![
            make_quota("codex-weekly", 40.0, half_week, now),       // m = -10% (Tight)
            make_quota("claude-weekly", 40.0, half_week, now),      // m = -10% (Tight)
            make_quota("claude-fable-weekly", 40.0, half_week, now),// m = -10% (Tight)
            make_quota("gemini-weekly", 80.0, half_week, now),      // m = +30% (Ok)
        ];
        let mut crit_exp = base_req("experiment");
        crit_exp.stakes = Stakes::Critical;
        let d_crit_exp = select_route(
            DEFAULT_MODELS_TOML,
            &crit_exp,
            None,
            &g0_tight_g1_ok,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_crit_exp.model, "gpt-6.3-astra");
        assert!(d_crit_exp.rationale.contains("tight"), "rationale={}", d_crit_exp.rationale);

        // read R2 (high): g0 = (gemini-helium | claude-opus-5-6), g1 = gpt-6.1-terra.
        // Even when both g0 peers are Tight and g1 is Ok, High keeps g0 instead of evading to g1.
        let read_r2_g0_tight = vec![
            make_quota("gemini-weekly", 40.0, half_week, now),      // m = -10% (Tight)
            make_quota("claude-weekly", 40.0, half_week, now),      // m = -10% (Tight)
            make_quota("codex-weekly", 80.0, half_week, now),       // m = +30% (Ok)
        ];
        let mut high_read = base_req("read");
        high_read.stakes = Stakes::High;
        let d_high_read = select_route(
            DEFAULT_MODELS_TOML,
            &high_read,
            None,
            &read_r2_g0_tight,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_high_read.model, "gemini-helium");
        assert!(d_high_read.rationale.contains("tight"), "rationale={}", d_high_read.rationale);

        // High still prefers an Ok peer inside the same g0 peer group (edit R2: neon | opus | astra),
        // and still enforces Reserve (<= 5%) blocking.
        let mut high_edit = base_req("edit");
        high_edit.stakes = Stakes::High;
        let d_high_edit = select_route(
            DEFAULT_MODELS_TOML,
            &high_edit,
            None,
            &g0_tight_g1_ok,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_high_edit.model, "gemini-4-neon");
        assert_eq!(
            select_route(
                DEFAULT_MODELS_TOML,
                &high_edit,
                None,
                &reserve_ahead_of_pace,
                &HashMap::new(),
                now
            )
            .unwrap_err()
            .code,
            "quota_exhausted"
        );

        // With Opus unavailable, high keeps the secondary vision specialist even when Tight.
        let mut high_view_vis = base_req("view");
        high_view_vis.stakes = Stakes::High;
        high_view_vis.need = Some("vision".into());
        let d_high_vis = select_route(
            DEFAULT_MODELS_TOML,
            &high_view_vis,
            Some(&json!({"providers":[
                {"providerInstanceId":"antigravity","models":["gemini-4-carbon","gemini-4-neon"]},
                {"providerInstanceId":"codex","models":["gpt-6.1-terra"]}
            ]})),
            &read_r2_g0_tight,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_high_vis.model, "gemini-4-carbon");

        // Within the same g0 peer group (design R3: astra | fable | neon | opus), Critical still prefers
        // an Ok peer over Tight peers without leaving g0.
        let mut crit_design = base_req("design");
        crit_design.stakes = Stakes::Critical;
        let d_crit_design = select_route(
            DEFAULT_MODELS_TOML,
            &crit_design,
            None,
            &g0_tight_g1_ok,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_crit_design.model, "gemini-4-neon");

        // Explicit override_model also succeeds when its pool is Tight.
        let mut ov = base_req("edit");
        ov.override_model = Some("gpt-6.2-sol".into());
        ov.override_reason = Some("designated model".into());
        let d_ov = select_route(
            DEFAULT_MODELS_TOML,
            &ov,
            None,
            &g0_tight_g1_ok,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_ov.model, "gpt-6.2-sol");

        // 5. 5-hour windows (*-5h) are completely ignored by routing.
        let spent_5h_only = vec![
            make_quota("gemini-weekly", 80.0, half_week, now),
            make_quota("gemini-5h", 0.0, now + 3600, now),
            make_quota("codex-weekly", 40.0, half_week, now), // Tight
            make_quota("claude-weekly", 40.0, half_week, now), // Tight
        ];
        let mut edit_5h = base_req("edit");
        edit_5h.stakes = Stakes::High;
        let d_5h = select_route(
            DEFAULT_MODELS_TOML,
            &edit_5h,
            None,
            &spent_5h_only,
            &HashMap::new(),
            now,
        )
        .unwrap();
        assert_eq!(d_5h.model, "gemini-4-neon");
        assert!(d_5h.rationale.contains("ok"), "rationale={}", d_5h.rationale);
    }

    #[test]
    fn default_catalog_satisfies_recalibration_portfolio_invariants() {
        let catalog = load_catalog(DEFAULT_MODELS_TOML).unwrap();
        let now = 1_800_000_000;
        let quotas = healthy_quotas(now);

        let vendor_of = |logical: &str| -> &str {
            catalog
                .models
                .iter()
                .find(|m| m.key() == logical || m.id == logical)
                .expect("cataloged model")
                .underlying_vendor
                .as_str()
        };
        let pools_of = |logical: &str| -> Vec<&str> {
            catalog
                .models
                .iter()
                .filter(|m| m.key() == logical || m.id == logical)
                .flat_map(|m| m.quota_pools.iter().map(String::as_str))
                .collect()
        };

        // Bundled catalog only. Users can still supply single-vendor catalogs.
        let ladders = catalog.ladders.iter().map(|(k, v)| (k.as_str(), v));
        for (kind, ladder) in ladders.chain([("driver", catalog.driver.as_ref().unwrap())]) {
            for r in 1..=3 {
                let vendors: HashSet<_> = ladder
                    .rung(r)
                    .iter()
                    .flat_map(|g| parse_group(g).unwrap())
                    .map(|(m, _)| vendor_of(m))
                    .collect();
                let min = match (kind, r) {
                    ("review", _) | ("design", 3) => 3,
                    _ => 2,
                };
                assert!(vendors.len() >= min, "{kind}.rung{r} has only {vendors:?}");
            }
        }

        // 1. Review anti-monopoly invariant: no rung may strand a 3rd vendor in g1 behind a 2-vendor g0,
        // and all three active vendors must be reachable across single-vendor exclusions under healthy quotas.
        let review_ladder = catalog.ladders.get("review").unwrap();
        for r in 1..=3 {
            let groups = review_ladder.rung(r);
            let g0_vendors: HashSet<&str> = parse_group(&groups[0])
                .unwrap()
                .into_iter()
                .map(|(m, _)| vendor_of(m))
                .collect();
            let later_vendors: HashSet<&str> = groups[1..]
                .iter()
                .flat_map(|g| parse_group(g).unwrap())
                .map(|(m, _)| vendor_of(m))
                .filter(|v| !g0_vendors.contains(v))
                .collect();
            assert!(
                g0_vendors.len() != 2 || later_vendors.is_empty(),
                "review.rung{r} strands {:?} behind 2-vendor g0 {:?}",
                later_vendors,
                g0_vendors
            );

            let stakes = match r {
                1 => Stakes::Routine,
                2 => Stakes::High,
                _ => Stakes::Critical,
            };
            let mut reachable = HashSet::new();
            for excl in ["openai", "google", "anthropic"] {
                let mut uses = HashMap::new();
                for _ in 0..4 {
                    let mut req = base_req("review");
                    req.stakes = stakes;
                    req.exclude_vendors = vec![excl.into()];
                    let d = select_route(DEFAULT_MODELS_TOML, &req, None, &quotas, &uses, now)
                        .unwrap();
                    reachable.insert(d.underlying_vendor.clone());
                    *uses.entry(d.model).or_insert(0) += 1;
                }
            }
            for expected in ["openai", "google", "anthropic"] {
                assert!(
                    reachable.contains(expected),
                    "review.rung{r} cannot reach vendor '{expected}' under healthy quotas (got {reachable:?})"
                );
            }
        }

        // 2. Active weekly pool coverage: every 7-day subscription pool must have g0 reachability
        // in at least 2 core work ladder rungs (edit/review/design/experiment).
        let core_kinds = ["edit", "review", "design", "experiment"];
        for (pool_name, pool_spec) in &catalog.pools {
            if pool_spec.window_days != 7 {
                continue;
            }
            let mut g0_hits = 0usize;
            for kind in core_kinds {
                let ladder = catalog.ladders.get(kind).unwrap();
                for r in 1..=3 {
                    let g0 = &ladder.rung(r)[0];
                    if parse_group(g0)
                        .unwrap()
                        .into_iter()
                        .any(|(m, _)| pools_of(m).contains(&pool_name.as_str()))
                    {
                        g0_hits += 1;
                    }
                }
            }
            assert!(
                g0_hits >= 2,
                "weekly pool '{pool_name}' appears in only {g0_hits} core ladder g0 rungs (need >= 2)"
            );
        }

        // 3. Dedicated multi-pool tier coverage (e.g., claude-fable-weekly): any dedicated pool
        // paired with a broader weekly pool must appear in g0 of at least 2 Rung 3 ladders.
        let mut dedicated_pools: HashSet<&str> = HashSet::new();
        for spec in &catalog.models {
            if spec.quota_pools.len() >= 2 {
                for p in &spec.quota_pools[1..] {
                    dedicated_pools.insert(p.as_str());
                }
            }
        }
        for pool_name in dedicated_pools {
            let r3_g0_hits = catalog
                .ladders
                .values()
                .filter(|ladder| {
                    parse_group(&ladder.rung(3)[0])
                        .unwrap()
                        .into_iter()
                        .any(|(m, _)| pools_of(m).contains(&pool_name))
                })
                .count();
            assert!(
                r3_g0_hits >= 2,
                "dedicated pool '{pool_name}' appears in only {r3_g0_hits} Rung 3 g0 ladders (need >= 2)"
            );
        }
    }
}
