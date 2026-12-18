//! Real agents, real worktrees, real git. Nothing in here touches GPUI, so it can be
//! unit-tested on its own (`cargo test`), and the UI only ever sees the small, harness-neutral
//! types from `harness`.
//!
//! - `harness` — the interface every coding agent implements (`Harness`, `AgentSession`,
//!   `Event`), plus the registry of known agents.
//! - `acp` — a client for the Agent Client Protocol. omp and Claude Code (through its ACP
//!   adapter) run through it; Codex (via `codex-acp`) would be one more registry entry.
//! - `omp` — omp's model catalog, and signing in to model providers through it.
//! - `workspace` — projects on disk and per-chat git worktrees (with copy-on-write build caches).
//! - `git` — status / stage / commit / push, and pull requests through `gh`.
//! - `env` — finding command-line tools from a GUI app, which doesn't inherit the shell's PATH.

pub mod acp;
pub mod env;
pub mod feed;
pub mod git;
pub mod harness;
pub mod omp;
pub mod workspace;

#[cfg(test)]
mod tests;
