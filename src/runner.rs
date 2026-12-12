use crate::common::{self, CheckDef, LtgConfig, LtgError, LtgResult, RepoLayout, TrustState};
use crate::git::{self, ReverifyOutcome};
use crate::redact::SpoolResult;
use crate::win::SpawnOutput;
use crate::{db, hook, redact, win};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use std::io::Write as _;
use std::path::{Path, PathBuf};

const MAX_CAPTURE_BYTES: usize = 64 * 1024 * 1024;
const PS_ENCODED_CMD_CHAR_LIMIT: usize = 32_767;
/// CreateProcess limits the whole command line to 32,767 chars, so leave room
/// for the `powershell.exe` path and the flags in front of the encoded script.
const PS_ARGV_OVERHEAD: usize = 320;
const MAX_SUMMARY_BYTES: usize = 4000;
// Frozen check wrappers can reject an old MCP process during a rolling upgrade.
// This is a compatibility signal and carries no authorization or secret.
const CHECK_ENV: &[(&str, &str)] = &[
    ("PYTHONUTF8", "1"),
    ("PYTHONIOENCODING", "utf-8"),
    ("LTG_CHECK_PROTOCOL", "2"),
];
const CHILD_ENV: &[(&str, &str)] = &[("PYTHONUTF8", "1"), ("PYTHONIOENCODING", "utf-8")];
const PS_PREAMBLE: &str = "$ErrorActionPreference = 'Continue'; $OutputEncoding = [Console]::OutputEncoding = [System.Text.UTF8Encoding]::new($false); $env:PYTHONUTF8 = '1'; $env:PYTHONIOENCODING = 'utf-8';";
// Starts on its own line so a trailing `# comment` in the user script cannot swallow it.
const PS_EPILOGUE: &str = "$__ltg_ok = $?; if ($null -ne $LASTEXITCODE -and $LASTEXITCODE -ne 0) { exit $LASTEXITCODE }; if (-not $__ltg_ok) { exit 1 }";

#[derive(Debug, Clone)]
pub struct ExecArgs {
    pub timeout_s: u64,
    pub check_id: Option<String>,
    pub attempt_id: Option<String>,
    pub cwd: Option<std::path::PathBuf>,
    pub ps1_b64: Option<String>,
    pub cmd: Vec<String>,
}

struct TempScript(PathBuf);

impl Drop for TempScript {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

struct Launch {
    exe: PathBuf,
    argv: Vec<String>,
    timeout_s: u64,
    check: Option<(String, CheckDef)>,
    label: String,
    _temp: Option<TempScript>,
}

fn resolves_to_batch_file(exe: &Path) -> bool {
    let is_batch = |p: &str| {
        let low = p.trim_end_matches(['.', ' ']).to_ascii_lowercase();
        low.ends_with(".cmd") || low.ends_with(".bat")
    };
    let raw = exe.to_string_lossy();
    if is_batch(&raw) {
        return true;
    }
    if exe.extension().is_some() {
        return false;
    }
    let pathext: Vec<String> = std::env::var("PATHEXT")
        .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
        .split(';')
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect();
    let search_dirs: Vec<PathBuf> = if exe.components().count() > 1 {
        vec![PathBuf::new()]
    } else {
        let mut dirs = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            dirs.push(cwd);
        }
        if let Ok(path_var) = std::env::var("PATH") {
            dirs.extend(std::env::split_paths(&path_var));
        }
        dirs
    };
    for dir in search_dirs {
        for ext in &pathext {
            let candidate = if dir.as_os_str().is_empty() {
                PathBuf::from(format!("{raw}{ext}"))
            } else {
                dir.join(format!("{raw}{ext}"))
            };
            if candidate.is_file() {
                return is_batch(&candidate.to_string_lossy());
            }
        }
    }
    false
}

fn has_unsafe_batch_metachars(exe: &Path, args: &[String]) -> bool {
    // Windows ignores trailing dots and spaces, and bare names (e.g. `npm`) may resolve to `.cmd`.
    resolves_to_batch_file(exe)
        && args.iter().any(|a| a.contains(['&', '|', '<', '>', '^', '%', '!', '(', ')', '\r', '\n']))
}

fn ensure_safe_batch(exe: &Path, args: &[String]) -> LtgResult<()> {
    if has_unsafe_batch_metachars(exe, args) {
        return Err(LtgError::new(
            "unsafe_batch_arg",
            "cmd.exe metacharacters cannot be passed to a .cmd/.bat file (CVE-2024-24576)",
        ));
    }
    Ok(())
}

fn ensure_command_safe(cmd: &str, cwd: &Path, home: &Path, globs: &[String]) -> LtgResult<()> {
    match hook::check_command_safety(cmd, cwd, home, globs) {
        Some(v) => Err(LtgError::new("guard_denied", format!("{}: {}", v.rule_id, v.reason))),
        None => Ok(()),
    }
}

fn decode_ps1_b64(b64: &str) -> LtgResult<String> {
    let bad = |m: &str| LtgError::new("bad_ps1_b64", m);
    let bytes = STANDARD.decode(b64.trim()).map_err(|e| bad(&format!("invalid base64: {e}")))?;
    if !bytes.len().is_multiple_of(2) {
        return Err(bad("odd byte length; expected UTF-16LE"));
    }
    let text = encoding_rs::UTF_16LE
        .decode_without_bom_handling_and_without_replacement(&bytes)
        .ok_or_else(|| bad("not valid UTF-16LE"))?;
    Ok(text.strip_prefix('\u{feff}').unwrap_or(&text).to_string())
}

fn wrap_ps_script(script: &str) -> String {
    format!("{PS_PREAMBLE}\n{script}\n{PS_EPILOGUE}")
}

fn build_ps_command(script: &str) -> LtgResult<(Vec<String>, Option<TempScript>)> {
    let full = wrap_ps_script(script);
    let utf16: Vec<u8> = full.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let encoded = STANDARD.encode(utf16);
    let mut argv: Vec<String> = vec!["-NoProfile".into(), "-NonInteractive".into()];
    if encoded.len() <= PS_ENCODED_CMD_CHAR_LIMIT - PS_ARGV_OVERHEAD {
        argv.extend(["-EncodedCommand".into(), encoded]);
        return Ok((argv, None));
    }
    let path = std::env::temp_dir()
        .join(format!("ltg-ps-{}-{}.ps1", std::process::id(), win::random_hex(4)));
    let mut file = std::fs::OpenOptions::new().write(true).create_new(true).open(&path)?;
    let guard = TempScript(path.clone());
    file.write_all(&[0xEF, 0xBB, 0xBF])?;
    file.write_all(full.as_bytes())?;
    drop(file);
    argv.extend(["-ExecutionPolicy".into(), "Bypass".into(), "-File".into()]);
    argv.push(path.to_string_lossy().into_owned());
    Ok((argv, Some(guard)))
}

fn repo_layout(cwd: &Path, ltg_home: &Path) -> LtgResult<RepoLayout> {
    let (repo_id, _, _) = git::compute_repo_id(cwd)?;
    Ok(RepoLayout::for_repo(ltg_home, &repo_id))
}

fn trusted_repo(cwd: &Path, ltg_home: &Path) -> LtgResult<(RepoLayout, LtgConfig)> {
    let layout = repo_layout(cwd, ltg_home)?;
    match common::load_trust_state(&git::git_toplevel(cwd)?, &layout)? {
        TrustState::Trusted { config, .. } => Ok((layout, config)),
        TrustState::Untrusted => {
            Err(LtgError::new("untrusted_repo", "repository is not trusted; run `ltg trust`"))
        }
        TrustState::ConfigTampered { .. } => Err(LtgError::new(
            "config_tampered",
            "ltg.toml changed since it was trusted; review it and run `ltg trust`",
        )),
    }
}

/// Resolve a bare executable strictly along `PATH` (never the caller's cwd/worktree)
/// so an untrusted file dropped in the repo cannot shadow a trusted check binary.
fn resolve_trusted_exe(exe: &Path) -> LtgResult<PathBuf> {
    if exe.components().count() > 1 {
        return Ok(exe.to_path_buf());
    }
    let raw = exe.to_string_lossy();
    let has_ext = exe.extension().is_some();
    let pathext: Vec<String> = if has_ext {
        vec![String::new()]
    } else {
        std::env::var("PATHEXT")
            .unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into())
            .split(';')
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .collect()
    };
    if let Ok(path_var) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_var) {
            if dir.as_os_str().is_empty() || dir == Path::new(".") {
                continue;
            }
            for ext in &pathext {
                let candidate = dir.join(format!("{raw}{ext}"));
                if candidate.is_file() {
                    return Ok(candidate);
                }
            }
        }
    }
    Err(LtgError::new(
        "check_exe_not_found",
        format!("trusted check executable '{}' not found on PATH", raw),
    ))
}

fn resolve_launch(
    args: &ExecArgs,
    cwd: &Path,
    ltg_home: &Path,
    config: Option<&LtgConfig>,
) -> LtgResult<Launch> {
    let globs = config.map(|c| c.protected_globs.as_slice()).unwrap_or(&[]);
    if let Some(cid) = &args.check_id {
        if args.ps1_b64.is_some() || !args.cmd.is_empty() {
            return Err(LtgError::new("check_override", "--check does not accept a command"));
        }
        let def = config
            .and_then(|c| c.checks.get(cid))
            .ok_or_else(|| LtgError::new("unknown_check", format!("no check '{cid}' in ltg.toml")))?;
        let Some((exe, argv)) = def.cmd.split_first() else {
            return Err(LtgError::new("empty_check", format!("check '{cid}' has an empty cmd")));
        };
        let resolved_exe = resolve_trusted_exe(Path::new(exe))?;
        ensure_safe_batch(&resolved_exe, argv)?;
        return Ok(Launch {
            exe: resolved_exe,
            argv: argv.to_vec(),
            timeout_s: def.timeout_s,
            check: Some((cid.clone(), def.clone())),
            label: def.cmd.join(" "),
            _temp: None,
        });
    }
    if let Some(b64) = &args.ps1_b64 {
        if !args.cmd.is_empty() {
            return Err(LtgError::new("usage", "use either --ps1-b64 or `-- <exe>`, not both"));
        }
        let script = decode_ps1_b64(b64)?;
        ensure_command_safe(&script, cwd, ltg_home, globs)?;
        let (argv, temp) = build_ps_command(&script)?;
        return Ok(Launch {
            exe: "powershell.exe".into(),
            argv,
            timeout_s: args.timeout_s,
            check: None,
            label: format!("ps1: {script}"),
            _temp: temp,
        });
    }
    let Some((exe, argv)) = args.cmd.split_first() else {
        return Err(LtgError::new("usage", "no command given"));
    };
    ensure_safe_batch(Path::new(exe), argv)?;
    let label = args.cmd.join(" ");
    ensure_command_safe(&label, cwd, ltg_home, globs)?;
    Ok(Launch {
        exe: exe.into(),
        argv: argv.to_vec(),
        timeout_s: args.timeout_s,
        check: None,
        label,
        _temp: None,
    })
}

/// A run row with the fields every caller shares; check-specific fields start empty.
fn base_run(
    phase: &str,
    attempt_id: Option<&str>,
    label: &str,
    out: &SpawnOutput,
    spool: Option<&SpoolResult>,
    created_at: String,
) -> db::NewRun {
    let blob = spool.filter(|s| s.stored_bytes > 0);
    db::NewRun {
        attempt_id: attempt_id.map(str::to_string),
        phase: phase.to_string(),
        check_id: None,
        check_def_sha256: None,
        cmd_fingerprint: redact::redact_short_label(label, 200),
        base_oid: None,
        pre_hash: None,
        post_hash: None,
        tree_clean_during: false,
        is_independent: false,
        is_holdout: false,
        exit_code: out.exit_code.filter(|_| !out.timed_out),
        timed_out: out.timed_out,
        duration_ms: Some(out.duration_ms),
        blob_sha256: blob.map(|s| s.sha256.clone()),
        blob_codec: blob.map(|s| s.codec.clone()),
        raw_bytes: spool.map_or(out.output_bytes.len(), |s| s.raw_bytes) as i64,
        stored_bytes: blob.map_or(0, |s| s.stored_bytes) as i64,
        redaction_count: spool.map_or(0, |s| s.redaction_count) as i64,
        metrics_json: spool
            .filter(|s| !s.metrics.is_empty())
            .and_then(|s| serde_json::to_string(&s.metrics).ok()),
        created_at,
        finished_at: Some(common::utc_now_iso()),
    }
}

fn record_run(layout: &RepoLayout, run: &db::NewRun) -> LtgResult<i64> {
    let conn = db::open_state_db(&layout.state_db)?;
    db::insert_run(&conn, run)
}

/// `println!` panics on a closed pipe; this does not.
fn emit(text: &str) {
    let mut out = std::io::stdout().lock();
    let _ = out.write_all(text.as_bytes());
    if !text.is_empty() && !text.ends_with('\n') {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
}

fn exec_inner(args: ExecArgs) -> LtgResult<i32> {
    if args.attempt_id.as_deref().is_some_and(|id| !common::is_valid_id(id)) {
        return Err(LtgError::new("invalid_id", "invalid --attempt id"));
    }
    let cwd = match &args.cwd {
        Some(dir) => std::path::absolute(dir)?,
        None => std::env::current_dir()?,
    };
    let ltg_home = common::ltg_home_dir()?;
    let (layout, config) = match trusted_repo(&cwd, &ltg_home) {
        Ok((l, c)) => (Some(l), Some(c)),
        Err(e) if args.check_id.is_some() => return Err(e),
        Err(_) => (None, None),
    };
    let launch = resolve_launch(&args, &cwd, &ltg_home, config.as_ref())?;
    let exec_cwd = if launch.check.is_some() {
        git::git_toplevel(&cwd)?
    } else {
        cwd.clone()
    };
    let (base_oid, pre_hash) = match launch.check {
        Some(_) => (git::head_oid(&exec_cwd).ok(), Some(git::compute_tree_hash(&exec_cwd)?)),
        None => (None, None),
    };

    let created_at = common::utc_now_iso();
    let out = win::spawn_in_job_object(
        &launch.exe,
        &launch.argv,
        &exec_cwd,
        if launch.check.is_some() { CHECK_ENV } else { CHILD_ENV },
        launch.timeout_s,
        MAX_CAPTURE_BYTES,
    )?;
    let passed = out.exit_code == Some(0) && !out.timed_out;
    let mut code = if out.timed_out { 124 } else { out.exit_code.unwrap_or(1) };

    let mut post_hash = None;
    if launch.check.is_some() && passed {
        match git::compute_tree_hash(&exec_cwd) {
            Ok(h) => post_hash = Some(h),
            Err(e) => {
                eprintln!("ltg x: post-check tree hash failed, run is not verified: {e}");
                code = 2;
            }
        }
    }
    let clean = pre_hash.is_some() && pre_hash == post_hash;

    // Never fall back to printing raw output: it has not been redacted.
    let spool = redact::sanitize_and_spool(&out.output_bytes, layout.as_ref())
        .map_err(|e| eprintln!("ltg x: output withheld, redaction/spool failed: {e}"))
        .ok();

    if let Some(l) = &layout {
        let phase = if args.attempt_id.is_some() { "child" } else { "manual" };
        let attempt = args.attempt_id.as_deref();
        let mut run = base_run(phase, attempt, &launch.label, &out, spool.as_ref(), created_at);
        if let (Some((cid, def)), Some(cfg)) = (&launch.check, &config) {
            let base = match attempt {
                Some(id) => db::open_state_db(&l.state_db)
                    .and_then(|c| db::get_attempt(&c, id))
                    .ok()
                    .flatten()
                    .map(|a| a.base_oid),
                None => Some("HEAD".to_string()),
            };
            run.is_independent = cfg
                .frozen_check_globs
                .iter()
                .any(|g| !g.eq_ignore_ascii_case("ltg.toml"))
                && base.is_some_and(|b| {
                    git::check_frozen_globs_untouched(&cwd, &b, &cfg.frozen_check_globs)
                        .unwrap_or(false)
                });
            run.check_id = Some(cid.clone());
            run.check_def_sha256 = Some(def.def_sha256());
            run.is_holdout = def.is_holdout;
            run.base_oid = base_oid;
            run.pre_hash = pre_hash.clone();
            run.post_hash = post_hash.clone();
            run.tree_clean_during = clean;
        }
        if let Err(e) = record_run(l, &run) {
            eprintln!("ltg x: run was not recorded: {e}");
        }
    }

    if let Some(s) = &spool {
        emit(&s.summary_text);
    }
    if out.truncated {
        emit(&format!(
            "[ltg] OUTPUT TRUNCATED: only {} MiB of the child output was captured",
            MAX_CAPTURE_BYTES / (1024 * 1024)
        ));
    }
    if let Some((cid, _)) = &launch.check {
        let hash = post_hash.as_deref().or(pre_hash.as_deref()).unwrap_or("-");
        let exit = if out.timed_out { "timeout".to_string() } else { code.to_string() };
        emit(&format!(
            "[ltg check {cid}] exit={exit} clean_during={clean} hash={}",
            hash.get(..12).unwrap_or(hash)
        ));
        if code == 0 && !clean {
            emit("[ltg] WARNING dirty_during_check: the tree changed while the check ran; not verified");
            code = 3;
        }
    }
    Ok(code)
}

pub fn run_exec_cli(args: ExecArgs) -> i32 {
    exec_inner(args).unwrap_or_else(|e| {
        eprintln!("ltg x: {e}");
        2
    })
}

pub fn run_trusted_check_for_land(
    worktree: &Path,
    layout: &RepoLayout,
    attempt_id: Option<&str>,
    check_id: &str,
    check_def: &CheckDef,
    base_oid: &str,
    is_independent: bool,
) -> LtgResult<ReverifyOutcome> {
    let pre_hash = git::compute_tree_hash(worktree)?;
    let Some((exe, argv)) = check_def.cmd.split_first() else {
        return Err(LtgError::new("empty_check", format!("check '{check_id}' has an empty cmd")));
    };
    let resolved_exe = resolve_trusted_exe(Path::new(exe))?;
    ensure_safe_batch(&resolved_exe, argv)?;
    let created_at = common::utc_now_iso();
    let out = win::spawn_in_job_object(
        &resolved_exe,
        argv,
        worktree,
        CHECK_ENV,
        check_def.timeout_s,
        MAX_CAPTURE_BYTES,
    )?;
    let post_hash = git::compute_tree_hash(worktree)?;
    let spool = redact::sanitize_and_spool(&out.output_bytes, Some(layout))?;
    let label = check_def.cmd.join(" ");
    let mut run = base_run("land_queue", attempt_id, &label, &out, Some(&spool), created_at);
    run.check_id = Some(check_id.to_string());
    run.check_def_sha256 = Some(check_def.def_sha256());
    run.base_oid = Some(base_oid.to_string());
    run.tree_clean_during = pre_hash == post_hash;
    run.pre_hash = Some(pre_hash.clone());
    run.post_hash = Some(post_hash.clone());
    run.is_independent = is_independent;
    run.is_holdout = check_def.is_holdout;
    let exit_code = run.exit_code; // None on timeout, so a timed-out check never reads as a pass.
    let run_id = record_run(layout, &run)?;
    Ok(ReverifyOutcome { run_id, exit_code, pre_hash, post_hash, is_independent })
}

/// `A:B`, `A:`, `:B` or `A`, 1-based and inclusive.
fn parse_lines_spec(spec: &str) -> LtgResult<(usize, usize)> {
    let bad = || LtgError::new("bad_lines", format!("invalid --lines '{spec}' (use A:B)"));
    let num = |s: &str| s.trim().parse::<usize>().ok().filter(|&n| n > 0).ok_or_else(bad);
    let (start, end) = match spec.split_once(':') {
        None => {
            let n = num(spec)?;
            (n, n)
        }
        Some((a, b)) if a.trim().is_empty() && b.trim().is_empty() => return Err(bad()),
        Some((a, b)) => (
            if a.trim().is_empty() { 1 } else { num(a)? },
            if b.trim().is_empty() { usize::MAX } else { num(b)? },
        ),
    };
    if start > end {
        return Err(bad());
    }
    Ok((start, end))
}

pub fn run_slice_cli(cwd: &Path, sha_prefix: &str, lines: Option<&str>, grep: Option<&str>, context: usize) -> i32 {
    let slice = || -> LtgResult<String> {
        let range = lines.map(parse_lines_spec).transpose()?;
        let layout = repo_layout(cwd, &common::ltg_home_dir()?)?;
        redact::read_blob_slice(&layout, sha_prefix, range, grep, context)
    };
    match slice() {
        Ok(text) => {
            emit(&text);
            0
        }
        Err(e) => {
            eprintln!("ltg slice: {e}");
            1
        }
    }
}

/// A JSON object with a string `summary` yields that string; anything else is used as text.
fn extract_summary(text: &str) -> String {
    let text = text.trim_start_matches('\u{feff}').trim();
    serde_json::from_str::<serde_json::Value>(text)
        .ok()
        .and_then(|v| v.get("summary")?.as_str().map(|s| s.trim().to_string()))
        .unwrap_or_else(|| text.to_string())
}

fn clamp_summary(text: &str) -> String {
    if text.len() <= MAX_SUMMARY_BYTES {
        return text.to_string();
    }
    const MARK: &str = "…";
    let mut end = MAX_SUMMARY_BYTES - MARK.len();
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    format!("{}{MARK}", &text[..end])
}

#[derive(Default)]
pub struct CloseEvidence<'a> {
    pub review_by: Option<&'a str>,
    pub verdict: Option<&'a str>,
    pub reviewed_hash: Option<&'a str>,
}

pub fn run_close_cli(
    cwd: &Path,
    attempt_id: &str,
    status: &str,
    summary: Option<&str>,
    from_path: Option<&Path>,
    proof: CloseEvidence<'_>,
) -> i32 {
    let close = || -> LtgResult<bool> {
        if !common::is_valid_id(attempt_id) {
            return Err(LtgError::new("invalid_id", "invalid attempt id"));
        }
        let text = match from_path {
            // Lossy: PowerShell 5.1 may have written the report in a non-UTF-8 code page.
            Some(p) => extract_summary(&redact::decode_console_bytes(&std::fs::read(p)?)),
            None => summary.unwrap_or("").trim().to_string(),
        };
        let layout = repo_layout(cwd, &common::ltg_home_dir()?)?;
        if !layout.state_db.exists() {
            return Err(LtgError::new("no_state_db", "no ltg state for this repository"));
        }
        let _guard = win::lock_file_exclusive(&layout.root.join("mcp-mutation.lock"))?;
        let mut conn = db::open_state_db(&layout.state_db)?;
        let attempt = db::get_attempt(&conn, attempt_id)?.ok_or_else(|| {
            LtgError::new("unknown_attempt", format!("no attempt '{attempt_id}'"))
        })?;
        if proof
            .review_by
            .is_some_and(|s| status != "waiting" || !common::valid_utc(s))
        {
            return Err(LtgError::new(
                "invalid_review_by",
                "use --status waiting --review-by YYYY-MM-DDTHH:MM:SSZ",
            ));
        }
        if proof.verdict.is_some() || proof.reviewed_hash.is_some() {
            if attempt.kind != "review"
                || status != "done"
                || !matches!(proof.verdict, Some("approve" | "changes_requested"))
                || text.is_empty()
                || proof
                    .reviewed_hash
                    .is_none_or(|s| s.len() != 64 || !s.bytes().all(|b| b.is_ascii_hexdigit()))
            {
                return Err(LtgError::new(
                    "invalid_verdict",
                    "review needs done, summary, verdict and reviewed hash",
                ));
            }
            let expected: Option<String> = conn.query_row(
                "SELECT reviewed_hash FROM evidence WHERE attempt_id=?1",
                [attempt_id],
                |r| r.get(0),
            )?;
            if expected.as_deref() != proof.reviewed_hash {
                return Err(LtgError::new(
                    "review_mismatch",
                    "use the exact candidate hash from the review brief",
                ));
            }
        }
        let top = git::git_toplevel(cwd)?;
        let is_linked = top.join(".git").is_file() && !top.starts_with(git::git_common_dir(cwd)?);
        let bind = attempt.isolation == "worktree" && attempt.kind != "review" && is_linked;
        let branch = if bind {
            let out = git::run_git(&top, &["symbolic-ref", "--quiet", "--short", "HEAD"])?;
            out.status
                .success()
                .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        } else {
            None
        };
        let path = top.to_string_lossy().into_owned();
        let oid = if attempt.kind == "edit" && status == "done" && bind {
            if branch.is_none() || !git::is_worktree_clean(&top)? {
                return Err(LtgError::new(
                    "unfinished_edit",
                    "commit changes on your candidate branch before close",
                ));
            }
            Some(git::head_oid(&top)?)
        } else {
            None
        };
        if bind
            && (attempt
                .branch_name
                .as_ref()
                .is_some_and(|b| Some(b) != branch.as_ref())
                || attempt.worktree_path.as_deref().is_some_and(|p| {
                    win::normalize_final_path(Path::new(p)).ok().as_ref() != Some(&top)
                }))
        {
            return Err(LtgError::new(
                "worktree_mismatch",
                "close must run in the assigned worktree",
            ));
        }
        let mutated = git::has_code_mutation(cwd, &attempt.base_oid).ok();
        let safe_summary = redact::redact_short_label(&clamp_summary(&text), 2000);
        db::with_immediate_tx(&mut conn, |tx| {
            if matches!(
                attempt.status.as_str(),
                "landed" | "abandoned" | "parked" | "cancelled"
            ) {
                return Ok(false);
            }
            if bind {
                if tx.query_row("SELECT EXISTS(SELECT 1 FROM attempts WHERE id!=?1 AND worktree_path=?2 COLLATE NOCASE AND worktree_state='open' AND kind!='review' AND status IN ('reserved','running','closed','waiting'))",rusqlite::params![attempt_id,path],|r|r.get::<_,bool>(0))? {
                    return Err(LtgError::new("worktree_mismatch","another attempt owns the active worktree"));
                }
                tx.execute("UPDATE attempts SET worktree_path=?1,branch_name=?2,worktree_state='open' WHERE id=?3",rusqlite::params![path,branch,attempt_id])?;
            }
            if attempt.kind == "edit" {
                tx.execute(
                    "INSERT INTO evidence(attempt_id,closed_oid) VALUES(?1,?2)
                 ON CONFLICT(attempt_id) DO UPDATE SET closed_oid=excluded.closed_oid",
                    rusqlite::params![attempt_id, oid],
                )?;
            }
            if let Some(verdict) = proof.verdict {
                let updated=tx.execute("UPDATE evidence SET verdict=?2,findings=?3 WHERE attempt_id=?1 AND (verdict IS NULL OR verdict=?2)",rusqlite::params![attempt_id,verdict,safe_summary])?;
                if updated == 0 {
                    return Err(LtgError::new(
                        "verdict_final",
                        "request another review for a changed decision",
                    ));
                }
            }
            db::close_in_tx(
                tx,
                attempt_id,
                status,
                &safe_summary,
                mutated,
                proof.review_by,
            )
        })
    };
    match close() {
        Ok(updated) => {
            emit(&serde_json::json!({"ok": true, "attempt_id": attempt_id, "updated": updated}).to_string());
            0
        }
        Err(e) => {
            eprintln!("ltg close: {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn b64_utf16(s: &str) -> String {
        STANDARD.encode(s.encode_utf16().flat_map(u16::to_le_bytes).collect::<Vec<u8>>())
    }

    #[test]
    fn lines_spec_forms() {
        assert_eq!(parse_lines_spec("3:9").unwrap(), (3, 9));
        assert_eq!(parse_lines_spec("3:").unwrap(), (3, usize::MAX));
        assert_eq!(parse_lines_spec(":9").unwrap(), (1, 9));
        assert_eq!(parse_lines_spec("4").unwrap(), (4, 4));
        for bad in ["", ":", "0", "9:3", "a:2", "1:2:3", "-1"] {
            assert!(parse_lines_spec(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn batch_metachar_guard() {
        let args = |s: &str| vec![s.to_string()];
        for c in ["&", "|", "<", ">", "^", "%", "!", "(", ")", "\r", "\n"] {
            assert!(has_unsafe_batch_metachars(Path::new("a.CMD"), &args(c)), "{c:?}");
        }
        assert!(has_unsafe_batch_metachars(Path::new(r"C:\x\run.bat. "), &args("a&b")));
        assert!(!has_unsafe_batch_metachars(Path::new("run.bat"), &args("plain value")));
        assert!(!has_unsafe_batch_metachars(Path::new("git.exe"), &args("a&b")));
    }

    #[test]
    fn ps1_b64_decoding() {
        let script = "Write-Output 'テスト 😀'";
        assert_eq!(decode_ps1_b64(&b64_utf16(script)).unwrap(), script);
        assert_eq!(decode_ps1_b64(&b64_utf16("\u{feff}ls")).unwrap(), "ls");
        assert_eq!(decode_ps1_b64("!!!").unwrap_err().code, "bad_ps1_b64");
        assert!(decode_ps1_b64(&STANDARD.encode([b'a', 0, b'b'])).is_err()); // odd length
        assert!(decode_ps1_b64(&STANDARD.encode([0x00, 0xD8])).is_err()); // lone surrogate
    }

    #[test]
    fn ps_command_inline_and_wrapping() {
        let (argv, temp) = build_ps_command("ls # trailing comment").unwrap();
        assert!(temp.is_none());
        assert_eq!(argv[2], "-EncodedCommand");
        let full = decode_ps1_b64(&argv[3]).unwrap();
        assert!(full.starts_with(PS_PREAMBLE));
        assert!(full.ends_with(&format!("# trailing comment\n{PS_EPILOGUE}")));
    }

    #[test]
    fn long_ps_script_uses_bom_temp_file_and_removes_it() {
        let script = format!("# {}", "x".repeat(PS_ENCODED_CMD_CHAR_LIMIT));
        let (argv, temp) = build_ps_command(&script).unwrap();
        let path = temp.as_ref().unwrap().0.clone();
        assert_eq!(argv[4], "-File");
        assert_eq!(Path::new(&argv[5]), path);
        assert!(std::fs::read(&path).unwrap().starts_with(&[0xEF, 0xBB, 0xBF, b'$']));
        drop(temp);
        assert!(!path.exists());
    }

    #[test]
    fn summary_extraction_and_clamp() {
        assert_eq!(extract_summary("\u{feff}{\"summary\":\" done \"}"), "done");
        assert_eq!(extract_summary("  # report\n"), "# report");
        assert_eq!(extract_summary("{\"other\":1}"), "{\"other\":1}");
        let long = "あ".repeat(2000);
        let cut = clamp_summary(&long);
        assert!(cut.len() <= MAX_SUMMARY_BYTES && cut.ends_with('…'));
        assert_eq!(clamp_summary("short"), "short");
    }
}
