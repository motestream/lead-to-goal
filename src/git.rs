use crate::common::{CheckDef, LtgError, LtgResult, RepoLayout, is_valid_id, sha256_hex};
use crate::win;
use globset::{GlobBuilder, GlobSet, GlobSetBuilder};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::thread;
use std::time::Duration;

const STATUS: &[&str] = &[
    "status",
    "--porcelain=v2",
    "-z",
    "--untracked-files=all",
    "--ignored=no",
];
const MAX_UNTRACKED: usize = 20_000;
const MAX_FILE_BYTES: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ReverifyOutcome {
    pub run_id: i64,
    pub exit_code: Option<i32>,
    pub pre_hash: String,
    pub post_hash: String,
    pub is_independent: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LandResult {
    pub old_oid: String,
    pub new_oid: String,
    pub target_branch: String,
    pub rebased: bool,
    pub reverified_run_id: Option<i64>,
    pub worktree_state: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum AbandonOutcome {
    Abandoned {
        attic_ref: String,
        head_oid: String,
        worktree_state: String,
    },
    ParkedDirty {
        reason: String,
    },
}

pub fn run_git(cwd: &Path, args: &[&str]) -> LtgResult<Output> {
    Ok(Command::new("git")
        .args([
            "-C",
            &win::to_git_path(cwd),
            "-c",
            "core.quotepath=false",
            "-c",
            "core.longpaths=true",
        ])
        .env("LC_ALL", "C.UTF-8")
        .args(args)
        .output()?)
}

fn git_error(code: &'static str, output: &Output) -> LtgError {
    LtgError::new(code, String::from_utf8_lossy(&output.stderr).trim())
}

fn checked_output(cwd: &Path, args: &[&str]) -> LtgResult<Vec<u8>> {
    let output = run_git(cwd, args)?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(git_error("git_error", &output))
    }
}

fn git_utf8(bytes: &[u8]) -> LtgResult<&str> {
    std::str::from_utf8(bytes).map_err(|e| LtgError::new("git_utf8", e.to_string()))
}

fn run_git_ok(cwd: &Path, args: &[&str]) -> LtgResult<String> {
    Ok(git_utf8(&checked_output(cwd, args)?)?.trim().to_owned())
}

fn rev_parse_path(cwd: &Path, arg: &str) -> LtgResult<PathBuf> {
    let output = checked_output(cwd, &["rev-parse", "--path-format=absolute", arg])?;
    let path = git_utf8(&output)?.trim_end_matches(['\r', '\n']);
    win::normalize_final_path(Path::new(path))
}

pub fn git_common_dir(cwd: &Path) -> LtgResult<PathBuf> {
    rev_parse_path(cwd, "--git-common-dir")
}

pub fn git_toplevel(cwd: &Path) -> LtgResult<PathBuf> {
    rev_parse_path(cwd, "--show-toplevel")
}

pub fn compute_repo_id(cwd: &Path) -> LtgResult<(String, PathBuf, String)> {
    let common = git_common_dir(cwd)?;
    let canonical = common
        .to_str()
        .ok_or_else(|| LtgError::new("git_utf8", "Git common dir is not UTF-8"))?;
    Ok((
        sha256_hex(canonical.as_bytes())[..32].to_owned(),
        git_toplevel(cwd)?,
        canonical.to_owned(),
    ))
}

pub fn init_repo_if_needed(dir: &Path) -> LtgResult<bool> {
    fs::create_dir_all(dir)?;
    let inside = run_git(dir, &["rev-parse", "--is-inside-work-tree"])?;
    if !inside.status.success() || git_utf8(&inside.stdout)?.trim() != "true" {
        run_git_ok(dir, &["init", "-b", "main"])?;
    } else if git_toplevel(dir)? != win::normalize_final_path(dir)? {
        return Err(LtgError::new(
            "init_requires_root",
            "Run ltg init from the intended Git root. A nested directory would modify its parent repository.",
        ));
    } else if head_oid(dir).is_ok() {
        return Ok(false);
    }
    for (key, default) in [
        ("user.name", "ltg-agent"),
        ("user.email", "ltg-agent@local"),
    ] {
        let config = run_git(dir, &["config", key])?;
        if !config.status.success() && config.status.code() != Some(1) {
            return Err(git_error("git_error", &config));
        }
        if git_utf8(&config.stdout)?.trim().is_empty() {
            run_git_ok(dir, &["config", "--local", key, default])?;
        }
    }
    run_git_ok(
        dir,
        &[
            "commit",
            "--allow-empty",
            "--only",
            "-m",
            "chore: initialize ltg repository",
        ],
    )?;
    Ok(true)
}

pub fn resolve_default_branch(repo_root: &Path, configured: Option<&str>) -> LtgResult<String> {
    if let Some(branch) = configured.filter(|b| !b.is_empty()) {
        branch_oid(repo_root, branch).map_err(|e| {
            LtgError::new(
                "no_default_branch",
                format!("configured branch {branch:?} is unavailable: {}", e.message),
            )
        })?;
        return Ok(branch.to_owned());
    }
    if run_git_ok(repo_root, &["remote"])?
        .lines()
        .any(|remote| remote == "origin")
        && let Ok(remote_head) = run_git_ok(
            repo_root,
            &["symbolic-ref", "--short", "refs/remotes/origin/HEAD"],
        )
        && let Some(branch) = remote_head
            .strip_prefix("origin/")
            .filter(|name| !name.is_empty())
    {
        return Ok(branch.to_owned());
    }
    ["main", "master"]
        .into_iter()
        .find(|b| branch_oid(repo_root, b).is_ok())
        .map(str::to_owned)
        .ok_or_else(|| {
            LtgError::new(
                "no_default_branch",
                "configure a default branch or create main or master",
            )
        })
}

pub fn head_oid(cwd: &Path) -> LtgResult<String> {
    run_git_ok(cwd, &["rev-parse", "--verify", "HEAD"])
}

pub fn branch_oid(repo_root: &Path, branch: &str) -> LtgResult<String> {
    let reference = format!("refs/heads/{branch}");
    run_git_ok(repo_root, &["check-ref-format", &reference])?;
    run_git_ok(repo_root, &["rev-parse", "--verify", &reference])
}

pub fn is_worktree_clean(cwd: &Path) -> LtgResult<bool> {
    Ok(checked_output(cwd, STATUS)?.is_empty())
}

fn diff_exit(output: Output) -> LtgResult<bool> {
    match output.status.code() {
        Some(0) => Ok(false),
        Some(1) => Ok(true),
        _ => Err(git_error("git_error", &output)),
    }
}

pub fn has_code_mutation(cwd: &Path, base_oid: &str) -> LtgResult<bool> {
    Ok(!is_worktree_clean(cwd)?
        || diff_exit(run_git(
            cwd,
            &[
                "diff",
                "--quiet",
                "--end-of-options",
                base_oid,
                "HEAD",
                "--",
            ],
        )?)?)
}

pub fn compute_commit_tree_hash(cwd: &Path, commit: &str) -> LtgResult<String> {
    let tree = run_git_ok(cwd, &["rev-parse", "--verify", &format!("{commit}^{{tree}}")])?;
    Ok(blake3::hash(tree.as_bytes()).to_hex().to_string())
}

/// True when `target` and `candidate` changed no common path since their merge base,
/// so a clean rebase of `candidate` onto `target` leaves the candidate's own diff unchanged.
pub fn rebase_is_path_disjoint(cwd: &Path, target: &str, candidate: &str) -> LtgResult<bool> {
    let base = run_git_ok(cwd, &["merge-base", "--end-of-options", target, candidate])?;
    let changed = |tip: &str| -> LtgResult<HashSet<String>> {
        let paths = checked_output(
            cwd,
            &["diff", "--name-only", "--no-relative", "--no-renames", "-z", "--end-of-options", &base, tip, "--"],
        )?;
        Ok(git_utf8(&paths)?
            .split_terminator('\0')
            .map(|p| p.replace('\\', "/").to_ascii_lowercase())
            .collect())
    };
    Ok(changed(target)?.is_disjoint(&changed(candidate)?))
}

pub fn compute_tree_hash(cwd: &Path) -> LtgResult<String> {
    let head_tree = run_git_ok(cwd, &["rev-parse", "--verify", "HEAD^{tree}"])?;
    let status = checked_output(cwd, STATUS)?;
    let invalid_status = || LtgError::new("git_status", "invalid porcelain v2 record");
    let mut records = git_utf8(&status)?.split_terminator('\0');
    let mut entries = Vec::new();
    let mut untracked = 0;
    while let Some(record) = records.next() {
        let (fields, original) = match record.as_bytes().get(..2) {
            Some(b"1 ") => (9, None),
            Some(b"2 ") => (
                10,
                Some(
                    records
                        .next()
                        .filter(|p| !p.is_empty())
                        .ok_or_else(invalid_status)?,
                ),
            ),
            Some(b"u ") => (11, None),
            Some(b"? ") => {
                untracked += 1;
                if untracked > MAX_UNTRACKED {
                    return Err(LtgError::new(
                        "tree_hash_limit",
                        "more than 20,000 untracked files",
                    ));
                }
                (2, None)
            }
            _ => return Err(invalid_status()),
        };
        let path = record
            .splitn(fields, ' ')
            .nth(fields - 1)
            .filter(|p| !p.is_empty())
            .ok_or_else(invalid_status)?;
        entries.push((record, path, original));
    }
    entries.sort_unstable();
    let mut hash = blake3::Hasher::new();
    hash.update(head_tree.as_bytes());
    if entries.is_empty() {
        return Ok(hash.finalize().to_hex().to_string());
    }
    let root = git_toplevel(cwd)?;
    let mut buffer = [0; 64 * 1024];
    for (record, path, original) in entries {
        hash.update(record.as_bytes());
        hash.update(b"\0");
        if let Some(original) = original {
            hash.update(original.as_bytes());
            hash.update(b"\0");
        }
        let path = root.join(path);
        let meta = match fs::symlink_metadata(&path) {
            Ok(meta) => meta,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {
                hash.update(b"missing\0");
                continue;
            }
            Err(e) => return Err(e.into()),
        };
        if !meta.is_file() {
            hash.update(if meta.is_dir() {
                b"dir\0"
            } else {
                b"special\0"
            });
            continue;
        }
        let limit = || {
            LtgError::new(
                "tree_hash_limit",
                format!("file exceeds 16 MiB: {}", path.display()),
            )
        };
        if meta.len() > MAX_FILE_BYTES {
            return Err(limit());
        }
        hash.update(b"file\0");
        hash.update(&meta.len().to_le_bytes());
        let mut file = fs::File::open(&path)?.take(MAX_FILE_BYTES + 1);
        let mut total = 0;
        loop {
            let n = file.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            total += n as u64;
            if total > MAX_FILE_BYTES {
                return Err(limit());
            }
            hash.update(&buffer[..n]);
        }
        if total != meta.len() {
            return Err(LtgError::new(
                "tree_hash_changed",
                format!("file size changed while hashing: {}", path.display()),
            ));
        }
    }
    Ok(hash.finalize().to_hex().to_string())
}

pub fn protected_matcher(patterns: &[String]) -> LtgResult<GlobSet> {
    let invalid = |e: globset::Error| LtgError::new("invalid_glob", e.to_string());
    let mut builder = GlobSetBuilder::new();
    for pattern in patterns {
        if pattern.trim().is_empty() {
            return Err(LtgError::new("invalid_glob", "empty protected path"));
        }
        builder.add(
            GlobBuilder::new(&pattern.replace('\\', "/"))
                .case_insensitive(true)
                .build()
                .map_err(invalid)?,
        );
    }
    builder.build().map_err(invalid)
}

pub fn check_frozen_globs_untouched(
    cwd: &Path,
    base_oid: &str,
    frozen_globs: &[String],
) -> LtgResult<bool> {
    if frozen_globs.is_empty() {
        return Ok(true);
    }
    let globs = protected_matcher(frozen_globs)?;
    let root = git_toplevel(cwd)?;
    for args in [
        &[
            "diff",
            "--name-only",
            "--no-relative",
            "--no-renames",
            "-z",
            "--end-of-options",
            base_oid,
            "--",
        ][..],
        &[
            "diff",
            "--cached",
            "--name-only",
            "--no-relative",
            "--no-renames",
            "-z",
            "--end-of-options",
            base_oid,
            "--",
        ],
        &["ls-files", "--others", "--exclude-standard", "-z"],
    ] {
        let paths = checked_output(&root, args)?;
        if git_utf8(&paths)?
            .split_terminator('\0')
            .any(|path| globs.is_match(path.replace('\\', "/")))
        {
            return Ok(false);
        }
    }
    Ok(true)
}

#[allow(clippy::too_many_arguments)]
pub fn land_branch<F>(
    repo_root: &Path,
    layout: &RepoLayout,
    target_branch: &str,
    source_branch: &str,
    source_worktree: Option<&Path>,
    expected_source_oid: Option<&str>,
    confirmed_terminal: bool,
    fast_check: Option<(&str, &CheckDef)>,
    protected_globs: &[String],
    mut reverify_fn: F,
) -> LtgResult<LandResult>
where
    F: FnMut(&Path, &str, &CheckDef) -> LtgResult<ReverifyOutcome>,
{
    let _lock = win::lock_file_exclusive(&layout.land_lock)?;
    let source_worktree = source_worktree.map(win::normalize_final_path).transpose()?;
    if source_branch == target_branch {
        return Err(LtgError::new(
            "no_change",
            "source must be a distinct candidate branch",
        ));
    }
    let source_ref = format!("refs/heads/{source_branch}");
    if let Some(wt) = &source_worktree {
        let repo_common = git_common_dir(repo_root)?;
        if git_common_dir(wt).ok().as_ref() != Some(&repo_common)
            || git_toplevel(wt).ok().as_ref() != Some(wt)
        {
            return Err(LtgError::new(
                "worktree_mismatch",
                "source does not belong to this repository",
            ));
        }
        let sym = run_git(wt, &["symbolic-ref", "--quiet", "HEAD"])?;
        let actual_ref = if sym.status.code() == Some(0) {
            git_utf8(&sym.stdout)?.trim().to_owned()
        } else {
            String::new()
        };
        if actual_ref != source_ref {
            return Err(LtgError::new(
                "worktree_branch_mismatch",
                format!(
                    "source worktree {} is at {actual_ref:?}, expected {source_ref:?}",
                    wt.display()
                ),
            ));
        }
        if !is_worktree_clean(wt)? {
            return Err(LtgError::new(
                "dirty_worktree",
                format!("source worktree is dirty: {}", wt.display()),
            ));
        }
    }
    let target_ref = format!("refs/heads/{target_branch}");
    let checked_out_wt = find_worktree_on_ref(repo_root, &target_ref)?;
    if let Some(ref wt) = checked_out_wt
        && !is_worktree_clean(wt)?
    {
        return Err(LtgError::new(
            "target_worktree_dirty",
            format!("target branch worktree is dirty: {}", wt.display()),
        ));
    }
    let old_oid = branch_oid(repo_root, target_branch).map_err(|_| {
        LtgError::new(
            "branch_not_found",
            format!("target branch {target_branch:?} does not exist"),
        )
    })?;
    let src_oid = branch_oid(repo_root, source_branch).map_err(|_| {
        LtgError::new(
            "branch_not_found",
            format!("source branch {source_branch:?} does not exist"),
        )
    })?;
    if expected_source_oid.is_some_and(|oid| oid != src_oid) {
        return Err(LtgError::new(
            "source_moved",
            "candidate changed since close; close the current revision again",
        ));
    }
    let rebased = diff_exit(run_git(
        repo_root,
        &["merge-base", "--is-ancestor", &old_oid, &src_oid],
    )?)?;
    let integrate = &layout.wt_integrate;
    prepare_integration_worktree(repo_root, integrate, &src_oid)?;
    if rebased {
        let output = run_git(
            integrate,
            &["rebase", "--no-update-refs", "--no-autostash", &old_oid],
        )?;
        if !output.status.success() {
            let _ = run_git(integrate, &["rebase", "--abort"]);
            return Err(git_error("rebase_conflict", &output));
        }
    }
    let candidate_oid = head_oid(integrate)?;
    enforce_contract_diff(integrate, &old_oid, &candidate_oid, protected_globs)?;
    let candidate_hash = compute_tree_hash(integrate)?;
    if !diff_exit(run_git(
        integrate,
        &["diff", "--quiet", &old_oid, &candidate_oid, "--"],
    )?)? {
        return Err(LtgError::new("no_change", "candidate has no tree changes"));
    }
    let reverified_run_id;
    // Always verify inside the clean detached integration worktree to avoid local
    // assume-unchanged index flags or stray ignored helper files masking regressions.
    if let Some((check_id, check_def)) = fast_check {
        let result = reverify_fn(integrate, check_id, check_def)?;
        if result.exit_code != Some(0)
            || result.pre_hash != result.post_hash
            || result.post_hash != candidate_hash
        {
            return Err(LtgError::new(
                "reverify_failed",
                format!("check {check_id:?} failed or changed the candidate tree"),
            ));
        }
        reverified_run_id = Some(result.run_id);
    } else {
        return Err(LtgError::new(
            "missing_fast_check",
            "configure checks.fast and run ltg trust",
        ));
    }
    if branch_oid(repo_root, source_branch).ok().as_deref() != Some(src_oid.as_str())
        || head_oid(integrate)? != candidate_oid
        || !is_worktree_clean(integrate)?
    {
        return Err(LtgError::new(
            "source_moved",
            "source or integration checkout changed during verification",
        ));
    }

    if let Some(ref wt) = checked_out_wt
        && !is_worktree_clean(wt)?
    {
        return Err(LtgError::new(
            "target_worktree_dirty",
            format!("target branch worktree is dirty: {}", wt.display()),
        ));
    }
    if branch_oid(repo_root, target_branch).ok().as_deref() != Some(old_oid.as_str()) {
        return Err(LtgError::new(
            "target_moved",
            "target branch moved concurrently; retry land",
        ));
    }
    if let Some(ref wt) = checked_out_wt {
        run_git_ok(wt, &["merge", "--ff-only", "--no-overwrite-ignore", &candidate_oid])?;
    } else {
        run_git_ok(
            repo_root,
            &["update-ref", &target_ref, &candidate_oid, &old_oid],
        )?;
    }

    // Cleanup failures after the ref advances must remain recoverable by GC.
    let worktree_state = match source_worktree {
        Some(wt) if win::normalize_final_path(repo_root).is_ok_and(|root| root == wt) => "none",
        Some(_) if !confirmed_terminal => "pending_gc",
        Some(wt) => remove_worktree(repo_root, &wt),
        None => "none",
    };
    Ok(LandResult {
        old_oid,
        new_oid: candidate_oid,
        target_branch: target_branch.to_owned(),
        rebased,
        reverified_run_id,
        worktree_state: worktree_state.to_owned(),
    })
}

fn enforce_contract_diff(
    integrate: &Path,
    old_oid: &str,
    candidate_oid: &str,
    protected_globs: &[String],
) -> LtgResult<()> {
    let paths = checked_output(
        integrate,
        &[
            "diff",
            "--name-only",
            "--no-relative",
            "--no-renames",
            "-z",
            "--end-of-options",
            old_oid,
            candidate_oid,
            "--",
        ],
    )?;
    let matcher = protected_matcher(protected_globs)?;
    for p in git_utf8(&paths)?.split_terminator('\0') {
        let is_contract = ["GOAL.md", "RULES.md", "AGENTS.md", "ltg.toml"]
            .iter()
            .any(|name| p.eq_ignore_ascii_case(name));
        let is_protected = matcher.is_match(p);
        if is_contract || is_protected {
            return Err(LtgError::new(
                "contract_violation",
                format!("landing rejected: candidate branch modifies protected path '{p}'"),
            ));
        }
    }
    Ok(())
}

pub fn prepare_integration_worktree(repo_root: &Path, path: &Path, oid: &str) -> LtgResult<()> {
    let invalid = || {
        LtgError::new(
            "integration_worktree",
            format!("unsafe integration worktree path: {}", path.display()),
        )
    };
    let parent = path.parent().ok_or_else(invalid)?;
    fs::create_dir_all(parent)?;
    let parent = win::normalize_final_path(parent)?;
    let expected = parent.join(path.file_name().ok_or_else(invalid)?);
    if expected == win::normalize_final_path(repo_root)? {
        return Err(invalid());
    }
    match fs::symlink_metadata(&expected) {
        Ok(meta) => {
            if !meta.is_dir()
                || !win::check_reparse_safe(&expected)?
                || win::normalize_final_path(&expected)? != expected
            {
                return Err(invalid());
            }
            if git_toplevel(&expected).is_ok_and(|root| root == expected) {
                if git_common_dir(&expected)? != git_common_dir(repo_root)?
                    || !expected.join(".git").is_file()
                {
                    return Err(invalid());
                }
                if run_git(&expected, &["symbolic-ref", "-q", "HEAD"])?
                    .status
                    .code()
                    != Some(1)
                    || !is_worktree_clean(&expected)?
                    || has_non_disposable_ignored(&expected)?.is_some()
                {
                    return Err(LtgError::new(
                        "integration_busy",
                        "preserve and inspect the non-disposable integration checkout before retrying",
                    ));
                }
                run_git_ok(&expected, &["checkout", "--detach", oid])?;
                return Ok(());
            }
            if fs::read_dir(&expected)?.next().is_some() {
                return Err(invalid());
            }
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    run_git_ok(
        repo_root,
        &[
            "worktree",
            "add",
            "--detach",
            "--force",
            &win::to_git_path(&expected),
            oid,
        ],
    )?;
    Ok(())
}

fn find_worktree_on_ref(repo_root: &Path, target_ref: &str) -> LtgResult<Option<PathBuf>> {
    let out = run_git_ok(repo_root, &["worktree", "list", "--porcelain"])?;
    let mut current: Option<PathBuf> = None;
    for line in out.lines() {
        if let Some(path) = line.strip_prefix("worktree ") {
            current = Some(PathBuf::from(path.trim()));
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if branch.trim() == target_ref {
                return Ok(current);
            }
        } else if line.trim().is_empty() {
            current = None;
        }
    }
    Ok(None)
}

fn has_non_disposable_ignored(worktree: &Path) -> LtgResult<Option<String>> {
    const DISPOSABLE: &[&str] = &[
        "target",
        "__pycache__",
        ".pytest_cache",
        ".ruff_cache",
        ".mypy_cache",
        "node_modules",
        ".venv",
    ];
    let out = run_git(
        worktree,
        &["ls-files", "--others", "--ignored", "--exclude-standard", "--directory", "-z"],
    )?;
    if !out.status.success() {
        return Err(git_error("git_error", &out));
    }
    for entry in git_utf8(&out.stdout)?.split('\0').filter(|s| !s.is_empty()) {
        // Only directory components count, so nested caches such as
        // `pkg/__pycache__/` are disposable but a file named `target` is not.
        let mut dirs = entry.split('/').collect::<Vec<_>>();
        dirs.pop();
        let disposable = dirs
            .iter()
            .any(|dir| DISPOSABLE.iter().any(|d| d.eq_ignore_ascii_case(dir)));
        if !disposable {
            return Ok(Some(entry.to_owned()));
        }
    }
    Ok(None)
}

fn remove_worktree(repo_root: &Path, path: &Path) -> &'static str {
    if !matches!(has_non_disposable_ignored(path), Ok(None)) {
        return "parked";
    }
    let args = ["worktree", "remove", &win::to_git_path(path)];
    for retry in 0..3 {
        if run_git(repo_root, &args).is_ok_and(|output| output.status.success()) {
            return "removed";
        }
        if retry < 2 {
            thread::sleep(Duration::from_millis(150));
        }
    }
    "pending_gc"
}

pub fn abandon_worktree(
    repo_root: &Path,
    attempt_id: &str,
    worktree_path: &Path,
    confirmed_terminal: bool,
) -> LtgResult<AbandonOutcome> {
    if !is_valid_id(attempt_id) {
        return Err(LtgError::new("invalid_id", "invalid attempt ID"));
    }
    let park = |reason: &str| {
        Ok(AbandonOutcome::ParkedDirty {
            reason: reason.to_owned(),
        })
    };
    if !confirmed_terminal {
        return park("attempt not confirmed terminal");
    }
    if !worktree_path.try_exists()? {
        return park("worktree path missing");
    }
    let repo_common = git_common_dir(repo_root)?;
    let normalized = match win::normalize_final_path(worktree_path) {
        Ok(p) => p,
        Err(_) => return park("unconfirmed worktree ownership"),
    };
    if !worktree_path.join(".git").is_file()
        || git_common_dir(worktree_path).ok().as_ref() != Some(&repo_common)
        || git_toplevel(worktree_path).ok().as_ref() != Some(&normalized)
    {
        return park("unconfirmed worktree ownership");
    }
    if !is_worktree_clean(worktree_path)? {
        return park("worktree has uncommitted or untracked files");
    }
    if let Some(ignored) = has_non_disposable_ignored(worktree_path)? {
        return park(&format!("worktree has non-disposable ignored path: {ignored}"));
    }
    let Ok(head) = head_oid(worktree_path) else {
        return park("worktree HEAD is unborn or unreadable");
    };
    let attic_ref = format!("refs/ltg/attic/{attempt_id}");
    run_git_ok(repo_root, &["update-ref", "--no-deref", &attic_ref, &head])?;
    if run_git_ok(repo_root, &["rev-parse", "--verify", &attic_ref])? != head {
        return Err(LtgError::new(
            "attic_ref_mismatch",
            "attic ref does not match worktree HEAD",
        ));
    }
    let worktree_state =
        remove_worktree(repo_root, &win::normalize_final_path(worktree_path)?).to_owned();
    Ok(AbandonOutcome::Abandoned {
        attic_ref,
        head_oid: head,
        worktree_state,
    })
}

pub fn gc_pending_worktrees(
    repo_root: &Path,
    paths: &[(String, PathBuf)],
    apply: bool,
) -> Vec<(String, String)> {
    paths
        .iter()
        .map(|(id, path)| {
            let collect = || -> LtgResult<&'static str> {
                if !path.try_exists()? {
                    return Ok("missing");
                }
                let path = win::normalize_final_path(path)?;
                if !path.join(".git").is_file()
                    || git_common_dir(&path)? != git_common_dir(repo_root)?
                    || git_toplevel(&path)? != path
                {
                    return Ok("unconfirmed_owner");
                }
                if !is_worktree_clean(&path)? {
                    return Ok("dirty");
                }
                Ok(if apply {
                    remove_worktree(repo_root, &path)
                } else {
                    "would_remove"
                })
            };
            (
                id.clone(),
                collect()
                    .map(str::to_owned)
                    .unwrap_or_else(|e| e.to_string()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Repo {
        temp: PathBuf,
        root: PathBuf,
        layout: RepoLayout,
    }

    impl Repo {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let temp = std::env::temp_dir().join(format!(
                "ltg-git-{}-{}-{}",
                std::process::id(),
                crate::common::unix_now_ms(),
                NEXT.fetch_add(1, Ordering::Relaxed),
            ));
            fs::create_dir(&temp).unwrap();
            let root = temp.join("repo");
            assert!(init_repo_if_needed(&root).unwrap());
            run_git_ok(&root, &["config", "user.name", "ltg test"]).unwrap();
            run_git_ok(&root, &["config", "user.email", "ltg-test@local"]).unwrap();
            run_git_ok(&root, &["config", "commit.gpgSign", "false"]).unwrap();
            let layout = RepoLayout::for_repo(&temp.join("home"), "test");
            Self { temp, root, layout }
        }

        fn source(&self) -> PathBuf {
            let path = self.temp.join("source");
            run_git_ok(
                &self.root,
                &[
                    "worktree",
                    "add",
                    "-b",
                    "source",
                    &win::to_git_path(&path),
                    "HEAD",
                ],
            )
            .unwrap();
            path
        }
    }

    impl Drop for Repo {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.temp);
        }
    }

    fn commit(path: &Path, file: &str, content: &str) -> String {
        fs::write(path.join(file), content).unwrap();
        run_git_ok(path, &["add", "--", file]).unwrap();
        run_git_ok(path, &["commit", "-m", "test change"]).unwrap();
        head_oid(path).unwrap()
    }

    fn check() -> CheckDef {
        CheckDef {
            cmd: vec!["test".into()],
            timeout_s: 2,
            is_holdout: false,
        }
    }

    #[test]
    fn protects_both_rename_paths_and_rejects_invalid_patterns() {
        let repo = Repo::new();
        let root = &repo.root;
        fs::create_dir(root.join("日本語")).unwrap();
        for (file, to, blocked) in [
            ("RULES.md", "docs.txt", true),
            ("日本語/Goal.md", "other.md", true),
            ("free.txt", "new.txt", false),
        ] {
            let old = commit(root, file, "protected");
            run_git_ok(root, &["mv", file, to]).unwrap();
            run_git_ok(root, &["commit", "-m", "rename"]).unwrap();
            let now = head_oid(root).unwrap();
            let patterns = ["日本語/GOAL.md".to_owned()];
            assert_eq!(
                enforce_contract_diff(root, &old, &now, &patterns).is_err(),
                blocked
            );
            assert_eq!(
                enforce_contract_diff(root, &now, &old, &patterns).is_err(),
                blocked
            );
            assert!(enforce_contract_diff(root, &old, &now, &["[".into()]).is_err());
        }
    }

    #[test]
    fn refuses_changed_verification_and_timed_out_checks() {
        let repo = Repo::new();
        let source = repo.source();
        let main = head_oid(&repo.root).unwrap();
        commit(&source, "new.txt", "change");
        for exit_code in [None, Some(1), Some(0)] {
            let outcome = land_branch(
                &repo.root,
                &repo.layout,
                "main",
                "source",
                Some(&source),
                None,
                false,
                Some(("fast", &check())),
                &[],
                |wt, _, _| {
                    let hash = compute_tree_hash(wt)?;
                    Ok(ReverifyOutcome {
                        run_id: 7,
                        exit_code,
                        pre_hash: hash.clone(),
                        post_hash: if exit_code == Some(0) {
                            "changed".into()
                        } else {
                            hash
                        },
                        is_independent: false,
                    })
                },
            );
            assert_eq!(outcome.unwrap_err().code, "reverify_failed");
            assert_eq!(head_oid(&repo.root).unwrap(), main);
        }
    }

    #[test]
    fn refuses_unverified_or_empty_candidates() {
        let repo = Repo::new();
        let source = repo.source();
        let main = head_oid(&repo.root).unwrap();
        let land = || {
            land_branch(
                &repo.root,
                &repo.layout,
                "main",
                "source",
                Some(&source),
                None,
                false,
                None,
                &[],
                |_, _, _| unreachable!(),
            )
        };
        assert_eq!(land().unwrap_err().code, "no_change");
        commit(&source, "new.txt", "change");
        assert_eq!(land().unwrap_err().code, "missing_fast_check");
        assert_eq!(head_oid(&repo.root).unwrap(), main);
    }

    #[test]
    fn reuses_integration_worktree_with_only_nested_disposable_caches() {
        let repo = Repo::new();
        fs::create_dir_all(repo.root.join("src/pkg")).unwrap();
        fs::create_dir_all(repo.root.join("scripts")).unwrap();
        commit(&repo.root, "src/pkg/mod.py", "pass");
        commit(&repo.root, "scripts/run.py", "pass");
        let oid = commit(&repo.root, ".gitignore", "__pycache__/\n*.env\ntarget\n");
        let integrate = repo.temp.join("wt-integrate");
        prepare_integration_worktree(&repo.root, &integrate, &oid).unwrap();
        let cache = integrate.join("src").join("pkg").join("__pycache__");
        fs::create_dir_all(&cache).unwrap();
        fs::write(cache.join("mod.pyc"), "cache").unwrap();
        fs::create_dir_all(integrate.join("scripts").join("__pycache__")).unwrap();
        fs::write(integrate.join("scripts/__pycache__/run.pyc"), "cache").unwrap();
        prepare_integration_worktree(&repo.root, &integrate, &oid).unwrap();

        for keep in ["src/secret.env", "src/target"] {
            fs::write(integrate.join(keep), "keep").unwrap();
            let error = prepare_integration_worktree(&repo.root, &integrate, &oid).unwrap_err();
            assert_eq!(error.code, "integration_busy");
            fs::remove_file(integrate.join(keep)).unwrap();
        }
    }

    #[test]
    fn init_from_nested_directory_cannot_commit_to_parent() {
        let repo = Repo::new();
        let before = head_oid(&repo.root).unwrap();
        let nested = repo.root.join("scratch");
        let error = init_repo_if_needed(&nested).unwrap_err();
        assert_eq!(error.code, "init_requires_root");
        assert_eq!(head_oid(&repo.root).unwrap(), before);
        assert!(!repo.root.join("GOAL.md").exists());
    }

    #[test]
    fn initializes_fresh_and_unborn_repos() {
        let repo = Repo::new();
        let base = head_oid(&repo.root).unwrap();
        assert_eq!(resolve_default_branch(&repo.root, None).unwrap(), "main");
        assert!(!init_repo_if_needed(&repo.root).unwrap());
        let (id, root, common) = compute_repo_id(&repo.root).unwrap();
        assert_eq!(id, sha256_hex(common.as_bytes())[..32]);
        assert_eq!(root, win::normalize_final_path(&repo.root).unwrap());
        let source = repo.source();
        assert_eq!(compute_repo_id(&source).unwrap().0, id);
        run_git_ok(&repo.root, &["commit", "--allow-empty", "-m", "empty"]).unwrap();
        assert!(!has_code_mutation(&repo.root, &base).unwrap());

        let unborn = repo.temp.join("unborn");
        fs::create_dir(&unborn).unwrap();
        run_git_ok(&unborn, &["init", "-b", "master"]).unwrap();
        run_git_ok(&unborn, &["config", "user.name", "existing name"]).unwrap();
        fs::write(unborn.join("staged.txt"), "already staged").unwrap();
        run_git_ok(&unborn, &["add", "staged.txt"]).unwrap();
        assert!(init_repo_if_needed(&unborn).unwrap());
        assert_eq!(run_git_ok(&unborn, &["ls-tree", "HEAD"]).unwrap(), "");
        assert_eq!(
            run_git_ok(&unborn, &["config", "user.name"]).unwrap(),
            "existing name"
        );
        assert!(!is_worktree_clean(&unborn).unwrap());
    }

    #[test]
    fn resolves_config_remote_main_and_master_in_order() {
        let repo = Repo::new();
        let root = &repo.root;
        run_git_ok(root, &["branch", "master"]).unwrap();
        run_git_ok(
            root,
            &[
                "symbolic-ref",
                "refs/remotes/origin/HEAD",
                "refs/remotes/origin/trunk",
            ],
        )
        .unwrap();
        assert_eq!(resolve_default_branch(root, Some("")).unwrap(), "main");
        run_git_ok(root, &["remote", "add", "origin", "."]).unwrap();
        run_git_ok(
            root,
            &[
                "update-ref",
                "refs/remotes/origin/trunk",
                &head_oid(root).unwrap(),
            ],
        )
        .unwrap();
        assert_eq!(resolve_default_branch(root, None).unwrap(), "trunk");
        assert_eq!(
            resolve_default_branch(root, Some("master")).unwrap(),
            "master"
        );
        assert_eq!(
            resolve_default_branch(root, Some("missing"))
                .unwrap_err()
                .code,
            "no_default_branch"
        );
        run_git_ok(root, &["remote", "remove", "origin"]).unwrap();
        run_git_ok(root, &["branch", "-m", "other"]).unwrap();
        assert_eq!(resolve_default_branch(root, None).unwrap(), "master");
        run_git_ok(root, &["branch", "-D", "master"]).unwrap();
        assert_eq!(
            resolve_default_branch(root, None).unwrap_err().code,
            "no_default_branch"
        );
    }

    #[test]
    fn hashes_japanese_rename_and_content_and_enforces_size_limit() {
        let repo = Repo::new();
        let root = &repo.root;
        let file = "日本語 資料.txt";
        let base = commit(root, file, "aaaa");
        let clean = compute_tree_hash(root).unwrap();
        fs::write(root.join(file), "bbbb").unwrap();
        let dirty = compute_tree_hash(root).unwrap();
        let subdir = root.join("subdir");
        fs::create_dir(&subdir).unwrap();
        assert_eq!(compute_tree_hash(&subdir).unwrap(), dirty);
        fs::write(root.join(file), "cccc").unwrap();
        assert_ne!(dirty, clean);
        assert_ne!(dirty, compute_tree_hash(root).unwrap());
        assert!(has_code_mutation(root, &base).unwrap());
        run_git_ok(root, &["restore", "--", file]).unwrap();
        assert_eq!(compute_tree_hash(root).unwrap(), clean);
        run_git_ok(root, &["mv", "--", file, "変更後.txt"]).unwrap();
        fs::write(root.join("別ファイル.txt"), "untracked").unwrap();
        assert_ne!(compute_tree_hash(root).unwrap(), clean);
        fs::File::create(root.join("large.bin"))
            .unwrap()
            .set_len(MAX_FILE_BYTES + 1)
            .unwrap();
        assert_eq!(compute_tree_hash(root).unwrap_err().code, "tree_hash_limit");
    }

    #[test]
    fn frozen_globs_cover_renamed_and_untracked_paths() {
        let repo = Repo::new();
        let base = commit(&repo.root, "ltg.toml", "protected");
        let globs = ["ltg.toml".into(), "**/*.policy".into()];
        assert!(check_frozen_globs_untouched(&repo.root, &base, &globs).unwrap());
        run_git_ok(&repo.root, &["mv", "ltg.toml", "moved.txt"]).unwrap();
        assert!(!check_frozen_globs_untouched(&repo.root, &base, &globs).unwrap());
        run_git_ok(&repo.root, &["reset", "--hard"]).unwrap();
        fs::write(repo.root.join("ltg.toml"), "staged change").unwrap();
        run_git_ok(&repo.root, &["add", "ltg.toml"]).unwrap();
        fs::write(repo.root.join("ltg.toml"), "protected").unwrap();
        assert!(!check_frozen_globs_untouched(&repo.root, &base, &globs).unwrap());
        run_git_ok(&repo.root, &["reset", "--hard"]).unwrap();
        fs::create_dir(repo.root.join("config")).unwrap();
        fs::write(repo.root.join("config/new.policy"), "").unwrap();
        assert!(!check_frozen_globs_untouched(&repo.root, &base, &globs).unwrap());
    }

    #[test]
    fn lands_fast_forward_with_matching_hash_and_removes_source() {
        let repo = Repo::new();
        let source = repo.source();
        let candidate = commit(&source, "change", "source");
        let hash = compute_tree_hash(&source).unwrap();
        let mut calls = 0usize;
        let result = land_branch(
            &repo.root,
            &repo.layout,
            "main",
            "source",
            Some(&source),
            Some(&candidate),
            true,
            Some(("fast", &check())),
            &[],
            |_, _, _| {
                calls += 1;
                Ok(ReverifyOutcome {
                    run_id: 7,
                    exit_code: Some(0),
                    pre_hash: hash.clone(),
                    post_hash: hash.clone(),
                    is_independent: true,
                })
            },
        )
        .unwrap();
        assert_eq!(result.new_oid, candidate);
        assert!(!result.rebased);
        assert_eq!(calls, 1, "clean integration worktree must always verify");
        assert_eq!(result.reverified_run_id, Some(7));
        assert_eq!(result.worktree_state, "removed");
        assert!(!source.exists());
        assert_eq!(
            fs::read_to_string(repo.root.join("change")).unwrap(),
            "source"
        );
    }

    #[test]
    fn rebases_then_reverifies_and_updates_unchecked_target() {
        let repo = Repo::new();
        let source = repo.source();
        let source_oid = commit(&source, "from-source", "source");
        let old_oid = commit(&repo.root, "from-main", "target");
        run_git_ok(&repo.root, &["checkout", "--detach", "HEAD"]).unwrap();
        let result = land_branch(
            &repo.root,
            &repo.layout,
            "main",
            "source",
            Some(&source),
            None,
            true,
            Some(("fast", &check())),
            &[],
            |wt, id, _| {
                assert_eq!(id, "fast");
                assert!(wt.join("from-source").is_file());
                assert!(wt.join("from-main").is_file());
                let hash = compute_tree_hash(wt)?;
                Ok(ReverifyOutcome {
                    run_id: 73,
                    exit_code: Some(0),
                    pre_hash: hash.clone(),
                    post_hash: hash,
                    is_independent: true,
                })
            },
        )
        .unwrap();
        assert!(result.rebased);
        assert_eq!(result.reverified_run_id, Some(73));
        assert_eq!(result.old_oid, old_oid);
        assert_ne!(result.new_oid, source_oid);
        assert_eq!(branch_oid(&repo.root, "main").unwrap(), result.new_oid);
        assert_eq!(head_oid(&repo.root).unwrap(), old_oid);
    }

    #[test]
    fn rebase_conflict_aborts_cleanly_and_integration_can_be_reused() {
        let repo = Repo::new();
        commit(&repo.root, "conflict", "base");
        let source = repo.source();
        let source_oid = commit(&source, "conflict", "ours");
        let target_oid = commit(&repo.root, "conflict", "theirs");
        let land = || {
            land_branch(
                &repo.root,
                &repo.layout,
                "main",
                "source",
                Some(&source),
                None,
                true,
                Some(("fast", &check())),
                &[],
                |wt, _, _| {
                    let hash = compute_tree_hash(wt)?;
                    Ok(ReverifyOutcome {
                        run_id: 1,
                        exit_code: Some(0),
                        pre_hash: hash.clone(),
                        post_hash: hash,
                        is_independent: false,
                    })
                },
            )
        };
        assert_eq!(land().unwrap_err().code, "rebase_conflict");
        assert!(is_worktree_clean(&repo.layout.wt_integrate).unwrap());
        assert_eq!(head_oid(&repo.layout.wt_integrate).unwrap(), source_oid);
        assert_eq!(head_oid(&repo.root).unwrap(), target_oid);
        run_git_ok(&source, &["reset", "--hard", &target_oid]).unwrap();
        commit(&source, "next", "retry");
        assert!(!land().unwrap().rebased);
    }

    #[test]
    fn parks_dirty_worktree_and_pins_clean_worktree_before_removal() {
        let repo = Repo::new();
        let source = repo.source();
        let head = commit(&source, "kept", "source");
        fs::write(source.join("untracked"), "keep me").unwrap();
        assert!(matches!(
            abandon_worktree(&repo.root, "a0001", &source, true).unwrap(),
            AbandonOutcome::ParkedDirty { .. }
        ));
        assert!(source.join("untracked").is_file());
        assert!(
            run_git_ok(
                &repo.root,
                &["rev-parse", "--verify", "refs/ltg/attic/a0001"]
            )
            .is_err()
        );
        fs::remove_file(source.join("untracked")).unwrap();
        let outcome = abandon_worktree(&repo.root, "a0001", &source, true).unwrap();
        let AbandonOutcome::Abandoned {
            attic_ref,
            head_oid,
            worktree_state,
        } = outcome
        else {
            panic!("{outcome:?}");
        };
        assert_eq!(attic_ref, "refs/ltg/attic/a0001");
        assert_eq!(head_oid, head);
        assert_eq!(worktree_state, "removed");
        assert_eq!(
            run_git_ok(&repo.root, &["rev-parse", "--verify", &attic_ref]).unwrap(),
            head
        );
        assert!(!source.exists());
    }

    #[test]
    fn land_refuses_dirty_source_and_reverify_mutation() {
        let repo = Repo::new();
        let source = repo.source();
        let base = head_oid(&repo.root).unwrap();
        commit(&source, "source", "candidate");
        let untracked = source.join("untracked");
        fs::write(&untracked, "keep").unwrap();
        let land = || {
            land_branch(
                &repo.root,
                &repo.layout,
                "main",
                "source",
                Some(&source),
                None,
                true,
                Some(("fast", &check())),
                &[],
                |wt, _, _| {
                    let pre_hash = compute_tree_hash(wt)?;
                    fs::write(wt.join("source"), "modified by check")?;
                    let post_hash = compute_tree_hash(wt)?;
                    Ok(ReverifyOutcome {
                        run_id: 1,
                        exit_code: Some(0),
                        pre_hash,
                        post_hash,
                        is_independent: true,
                    })
                },
            )
        };
        assert_eq!(land().unwrap_err().code, "dirty_worktree");
        assert!(untracked.is_file());
        fs::remove_file(untracked).unwrap();
        assert_eq!(land().unwrap_err().code, "reverify_failed");
        assert_eq!(head_oid(&repo.root).unwrap(), base);
        assert!(source.is_dir());
    }
}
