//! Projects on disk and per-chat worktrees.
//!
//! Each chat gets its own git worktree under `~/.tako/worktrees/<project>/<name>` on a new
//! branch, so agents never edit the same files.
//!
//! - Base: the remote's default branch, fetched first (`origin/main`), so agents start from
//!   current code rather than a stale local `main`. Offline or without a remote: the local one.
//! - Checkout: `omp worktree add` clones the main checkout copy-on-write and rewrites only what
//!   differs from the base, so a worktree costs almost no disk and ignored folders
//!   (`node_modules`, build caches) come along warm. Without omp: a plain `git worktree add`.
//! - Your edits in the main checkout never travel; its untracked `.env` files do, since agents
//!   need them to run the app (omp's clone drops them on purpose).

use super::{env, git, omp};
use std::{
    path::{Path, PathBuf},
    time::Duration,
};

/// How long a new chat waits for `git fetch` before starting from what it already has.
const FETCH_LIMIT: Duration = Duration::from_secs(20);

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

const ADJECTIVES: &[&str] = &[
    "amber", "brave", "bright", "calm", "clever", "coral", "cosmic", "crisp", "deep", "eager", "fizzy", "gentle", "glowing", "golden", "happy", "hidden", "jolly", "lucky", "mellow", "misty",
    "nimble", "quiet", "rapid", "rosy", "salty", "shiny", "silent", "silver", "sleepy", "snappy", "sunny", "swift", "tidal", "tiny", "violet", "wavy", "wild", "witty", "zesty", "zippy",
];
const CREATURES: &[&str] = &[
    "anemone", "angelfish", "barnacle", "beluga", "clam", "cod", "crab", "cuttlefish", "dolphin", "eel", "flounder", "grouper", "guppy", "halibut", "jellyfish", "krill", "lobster", "manatee",
    "marlin", "minnow", "narwhal", "nautilus", "orca", "otter", "oyster", "pufferfish", "remora", "seahorse", "seal", "shrimp", "snail", "squid", "starfish", "stingray", "sturgeon", "tuna", "urchin",
    "walrus", "whale", "wrasse",
];

/// A random two-word name for a chat's worktree and branch ("swift-narwhal"). `create_worktree`
/// adds "-2", "-3"… if it's taken.
pub fn random_name() -> String {
    use std::hash::{BuildHasher, Hasher};
    // RandomState is seeded randomly per process and advances per call: no rand crate needed
    let mut h = std::collections::hash_map::RandomState::new().build_hasher();
    h.write_u128(std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_nanos()).unwrap_or(0));
    let n = h.finish() as usize;
    format!("{}-{}", ADJECTIVES[n % ADJECTIVES.len()], CREATURES[(n / ADJECTIVES.len()) % CREATURES.len()])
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
    /// Fetching the base branch ("origin/main").
    Fetching(String),
    CreatingWorktree,
    Ready,
}

#[derive(Clone, Debug)]
pub struct Worktree {
    pub path: PathBuf,
    pub branch: String,
}

/// Make a new worktree for `project` on a fresh branch `<prefix>/<name>` from the default branch.
pub fn create_worktree(repo: &Repo, project: &str, name: &str, mut progress: impl FnMut(Step)) -> Result<Worktree, String> {
    let base = base_commit(repo, &mut progress)?;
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
    add_worktree(&repo.root, &path, &branch, &base)?;
    copy_env_files(&repo.root, &path);
    progress(Step::Ready);
    Ok(Worktree { path, branch })
}

/// The commit a new worktree starts from: `origin/<default>` after a fetch, so agents get current
/// code. Offline, the last fetched `origin/<default>`; without a remote, the local default branch.
fn base_commit(repo: &Repo, progress: &mut impl FnMut(Step)) -> Result<String, String> {
    let commit = |r: &str| git::git_ok(&repo.root, &["rev-parse", "--verify", "--quiet", &format!("{r}^{{commit}}")]);
    let branch = &repo.default_branch;
    if git::git_ok(&repo.root, &["remote", "get-url", "origin"]).is_some() {
        progress(Step::Fetching(format!("origin/{branch}")));
        if let Err(e) = git::fetch(&repo.root, "origin", branch, FETCH_LIMIT)
            && env::log_enabled()
        {
            eprintln!("[worktree] fetch failed, using what's here: {e}");
        }
        if let Some(c) = commit(&format!("refs/remotes/origin/{branch}")) {
            return Ok(c);
        }
    }
    commit(&format!("refs/heads/{branch}")).or_else(|| commit("HEAD")).ok_or_else(|| format!("{} has no commits", env::tildify(&repo.root)))
}

/// `omp worktree add` (copy-on-write) when omp is installed, else `git worktree add`. The branch
/// gets no upstream: its first push creates its own on the remote.
fn add_worktree(root: &Path, path: &Path, branch: &str, base: &str) -> Result<(), String> {
    if env::which("omp").is_some() {
        match omp::worktree_add(root, path, branch, base) {
            Ok(()) => return Ok(()),
            Err(e) => {
                if env::log_enabled() {
                    eprintln!("[worktree] omp worktree add failed, using git: {e}");
                }
                // `create_worktree` picked a path and branch that didn't exist: whatever is there
                // now is omp's half-made attempt
                let _ = std::fs::remove_dir_all(path);
                let _ = git::git(root, &["worktree", "prune"]);
                let _ = git::git(root, &["branch", "-D", branch]);
            }
        }
    }
    let p = path.display().to_string();
    git::git(root, &["worktree", "add", "-q", "--no-track", "-b", branch, &p, base]).map(|_| ())
}

/// Copy the main checkout's untracked and ignored `.env` files (`.env`, `.env.local`, …) into
/// the worktree, keeping their paths; a file the worktree already has is left alone. Ignored
/// folders aren't searched (`node_modules/x/.env` stays behind).
fn copy_env_files(root: &Path, worktree: &Path) {
    let untracked = git::git_ok(root, &["ls-files", "-z", "--others", "--exclude-standard"]);
    let ignored = git::git_ok(root, &["ls-files", "-z", "--others", "--ignored", "--exclude-standard", "--directory"]);
    for rel in untracked.iter().chain(ignored.iter()).flat_map(|s| s.split('\0')) {
        let name = rel.rsplit('/').next().unwrap_or(rel);
        if !(name == ".env" || name.starts_with(".env.")) {
            continue;
        }
        let dst = worktree.join(rel);
        if dst.exists() {
            continue;
        }
        if let Some(parent) = dst.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        if let Err(e) = std::fs::copy(root.join(rel), &dst)
            && env::log_enabled()
        {
            eprintln!("[worktree] couldn't copy {rel}: {e}");
        }
    }
}

/// The main checkout a linked worktree belongs to (its `.git` file points there).
pub fn repo_of_worktree(path: &Path) -> Result<PathBuf, String> {
    let common = git::git(path, &["rev-parse", "--path-format=absolute", "--git-common-dir"]).map_err(|e| format!("{} isn't a worktree: {e}", env::tildify(path)))?;
    PathBuf::from(common).parent().map(Path::to_path_buf).ok_or_else(|| format!("{} has no main checkout", env::tildify(path)))
}

/// Remove a chat's worktree, discarding uncommitted changes, then its branch, unless that has
/// commits that exist nowhere else (on no remote, and not merged into the main checkout).
/// Returns whether the branch went too. A worktree folder that's already gone is pruned.
pub fn remove_worktree(repo_root: &Path, path: &Path, branch: &str) -> Result<bool, String> {
    if path.exists() {
        let p = path.display().to_string();
        git::git(repo_root, &["worktree", "remove", "--force", &p])?;
    } else {
        git::git(repo_root, &["worktree", "prune"])?;
    }
    if git::git_ok(repo_root, &["rev-parse", "--verify", "--quiet", &format!("refs/heads/{branch}")]).is_none() {
        return Ok(true);
    }
    let only_here: u32 = git::git_ok(repo_root, &["rev-list", "--count", branch, "--not", "--remotes"]).and_then(|n| n.parse().ok()).unwrap_or(u32::MAX);
    let flag = if only_here == 0 { "-D" } else { "-d" };
    Ok(git::git_ok(repo_root, &["branch", flag, branch]).is_some())
}
