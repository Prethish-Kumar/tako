//! git and gh, run as subprocesses in a worktree. All blocking: call from a background thread.

use super::env;
use serde_json::Value;
use std::{
    path::Path,
    process::{Command, Output, Stdio},
    time::{Duration, Instant},
};

fn prepare(c: &mut Command, dir: &Path) {
    c.current_dir(dir)
        // never block on a credential / editor / pager prompt — there's no terminal
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_EDITOR", "true")
        .env("GIT_PAGER", "cat")
        .env("GH_PROMPT_DISABLED", "1")
        .env("GH_NO_UPDATE_NOTIFIER", "1")
        .env("NO_COLOR", "1")
        .env("LC_ALL", "C");
}

fn output(program: &str, dir: &Path, args: &[&str]) -> Result<Output, String> {
    let mut c = env::command(program);
    c.args(args);
    prepare(&mut c, dir);
    if env::log_enabled() {
        eprintln!("[{program}] {} (in {})", args.join(" "), dir.display());
    }
    c.output().map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { format!("{program} isn't installed") } else { format!("{program}: {e}") })
}

fn text(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).trim_end().to_string()
}

fn fail(program: &str, args: &[&str], out: &Output) -> String {
    let err = String::from_utf8_lossy(&out.stderr);
    let err = err.trim();
    let first: String = err.lines().filter(|l| !l.trim().is_empty()).take(3).collect::<Vec<_>>().join(" ");
    if first.is_empty() { format!("{program} {} failed", args.first().unwrap_or(&"")) } else { first }
}

/// Run git; Ok(stdout) on success, Err(first lines of stderr) otherwise.
pub fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = output("git", dir, args)?;
    if out.status.success() { Ok(text(&out)) } else { Err(fail("git", args, &out)) }
}

/// git that's allowed to "fail" (e.g. `rev-parse --verify`): Some(stdout) on success.
pub fn git_ok(dir: &Path, args: &[&str]) -> Option<String> {
    output("git", dir, args).ok().filter(|o| o.status.success()).map(|o| text(&o))
}

/// `git fetch origin <branch>`, given up after `limit`: a hung network mustn't block a new chat.
pub fn fetch(dir: &Path, remote: &str, branch: &str, limit: Duration) -> Result<(), String> {
    let args = ["fetch", "-q", "--no-tags", remote, branch];
    let mut c = env::command("git");
    c.args(args).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::piped());
    prepare(&mut c, dir);
    if env::log_enabled() {
        eprintln!("[git] {} (in {})", args.join(" "), dir.display());
    }
    let mut child = c.spawn().map_err(|e| format!("git: {e}"))?;
    let deadline = Instant::now() + limit;
    loop {
        if child.try_wait().map_err(|e| format!("git: {e}"))?.is_some() {
            let out = child.wait_with_output().map_err(|e| format!("git: {e}"))?;
            return if out.status.success() { Ok(()) } else { Err(fail("git", &args, &out)) };
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("git fetch gave up after {}s", limit.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

pub fn gh(dir: &Path, args: &[&str]) -> Result<String, String> {
    let out = output("gh", dir, args)?;
    if out.status.success() { Ok(text(&out)) } else { Err(fail("gh", args, &out)) }
}

pub fn gh_available() -> bool {
    env::which("gh").is_some()
}

#[derive(Clone, Debug, PartialEq)]
pub struct FileChange {
    /// Relative to the worktree root.
    pub path: String,
    /// 'M' modified, 'A' added / untracked, 'D' deleted.
    pub status: char,
    /// Fully staged (nothing left in the working tree for this file).
    pub staged: bool,
    pub add: u32,
    pub del: u32,
}

/// Every changed file against HEAD (staged, unstaged and untracked), with line counts.
pub fn status(dir: &Path) -> Result<Vec<FileChange>, String> {
    let raw = git(dir, &["status", "--porcelain=v1", "-z", "--untracked-files=all"])?;
    let mut files: Vec<FileChange> = vec![];
    let mut parts = raw.split('\0').filter(|s| !s.is_empty());
    while let Some(entry) = parts.next() {
        if entry.len() < 4 {
            continue;
        }
        let (x, y) = (entry.as_bytes()[0] as char, entry.as_bytes()[1] as char);
        let path = entry[3..].to_string();
        if matches!(x, 'R' | 'C') {
            parts.next(); // the original path of a rename / copy
        }
        let status = match (x, y) {
            ('?', _) => 'A',
            (_, 'D') | ('D', _) => 'D',
            ('A', _) => 'A',
            _ => 'M',
        };
        let staged = x != ' ' && x != '?' && y == ' ';
        files.push(FileChange { path, status, staged, add: 0, del: 0 });
    }
    if files.is_empty() {
        return Ok(files);
    }
    // line counts for tracked changes (staged + unstaged) against HEAD
    if let Some(ns) = git_ok(dir, &["diff", "--numstat", "-z", "HEAD"]) {
        let mut it = ns.split('\0');
        while let Some(rec) = it.next() {
            let mut f = rec.splitn(3, '\t');
            let (Some(a), Some(d), Some(p)) = (f.next(), f.next(), f.next()) else { continue };
            // a rename is "a\td\t" followed by the old and new paths
            let p = if p.is_empty() {
                it.next();
                it.next().unwrap_or("").to_string()
            } else {
                p.to_string()
            };
            if let Some(fc) = files.iter_mut().find(|fc| fc.path == p) {
                fc.add = a.parse().unwrap_or(0);
                fc.del = d.parse().unwrap_or(0);
            }
        }
    }
    // untracked files: every line is new
    for fc in files.iter_mut().filter(|f| f.status == 'A' && f.add == 0) {
        if let Ok(meta) = std::fs::metadata(dir.join(&fc.path)) {
            if meta.len() <= 2_000_000 {
                if let Ok(s) = std::fs::read_to_string(dir.join(&fc.path)) {
                    fc.add = s.lines().count() as u32;
                }
            }
        }
    }
    files.sort_by(|a, b| a.path.cmp(&b.path));
    Ok(files)
}

/// The worktree's files (tracked plus new ones that aren't ignored), for the Files view.
/// Capped so a huge repository doesn't flood the panel.
pub fn files(dir: &Path) -> Vec<String> {
    let mut v: Vec<String> = git_ok(dir, &["ls-files", "--cached", "--others", "--exclude-standard", "-z"])
        .map(|s| s.split('\0').filter(|p| !p.is_empty()).map(str::to_string).collect())
        .unwrap_or_default();
    v.retain(|p| dir.join(p).exists());
    v.sort();
    v.dedup();
    v.truncate(5000);
    v
}

pub fn stage(dir: &Path, paths: &[&str]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut a = vec!["add", "-A", "--"];
    a.extend_from_slice(paths);
    git(dir, &a).map(|_| ())
}

pub fn stage_all(dir: &Path) -> Result<(), String> {
    git(dir, &["add", "-A"]).map(|_| ())
}

pub fn unstage(dir: &Path, paths: &[&str]) -> Result<(), String> {
    if paths.is_empty() {
        return Ok(());
    }
    let mut a = vec!["restore", "--staged", "--"];
    a.extend_from_slice(paths);
    git(dir, &a).map(|_| ())
}

pub fn unstage_all(dir: &Path) -> Result<(), String> {
    git(dir, &["reset", "-q"]).map(|_| ())
}

/// Throw away the changes to one file: restore a tracked file to HEAD, delete an untracked one.
pub fn discard(dir: &Path, path: &str) -> Result<(), String> {
    let tracked = git_ok(dir, &["ls-files", "--error-unmatch", "--", path]).is_some() || git_ok(dir, &["cat-file", "-e", &format!("HEAD:{path}")]).is_some();
    if tracked {
        git(dir, &["restore", "--source=HEAD", "--staged", "--worktree", "--", path]).map(|_| ())
    } else {
        git(dir, &["clean", "-f", "-q", "--", path]).map(|_| ())
    }
}

/// Commit what's staged; returns the new commit's short hash.
pub fn commit(dir: &Path, message: &str) -> Result<String, String> {
    if message.trim().is_empty() {
        return Err("Write a commit message first".into());
    }
    git(dir, &["commit", "-q", "-m", message])?;
    git(dir, &["rev-parse", "--short", "HEAD"])
}

pub fn current_branch(dir: &Path) -> Option<String> {
    git_ok(dir, &["rev-parse", "--abbrev-ref", "HEAD"]).filter(|b| b != "HEAD")
}

pub fn has_remote(dir: &Path) -> bool {
    git_ok(dir, &["remote"]).is_some_and(|r| !r.trim().is_empty())
}

/// Commits on this branch that its upstream doesn't have (0 without an upstream).
pub fn ahead(dir: &Path) -> u32 {
    git_ok(dir, &["rev-list", "--count", "@{upstream}..HEAD"]).and_then(|s| s.parse().ok()).unwrap_or(0)
}

/// Push the current branch, setting its upstream on the first push.
pub fn push(dir: &Path) -> Result<(), String> {
    if !has_remote(dir) {
        return Err("This repository has no remote to push to".into());
    }
    let remote = git_ok(dir, &["remote"]).and_then(|r| r.lines().find(|l| *l == "origin").or(r.lines().next()).map(str::to_string)).unwrap_or_else(|| "origin".into());
    git(dir, &["push", "-q", "-u", &remote, "HEAD"]).map(|_| ())
}

/// Unified diff of one file against HEAD (an untracked file diffs against nothing).
pub fn diff(dir: &Path, path: &str) -> String {
    if let Some(d) = git_ok(dir, &["diff", "HEAD", "--", path]).filter(|d| !d.is_empty()) {
        return d;
    }
    // `git diff --no-index` exits 1 when the files differ, so read its output either way
    output("git", dir, &["diff", "--no-index", "--", "/dev/null", path]).map(|o| text(&o)).unwrap_or_default()
}

#[derive(Clone, Debug, PartialEq)]
pub struct Pr {
    pub number: u32,
    /// "OPEN", "MERGED" or "CLOSED"
    pub state: String,
    pub draft: bool,
    pub url: String,
}

/// The pull request for the current branch, if there is one.
pub fn pr_view(dir: &Path) -> Result<Option<Pr>, String> {
    let out = output("gh", dir, &["pr", "view", "--json", "number,state,isDraft,url"])?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).to_lowercase();
        if err.contains("no pull requests found") || err.contains("no open pull requests") {
            return Ok(None);
        }
        return Err(fail("gh", &["pr", "view"], &out));
    }
    let v: Value = serde_json::from_str(&text(&out)).map_err(|e| format!("gh pr view: {e}"))?;
    Ok(Some(Pr {
        number: v.get("number").and_then(Value::as_u64).unwrap_or(0) as u32,
        state: v.get("state").and_then(Value::as_str).unwrap_or("OPEN").to_string(),
        draft: v.get("isDraft").and_then(Value::as_bool).unwrap_or(false),
        url: v.get("url").and_then(Value::as_str).unwrap_or("").to_string(),
    }))
}

/// Push the branch and open a pull request titled and described from its commits.
pub fn pr_create(dir: &Path, draft: bool) -> Result<Pr, String> {
    if !gh_available() {
        return Err("Install the GitHub CLI (gh) and run `gh auth login` to create pull requests".into());
    }
    push(dir)?;
    let mut a = vec!["pr", "create", "--fill"];
    if draft {
        a.push("--draft");
    }
    gh(dir, &a)?;
    pr_view(dir)?.ok_or_else(|| "gh created the pull request but couldn't find it again".into())
}
