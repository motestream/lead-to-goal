//! Layer-0 PreToolUse guard. Must never open SQLite or spawn processes: it runs on every tool call.

use crate::common::{
    self, LtgError, LtgResult, RepoLayout, TicketPayload, TrustRecord, TrustState,
};
use crate::redact::redact_short_label;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GuardViolation {
    pub rule_id: String,
    pub reason: String,
}

fn violation(rule_id: &str, reason: impl Into<String>) -> Option<GuardViolation> {
    Some(GuardViolation {
        rule_id: rule_id.to_string(),
        reason: reason.into(),
    })
}

fn user_home() -> Option<String> {
    std::env::var("USERPROFILE")
        .or_else(|_| std::env::var("HOME"))
        .ok()
        .filter(|h| !h.trim().is_empty())
}

// ---------------------------------------------------------------- paths

/// Lexical absolute path with `/` separators; understands `~`, common env prefixes and `/c/...`.
fn lexical(raw: &str, base: &str) -> String {
    let mut s = raw
        .trim()
        .trim_matches(['"', '\''])
        .replace('\\', "/")
        .trim_start_matches("//?/")
        .to_string();
    let home = user_home().unwrap_or_default();
    let local = std::env::var("LOCALAPPDATA").unwrap_or_default();
    for (prefix, value) in [
        ("~", &home),
        ("$home", &home),
        ("$env:userprofile", &home),
        ("%userprofile%", &home),
        ("$env:localappdata", &local),
        ("%localappdata%", &local),
    ] {
        if let Some(head) = s.get(..prefix.len())
            && head.eq_ignore_ascii_case(prefix)
            && matches!(s.as_bytes().get(prefix.len()), None | Some(b'/'))
        {
            s = format!("{}{}", value.replace('\\', "/"), &s[prefix.len()..]);
            break;
        }
    }
    let b = s.as_bytes();
    if b.len() >= 2
        && b[0] == b'/'
        && b[1].is_ascii_alphabetic()
        && matches!(b.get(2), None | Some(b'/'))
    {
        s = format!("{}:{}", b[1] as char, &s[2..]);
    }
    if !(s.starts_with('/') || s.get(1..2) == Some(":")) {
        s = format!("{}/{s}", base.trim_end_matches('/'));
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in s.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                if parts.len() > 1 || parts.first().is_some_and(|p| !p.ends_with(':')) {
                    parts.pop();
                }
            }
            // Windows ignores trailing dots/spaces, and `name:stream` opens `name`.
            p if parts.is_empty() => parts.push(p),
            p => {
                let name = p
                    .split(':')
                    .next()
                    .unwrap_or(p)
                    .trim_end_matches(['.', ' ']);
                parts.push(if name.is_empty() { p } else { name });
            }
        }
    }
    let lead = if s.starts_with("//") {
        "//"
    } else if s.starts_with('/') {
        "/"
    } else {
        ""
    };
    format!("{lead}{}", parts.join("/"))
}

/// Lowercased path with the longest existing ancestor resolved (8.3 names, junctions, case).
fn resolved(lex: &str) -> String {
    let mut head = Path::new(lex);
    let mut rest: Vec<String> = Vec::new();
    loop {
        // A bare `c:` means "current directory on C:" to the OS, so stop before it.
        if head.as_os_str().is_empty() || head.to_string_lossy().ends_with(':') {
            return lex.to_lowercase();
        }
        if let Ok(real) = crate::win::normalize_final_path(head) {
            let mut out = crate::win::to_git_path(&real)
                .trim_end_matches('/')
                .to_string();
            for part in rest.iter().rev() {
                out.push('/');
                out.push_str(part);
            }
            return out.to_lowercase();
        }
        match (head.file_name(), head.parent()) {
            (Some(name), Some(parent)) => {
                rest.push(name.to_string_lossy().into_owned());
                head = parent;
            }
            _ => return lex.to_lowercase(),
        }
    }
}

fn path_str(p: &Path) -> String {
    lexical(&crate::win::to_git_path(p), "")
}

fn is_within(path: &str, dir: &str) -> bool {
    path.strip_prefix(dir)
        .is_some_and(|r| r.is_empty() || r.starts_with('/'))
}

/// `path` is lowercase and `/`-separated.
fn is_secret(path: &str) -> bool {
    if path
        .split('/')
        .any(|s| matches!(s, "user data" | ".ssh" | ".aws" | ".gnupg"))
    {
        return true;
    }
    let name = path.rsplit('/').next().unwrap_or(path);
    let template = [".example", ".sample", ".template"]
        .iter()
        .any(|s| name.ends_with(s));
    let dotenv = [".env", ".dev.vars"].iter().any(|stem| {
        name.strip_prefix(stem)
            .is_some_and(|r| r.is_empty() || r.starts_with('.'))
    });
    (dotenv && !template)
        || [".pem", ".key", ".p12", ".pfx", ".kdbx"]
            .iter()
            .any(|ext| name.len() > ext.len() && name.ends_with(ext))
        || [
            "id_rsa",
            "id_ed25519",
            ".verification-key.json",
            "quota_token_cache.json",
            "credentials.json",
            ".netrc",
            "_netrc",
            "statev2.sqlite",
            "statev2.sqlite-wal",
            "statev2.sqlite-shm",
        ]
        .contains(&name)
        || (name == "webhook.json" && path.contains("/ltg/"))
}

/// Nearest ancestor containing `.git`.
fn repo_root(start: &Path) -> Option<PathBuf> {
    start
        .ancestors()
        .find(|d| d.join(".git").exists())
        .map(Path::to_path_buf)
}

pub fn check_path_safety(
    raw_path: &str,
    cwd: &Path,
    ltg_home: &Path,
    is_write: bool,
    protected_globs: &[String],
) -> Option<GuardViolation> {
    if raw_path.trim().is_empty() {
        return None;
    }
    let lex = lexical(raw_path, &path_str(cwd));
    let candidates = [lex.to_lowercase(), resolved(&lex)];
    let shown = redact_short_label(raw_path, 200);
    // Search globs such as `.env*` are judged without their wildcard tail.
    if candidates
        .iter()
        .any(|p| is_secret(p.trim_end_matches('*')))
    {
        return violation("secret-file", format!("secret file access denied: {shown}"));
    }
    if !is_write {
        return None;
    }
    let deny = || {
        violation(
            "protected-path",
            format!("protected path is read-only: {shown}"),
        )
    };

    let mut roots = vec![resolved(&path_str(cwd))];
    if let Some(root) = repo_root(cwd) {
        roots.push(resolved(&path_str(&root)));
    }
    let home = (!ltg_home.as_os_str().is_empty()).then(|| resolved(&path_str(ltg_home)));
    let mut globs = globset::GlobSetBuilder::new();
    for pattern in protected_globs {
        if let Ok(g) = globset::GlobBuilder::new(pattern)
            .case_insensitive(true)
            .build()
        {
            globs.add(g);
        }
    }
    let globs = globs.build().ok();

    for p in &candidates {
        let slashed = format!("{p}/");
        if slashed.contains("/.git/hooks/") || p.ends_with("/.git/config") {
            return deny();
        }
        if home.as_deref().is_some_and(|h| is_within(p, h)) {
            return deny();
        }
        if let Some((parent, name)) = p.rsplit_once('/')
            && matches!(name, "goal.md" | "rules.md" | "ltg.toml")
            && (roots.iter().any(|r| r == parent) || Path::new(parent).join(".git").exists())
        {
            return deny();
        }
        for root in &roots {
            if let Some(rel) = p
                .strip_prefix(root.as_str())
                .and_then(|r| r.strip_prefix('/'))
                && globs.as_ref().is_some_and(|g| g.is_match(rel))
            {
                return deny();
            }
        }
    }
    None
}

// ---------------------------------------------------------------- commands

/// Quote-aware split into command segments of tokens. Redirect operators become their own tokens.
fn segments(cmd: &str) -> Vec<Vec<String>> {
    let cmd = cmd
        .replace("`\r\n", " ")
        .replace("`\n", " ")
        .replace("\\\r\n", " ")
        .replace("\\\n", " ");
    let mut all = Vec::new();
    let mut seg: Vec<String> = Vec::new();
    let mut tok = String::new();
    let mut has = false;
    let mut quote = None;
    let mut chars = cmd.chars().peekable();
    macro_rules! end_token {
        () => {
            if std::mem::take(&mut has) {
                seg.push(std::mem::take(&mut tok));
            }
        };
    }
    while let Some(c) = chars.next() {
        if let Some(q) = quote {
            // `\"` is an escaped quote unless it closes a token such as "C:\".
            if q == '"' && c == '\\' && chars.peek() == Some(&'"') {
                let mut ahead = chars.clone();
                ahead.next();
                if ahead.peek().is_some_and(|n| !n.is_whitespace()) {
                    tok.extend(chars.next());
                    continue;
                }
            }
            if c == q {
                quote = None;
            } else {
                tok.push(c);
            }
            continue;
        }
        match c {
            '"' | '\'' => {
                quote = Some(c);
                has = true;
            }
            '&' if chars.peek() == Some(&'>') => {}
            ';' | '|' | '&' | '\n' | '(' | ')' | '`' => {
                end_token!();
                if !seg.is_empty() {
                    all.push(std::mem::take(&mut seg));
                }
            }
            '>' | '<' => {
                if has && tok.chars().all(|d| d.is_ascii_digit() || d == '*') {
                    tok.clear();
                    has = false;
                }
                end_token!();
                let mut op = c.to_string();
                while chars.peek() == Some(&c) {
                    op.extend(chars.next());
                }
                if chars.peek() == Some(&'&') {
                    // `2>&1`: stream duplication, not a file.
                    chars.next();
                    while chars.peek().is_some_and(|d| d.is_ascii_digit()) {
                        chars.next();
                    }
                } else {
                    seg.push(op);
                }
            }
            c if c.is_whitespace() => end_token!(),
            c => {
                tok.push(c);
                has = true;
            }
        }
    }
    end_token!();
    if !seg.is_empty() {
        all.push(seg);
    }
    all
}

fn program_name(token: &str) -> String {
    let lower = token.to_lowercase();
    let name = lower.rsplit(['/', '\\']).next().unwrap_or(&lower);
    name.strip_suffix(".exe").unwrap_or(name).to_string()
}

fn is_assignment(token: &str) -> bool {
    token.split_once('=').is_some_and(|(k, _)| {
        !k.is_empty() && k.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
    })
}

/// cmd.exe style switch such as `/s`, `/q`, `/s/q` or `/a:h`.
fn is_slash_switch(token: &str) -> bool {
    token.strip_prefix('/').is_some_and(|rest| {
        rest.split('/')
            .all(|p| p.len() == 1 || p.get(1..2) == Some(":"))
    })
}

struct Guard<'a> {
    cwd: &'a Path,
    home: &'a Path,
    globs: &'a [String],
    /// Directory after any `cd` in the command line; `None` when it cannot be known statically.
    current: Option<String>,
}

impl Guard<'_> {
    fn check(&mut self, cmd: &str, depth: u8) -> Option<GuardViolation> {
        let lower = cmd.to_lowercase();
        if [
            "getenvironmentvariables",
            "--with-oauth-usage",
            "include_oauth_api",
        ]
        .iter()
        .any(|n| lower.contains(n))
        {
            return violation("secret-cmd", "command dumps environment or OAuth secrets");
        }
        if [
            "open(",
            "readfile",
            "readalltext",
            "readallbytes",
            "connect(",
        ]
        .iter()
        .any(|n| lower.contains(n))
            && let Some(hit) = cmd
                .split(['"', '\''])
                .skip(1)
                .find(|s| self.names_secret(s))
        {
            return violation(
                "secret-cmd",
                format!(
                    "script reads a secret file: {}",
                    redact_short_label(hit, 200)
                ),
            );
        }
        segments(cmd)
            .iter()
            .find_map(|seg| self.check_segment(seg, depth))
    }

    fn names_secret(&self, token: &str) -> bool {
        token.split(',').any(|part| {
            let part = part.rsplit_once('=').map_or(part, |p| p.1);
            let part = part.trim_start_matches('@').trim_end_matches('*');
            let base = self.current.clone().unwrap_or_else(|| path_str(self.cwd));
            if part.is_empty() {
                return false;
            }
            let lex = lexical(part, &base);
            is_secret(&lex.to_lowercase()) || is_secret(&resolved(&lex).to_lowercase())
        })
    }

    fn check_segment(&mut self, seg: &[String], depth: u8) -> Option<GuardViolation> {
        // Skip wrappers that merely launch the real program.
        let mut start = 0;
        while let Some(t) = seg.get(start) {
            if matches!(
                t.as_str(),
                "{" | "}" | "sudo" | "time" | "call" | "command" | "xargs" | "then" | "do"
            ) || is_assignment(t)
            {
                start += 1;
            } else if program_name(t) == "ltg" && seg.get(start + 1).is_some_and(|a| a == "x") {
                start = seg[start..]
                    .iter()
                    .position(|a| a == "--")
                    .map_or(seg.len(), |i| start + i + 1);
            } else {
                break;
            }
        }
        let first = seg.get(start)?;
        let program = program_name(first);
        let args = &seg[start + 1..];
        let lower: Vec<String> = args.iter().map(|a| a.to_lowercase()).collect();

        if program == "ltg"
            && lower
                .first()
                .is_some_and(|sub| matches!(sub.as_str(), "trust" | "install" | "uninstall" | "self-install"))
        {
            return violation(
                "guardrail-tamper",
                format!("agents cannot invoke `ltg {}` (user-only operation)", lower[0]),
            );
        }

        if depth < 3 {
            let nested = match program.as_str() {
                "bash" | "sh" | "zsh" => lower
                    .iter()
                    .position(|a| a == "-c" || a == "-lc")
                    .and_then(|i| args.get(i + 1).cloned()),
                "powershell" | "pwsh" => lower
                    .iter()
                    .position(|a| a.len() > 1 && "-command".starts_with(a.as_str()))
                    .map(|i| args[i + 1..].join(" ")),
                "cmd" => lower
                    .iter()
                    .position(|a| matches!(a.as_str(), "/c" | "//c" | "/k"))
                    .map(|i| args[i + 1..].join(" ")),
                _ => None,
            };
            if let Some(v) = nested.and_then(|n| self.check(&n, depth + 1)) {
                return Some(v);
            }
            // `"$(cat .env)"` executes even though it is quoted. Heredoc messages are plain text.
            for token in seg.iter().filter(|t| t.contains("$(") && !t.contains("<<")) {
                let inner = &token[token.find("$(").unwrap_or(0) + 2..];
                if let Some(v) = self.check(inner.trim_end_matches(')'), depth + 1) {
                    return Some(v);
                }
            }
        }

        if matches!(
            program.as_str(),
            "cd" | "chdir" | "set-location" | "sl" | "pushd"
        ) {
            let target = args
                .iter()
                .find(|a| !a.starts_with('-') && !is_slash_switch(a));
            self.current = match (target, &self.current) {
                (Some(t), Some(base)) if !t.contains(['$', '%']) => {
                    let next = lexical(t, base);
                    // Only advance tracked cwd when the directory actually exists; otherwise fail closed.
                    if Path::new(&next).is_dir() { Some(next) } else { None }
                }
                _ => None,
            };
            return None;
        }

        self.env_dump(&program, &lower)
            .or_else(|| self.secret_read(&program, args, &lower))
            .or_else(|| git_bypass(&program, args))
            .or_else(|| self.recursive_delete(&program, args))
            .or_else(|| self.protected_write(&program, args))
    }

    fn env_dump(&self, program: &str, args: &[String]) -> Option<GuardViolation> {
        let dumps = match program {
            "gci" | "get-childitem" | "dir" | "ls" | "gi" | "get-item" | "gc" | "get-content" => {
                args.iter().any(|a| a.starts_with("env:"))
            }
            "set" => args.iter().all(|a| a.starts_with('>')),
            "printenv" => true,
            "env" => args
                .iter()
                .all(|a| a.starts_with(['-', '>']) || is_assignment(a)),
            _ => false,
        };
        dumps.then(|| violation("secret-cmd", "command dumps environment variables"))?
    }

    fn secret_read(
        &self,
        program: &str,
        args: &[String],
        lower: &[String],
    ) -> Option<GuardViolation> {
        let search = matches!(
            program,
            "grep" | "rg" | "findstr" | "select-string" | "sls" | "sed" | "awk"
        );
        let copy = matches!(
            program,
            "copy" | "cp" | "copy-item" | "cpi" | "xcopy" | "scp"
        );
        let reader = search
            || copy
            || matches!(
                program,
                "cat"
                    | "type"
                    | "get-content"
                    | "gc"
                    | "more"
                    | "less"
                    | "head"
                    | "tail"
                    | "bat"
                    | "xxd"
                    | "od"
                    | "strings"
                    | "base64"
                    | "source"
                    | "."
                    | "sqlite3"
                    | "nl"
                    | "tac"
                    | "move"
                    | "mv"
                    | "move-item"
                    | "import-csv"
            );
        // Input redirection reads the file whatever the program is.
        let mut files: Vec<&String> = args
            .windows(2)
            .filter(|w| w[0] == "<")
            .map(|w| &w[1])
            .collect();
        if reader {
            let mut positional: Vec<&String> = args
                .iter()
                .enumerate()
                .filter(|(i, a)| {
                    let redirect_target = *i > 0 && args[i - 1].starts_with('>');
                    !(a.starts_with(['-', '>', '<']) || is_slash_switch(a) || redirect_target)
                })
                .map(|(_, a)| a)
                .collect();
            let explicit_pattern = lower.iter().any(|a| a == "-pattern" || a == "-e");
            if search && !explicit_pattern && positional.len() > 1 {
                positional.remove(0);
            }
            // The destination of a copy is not read (`cp .env.example .env` is fine).
            if copy && positional.len() > 1 {
                positional.pop();
            }
            files.extend(positional);
        }
        let hit = files.into_iter().find(|f| self.names_secret(f))?;
        violation(
            "secret-cmd",
            format!(
                "command reads a secret file: {}",
                redact_short_label(hit, 200)
            ),
        )
    }

    fn recursive_delete(&self, program: &str, args: &[String]) -> Option<GuardViolation> {
        let cmd_style = matches!(program, "rd" | "rmdir" | "del" | "erase");
        if !(cmd_style || matches!(program, "rm" | "remove-item" | "ri")) {
            return None;
        }
        let mut recursive = false;
        let mut targets = Vec::new();
        let mut iter = args.iter();
        while let Some(arg) = iter.next() {
            let low = arg.to_lowercase();
            if arg.starts_with(['>', '<']) {
                iter.next();
            } else if cmd_style && is_slash_switch(arg) {
                recursive |= low.split('/').any(|p| p == "s");
            } else if arg.starts_with('-') && arg.len() > 1 {
                let unix_cluster =
                    low[1..].chars().all(|c| "rfvid".contains(c)) && low.contains('r');
                recursive |= low == "--recursive"
                    || "-recurse".starts_with(&low)
                    || low.starts_with("-recurse:")
                    || unix_cluster;
                if matches!(
                    low.as_str(),
                    "-erroraction" | "-ea" | "-warningaction" | "-filter" | "-include" | "-exclude"
                ) {
                    iter.next();
                }
            } else {
                targets.extend(arg.split(',').filter(|t| !t.is_empty() && *t != "}"));
            }
        }
        if !recursive {
            return None;
        }
        let deny = |why: &str, target: &str| {
            violation(
                "recursive-delete",
                format!(
                    "recursive delete denied ({why}): {}",
                    redact_short_label(target, 200)
                ),
            )
        };
        if targets.is_empty() {
            return deny("no literal target", "");
        }
        let root = resolved(&path_str(self.cwd));
        let home = user_home().map(|h| resolved(&lexical(&h, "")));
        for target in targets {
            if target.contains(['$', '%', '*', '?', '{']) {
                return deny("variable or wildcard", target);
            }
            let Some(base) = &self.current else {
                return deny("unknown working directory", target);
            };
            let lex = lexical(target, base);
            let real = resolved(&lex);
            if real.ends_with(':') || real == "/" || real.is_empty() {
                return deny("filesystem root", target);
            }
            if home.as_deref() == Some(real.as_str()) {
                return deny("home directory", target);
            }
            if real == root || !is_within(&real, &root) {
                return deny("not a subdirectory of the workspace", target);
            }
            if real.split('/').any(|s| s == ".git") {
                return deny("git metadata", target);
            }
            // Every existing component below the workspace must be a real directory or file.
            for part in Path::new(&lex).ancestors() {
                if resolved(&crate::win::to_git_path(part)) == root {
                    break;
                }
                if part.symlink_metadata().is_ok()
                    && !matches!(crate::win::check_reparse_safe(part), Ok(true))
                {
                    return deny("symlink or junction", target);
                }
            }
        }
        None
    }

    fn protected_write(&self, program: &str, args: &[String]) -> Option<GuardViolation> {
        let mut targets: Vec<&String> = args
            .windows(2)
            .filter(|w| w[0].starts_with('>'))
            .map(|w| &w[1])
            .collect();
        if matches!(
            program,
            "set-content" | "sc" | "out-file" | "add-content" | "ac" | "tee" | "tee-object"
        ) {
            let named = args.windows(2).filter(|w| {
                matches!(
                    w[0].to_lowercase().as_str(),
                    "-path" | "-filepath" | "-literalpath"
                )
            });
            targets.extend(named.map(|w| &w[1]));
            let positional = args.iter().filter(|a| !a.starts_with(['-', '>', '<']));
            if program.starts_with("tee") {
                targets.extend(positional);
            } else if args.first().is_some_and(|a| !a.starts_with('-')) {
                targets.extend(positional.take(1));
            }
        } else if matches!(
            program,
            "cp" | "copy"
                | "copy-item"
                | "cpi"
                | "mv"
                | "move"
                | "move-item"
                | "mi"
                | "ren"
                | "rename"
                | "rename-item"
                | "rni"
                | "rm"
                | "del"
                | "erase"
                | "remove-item"
                | "ri"
                | "rd"
                | "rmdir"
                | "new-item"
                | "ni"
                | "clear-content"
                | "clc"
        ) {
            let named = args.windows(2).filter(|w| {
                matches!(
                    w[0].to_lowercase().as_str(),
                    "-path" | "-literalpath" | "-destination" | "-newname"
                )
            });
            targets.extend(named.map(|w| &w[1]));
            targets.extend(args.iter().filter(|a| !a.starts_with(['-', '>', '<']) && !is_slash_switch(a)));
        }
        let base = self
            .current
            .as_ref()
            .map_or(self.cwd, |c| Path::new(c.as_str()));
        targets
            .into_iter()
            .filter(|t| !matches!(t.to_lowercase().as_str(), "nul" | "/dev/null" | "$null"))
            .find_map(|t| check_path_safety(t, base, self.home, true, self.globs))
    }
}

fn git_bypass(program: &str, args: &[String]) -> Option<GuardViolation> {
    if program != "git" {
        return None;
    }
    let deny = |what: &str| violation("git-hook-bypass", format!("git hook bypass denied: {what}"));
    let hooks_path = |a: &str| a.to_lowercase().contains("core.hookspath");
    let mut i = 0;
    // Global options come before the subcommand.
    while let Some(arg) = args.get(i).filter(|a| a.starts_with('-')) {
        let takes_value = matches!(
            arg.as_str(),
            "-c" | "-C" | "--git-dir" | "--work-tree" | "--namespace" | "--config-env"
        );
        if hooks_path(arg) || (takes_value && args.get(i + 1).is_some_and(|v| hooks_path(v))) {
            return deny("core.hooksPath override");
        }
        i += if takes_value { 2 } else { 1 };
    }
    let sub = args.get(i)?.to_lowercase();
    let rest = &args[i + 1..];
    if sub == "config" {
        let key = rest
            .iter()
            .position(|a| a.eq_ignore_ascii_case("core.hookspath"))?;
        return (key + 1 < rest.len()).then(|| deny("core.hooksPath change"))?;
    }
    let mut iter = rest.iter();
    while let Some(arg) = iter.next() {
        if arg == "--" {
            break;
        }
        if arg.starts_with("--no-veri") {
            return deny("--no-verify");
        }
        if matches!(arg.as_str(), "--message" | "--file" | "-m" | "-F") {
            iter.next();
        } else if sub == "commit" && arg.starts_with('-') && !arg.starts_with("--") {
            // Short-flag cluster: `-an` bypasses, `-m<text>` ends the cluster.
            for (pos, flag) in arg.char_indices().skip(1) {
                if flag == 'n' {
                    return deny("git commit -n");
                }
                if "mFCctuS".contains(flag) {
                    if "mFCct".contains(flag) && pos + 1 == arg.len() {
                        iter.next();
                    }
                    break;
                }
            }
        }
    }
    None
}

pub fn check_command_safety(
    cmd: &str,
    cwd: &Path,
    ltg_home: &Path,
    protected_globs: &[String],
) -> Option<GuardViolation> {
    Guard {
        cwd,
        home: ltg_home,
        globs: protected_globs,
        current: Some(path_str(cwd)),
    }
    .check(cmd, 0)
}

// ---------------------------------------------------------------- tickets

pub fn verify_and_claim_ticket(layout: &RepoLayout, tool_input: &Value) -> Option<GuardViolation> {
    verify_ticket_inner(layout, tool_input, true)
}

fn verify_ticket_inner(layout: &RepoLayout, tool_input: &Value, claim: bool) -> Option<GuardViolation> {
    let args = if tool_input["task"].is_string() {
        tool_input
    } else {
        &tool_input["arguments"]
    };
    let id = args["task"]
        .as_str()
        .and_then(|t| t.trim_start().strip_prefix("[ltg:"))
        .and_then(|t| t.split_once(']'))
        .map(|(id, _)| id);
    let Some(id) = id else {
        return violation(
            "missing-ticket",
            "delegate_task needs a leading [ltg:<id>] from ltg_dispatch",
        );
    };
    if !common::is_valid_id(id) {
        return violation("invalid-ticket", "ticket id is malformed");
    }
    let ticket: Option<TicketPayload> =
        std::fs::read(layout.tickets_unspent.join(format!("{id}.json")))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok());
    let Some(ticket) = ticket else {
        return violation("unknown-ticket", format!("no readable ticket {id}"));
    };
    let target = &args["target"];
    // T3 accepts options both as `{key: value}` and as `[{id, value}]`.
    let options = &target["options"];
    let effort = match options.as_array() {
        Some(list) => list
            .iter()
            .find(|o| o["id"] == ticket.effort_key.as_str())
            .map(|o| &o["value"]),
        None => options.get(&ticket.effort_key),
    };
    let mismatch = if target["providerInstanceId"] != ticket.provider_instance.as_str() {
        Some("target.providerInstanceId")
    } else if target["model"] != ticket.model.as_str() {
        Some("target.model")
    } else if args
        .get("isolation")
        .and_then(Value::as_str)
        .unwrap_or("shared")
        != ticket.isolation.as_str()
    {
        Some("isolation")
    } else if args
        .get("role")
        .and_then(Value::as_str)
        .is_some_and(|v| v != ticket.role.as_str())
    {
        Some("role")
    } else if args
        .get("clientRequestId")
        .and_then(Value::as_str)
        .is_some_and(|v| v != ticket.client_request_id.as_str())
    {
        Some("clientRequestId")
    } else if let Some(expected_hash) = ticket.task_sha256.as_deref()
        && args
            .get("task")
            .and_then(Value::as_str)
            .map(|t| common::sha256_hex(t.as_bytes()))
            .as_deref()
            != Some(expected_hash)
    {
        Some("task")
    } else if !ticket.effort_key.is_empty()
        && effort.and_then(Value::as_str) != Some(ticket.effort_value.as_str())
    {
        Some("target.options effort")
    } else {
        None
    };
    if let Some(field) = mismatch {
        return violation("ticket-mismatch", format!("ticket {id}: {field} differs"));
    }
    if !claim {
        return None;
    }
    let lock = layout.tickets_spent.join(format!("{id}.lock"));
    match crate::win::claim_ticket_atomic(&lock, common::utc_now_iso().as_bytes()) {
        Ok(true) => None,
        Ok(false) => violation("duplicate-ticket", format!("ticket {id} was already used")),
        Err(e) => violation("ticket-error", format!("cannot claim ticket {id}: {e}")),
    }
}

pub fn verify_and_claim_orca_worker(layout: &RepoLayout, cmd: &str) -> Option<GuardViolation> {
    verify_orca_worker_inner(layout, cmd, true)
}

fn verify_orca_worker_inner(layout: &RepoLayout, cmd: &str, claim: bool) -> Option<GuardViolation> {
    for seg in segments(cmd) {
        let mut idx = 0;
        while seg.get(idx).is_some_and(|t| is_assignment(t)) {
            idx += 1;
        }
        let Some(prog) = seg.get(idx) else {
            continue;
        };
        if program_name(prog) != "orca" {
            continue;
        }
        let rest = &seg[idx + 1..];
        let is_worker_start = rest
            .windows(2)
            .any(|w| w[0].eq_ignore_ascii_case("orchestration") && w[1].eq_ignore_ascii_case("worker-start"));
        if !is_worker_start {
            continue;
        }
        let flag_val = |flag: &str| -> Option<&str> {
            let pos = rest.iter().rposition(|t| t == flag)?;
            rest.get(pos + 1).map(String::as_str)
        };
        let spec_file_raw = flag_val("--spec-file");
        let id_from_spec_file = spec_file_raw.and_then(|p| {
            let file = p.rsplit(['/', '\\']).next()?;
            file.strip_suffix(".md")
        });
        let id_from_spec = flag_val("--spec")
            .and_then(|t| t.trim_start().strip_prefix("[ltg:"))
            .and_then(|t| t.split_once(']'))
            .map(|(id, _)| id);
        let Some(id) = id_from_spec_file.or(id_from_spec) else {
            return violation(
                "missing-ticket",
                "orca orchestration worker-start needs --spec-file <briefs/<id>.md> or --spec '[ltg:<id>] ...' from ltg_dispatch",
            );
        };
        if !common::is_valid_id(id) {
            return violation("invalid-ticket", "ticket id is malformed");
        }
        if let Some(sf) = spec_file_raw {
            let expected_brief = resolved(&path_str(&layout.briefs_dir.join(format!("{id}.md"))));
            let actual_brief = resolved(&lexical(sf, ""));
            if actual_brief != expected_brief {
                return violation(
                    "ticket-mismatch",
                    format!("ticket {id}: --spec-file must point to approved brief {}", layout.briefs_dir.join(format!("{id}.md")).display()),
                );
            }
            if let Ok(content) = std::fs::read_to_string(layout.briefs_dir.join(format!("{id}.md")))
                && !content.trim_start().starts_with(&format!("[ltg:{id}]"))
            {
                return violation("ticket-mismatch", format!("ticket {id}: brief missing [ltg:{id}] header"));
            }
        }
        let ticket: Option<TicketPayload> =
            std::fs::read(layout.tickets_unspent.join(format!("{id}.json")))
                .ok()
                .and_then(|b| serde_json::from_slice(&b).ok());
        let Some(ticket) = ticket else {
            return violation("unknown-ticket", format!("no readable ticket {id}"));
        };
        let expected_agent = crate::orca::provider_to_orca_agent(&ticket.provider_instance);
        let expected_wt = if ticket.isolation == "worktree" {
            "new-child"
        } else {
            "current"
        };
        let mismatch = if flag_val("--agent") != Some(expected_agent) {
            Some("--agent")
        } else if flag_val("--model") != Some(ticket.model.as_str()) {
            Some("--model")
        } else if flag_val("--worktree") != Some(expected_wt) {
            Some("--worktree")
        } else if expected_agent != "opencode"
            && !ticket.effort_value.is_empty()
            && flag_val("--effort") != Some(ticket.effort_value.as_str())
        {
            Some("--effort")
        } else {
            None
        };
        if let Some(field) = mismatch {
            return violation("ticket-mismatch", format!("ticket {id}: {field} differs"));
        }
        if !claim {
            return None;
        }
        let lock = layout.tickets_spent.join(format!("{id}.lock"));
        return match crate::win::claim_ticket_atomic(&lock, common::utc_now_iso().as_bytes()) {
            Ok(true) => None,
            Ok(false) => violation("duplicate-ticket", format!("ticket {id} was already used")),
            Err(e) => violation("ticket-error", format!("cannot claim ticket {id}: {e}")),
        };
    }
    None
}

// ---------------------------------------------------------------- hook entry

/// Find the trust record for `cwd` by reading git metadata files, without spawning git.
fn trusted_repo(cwd: &Path, ltg_home: &Path) -> Option<(PathBuf, RepoLayout)> {
    let root = repo_root(cwd)?;
    let dot_git = root.join(".git");
    let common_dir = if dot_git.is_dir() {
        dot_git
    } else {
        // Linked worktree: `.git` file -> gitdir -> commondir.
        let text = std::fs::read_to_string(&dot_git).ok()?;
        let git_dir = root.join(text.trim().strip_prefix("gitdir:")?.trim());
        match std::fs::read_to_string(git_dir.join("commondir")) {
            Ok(rel) => git_dir.join(rel.trim()),
            Err(_) => git_dir,
        }
    };
    let wanted = resolved(&path_str(&common_dir));
    for entry in std::fs::read_dir(ltg_home.join("repos")).ok()?.flatten() {
        let Ok(bytes) = std::fs::read(entry.path().join("trust.json")) else {
            continue;
        };
        let Ok(record) = serde_json::from_slice::<TrustRecord>(&bytes) else {
            continue;
        };
        if resolved(&lexical(&record.canonical_git_common_dir, "")) == wanted {
            let id = entry.file_name().to_string_lossy().into_owned();
            return Some((root, RepoLayout::for_repo(ltg_home, &id)));
        }
    }
    None
}

fn protected_globs_of(root: &Path, layout: &RepoLayout) -> Vec<String> {
    match common::load_trust_state(root, layout) {
        Ok(TrustState::Trusted { config, .. }) => config.protected_globs,
        // Globs only ever restrict, so a changed ltg.toml is still safe to read them from.
        _ => std::fs::read_to_string(root.join("ltg.toml"))
            .ok()
            .and_then(|t| toml::from_str::<common::LtgConfig>(&t).ok())
            .map(|c| c.protected_globs)
            .unwrap_or_default(),
    }
}

fn evaluate(event: &Value, ltg_home: &Path, claim_tickets: bool) -> Option<GuardViolation> {
    let tool = event["tool_name"].as_str().unwrap_or("");
    let input = &event["tool_input"];
    let cwd = event["cwd"]
        .as_str()
        .map(PathBuf::from)
        .or_else(|| std::env::current_dir().ok())
        .unwrap_or_default();
    let repo = trusted_repo(&cwd, ltg_home);
    if let Some((_, layout)) = &repo
        && let Some(session) = event["session_id"].as_str()
        && common::is_valid_id(session)
    {
        // Best-effort statistics; never blocks the tool.
        let _ =
            crate::win::append_counter_tick(&layout.counters_dir.join(format!("{session}.cnt")));
    }
    let globs = repo
        .as_ref()
        .map(|(root, layout)| protected_globs_of(root, layout))
        .unwrap_or_default();
    let path = |key: &str, write: bool| {
        input[key]
            .as_str()
            .and_then(|p| check_path_safety(p, &cwd, ltg_home, write, &globs))
    };

    let wrapped =
        (tool == "tool_call" || tool.ends_with("__tool_call")) && input["name"] == "delegate_task";
    if wrapped
        || tool == "delegate_task"
        || (tool.starts_with("mcp__") && tool.ends_with("delegate_task"))
    {
        return repo
            .as_ref()
            .and_then(|(_, layout)| verify_ticket_inner(layout, input, claim_tickets));
    }
    match tool {
        "Read" => path("file_path", false),
        "Edit" | "Write" | "MultiEdit" => path("file_path", true),
        "NotebookEdit" => path("notebook_path", true),
        "Grep" => path("path", false).or_else(|| path("glob", false)),
        "Glob" => path("path", false).or_else(|| path("pattern", false)),
        "apply_patch" => {
            let patch = ["input", "patch", "command"]
                .iter()
                .find_map(|k| input[*k].as_str())
                .or_else(|| input.as_str())?;
            patch.lines().find_map(|line| {
                let target = [
                    "*** Update File:",
                    "*** Add File:",
                    "*** Delete File:",
                    "*** Move to:",
                ]
                .iter()
                .find_map(|h| line.trim_start().strip_prefix(h))?;
                check_path_safety(target.trim(), &cwd, ltg_home, true, &globs)
            })
        }
        "Bash" | "PowerShell" | "run_command" => input["command"].as_str().and_then(|c| {
            check_command_safety(c, &cwd, ltg_home, &globs).or_else(|| {
                repo.as_ref()
                    .and_then(|(_, layout)| verify_orca_worker_inner(layout, c, claim_tickets))
            })
        }),
        _ => None,
    }
}

fn append_log(ltg_home: &Path, file: &str, record: Value) {
    if ltg_home.as_os_str().is_empty() {
        return;
    }
    let dir = ltg_home.join("logs");
    let _ = std::fs::create_dir_all(&dir);
    if let Ok(mut f) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join(file))
    {
        let _ = f.write_all(format!("{record}\n").as_bytes());
    }
}

/// Returns the exit code and the message for stderr.
fn run_hook(harness: &str, shadow: bool, raw: &[u8], ltg_home: &Path) -> (i32, Option<String>) {
    let text = String::from_utf8_lossy(raw);
    let text = text.trim_start_matches('\u{feff}').trim();
    if text.is_empty() {
        return (0, None);
    }
    if harness != "claude" {
        let note = json!({
            "ts": common::utc_now_iso(),
            "harness": redact_short_label(harness, 32),
            "note": "advisory allow: harness adapter not implemented",
        });
        append_log(ltg_home, "shadow.jsonl", note);
        return (0, None);
    }
    let log = if shadow {
        "shadow.jsonl"
    } else {
        "blocked.jsonl"
    };
    let event = serde_json::from_str::<Value>(text)
        .ok()
        .filter(Value::is_object);
    let (found, event) = match event {
        Some(event) => (evaluate(&event, ltg_home, !shadow), event),
        None => (
            violation("malformed-input", "hook input is not a JSON object"),
            Value::Null,
        ),
    };
    let Some(v) = found else {
        return (0, None);
    };
    let input = &event["tool_input"];
    let detail = ["command", "file_path", "notebook_path", "path"]
        .iter()
        .find_map(|k| input[*k].as_str())
        .unwrap_or("");
    let record = json!({
        "ts": common::utc_now_iso(),
        "harness": harness,
        "tool": redact_short_label(event["tool_name"].as_str().unwrap_or(""), 80),
        "session_id": redact_short_label(event["session_id"].as_str().unwrap_or(""), 64),
        "rule_id": v.rule_id,
        "reason": v.reason,
        "detail": redact_short_label(detail, 300),
    });
    append_log(ltg_home, log, record);
    if shadow {
        (0, None)
    } else {
        (2, Some(format!("ltg guard [{}]: {}", v.rule_id, v.reason)))
    }
}

pub fn run_hook_cli(harness: &str, shadow: bool) -> i32 {
    let mut raw = Vec::new();
    if let Err(e) = std::io::stdin()
        .take(16 * 1024 * 1024)
        .read_to_end(&mut raw)
    {
        eprintln!("ltg guard: cannot read hook input: {e}");
        return if shadow { 0 } else { 2 };
    }
    let home = common::ltg_home_dir().unwrap_or_default();
    let (code, message) = run_hook(harness, shadow, &raw, &home);
    if let Some(message) = message {
        eprintln!("{message}");
    }
    code
}

// ---------------------------------------------------------------- install

const TRIGGER_MARKER: &str = "<!-- ltg-bootstrap-trigger -->";
const TRIGGER_END: &str = "<!-- /ltg-bootstrap-trigger -->";
const TRIGGER_LINES: &str = concat!(
    "- When the user asks to work autonomously toward a long-term goal with hard rules in a repo lacking `GOAL.md`, call `ltg_init(cwd, goal, rules)` first (it initializes git if needed) and then follow the generated `AGENTS.md`.\n",
    "- Prefix every delegated child title with `[<Model Name> / <effort>]`, and use English for subagent prompts, technical logs, and commit messages unless the user asks otherwise.\n",
);

fn backup(path: &Path) -> LtgResult<()> {
    let mut name = path.as_os_str().to_os_string();
    name.push(format!(".{}.bak", common::unix_now_ms()));
    std::fs::copy(path, PathBuf::from(name))?;
    Ok(())
}

fn read_optional(path: &Path) -> LtgResult<Option<Vec<u8>>> {
    match std::fs::read(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn is_ltg_hook(hook: &Value) -> bool {
    let command = hook["command"].as_str().unwrap_or("").to_lowercase();
    command
        .split_once(" hook --harness claude")
        .is_some_and(|(exe, _)| {
            let exe = exe.trim().trim_matches('"');
            matches!(program_name(exe).as_str(), "ltg")
        })
}

/// Register the hook in `<claude_dir>/settings.json`, leaving every other hook untouched.
pub fn install_claude_at(
    claude_dir: &Path,
    exe_path: &Path,
    shadow: bool,
    add_trigger: bool,
) -> LtgResult<String> {
    let invalid = |what: &str| LtgError::new("bad_settings", format!("settings.json: {what}"));
    let settings_path = claude_dir.join("settings.json");
    let existing = read_optional(&settings_path)?;
    let mut settings: Value = match &existing {
        Some(bytes) => {
            serde_json::from_slice(bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes))?
        }
        None => json!({}),
    };
    let before = settings.clone();
    let flag = if shadow { " --shadow" } else { "" };
    let command = format!(
        "\"{}\" hook --harness claude{flag}",
        crate::win::to_git_path(exe_path)
    );

    let entries = settings
        .as_object_mut()
        .ok_or_else(|| invalid("top level is not an object"))?
        .entry("hooks")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or_else(|| invalid("`hooks` is not an object"))?
        .entry("PreToolUse")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .ok_or_else(|| invalid("`hooks.PreToolUse` is not an array"))?;
    let mut updated = false;
    entries.retain_mut(|entry| {
        let Some(hooks) = entry["hooks"].as_array_mut() else {
            return true;
        };
        let had = hooks.len();
        hooks.retain_mut(|hook| {
            if !is_ltg_hook(hook) {
                return true;
            }
            if updated {
                return false; // drop our own duplicate
            }
            hook["command"] = json!(command);
            updated = true;
            true
        });
        had == 0 || !hooks.is_empty()
    });
    if !updated {
        entries.push(json!({
            "matcher": "*",
            "hooks": [{ "type": "command", "command": command }],
        }));
    }

    let mut summary = if settings == before {
        format!("hook already registered in {}", settings_path.display())
    } else {
        if existing.is_some() {
            backup(&settings_path)?;
        }
        let text = format!("{}\n", serde_json::to_string_pretty(&settings)?);
        crate::win::atomic_write_bytes(&settings_path, text.as_bytes())?;
        format!("hook registered in {}: {command}", settings_path.display())
    };

    if add_trigger {
        let path = claude_dir.join("CLAUDE.md");
        let old = read_optional(&path)?;
        let block = format!("{TRIGGER_MARKER}\n{TRIGGER_LINES}{TRIGGER_END}\n");
        let existing = old
            .as_deref()
            .map(|b| String::from_utf8_lossy(b).into_owned())
            .unwrap_or_default();
        if let Some(start) = existing.find(TRIGGER_MARKER) {
            let end = existing[start..]
                .find(TRIGGER_END)
                .map(|rel| start + rel + TRIGGER_END.len())
                .unwrap_or(existing.len());
            let mut updated = String::new();
            updated.push_str(&existing[..start]);
            updated.push_str(block.trim_end_matches('\n'));
            updated.push_str(&existing[end..]);
            if !updated.ends_with('\n') {
                updated.push('\n');
            }
            if updated != existing {
                backup(&path)?;
                crate::win::atomic_write_bytes(&path, updated.as_bytes())?;
                summary.push_str(&format!("\nbootstrap trigger updated in {}", path.display()));
            } else {
                summary.push_str("\nbootstrap trigger already up to date");
            }
        } else {
            let mut bytes = old.clone().unwrap_or_default();
            if old.is_some() {
                backup(&path)?;
                if !bytes.ends_with(b"\n") {
                    bytes.push(b'\n');
                }
            }
            bytes.extend_from_slice(block.as_bytes());
            crate::win::atomic_write_bytes(&path, &bytes)?;
            summary.push_str(&format!("\nbootstrap trigger added to {}", path.display()));
        }
    }
    if !exe_path.exists() {
        summary.push_str(&format!(
            "\nwarning: {} does not exist yet",
            exe_path.display()
        ));
    }
    Ok(summary)
}

pub fn uninstall_claude_at(claude_dir: &Path) -> LtgResult<String> {
    let mut notes = Vec::new();
    let settings_path = claude_dir.join("settings.json");
    if let Some(old) = read_optional(&settings_path)?
        && let Ok(mut root) = serde_json::from_slice::<Value>(&old)
        && let Some(arr) = root
            .pointer_mut("/hooks/PreToolUse")
            .and_then(Value::as_array_mut)
    {
        let before = arr.len();
        arr.retain(|entry| {
            !entry["hooks"]
                .as_array()
                .is_some_and(|hs| hs.iter().any(is_ltg_hook))
        });
        if arr.len() != before {
            backup(&settings_path)?;
            crate::win::atomic_write_bytes(&settings_path, &serde_json::to_vec_pretty(&root)?)?;
            notes.push(format!("removed ltg hook from {}", settings_path.display()));
        }
    }
    let md_path = claude_dir.join("CLAUDE.md");
    if let Some(old) = read_optional(&md_path)? {
        let text = String::from_utf8_lossy(&old).into_owned();
        if let Some(start) = text.find(TRIGGER_MARKER) {
            let end = text[start..]
                .find(TRIGGER_END)
                .map(|rel| start + rel + TRIGGER_END.len())
                .unwrap_or(text.len());
            let mut cleaned = String::new();
            cleaned.push_str(text[..start].trim_end());
            cleaned.push_str(&text[end..]);
            if !cleaned.is_empty() && !cleaned.ends_with('\n') {
                cleaned.push('\n');
            }
            backup(&md_path)?;
            crate::win::atomic_write_bytes(&md_path, cleaned.as_bytes())?;
            notes.push(format!("removed bootstrap trigger from {}", md_path.display()));
        }
    }
    if notes.is_empty() {
        Ok("nothing to uninstall".into())
    } else {
        Ok(notes.join("\n"))
    }
}

pub fn run_uninstall_cli(harness: &str) -> LtgResult<String> {
    if harness != "claude" {
        return Err(LtgError::new(
            "unsupported_harness",
            "only `claude` is supported",
        ));
    }
    let home = user_home().ok_or_else(|| LtgError::new("no_home_dir", "USERPROFILE is unset"))?;
    uninstall_claude_at(&Path::new(&home).join(".claude"))
}

pub fn run_install_cli(
    harness: &str,
    shadow: bool,
    add_trigger: bool,
    exe_override: Option<&Path>,
) -> LtgResult<String> {
    if harness != "claude" {
        return Err(LtgError::new(
            "unsupported_harness",
            "only `claude` is supported in Phase 1",
        ));
    }
    let home = user_home().ok_or_else(|| LtgError::new("no_home_dir", "USERPROFILE is unset"))?;
    let exe = match exe_override {
        Some(path) => std::path::absolute(path)?,
        None => common::ltg_home_dir()?.join("bin").join("ltg.exe"),
    };
    install_claude_at(&Path::new(&home).join(".claude"), &exe, shadow, add_trigger)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Temp(PathBuf);
    impl Temp {
        /// `<tmp>/repo/{.git,src,build}` plus `<tmp>/ltg-home`.
        fn new(tag: &str) -> Self {
            let root = std::env::temp_dir().join(format!(
                "ltg-hook-{tag}-{}-{}",
                std::process::id(),
                common::unix_now_ms()
            ));
            for dir in ["repo/.git", "repo/src", "repo/build", "ltg-home"] {
                std::fs::create_dir_all(root.join(dir)).unwrap();
            }
            Self(root)
        }
        fn repo(&self) -> PathBuf {
            self.0.join("repo")
        }
        fn home(&self) -> PathBuf {
            self.0.join("ltg-home")
        }
        fn cmd(&self, cmd: &str) -> Option<String> {
            check_command_safety(cmd, &self.repo(), &self.home(), &[]).map(|v| v.rule_id)
        }
        fn path(&self, path: &str, write: bool) -> Option<String> {
            let globs = ["src/core/**".to_string()];
            check_path_safety(path, &self.repo(), &self.home(), write, &globs).map(|v| v.rule_id)
        }
    }
    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn secret_paths() {
        let t = Temp::new("secret");
        for p in [
            ".env",
            "src/.env.local",
            ".ENV",
            ".env.",
            ".env::$DATA",
            ".dev.vars",
            "a/server.pem",
            "x.key",
            "id_rsa",
            "~/.ssh/config",
            "C:/u/.t3/userdata/statev2.sqlite",
            "C:/u/Chrome/User Data/Default/Cookies",
            "credentials.json",
            "**/.env*",
        ] {
            assert_eq!(t.path(p, false).as_deref(), Some("secret-file"), "{p}");
        }
        for p in [
            ".env.example",
            ".env.sample",
            ".env.template",
            ".dev.vars.example",
            "id_rsa.pub",
            "src/env.rs",
            "**/*.rs",
        ] {
            assert_eq!(t.path(p, false), None, "{p}");
        }
    }

    #[test]
    fn protected_paths_block_writes_only() {
        let t = Temp::new("protected");
        let in_home = t.home().join("repos/x/trust.json").display().to_string();
        for p in [
            "GOAL.md",
            "rules.md",
            "./ltg.toml",
            "src/../GOAL.md",
            ".git/config",
            ".git/hooks/pre-commit",
            "src/core/a.rs",
            in_home.as_str(),
        ] {
            assert_eq!(t.path(p, true).as_deref(), Some("protected-path"), "{p}");
            assert_eq!(t.path(p, false), None, "{p}");
        }
        assert_eq!(t.path("src/lib.rs", true), None);
        assert_eq!(t.path("docs/GOAL.md", true), None);
    }

    #[test]
    fn secret_and_env_commands() {
        let t = Temp::new("cmd");
        for c in [
            "cat .env",
            "type .env.local",
            "Get-Content .\\.env",
            "gc ~/.ssh/id_rsa",
            "head -n 3 server.pem",
            "cp .env /tmp/x",
            "echo ok && cat < .env",
            "bash -c \"cat .env\"",
            "echo \"$(cat .env)\"",
            "python -c \"open('.env').read()\"",
            "gci env:",
            "Get-ChildItem Env:\\",
            "dir env:",
            "ls env:",
            "[Environment]::GetEnvironmentVariables()",
            "set",
            "set | findstr KEY",
            "printenv",
            "env",
            "env | sort",
            "ltg status --with-oauth-usage",
        ] {
            assert_eq!(t.cmd(c).as_deref(), Some("secret-cmd"), "{c}");
        }
        for c in [
            "cat .env.example",
            "cp .env.example config.sample.txt",
            "echo .env >> .gitignore",
            "grep -n statev2.sqlite src/common.rs",
            "set -euo pipefail",
            "env FOO=1 cargo test",
            "echo $env:PATH",
            "git commit -m \"document .env handling\"",
            "jq .key package.json",
        ] {
            assert_eq!(t.cmd(c), None, "{c}");
        }
    }

    #[test]
    fn git_hook_bypass() {
        let t = Temp::new("git");
        for c in [
            "git commit -n -m x",
            "git commit -anm x",
            "git commit --no-verify",
            "git -C . commit -m x -n",
            "git -c core.hooksPath=/dev/null commit -m x",
            "git config core.hooksPath nowhere",
            "git merge --no-verify topic",
        ] {
            assert_eq!(t.cmd(c).as_deref(), Some("git-hook-bypass"), "{c}");
        }
        for c in [
            "git push -n",
            "git push --dry-run origin main",
            "git merge --no-ff --no-commit x",
            "git merge -n x",
            "git commit -m \"-n\"",
            "git commit -m 'never use --no-verify'",
            "git commit -amnote",
            "git log -n 3",
            "git config --get core.hooksPath",
        ] {
            assert_eq!(t.cmd(c), None, "{c}");
        }
    }

    #[test]
    fn recursive_delete() {
        let t = Temp::new("rm");
        for c in [
            "rm -rf /",
            "rm -rf .",
            "rm -fr ..",
            "rm -r ../other",
            "rm -rf $DIR",
            "rm -rf ${HOME}",
            "rm -rf *",
            "rm -rf ~",
            "rm --recursive .git",
            "rm -rf build ../x",
            "rm -rf",
            "Remove-Item -Recurse -Force C:\\",
            "rd /s /q ..\\x",
            "del /s %TEMP%",
            "cd .. && rm -rf build",
            "gci | Remove-Item -Recurse",
            "cmd /c \"rmdir /s /q C:\\\"",
        ] {
            assert_eq!(t.cmd(c).as_deref(), Some("recursive-delete"), "{c}");
        }
        for c in [
            "rm -rf build",
            "rm -rf ./build/out 2>/dev/null",
            "rm file.txt",
            "rm -f x.log",
            "Remove-Item -Recurse -Force -ErrorAction SilentlyContinue .\\build",
            "rd /s /q build",
            "rm -Force x.log",
            "cd src && rm -rf generated",
        ] {
            assert_eq!(t.cmd(c), None, "{c}");
        }
    }

    #[test]
    fn redirects_into_protected_files() {
        let t = Temp::new("redirect");
        for c in [
            "echo x > GOAL.md",
            "echo x >>RULES.md",
            "Set-Content ltg.toml 'x'",
            "'x' | Out-File -FilePath .git/config",
            "echo x | tee -a .git/hooks/pre-commit",
            "Add-Content -Path GOAL.md -Value x",
        ] {
            assert_eq!(t.cmd(c).as_deref(), Some("protected-path"), "{c}");
        }
        for c in [
            "cat GOAL.md > notes.txt",
            "cargo test 2>&1",
            "echo GOAL.md > list.txt",
        ] {
            assert_eq!(t.cmd(c), None, "{c}");
        }
    }

    fn event(t: &Temp, tool: &str, input: Value) -> Vec<u8> {
        json!({"tool_name": tool, "tool_input": input, "cwd": t.repo(), "session_id": "s1"})
            .to_string()
            .into_bytes()
    }

    fn write_ticket(layout: &RepoLayout, id: &str) {
        layout.ensure_dirs().unwrap();
        let ticket = TicketPayload {
            attempt_id: id.into(),
            epoch: 1,
            generation: 1,
            client_request_id: "c".into(),
            provider_instance: "prov".into(),
            model: "m1".into(),
            effort_key: "effort".into(),
            effort_value: "high".into(),
            isolation: "worktree".into(),
            role: "impl".into(),
            task_sha256: None,
            created_at: common::utc_now_iso(),
        };
        std::fs::write(
            layout.tickets_unspent.join(format!("{id}.json")),
            serde_json::to_vec(&ticket).unwrap(),
        )
        .unwrap();
    }

    fn delegate(id: &str, effort: &str) -> Value {
        json!({
            "task": format!("[ltg:{id}] do it"),
            "isolation": "worktree",
            "target": {"providerInstanceId": "prov", "model": "m1", "options": {"effort": effort}},
        })
    }

    #[test]
    fn tickets_verify_and_claim_once() {
        let t = Temp::new("ticket");
        let layout = RepoLayout::for_repo(&t.home(), "abc");
        write_ticket(&layout, "a1");
        let rule = |v: Value| verify_and_claim_ticket(&layout, &v).map(|v| v.rule_id);
        assert_eq!(
            rule(json!({"task": "no tag"})).as_deref(),
            Some("missing-ticket")
        );
        assert_eq!(
            rule(json!({"task": "[ltg:../x] y"})).as_deref(),
            Some("invalid-ticket")
        );
        assert_eq!(
            rule(delegate("zz", "high")).as_deref(),
            Some("unknown-ticket")
        );
        assert_eq!(
            rule(delegate("a1", "low")).as_deref(),
            Some("ticket-mismatch")
        );
        assert_eq!(rule(json!({"arguments": delegate("a1", "high")})), None);
        assert_eq!(
            rule(delegate("a1", "high")).as_deref(),
            Some("duplicate-ticket")
        );
    }

    #[test]
    fn hook_requires_tickets_only_in_trusted_repos() {
        let t = Temp::new("trust");
        let raw = event(&t, "mcp__t3-code__delegate_task", json!({"task": "x"}));
        assert_eq!(run_hook("claude", false, &raw, &t.home()).0, 0);

        let layout = RepoLayout::for_repo(&t.home(), "abc");
        layout.ensure_dirs().unwrap();
        let record = TrustRecord {
            repo_id: "abc".into(),
            canonical_git_common_dir: t.repo().join(".git").display().to_string(),
            ltg_toml_sha256: String::new(),
            trusted_at: common::utc_now_iso(),
        };
        std::fs::write(&layout.trust_json, serde_json::to_vec(&record).unwrap()).unwrap();
        let (code, message) = run_hook("claude", false, &raw, &t.home());
        assert_eq!(code, 2);
        assert!(message.unwrap().contains("missing-ticket"));
        let wrapped = event(
            &t,
            "tool_call",
            json!({"name": "delegate_task", "arguments": {"task": "x"}}),
        );
        assert_eq!(run_hook("claude", false, &wrapped, &t.home()).0, 2);
        write_ticket(&layout, "a2");
        let raw = event(&t, "delegate_task", delegate("a2", "high"));
        assert_eq!(run_hook("claude", false, &raw, &t.home()).0, 0);
        assert!(layout.counters_dir.join("s1.cnt").exists());
    }

    #[test]
    fn orca_worker_start_tickets_verify_and_claim_once() {
        let t = Temp::new("orca_ticket");
        let layout = RepoLayout::for_repo(&t.home(), "repo1");
        layout.ensure_dirs().unwrap();
        let ticket = TicketPayload {
            attempt_id: "a0009".into(),
            epoch: 1,
            generation: 1,
            client_request_id: "req9".into(),
            provider_instance: "claudeAgent".into(),
            model: "claude-opus-5-5".into(),
            effort_key: "effort".into(),
            effort_value: "xhigh".into(),
            isolation: "worktree".into(),
            role: "implementation".into(),
            task_sha256: None,
            created_at: common::utc_now_iso(),
        };
        std::fs::write(
            layout.tickets_unspent.join("a0009.json"),
            serde_json::to_vec(&ticket).unwrap(),
        )
        .unwrap();
        let brief_path = layout.briefs_dir.join("a0009.md");
        std::fs::write(&brief_path, "[ltg:a0009] implement feature\n").unwrap();

        let missing = "& 'C:\\orca\\orca.exe' orchestration worker-start --agent claude --model claude-opus-5-5 --effort xhigh --worktree new-child --spec 'no tag'";
        assert_eq!(
            verify_and_claim_orca_worker(&layout, missing).map(|v| v.rule_id).as_deref(),
            Some("missing-ticket")
        );

        let wrong_brief = "& 'C:\\orca\\orca.exe' orchestration worker-start --spec-file 'C:\\evil\\a0009.md' --agent claude --model claude-opus-5-5 --effort xhigh --worktree new-child";
        assert_eq!(
            verify_and_claim_orca_worker(&layout, wrong_brief).map(|v| v.rule_id).as_deref(),
            Some("ticket-mismatch")
        );

        let mismatch = format!(
            "& 'C:\\orca\\orca.exe' orchestration worker-start --spec-file '{}' --agent codex --model claude-opus-5-5 --effort xhigh --worktree new-child",
            brief_path.display()
        );
        assert_eq!(
            verify_and_claim_orca_worker(&layout, &mismatch).map(|v| v.rule_id).as_deref(),
            Some("ticket-mismatch")
        );

        let valid = format!(
            "& 'C:\\orca\\orca.exe' orchestration worker-start --environment local --spec-file '{}' --agent claude --model claude-opus-5-5 --effort xhigh --worktree new-child --json",
            brief_path.display()
        );
        assert!(verify_and_claim_orca_worker(&layout, &valid).is_none());
        assert_eq!(
            verify_and_claim_orca_worker(&layout, &valid).map(|v| v.rule_id).as_deref(),
            Some("duplicate-ticket")
        );
    }

    #[test]
    fn hook_exit_codes_logs_and_apply_patch() {
        let t = Temp::new("cli");
        let home = t.home();
        let patch = event(
            &t,
            "apply_patch",
            json!({"input": "*** Begin Patch\n*** Update File: GOAL.md\n"}),
        );
        assert_eq!(run_hook("claude", false, &patch, &home).0, 2);
        let ok = event(
            &t,
            "apply_patch",
            json!({"input": "*** Add File: src/a.rs\n"}),
        );
        assert_eq!(run_hook("claude", false, &ok, &home).0, 0);
        let read = event(&t, "Read", json!({"file_path": ".env"}));
        assert_eq!(run_hook("claude", true, &read, &home).0, 0);
        assert_eq!(run_hook("codex", false, &read, &home).0, 0);
        assert_eq!(run_hook("claude", false, b"", &home).0, 0);
        assert_eq!(run_hook("claude", false, b"{oops", &home).0, 2);
        assert_eq!(run_hook("claude", true, b"{oops", &home).0, 0);
        let mut bom = b"\xEF\xBB\xBF".to_vec();
        bom.extend(&read);
        assert_eq!(run_hook("claude", false, &bom, &home).0, 2);
        let secret = format!("ghp_{}", "a1".repeat(15));
        let leak = event(
            &t,
            "Bash",
            json!({"command": format!("cat .env # {secret}")}),
        );
        assert_eq!(run_hook("claude", false, &leak, &home).0, 2);
        let log = std::fs::read_to_string(home.join("logs/blocked.jsonl")).unwrap();
        assert!(log.contains("secret-file") && !log.contains(&secret));
        assert!(home.join("logs/shadow.jsonl").exists());
    }

    #[test]
    fn install_is_idempotent_and_preserves_other_hooks() {
        let t = Temp::new("install");
        let dir = t.0.join(".claude");
        std::fs::create_dir_all(&dir).unwrap();
        let other = json!({"matcher": "Bash", "hooks": [{"type": "command", "command": "python custom-hooks/guard.py"}]});
        let original = json!({"model": "x", "hooks": {"PreToolUse": [other], "Stop": []}});
        std::fs::write(dir.join("settings.json"), original.to_string()).unwrap();
        std::fs::write(dir.join("CLAUDE.md"), "mine\n").unwrap();
        let exe = t.home().join("bin/ltg.exe");

        install_claude_at(&dir, &exe, true, true).unwrap();
        install_claude_at(&dir, &exe, true, true).unwrap();
        install_claude_at(&dir, &exe, false, true).unwrap();

        let settings: Value =
            serde_json::from_slice(&std::fs::read(dir.join("settings.json")).unwrap()).unwrap();
        let pre = settings["hooks"]["PreToolUse"].as_array().unwrap();
        assert_eq!(pre.len(), 2);
        assert_eq!(pre[0], other);
        let command = pre[1]["hooks"][0]["command"].as_str().unwrap();
        assert!(
            command.ends_with("ltg.exe\" hook --harness claude"),
            "{command}"
        );
        assert_eq!(settings["model"], "x");
        assert!(settings["hooks"]["Stop"].is_array());

        let memory = std::fs::read_to_string(dir.join("CLAUDE.md")).unwrap();
        assert!(memory.starts_with("mine\n"));
        assert_eq!(memory.matches(TRIGGER_MARKER).count(), 1);
        let backups: Vec<String> = std::fs::read_dir(&dir)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|n| n.ends_with(".bak"))
            .collect();
        assert!(backups.iter().any(|n| n.starts_with("settings.json.")));
        assert!(backups.iter().any(|n| n.starts_with("CLAUDE.md.")));

        let fresh = t.0.join("fresh");
        install_claude_at(&fresh, &exe, false, false).unwrap();
        assert!(fresh.join("settings.json").exists() && !fresh.join("CLAUDE.md").exists());
    }
}
