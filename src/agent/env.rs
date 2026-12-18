//! Locating command-line tools.
//!
//! An app started from the Dock or Finder gets a minimal PATH (`/usr/bin:/bin:…`), so tools
//! installed with Homebrew, bun or cargo aren't found by name. Every child process we start goes
//! through `command()`, which looks in the usual install locations too and passes the widened
//! PATH on, so the agent's own subprocesses (git, gh, bun, …) resolve the same way.

use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
    process::Command,
};

pub fn home() -> PathBuf {
    env::var_os("HOME").map(PathBuf::from).unwrap_or_else(|| PathBuf::from("/"))
}

/// `~/x` → `$HOME/x`; anything else unchanged.
pub fn expand_tilde(p: &str) -> PathBuf {
    let p = p.trim();
    if p == "~" {
        home()
    } else if let Some(rest) = p.strip_prefix("~/") {
        home().join(rest)
    } else {
        PathBuf::from(p)
    }
}

/// `$HOME/x` → `~/x`, for showing paths.
pub fn tildify(p: &Path) -> String {
    let h = home();
    match p.strip_prefix(&h) {
        Ok(rest) if rest.as_os_str().is_empty() => "~".into(),
        Ok(rest) => format!("~/{}", rest.display()),
        Err(_) => p.display().to_string(),
    }
}

/// The inherited PATH plus the common install locations, de-duplicated, inherited first.
pub fn search_path() -> OsString {
    let h = home();
    let mut dirs: Vec<PathBuf> = env::var_os("PATH").map(|p| env::split_paths(&p).collect()).unwrap_or_default();
    for extra in [
        h.join(".bun/bin"),
        h.join(".local/bin"),
        h.join(".cargo/bin"),
        h.join(".npm-global/bin"),
        PathBuf::from("/opt/homebrew/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
        PathBuf::from("/bin"),
    ] {
        if !dirs.contains(&extra) {
            dirs.push(extra);
        }
    }
    env::join_paths(dirs).unwrap_or_default()
}

/// Full path of `program`, searching `search_path()`. An absolute or relative path is returned
/// as-is if it exists. `TAKO_<PROGRAM>` (e.g. `TAKO_OMP=/path/to/omp`) overrides the lookup.
pub fn which(program: &str) -> Option<PathBuf> {
    let key = format!("TAKO_{}", program.to_uppercase().replace('-', "_"));
    if let Some(p) = env::var_os(&key).map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(p);
    }
    if program.contains('/') {
        let p = PathBuf::from(program);
        return p.is_file().then_some(p);
    }
    env::split_paths(&search_path()).map(|d| d.join(program)).find(|p| is_executable(p))
}

fn is_executable(p: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        p.metadata().map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0).unwrap_or(false)
    }
    #[cfg(not(unix))]
    {
        p.is_file()
    }
}

/// A `Command` for `program` (resolved through `which`) with the widened PATH.
pub fn command(program: &str) -> Command {
    let exe = which(program).map(OsString::from).unwrap_or_else(|| OsString::from(program));
    let mut c = Command::new(exe);
    c.env("PATH", search_path());
    c
}

/// Debug logging of protocol traffic and commands: set `TAKO_AGENT_LOG=1`.
pub fn log_enabled() -> bool {
    env::var_os("TAKO_AGENT_LOG").is_some()
}
