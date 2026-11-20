//! Projects on disk and per-chat worktrees.
//!
//! Each chat gets its own `git worktree` under `~/.tako/worktrees/<project>/<name>` on a new
//! branch, so agents never edit the same files. Worktrees share the repository's history, so
//! they're cheap; what makes them slow and big is everything git ignores (`target/`,
//! `node_modules/`, …). Those folders are cloned from the main checkout with copy-on-write
//! (APFS `clonefile`, Btrfs/XFS reflinks), which costs almost no disk space and gives the agent
//! a warm build. If the disk can't do copy-on-write they're simply skipped — never a slow full copy.
//!
//! Which ignored folders get cloned: `.worktreeinclude` in the repository root (one path per
//! line, `#` comments), or else `node_modules`, `target` and `.venv` when present.

use super::{env, git};
use std::path::{Path, PathBuf};

#[derive(Clone, Debug)]
pub struct Repo {
    pub root: PathBuf,
    /// Branch new worktrees start from ("main").
    pub default_branch: String,
}

/// The repository containing `path`.
pub fn open_repo(path: &Path) -> Result<Repo, String> {
    if !path.is_dir() {
        return Err(format!("There's no folder at {}", env::tildify(path)));
    }
    let root = git::git(path, &["rev-parse", "--show-toplevel"]).map_err(|_| format!("{} isn't a git repository", env::tildify(path)))?;
    let root = PathBuf::from(root);
    if git::git_ok(&root, &["rev-parse", "--verify", "--quiet", "HEAD"]).is_none() {
        return Err(format!("{} has no commits yet — make a first commit, then add it", env::tildify(&root)));
    }
    let default_branch = git::git_ok(&root, &["symbolic-ref", "--quiet", "--short", "refs/remotes/origin/HEAD"])
        .and_then(|b| b.strip_prefix("origin/").map(str::to_string))
        .filter(|b| git::git_ok(&root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{b}")]).is_some())
        .or_else(|| git::current_branch(&root))
        .unwrap_or_else(|| "main".into());
    Ok(Repo { root, default_branch })
}

/// Where new and cloned projects go: `~/code`.
pub fn code_dir() -> PathBuf {
    env::home().join("code")
}

/// `git init` a new project with an empty first commit (worktrees need one).
pub fn init_repo(dir: &Path) -> Result<Repo, String> {
    if dir.exists() && std::fs::read_dir(dir).map(|mut d| d.next().is_some()).unwrap_or(true) {
        return Err(format!("{} already exists and isn't empty", env::tildify(dir)));
    }
    std::fs::create_dir_all(dir).map_err(|e| format!("Couldn't create {}: {e}", env::tildify(dir)))?;
    git::git(dir, &["init", "-q", "-b", "main"])?;
    if git::git(dir, &["commit", "-q", "--allow-empty", "-m", "Initial commit"]).is_err() {
        // no git identity configured yet — commit as Tako so the repo is usable
        git::git(dir, &["-c", "user.name=Tako", "-c", "user.email=tako@localhost", "commit", "-q", "--allow-empty", "-m", "Initial commit"])?;
    }
    open_repo(dir)
}

/// Turn what the user typed into something `git clone` understands:
/// `owner/repo` and `github.com/owner/repo` become GitHub HTTPS URLs; real URLs pass through.
pub fn clone_url(input: &str) -> String {
    let s = input.trim().trim_end_matches('/');
    if s.contains("://") || s.starts_with("git@") {
        return s.to_string();
    }
    if let Some(rest) = s.strip_prefix("github.com/") {
        return format!("https://github.com/{}", rest);
    }
    if s.split('/').count() == 2 && !s.contains(' ') && !s.starts_with('.') && !s.starts_with('~') {
        return format!("https://github.com/{s}");
    }
    s.to_string()
}

/// The folder name a clone of `url` gets.
pub fn repo_name(url: &str) -> String {
    url.trim_end_matches('/').rsplit(['/', ':']).next().unwrap_or("").trim_end_matches(".git").to_string()
}

/// Clone into `~/code/<name>`.
pub fn clone_repo(input: &str) -> Result<Repo, String> {
    let url = clone_url(input);
    let name = repo_name(&url);
    if name.is_empty() {
        return Err("That doesn't look like a repository URL".into());
    }
    let dir = code_dir().join(&name);
    if dir.exists() {
        return Err(format!("{} already exists — add it as a folder instead", env::tildify(&dir)));
    }
    std::fs::create_dir_all(code_dir()).map_err(|e| e.to_string())?;
    let dest = dir.display().to_string();
    git::git(&code_dir(), &["clone", "-q", &url, &dest])?;
    open_repo(&dir)
}

/// `~/.tako/worktrees`
pub fn worktrees_root() -> PathBuf {
    env::home().join(".tako").join("worktrees")
}

/// A short lowercase slug for branch and folder names.
pub fn slug(text: &str, max: usize) -> String {
    let s: String = text.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let s = s.split('-').filter(|p| !p.is_empty()).collect::<Vec<_>>().join("-");
    let mut out = String::new();
    for part in s.split('-') {
        if !out.is_empty() && out.len() + 1 + part.len() > max {
            break;
        }
        if !out.is_empty() {
            out.push('-');
        }
        out.push_str(&part[..part.len().min(max)]);
    }
    if out.is_empty() { "task".into() } else { out }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    CreatingWorktree,
    /// Cloning an ignored folder (e.g. "target") with copy-on-write.
    CloningCache(String),
    Ready,
}

#[derive(Clone, Debug)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

/// Make a new worktree for `project` on a fresh branch `<prefix>/<name>` from the default branch.
pub fn create_worktree(repo: &Repo, project: &str, name: &str, mut progress: impl FnMut(Step)) -> Result<Worktree, String> {
    progress(Step::CreatingWorktree);
    let base_name = slug(name, 32);
    let prefix = slug(project, 24);
    // first free branch name and folder
    let mut n = 1;
    let (branch, path) = loop {
        let suffix = if n == 1 { String::new() } else { format!("-{n}") };
        let branch = format!("{prefix}/{base_name}{suffix}");
        let path = worktrees_root().join(&prefix).join(format!("{base_name}{suffix}"));
        let taken = path.exists() || git::git_ok(&repo.root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_some();
        if !taken {
            break (branch, path);
        }
        n += 1;
    };
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Couldn't create {}: {e}", env::tildify(parent)))?;
    }
    let p = path.display().to_string();
    let base = if git::git_ok(&repo.root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{}", repo.default_branch)]).is_some() { repo.default_branch.as_str() } else { "HEAD" };
    git::git(&repo.root, &["worktree", "add", "-q", "-b", &branch, &p, base])?;

    for dir in cache_dirs(repo) {
        progress(Step::CloningCache(dir.clone()));
        let dst = path.join(&dir);
        if dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = cow_clone(&repo.root.join(&dir), &dst) {
            if env::log_enabled() {
                eprintln!("[worktree] skipped {dir}: {e}");
            }
        }
    }
    progress(Step::Ready);
    Ok(Worktree { path, branch })
}

/// Ignored folders worth cloning into a new worktree (only ones that exist and that git ignores,
/// so tracked files are never duplicated).
pub fn cache_dirs(repo: &Repo) -> Vec<String> {
    let listed: Vec<String> = match std::fs::read_to_string(repo.root.join(".worktreeinclude")) {
        Ok(s) => s.lines().map(|l| l.trim().trim_end_matches('/').to_string()).filter(|l| !l.is_empty() && !l.starts_with('#')).collect(),
        Err(_) => vec!["node_modules".into(), "target".into(), ".venv".into()],
    };
    listed
        .into_iter()
        .filter(|d| !d.contains("..") && !d.starts_with('/') && !d.starts_with(".git"))
        .filter(|d| repo.root.join(d).is_dir())
        .filter(|d| git::git_ok(&repo.root, &["check-ignore", "-q", d]).is_some())
        .collect()
}

/// Copy-on-write clone of a directory tree. Errors (instead of copying for real) when the disk
/// can't share blocks.
pub fn cow_clone(src: &Path, dst: &Path) -> Result<(), String> {
    // Clones only work within one volume, and macOS `cp -c` falls back to a full copy when it
    // can't clone — so refuse up front if source and destination are on different disks.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let dev = |p: &Path| std::fs::metadata(p).map(|m| m.dev()).ok();
        let dst_parent = dst.parent().unwrap_or(dst);
        if dev(src).is_none() || dev(src) != dev(dst_parent) {
            return Err("source and worktree are on different disks".into());
        }
    }
    let (s, d) = (src.display().to_string(), dst.display().to_string());
    let out = if cfg!(target_os = "macos") {
        // -c: clonefile(2) every file (APFS); fails rather than copying when it can't
        std::process::Command::new("/bin/cp").args(["-cR", &s, &d]).output()
    } else if cfg!(target_os = "linux") {
        std::process::Command::new("cp").args(["-R", "--reflink=always", &s, &d]).output()
    } else {
        return Err("copy-on-write isn't supported on this platform".into());
    }
    .map_err(|e| e.to_string())?;
    if out.status.success() {
        Ok(())
    } else {
        // don't leave a half-made copy behind
        let _ = std::fs::remove_dir_all(dst);
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Remove a chat's worktree (and its branch if it was never pushed or merged anywhere).
pub fn remove_worktree(repo_root: &Path, path: &Path, branch: &str) -> Result<(), String> {
    let p = path.display().to_string();
    git::git(repo_root, &["worktree", "remove", "--force", &p])?;
    let _ = git::git(repo_root, &["branch", "-d", branch]);
    Ok(())
}
