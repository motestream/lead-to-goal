use crate::common::{LtgError, LtgResult, RepoLayout, sha256_hex};
use flate2::{Compression, read::GzDecoder, write::GzEncoder};
use regex::Regex;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::io::{Read, Write};
use std::sync::OnceLock;

const INPUT_CAP: usize = 256 * 1024 * 1024;
const INLINE_MAX_BYTES: usize = 12 * 1024;
const INLINE_MAX_LINES: usize = 180;
const SLICE_MAX_BYTES: usize = 8 * 1024;
const DECOMPRESS_CAP: u64 = 32 * 1024 * 1024;
const PEM_MAX_LINES: usize = 256;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SpoolResult {
    pub sha256: String,
    pub codec: String,
    pub raw_bytes: usize,
    pub stored_bytes: usize,
    pub redaction_count: usize,
    pub line_count: usize,
    pub metrics: BTreeMap<String, Vec<f64>>,
    pub summary_text: String,
    pub was_spooled: bool,
    pub capped_256mib: bool,
}

pub fn decode_console_bytes(raw: &[u8]) -> String {
    let utf16 = |enc: &'static encoding_rs::Encoding, b: &[u8]| {
        enc.decode_without_bom_handling(b).0.into_owned()
    };
    if let Some(rest) = raw.strip_prefix(&[0xFF, 0xFE]) {
        return utf16(encoding_rs::UTF_16LE, rest);
    }
    if let Some(rest) = raw.strip_prefix(&[0xFE, 0xFF]) {
        return utf16(encoding_rs::UTF_16BE, rest);
    }
    if looks_like_utf16le(raw) {
        return utf16(encoding_rs::UTF_16LE, raw);
    }
    let body = raw.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(raw);
    match std::str::from_utf8(body) {
        Ok(s) => s.to_string(),
        Err(_) => encoding_rs::SHIFT_JIS.decode(body).0.into_owned(),
    }
}

/// BOM-less UTF-16LE: ASCII-heavy text has zeros in odd positions and almost none in even ones.
fn looks_like_utf16le(raw: &[u8]) -> bool {
    if raw.len() < 4 {
        return false;
    }
    let sample = &raw[..raw.len().min(64) & !1];
    let pairs = sample.len() / 2;
    let odd = sample.chunks_exact(2).filter(|c| c[1] == 0).count();
    let even = sample.chunks_exact(2).filter(|c| c[0] == 0).count();
    odd * 10 >= pairs * 4 && even * 10 < pairs
}

fn re(cell: &'static OnceLock<Regex>, pattern: &str) -> &'static Regex {
    cell.get_or_init(|| Regex::new(pattern).expect("static regex"))
}

/// Drop ANSI/OSC escapes and stray control bytes, then resolve backspace and carriage returns.
fn clean_terminal(text: &str) -> String {
    static ANSI: OnceLock<Regex> = OnceLock::new();
    static CTRL: OnceLock<Regex> = OnceLock::new();
    let ansi = re(
        &ANSI,
        r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\][^\x07\x1b]*(?:\x07|\x1b\\)|\x1b[ -/]*[0-~]|\x1b",
    );
    let ctrl = re(&CTRL, r"[\x00-\x07\x0b\x0c\x0e-\x1f\x7f]");
    let text = ansi.replace_all(text, "");
    let text = ctrl.replace_all(&text, "").replace("\r\n", "\n");
    if !text.contains(['\r', '\x08']) {
        return text;
    }
    let lines: Vec<String> = text.split('\n').map(apply_cr_bs).collect();
    lines.join("\n")
}

/// Backspace deletes the previous char. A CR rewrite that fully covers the old text replaces it;
/// a shorter one keeps both as separate lines so no half-overwritten key/value chimera is built.
fn apply_cr_bs(line: &str) -> String {
    if !line.contains(['\r', '\x08']) {
        return line.to_string();
    }
    let mut kept: Vec<String> = Vec::new();
    let (mut current, mut current_len) = (String::new(), 0usize);
    for segment in line.split('\r') {
        let mut next = String::new();
        for c in segment.chars() {
            if c == '\x08' {
                next.pop();
            } else {
                next.push(c);
            }
        }
        if next.is_empty() {
            continue;
        }
        let next_len = next.chars().count();
        if next_len < current_len {
            kept.push(std::mem::take(&mut current));
        }
        (current, current_len) = (next, next_len);
    }
    kept.push(current);
    kept.join("\n")
}

/// Secret scrubbers for one logical line. The whole line is scanned in one linear-time pass,
/// so there is no chunk boundary a long secret could straddle.
fn scrub_line(line: &str, count: &mut usize) -> String {
    static AUTH: OnceLock<Regex> = OnceLock::new();
    static URL: OnceLock<Regex> = OnceLock::new();
    static TOKEN: OnceLock<Regex> = OnceLock::new();
    static ASSIGN: OnceLock<Regex> = OnceLock::new();
    let rules: [(&Regex, &str); 4] = [
        (
            re(
                &AUTH,
                r#"(?i)(Authorization["']?\s*[:=]\s*["']?(?:Bearer|Basic)\s+)[^\s"']+"#,
            ),
            "${1}[REDACTED]",
        ),
        (
            re(
                &URL,
                r#"([a-zA-Z][a-zA-Z0-9+.-]*://)([^/\s?#"']+)@"#,
            ),
            "${1}[REDACTED]@",
        ),
        (
            re(
                &TOKEN,
                concat!(
                    r"(^|[^A-Za-z0-9])sk-(?:live_|test_|proj-)?[A-Za-z0-9_-]{16,}",
                    r"|gh[pousr]_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}",
                    r"|glpat-[A-Za-z0-9_-]{20,}|hf_[A-Za-z0-9]{20,}|npm_[A-Za-z0-9]{20,}|pypi-[A-Za-z0-9_-]{20,}",
                    r"|AIza[0-9A-Za-z_-]{20,}|ya29\.[0-9A-Za-z_-]{20,}|AKIA[0-9A-Z]{16}|xox[baprs]-[0-9A-Za-z-]{10,}",
                    r#"|https?://[^\s"'<>]+/(?:v1/)?(?:hooks|webhooks)/[^\s"'<>]+"#,
                    r"|eyJ[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}\.[A-Za-z0-9_-]{10,}",
                ),
            ),
            "${1}[REDACTED]",
        ),
        // No leading \b: `OPENAI_API_KEY=` must match and `_` is a word character.
        (
            re(
                &ASSIGN,
                r#"(?i)((?:api[_-]?key|access[_-]?token|refresh[_-]?token|client[_-]?secret|aws[_-]?secret[_-]?access[_-]?key|password|passwd|secret[_-]?key|webhook[_-]?token|token|secret)["']?)\s*([=:])\s*['"]?[^\s&'",;]{6,}['"]?"#,
            ),
            "${1}${2}[REDACTED]",
        ),
    ];
    let mut out = line.to_string();
    for (regex, replacement) in rules {
        let hits = regex.find_iter(&out).count();
        if hits > 0 {
            *count += hits;
            out = regex.replace_all(&out, replacement).into_owned();
        }
    }
    out
}

pub(crate) fn sensitive_text(text: &str) -> bool {
    sanitize_text(text).1 != 0
}

/// `text` with secret-like values replaced; line breaks are kept.
pub(crate) fn redact_text(text: &str) -> String {
    sanitize_text(text).0
}

fn sanitize_text(text: &str) -> (String, usize) {
    static BEGIN: OnceLock<Regex> = OnceLock::new();
    static END: OnceLock<Regex> = OnceLock::new();
    let begin = re(&BEGIN, r"-----BEGIN [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----");
    let end = re(&END, r"-----END [A-Z0-9 ]*PRIVATE KEY(?: BLOCK)?-----");

    let cleaned = clean_terminal(text);
    let mut out = String::with_capacity(cleaned.len());
    let mut count = 0usize;
    let mut in_pem = false;
    let mut pem_markers_emitted = 0usize;
    for (i, line) in cleaned.split('\n').enumerate() {
        if in_pem {
            if end.is_match(line) {
                in_pem = false;
            }
            if pem_markers_emitted < PEM_MAX_LINES {
                if i > 0 {
                    out.push('\n');
                }
                out.push_str("[REDACTED:PEM]");
                pem_markers_emitted += 1;
            }
        } else if let Some(m) = begin.find(line) {
            count += 1;
            if i > 0 {
                out.push('\n');
            }
            out.push_str("[REDACTED:PEM]");
            if !end.is_match(&line[m.end()..]) {
                in_pem = true;
                pem_markers_emitted = 1;
            }
        } else {
            if i > 0 {
                out.push('\n');
            }
            out.push_str(&scrub_line(line, &mut count));
        }
    }
    (out, count)
}

fn parse_metrics(text: &str) -> BTreeMap<String, Vec<f64>> {
    static METRIC: OnceLock<Regex> = OnceLock::new();
    let metric = re(
        &METRIC,
        r"^LTG_METRIC ([A-Za-z0-9_.-]{1,64})=(-?[0-9]+(?:\.[0-9]+)?(?:[eE][+-]?[0-9]+)?)$",
    );
    let mut out: BTreeMap<String, Vec<f64>> = BTreeMap::new();
    let mut samples = 0;
    for caps in text.lines().filter_map(|l| metric.captures(l)) {
        let Ok(value) = caps[2].parse::<f64>() else {
            continue;
        };
        if !value.is_finite() || (out.len() >= 200 && !out.contains_key(&caps[1])) {
            continue;
        }
        out.entry(caps[1].to_string()).or_default().push(value);
        samples += 1;
        if samples >= 2000 {
            break;
        }
    }
    out
}

fn floor_boundary(s: &str, mut at: usize) -> usize {
    at = at.min(s.len());
    while !s.is_char_boundary(at) {
        at -= 1;
    }
    at
}

fn truncate_utf8(s: &str, max: usize) -> &str {
    &s[..floor_boundary(s, max)]
}

/// Keep both ends of an overlong line so a trailing error message stays visible.
fn clip_line(line: &str) -> String {
    if line.len() <= 1000 {
        return line.to_string();
    }
    let head = floor_boundary(line, 700);
    let mut tail = line.len() - 250;
    while !line.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{} …[{} B cut]… {}",
        &line[..head],
        tail - head,
        &line[tail..]
    )
}

/// Take entries while they fit in `budget` bytes (newline included).
fn fit(lines: impl Iterator<Item = String>, budget: usize) -> Vec<String> {
    let mut used = 0;
    lines
        .take_while(|l| {
            used += l.len() + 1;
            used <= budget
        })
        .collect()
}

fn summarize(text: &str, raw_bytes: usize, sha: &str) -> String {
    static ERRORS: OnceLock<Regex> = OnceLock::new();
    let errors = re(&ERRORS, r"(?i)error|panic|fail|assert|exception");
    let lines: Vec<&str> = text.lines().collect();
    let n = lines.len();
    let sha12 = &sha[..12];
    let footer = format!(
        "[ltg spooled: {raw_bytes} B, {n} lines, sha={sha12} — run `ltg slice {sha12}` to inspect]"
    );
    let head_end = n.min(30);
    let tail_start = n.saturating_sub(60).max(head_end);

    let mut seen = HashSet::new();
    let mut picked = BTreeSet::new();
    for (i, line) in lines
        .iter()
        .enumerate()
        .take(tail_start)
        .skip(head_end)
        .filter(|(_, l)| errors.is_match(l))
    {
        if seen.len() >= 40 {
            break;
        }
        if seen.insert(line.trim()) {
            picked.extend(i.saturating_sub(2).max(head_end)..(i + 3).min(tail_start));
        }
    }

    let budget = INLINE_MAX_BYTES - footer.len() - 64;
    let head = fit(
        lines[..head_end].iter().map(|l| clip_line(l)),
        budget * 3 / 10,
    );
    let mut tail = fit(
        lines[tail_start..].iter().rev().map(|l| clip_line(l)),
        budget * 4 / 10,
    );
    tail.reverse();
    let used: usize = head.iter().chain(&tail).map(|l| l.len() + 1).sum();
    let middle = fit(
        picked
            .iter()
            .map(|&i| format!("L{}: {}", i + 1, clip_line(lines[i]))),
        budget - used,
    );

    let mut out = head;
    if n > head_end {
        out.push("…".to_string());
        out.extend(middle);
        out.push("…".to_string());
        out.extend(tail);
    }
    let body = out.join("\n");
    let body = truncate_utf8(&body, INLINE_MAX_BYTES - footer.len() - 1);
    format!("{body}\n{footer}")
}

pub fn sanitize_and_spool(raw: &[u8], layout: Option<&RepoLayout>) -> LtgResult<SpoolResult> {
    let capped = raw.len() > INPUT_CAP;
    let mut input = &raw[..raw.len().min(INPUT_CAP)];
    // A cap that lands inside a UTF-8 char must not flip the whole log to Shift-JIS.
    if capped
        && let Err(e) = std::str::from_utf8(input)
        && e.error_len().is_none()
    {
        input = &input[..e.valid_up_to()];
    }
    let (text, redaction_count) = sanitize_text(&decode_console_bytes(input));
    let metrics = parse_metrics(&text);
    let line_count = text.lines().count();
    let sha256 = sha256_hex(text.as_bytes());

    let (mut codec, mut stored_bytes) = (String::new(), 0);
    if let Some(layout) = layout {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::fast());
        encoder.write_all(text.as_bytes())?;
        let packed = encoder.finish()?;
        let path = layout.blob_path(&sha256, "gzip");
        // Content-addressed: an existing blob already holds these bytes.
        if !path.exists() {
            crate::win::atomic_write_bytes(&path, &packed)?;
        }
        codec = "gzip".to_string();
        stored_bytes = packed.len();
    }

    let was_spooled = text.len() > INLINE_MAX_BYTES || line_count > INLINE_MAX_LINES;
    let summary_text = if was_spooled {
        summarize(&text, raw.len(), &sha256)
    } else {
        text
    };
    Ok(SpoolResult {
        sha256,
        codec,
        raw_bytes: raw.len(),
        stored_bytes,
        redaction_count,
        line_count,
        metrics,
        summary_text,
        was_spooled,
        capped_256mib: capped,
    })
}

pub fn read_blob_slice(
    layout: &RepoLayout,
    sha_prefix: &str,
    lines: Option<(usize, usize)>,
    grep: Option<&str>,
    context: usize,
) -> LtgResult<String> {
    if !(6..=64).contains(&sha_prefix.len()) || !sha_prefix.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(LtgError::new("bad_sha", "sha prefix must be 6..=64 hex"));
    }
    let prefix = sha_prefix.to_ascii_lowercase();
    let missing = || LtgError::new("blob_not_found", format!("no blob matches {prefix}"));
    let mut matches = Vec::new();
    let dir = layout.blobs_dir.join(&prefix[..2]);
    for entry in std::fs::read_dir(dir).map_err(|_| missing())? {
        let path = entry?.path();
        let name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
        if name.starts_with(&prefix) && name.ends_with(".gz") {
            matches.push(path);
        }
    }
    if matches.len() > 1 {
        return Err(LtgError::new("ambiguous_sha", "prefix matches >1 blob"));
    }
    let path = matches.pop().ok_or_else(missing)?;

    let mut bytes = Vec::new();
    GzDecoder::new(std::fs::File::open(path)?)
        .take(DECOMPRESS_CAP)
        .read_to_end(&mut bytes)?;
    let text = String::from_utf8_lossy(&bytes);
    let all: Vec<&str> = text.lines().collect();
    let (start, end) = lines.unwrap_or((1, all.len()));
    let (first, last) = (start.max(1) - 1, end.min(all.len()));
    let regex = grep
        .map(Regex::new)
        .transpose()
        .map_err(|e| LtgError::new("bad_regex", e.to_string()))?;

    let mut wanted = BTreeSet::new();
    for (i, line) in all.iter().enumerate().take(last).skip(first) {
        match &regex {
            None => {
                wanted.insert(i);
            }
            Some(r) if r.is_match(line) => {
                let from = i.saturating_sub(context).max(first);
                wanted.extend(from..i.saturating_add(context).saturating_add(1).min(last));
            }
            Some(_) => {}
        }
        // Far beyond the output cap; stop collecting.
        if wanted.len() > SLICE_MAX_BYTES {
            break;
        }
    }

    const NOTICE: &str = "\n[truncated to 8 KB]";
    let mut content = String::new();
    for &i in &wanted {
        if !content.is_empty() {
            content.push('\n');
        }
        content.push_str(&format!("L{}: {}", i + 1, all[i]));
        if content.len() > SLICE_MAX_BYTES {
            break;
        }
    }
    // The data must never be able to spell the closing delimiter.
    let mut content = content.replace("UNTRUSTED_DATA_", "UNTRUSTED-DATA_");
    if content.len() > SLICE_MAX_BYTES {
        content.truncate(floor_boundary(&content, SLICE_MAX_BYTES - NOTICE.len()));
        content.push_str(NOTICE);
    }
    let nonce = crate::win::random_hex(8);
    Ok(format!(
        "<<<UNTRUSTED_DATA_{nonce}\n{content}\nUNTRUSTED_DATA_{nonce}>>>"
    ))
}

pub fn redact_short_label(input: &str, max_bytes: usize) -> String {
    let (text, _) = sanitize_text(input);
    let joined = text.split_whitespace().collect::<Vec<_>>().join(" ");
    truncate_utf8(&joined, max_bytes).to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_layout(tag: &str) -> RepoLayout {
        let home = std::env::temp_dir().join(format!(
            "ltg-redact-{tag}-{}-{}",
            std::process::id(),
            crate::common::unix_now_ms()
        ));
        RepoLayout::for_repo(&home, "r")
    }

    fn run(text: &str) -> SpoolResult {
        sanitize_and_spool(text.as_bytes(), None).unwrap()
    }

    // Fake credentials are assembled at run time so no scanner mistakes the source for a leak.
    fn fake(prefix: &str, n: usize) -> String {
        format!("{prefix}{}", "a1B2".repeat(n).get(..n).unwrap())
    }

    #[test]
    fn decodes_utf16_utf8_bom_and_shift_jis() {
        let mut le = vec![0xFF, 0xFE];
        le.extend("日本 ok".encode_utf16().flat_map(u16::to_le_bytes));
        assert_eq!(decode_console_bytes(&le), "日本 ok");
        let mut be = vec![0xFE, 0xFF];
        be.extend("ok".encode_utf16().flat_map(u16::to_be_bytes));
        assert_eq!(decode_console_bytes(&be), "ok");
        let bare: Vec<u8> = "plain text"
            .encode_utf16()
            .flat_map(u16::to_le_bytes)
            .collect();
        assert_eq!(decode_console_bytes(&bare), "plain text");
        assert_eq!(decode_console_bytes(b"\xEF\xBB\xBFhi"), "hi");
        let sjis = encoding_rs::SHIFT_JIS.encode("テスト失敗").0;
        assert_eq!(decode_console_bytes(&sjis), "テスト失敗");
    }

    #[test]
    fn strips_ansi_osc_cr_and_backspace() {
        let r = run("\x1b[31mred\x1b[0m\r\n\x1b]0;title\x07x\n10%\r100%\nab\x08c");
        assert_eq!(r.summary_text, "red\nx\n100%\nac");
        let token = fake("ghp_", 30);
        let (a, b) = token.split_at(8);
        let r = run(&format!("{a}\x1b[1m{b} {a}Z\x08{b}"));
        assert_eq!(r.summary_text, "[REDACTED] [REDACTED]");
        let r = run("password=hunter2hunter2\rok");
        assert!(!r.summary_text.contains("hunter2"));
    }

    #[test]
    fn secret_straddling_16k_boundary_is_redacted() {
        let token = fake("ghp_", 36);
        let text = format!("{} {token} tail", "x".repeat(16_384 - 11));
        let layout = temp_layout("straddle");
        let r = sanitize_and_spool(text.as_bytes(), Some(&layout)).unwrap();
        assert_eq!(r.redaction_count, 1);
        let slice = read_blob_slice(&layout, &r.sha256[..12], None, None, 0).unwrap();
        assert!(!slice.contains("ghp_") && !r.summary_text.contains("ghp_"));
        let _ = std::fs::remove_dir_all(&layout.root);
    }

    #[test]
    fn pem_block_is_redacted_and_capped() {
        let marker = "PRIVATE KEY";
        let r = run(&format!(
            "a\n-----BEGIN RSA {marker}-----\nMIIsecret\n-----END RSA {marker}-----\nb"
        ));
        assert_eq!(
            r.summary_text,
            "a\n[REDACTED:PEM]\n[REDACTED:PEM]\n[REDACTED:PEM]\nb"
        );
        let unterminated = format!("-----BEGIN {marker}-----\n{}", "k\n".repeat(300));
        let (out, _) = sanitize_text(&unterminated);
        assert_eq!(out.matches("[REDACTED:PEM]").count(), 256);
        assert!(!out.contains("\nk\n"), "unterminated PEM must not resume emitting key bytes");
    }

    #[test]
    fn redacts_keys_headers_urls_before_hashing() {
        let secrets = [
            fake("sk-", 24),
            fake("AIza", 30),
            format!("AKIA{}", "ABCD".repeat(4)),
            fake("xoxb-", 20),
            format!("{}.{}.{}", fake("eyJ", 20), fake("x", 20), fake("y", 20)),
        ];
        let text = format!(
            "{}\nAuthorization: Bearer opaque.value-123\nhttps://bob:pa55@w0rd@host/x\nOPENAI_API_KEY={}\n\"password\": \"correcthorse\"\ntask-management-system-config",
            secrets.join(" "),
            fake("zz", 12),
        );
        let r = run(&text);
        for s in &secrets {
            assert!(!r.summary_text.contains(s.as_str()), "{s}");
        }
        for s in ["opaque", "pa55", "w0rd", "zza1B2", "correcthorse"] {
            assert!(!r.summary_text.contains(s), "{s}");
        }
        assert!(r.summary_text.contains("Authorization: Bearer [REDACTED]"));
        assert!(r.summary_text.contains("https://[REDACTED]@host/x"));
        assert!(run("https://tokenonly123@host/y").summary_text.contains("https://[REDACTED]@host/y"));
        assert!(r.summary_text.contains("task-management-system-config"));
        assert_eq!(r.redaction_count, 9);
        assert_eq!(r.sha256, sha256_hex(r.summary_text.as_bytes()));
        assert_ne!(r.sha256, sha256_hex(text.as_bytes()));
    }

    #[test]
    fn metrics_are_strictly_anchored_and_finite() {
        let r = run(
            "LTG_METRIC a.b=1.5\r\nLTG_METRIC a.b=-2e3\n LTG_METRIC c=1\nLTG_METRIC d=NaN\nLTG_METRIC e=1e999\nLTG_METRIC f=1 x\n",
        );
        assert_eq!(r.metrics.len(), 1);
        assert_eq!(r.metrics["a.b"], vec![1.5, -2000.0]);
        let many: String = (0..300).map(|i| format!("LTG_METRIC k{i}=1\n")).collect();
        assert_eq!(parse_metrics(&many).len(), 200);
        assert_eq!(
            parse_metrics(&"LTG_METRIC k=1\n".repeat(2500))["k"].len(),
            2000
        );
    }

    #[test]
    fn summary_is_clamped_and_keeps_errors() {
        let r = run(&"あ".repeat(34_000));
        assert!(r.was_spooled && r.summary_text.len() <= 12 * 1024);
        assert!(r.summary_text.contains("ltg slice"));
        let mut lines: Vec<String> = (0..1000).map(|i| format!("line {i}")).collect();
        lines[500] = "thread panicked here".into();
        let r = run(&lines.join("\n"));
        assert!(r.summary_text.len() <= 12 * 1024);
        for needle in [
            "line 0\n",
            "L501: thread panicked here",
            "L499: line 498",
            "line 999",
        ] {
            assert!(r.summary_text.contains(needle), "{needle}");
        }
        assert!(!run(&"x\n".repeat(180)).was_spooled);
        assert!(run(&"x\n".repeat(181)).was_spooled);
    }

    #[test]
    fn spool_and_slice_roundtrip() {
        let layout = temp_layout("slice");
        let text: String = (1..=2000).map(|i| format!("row {i}\n")).collect();
        let r = sanitize_and_spool(text.as_bytes(), Some(&layout)).unwrap();
        assert_eq!(r.codec, "gzip");
        assert!(r.stored_bytes > 0 && layout.blob_path(&r.sha256, "gzip").exists());
        let sha = &r.sha256[..12];

        let s = read_blob_slice(&layout, sha, Some((3, 4)), None, 0).unwrap();
        let nonce = s
            .lines()
            .next()
            .unwrap()
            .strip_prefix("<<<UNTRUSTED_DATA_")
            .unwrap();
        assert!(s.ends_with(&format!("\nUNTRUSTED_DATA_{nonce}>>>")));
        assert!(s.contains("L3: row 3\nL4: row 4\n") && !s.contains("row 5"));

        let s = read_blob_slice(&layout, sha, None, Some("^row 100$"), 1).unwrap();
        assert!(s.contains("L99: row 99\nL100: row 100\nL101: row 101\n"));

        let s = read_blob_slice(&layout, sha, None, None, 0).unwrap();
        assert!(s.contains("[truncated to 8 KB]") && s.len() < 8 * 1024 + 100);
        assert!(read_blob_slice(&layout, "zzzzzz", None, None, 0).is_err());
        assert!(read_blob_slice(&layout, "abc", None, None, 0).is_err());
        let _ = std::fs::remove_dir_all(&layout.root);
    }

    #[test]
    fn short_label_redacts_collapses_and_truncates() {
        let label = redact_short_label(&format!("a\n\n  b {}", fake("sk-", 24)), 100);
        assert_eq!(label, "a b [REDACTED]");
        assert_eq!(redact_short_label("ああ", 4), "あ");
    }
}
