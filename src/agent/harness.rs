//! The harness interface: what tako needs from any coding agent, independent of how the
//! agent is driven.
//!
//! A `Harness` describes an installable agent (omp, Claude Code, Codex, …) and starts
//! `AgentSession`s in a working directory. A session takes prompts and produces a stream of
//! `Event`s; the chat feed is built purely from those events, so the UI never knows which
//! agent or protocol is behind a chat.
//!
//! Adding an agent that speaks ACP is one `AcpHarness` entry in `registry()`. An agent with its
//! own protocol implements `Harness` + `AgentSession` itself and maps its frames onto `Event`.

use super::{
    acp::{self, AcpHarness},
    env,
};
use serde_json::{Value, json};
use std::path::PathBuf;

/// How much the agent may do without asking (the composer's access chip).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    /// Edit files and run commands without asking.
    Full,
    /// Every edit and command is surfaced as an `Event::Permission` for the user to answer.
    Ask,
    /// Reads only; anything that would change the workspace is refused automatically.
    ReadOnly,
}

impl Access {
    /// From the composer chip ids in `ctx::ACCESS` ("full" / "ask" / "read").
    pub fn from_id(id: &str) -> Access {
        match id {
            "ask" => Access::Ask,
            "read" => Access::ReadOnly,
            _ => Access::Full,
        }
    }
}

/// Everything a harness needs to start a session.
#[derive(Clone, Debug)]
pub struct SessionConfig {
    /// Absolute path the agent works in (the chat's worktree).
    pub cwd: PathBuf,
    /// The model in the harness's own terms: omp's selector ("anthropic/claude-opus-5-5"), or
    /// a Claude Code alias ("opus"). None keeps the agent's default.
    pub model: Option<String>,
    /// The composer's effort ("Low" … "Max").
    pub effort: Option<String>,
    pub access: Access,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ToolStatus {
    Pending,
    Running,
    Done,
    Failed,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PermissionOption {
    pub id: String,
    pub name: String,
    /// "allow_once" | "allow_always" | "reject_once" | "reject_always"
    pub kind: String,
}

impl PermissionOption {
    pub fn allows(&self) -> bool {
        self.kind.starts_with("allow")
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SubStatus {
    #[default]
    Pending,
    Running,
    Done,
    Failed,
}

/// One step a subagent took.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SubTool {
    pub tool: String,
    pub args: String,
    pub error: bool,
    /// When it finished (ms since epoch); 0 while running. Used to merge repeated reports.
    pub end_ms: u64,
}

/// A snapshot of a subagent the main agent started. Reports are partial: empty / zero fields
/// mean "not reported this time", and `tools` / `output` hold only the latest few entries —
/// the transcript builder merges them into the full history.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Subagent {
    pub id: String,
    /// Kind of agent ("scout", …).
    pub agent: String,
    pub model: String,
    pub status: SubStatus,
    pub task: String,
    /// The tool it's running right now.
    pub current: Option<SubTool>,
    pub tools: Vec<SubTool>,
    pub output: Vec<String>,
    pub tool_count: u32,
    pub requests: u32,
    pub tokens: u64,
    pub cost: f64,
    pub duration_ms: u64,
    pub context_tokens: u64,
    pub context_window: u64,
}

/// What a session reports. Text and thoughts arrive as deltas to append.
/// A slash command the agent advertises. Sent as a plain prompt: "/name args".
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Command {
    pub name: String,
    pub description: String,
    /// What goes after the name, e.g. "[on|off|status]"; empty when it takes nothing.
    pub hint: String,
}

impl Command {
    /// Skills come through as "skill:name".
    pub fn is_skill(&self) -> bool {
        self.name.starts_with("skill:")
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The session exists; prompts sent before this were queued and are now on their way.
    Ready { agent: String },
    /// The slash commands (and skills) the agent accepts as "/name args" prompts.
    Commands(Vec<Command>),
    Text(String),
    Thought(String),
    ToolStart { id: String, title: String, kind: String },
    /// Only the fields that changed are `Some`. `output` replaces the previous output.
    ToolUpdate { id: String, title: Option<String>, status: Option<ToolStatus>, output: Option<String> },
    /// The agent wants approval. Answer with `AgentSession::answer(request, Some(option.id))`.
    Permission { request: u64, title: String, detail: Option<String>, options: Vec<PermissionOption> },
    /// The agent's task list, replaced whole each time. Status: pending / in_progress / completed.
    Plan(Vec<(String, String)>),
    /// Context use and cost of the whole session so far.
    Usage { used: u64, size: u64, cost: Option<f64> },
    /// Subagents the agent started (`spawned`, from the call that started them) or progress on
    /// ones already running (e.g. from a call that waits on them). `call` is that tool call's id.
    Subagents { call: String, spawned: bool, agents: Vec<Subagent> },
    /// The agent finished responding to a prompt: "end_turn", "cancelled", "max_tokens",
    /// "max_turn_requests", "refusal", or "error".
    TurnEnd { reason: String },
    /// Something went wrong that the user should see; the session may still be usable.
    Error(String),
    /// The agent process is gone. Carries the last lines it printed to stderr.
    Exited { detail: String },
}

pub trait AgentSession: Send {
    /// Send a prompt. If a turn is already running the prompt is queued and sent when it ends.
    fn prompt(&mut self, text: &str);
    /// Ask the agent to stop the current turn (it answers with `TurnEnd { reason: "cancelled" }`).
    /// Queued prompts are dropped and open permission requests are cancelled.
    fn cancel(&mut self);
    /// Answer an `Event::Permission`; `None` cancels the request.
    fn answer(&mut self, request: u64, option: Option<&str>);
    /// Events since the last call, in order. Never blocks.
    fn poll(&mut self) -> Vec<Event>;
    /// A turn is in progress (or prompts are waiting to be sent).
    fn busy(&self) -> bool;
    /// The process is still running.
    fn alive(&mut self) -> bool;
}

pub trait Harness: Sync {
    /// Stable id, used in settings and persistence ("omp").
    fn id(&self) -> &'static str;
    /// Name shown in the UI.
    fn name(&self) -> &'static str;
    /// The executable, if installed.
    fn program(&self) -> Option<PathBuf>;
    /// One line telling the user how to install / sign in.
    fn install_hint(&self) -> &'static str;
    fn start(&self, cfg: &SessionConfig) -> Result<Box<dyn AgentSession>, String>;
}

/// omp, driven over ACP (`omp acp`).
pub static OMP: AcpHarness = AcpHarness {
    id: "omp",
    name: "omp",
    program: "omp",
    args: &["acp"],
    fallback: None,
    extra_args: omp_args,
    env: acp::none,
    config_options: acp::none,
    install_hint: "Install omp from omp.sh, then run `omp` in a terminal and sign in with /login.",
    login_hint: "run `omp` in a terminal and use /login",
};

/// The npm package of Claude Code's ACP adapter.
pub const CLAUDE_ACP_PACKAGE: &str = "@agentclientprotocol/claude-agent-acp";

/// Claude Code, through its ACP adapter (`claude-agent-acp`). The adapter runs the Claude Code
/// that ships with it, signed in with the same account as the `claude` command.
pub static CLAUDE: AcpHarness = AcpHarness {
    id: "claude",
    name: "Claude Code",
    program: "claude-agent-acp",
    args: &[],
    fallback: Some(claude_via_npx),
    extra_args: acp::none,
    env: claude_env,
    config_options: claude_options,
    install_hint: "Install Claude Code (claude.com/claude-code), run `claude` in a terminal and sign in. Tako starts it through its ACP adapter: `npm i -g @agentclientprotocol/claude-agent-acp` (or it's fetched with npx on first use).",
    login_hint: "run `claude` in a terminal and use /login",
};

// Next up, one entry once its adapter is installed:
// pub static CODEX: AcpHarness = AcpHarness { id: "codex", name: "Codex", program: "codex-acp", args: &[], … };

/// Every agent tako knows about, in order of preference.
pub fn registry() -> Vec<&'static dyn Harness> {
    vec![&OMP, &CLAUDE]
}

/// Claude Code's models, as the aliases it accepts in `ANTHROPIC_MODEL`: (alias, name, what
/// it's for). "" is Claude Code's own default (from its settings).
pub const CLAUDE_MODELS: &[(&str, &str, &str)] = &[
    ("", "Default", "Claude Code's own pick, from its settings"),
    ("opus", "Opus", "Most capable · best for large changes"),
    ("sonnet", "Sonnet", "Fast and strong · everyday work"),
    ("haiku", "Haiku", "Fastest · small edits and questions"),
];

/// Without the adapter installed, fetch it with npx, as long as Claude Code itself is there
/// (so having Node alone doesn't make Claude Code look installed).
fn claude_via_npx() -> Option<(PathBuf, Vec<String>)> {
    env::which("claude")?;
    Some((env::which("npx")?, vec!["-y".into(), CLAUDE_ACP_PACKAGE.into()]))
}

/// The adapter takes the model from `ANTHROPIC_MODEL`, like the `claude` command.
fn claude_env(cfg: &SessionConfig) -> Vec<(String, String)> {
    cfg.model.iter().filter(|m| !m.is_empty()).map(|m| ("ANTHROPIC_MODEL".to_string(), m.clone())).collect()
}

/// Effort and permission mode as the session's initial config options. Values a model or
/// account doesn't offer are skipped by the adapter, which then keeps its default.
fn claude_options(cfg: &SessionConfig) -> Vec<Value> {
    let mode = match cfg.access {
        Access::Full => "bypassPermissions",
        // edits and commands ask (Ask shows them to the user, ReadOnly refuses them)
        Access::Ask | Access::ReadOnly => "default",
    };
    let mut o = vec![json!({ "configId": "mode", "value": mode })];
    if let Some(e) = cfg.effort.as_deref().and_then(omp_thinking) {
        o.push(json!({ "configId": "effort", "value": e }));
    }
    o
}

pub fn find(id: &str) -> Option<&'static dyn Harness> {
    registry().into_iter().find(|h| h.id() == id)
}

/// The first installed harness.
pub fn first_available() -> Option<&'static dyn Harness> {
    registry().into_iter().find(|h| h.program().is_some())
}

/// omp's flags for a session: approvals from the access level, plus model and thinking.
fn omp_args(cfg: &SessionConfig) -> Vec<String> {
    let mut a = vec![
        "--approval-mode".to_string(),
        match cfg.access {
            Access::Full => "yolo",
            // Reads run freely; writes and commands come back to us as permission requests,
            // which Ask shows to the user and ReadOnly refuses.
            Access::Ask | Access::ReadOnly => "always-ask",
        }
        .to_string(),
    ];
    if let Some(m) = cfg.model.as_deref().filter(|m| !m.is_empty()) {
        a.push("--model".into());
        a.push(m.into());
    }
    if let Some(e) = cfg.effort.as_deref().and_then(omp_thinking) {
        a.push("--thinking".into());
        a.push(e.into());
    }
    a
}

fn omp_thinking(effort: &str) -> Option<&'static str> {
    match effort.to_lowercase().as_str() {
        "low" => Some("low"),
        "medium" => Some("medium"),
        "high" => Some("high"),
        "max" => Some("max"),
        _ => None,
    }
}

/// Resolve a harness's executable through `env::which`.
pub fn locate(program: &str) -> Option<PathBuf> {
    env::which(program)
}
