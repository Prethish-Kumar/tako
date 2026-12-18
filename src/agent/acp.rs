//! Agent Client Protocol client (agentclientprotocol.com): JSON-RPC 2.0, one message per line
//! over the agent's stdin/stdout.
//!
//! Flow: `initialize` → `session/new { cwd }` → `session/prompt` per user message, while the
//! agent streams `session/update` notifications and may call back with
//! `session/request_permission`. We don't offer the optional filesystem / terminal capabilities,
//! so the agent reads, writes and runs commands in the worktree itself.

use super::{
    env,
    harness::{Access, AgentSession, Command as SlashCommand, Event, Harness, PermissionOption, SessionConfig, SubStatus, SubTool, Subagent, ToolStatus},
};
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet, VecDeque},
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, Command, Stdio},
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

/// How one session of an agent starts, worked out from its `SessionConfig`.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Launch {
    /// Appended to the harness's fixed `args`.
    pub args: Vec<String>,
    /// Extra environment for the agent process.
    pub env: Vec<(String, String)>,
    /// `_meta` of `session/new`, for agent-specific session options.
    pub meta: Option<Value>,
    /// An ACP session mode to switch to (`session/set_mode`) before the first prompt, if the
    /// agent offers it.
    pub mode: Option<String>,
}

/// An agent started as `<program> <args…> <launch(cfg).args…>` that speaks ACP on stdio.
pub struct AcpHarness {
    pub id: &'static str,
    pub name: &'static str,
    pub program: &'static str,
    pub args: &'static [&'static str],
    pub launch: fn(&SessionConfig) -> Launch,
    pub install_hint: &'static str,
    /// What to tell the user when the agent says they aren't signed in.
    pub sign_in_hint: &'static str,
}

impl Harness for AcpHarness {
    fn id(&self) -> &'static str {
        self.id
    }
    fn name(&self) -> &'static str {
        self.name
    }
    fn program(&self) -> Option<PathBuf> {
        env::which(self.program)
    }
    fn install_hint(&self) -> &'static str {
        self.install_hint
    }
    fn start(&self, cfg: &SessionConfig) -> Result<Box<dyn AgentSession>, String> {
        let exe = self.program().ok_or_else(|| format!("{} isn't installed. {}", self.name, self.install_hint))?;
        let mut launch = (self.launch)(cfg);
        launch.args.splice(0..0, self.args.iter().map(|s| s.to_string()));
        Ok(Box::new(AcpSession::launch(self.name, &exe, launch, self.sign_in_hint, cfg)?))
    }
}

#[derive(Clone, Debug)]
enum Pending {
    Initialize,
    NewSession,
    /// `session/set_mode` for the session that `session/new` returned.
    SetMode(String),
    Prompt,
}

#[derive(Default)]
struct State {
    session_id: Option<String>,
    /// Our outstanding requests, by id.
    pending: HashMap<u64, Pending>,
    /// Prompts waiting for the session or for the current turn to end.
    queue: VecDeque<String>,
    /// A `session/prompt` is outstanding.
    busy: bool,
    /// Permission requests shown to the user: our handle → the agent's request id.
    asks: HashMap<u64, Value>,
    next_ask: u64,
    /// Tool calls we've announced, so a stray update can still start one.
    tools: HashSet<String>,
    /// Tool calls that start or wait on subagents: reported as `Event::Subagents`, not tool rows.
    subagent_calls: HashSet<String>,
    /// Tool calls shown some other way (todo → the plan card).
    hidden_calls: HashSet<String>,
}

struct Shared {
    name: String,
    cwd: PathBuf,
    access: Access,
    meta: Option<Value>,
    mode: Option<String>,
    sign_in_hint: String,
    stdin: Mutex<Option<ChildStdin>>,
    next_id: AtomicU64,
    state: Mutex<State>,
    tx: Mutex<mpsc::Sender<Event>>,
    stderr: Mutex<VecDeque<String>>,
}

pub struct AcpSession {
    sh: Arc<Shared>,
    rx: mpsc::Receiver<Event>,
    child: Child,
}

impl AcpSession {
    pub fn spawn(name: &str, exe: &Path, args: &[String], cfg: &SessionConfig) -> Result<AcpSession, String> {
        let hint = format!("Run `{}` in a terminal and sign in.", exe.file_name().map(|f| f.to_string_lossy()).unwrap_or_default());
        AcpSession::launch(name, exe, Launch { args: args.to_vec(), ..Default::default() }, &hint, cfg)
    }

    pub fn launch(name: &str, exe: &Path, launch: Launch, sign_in_hint: &str, cfg: &SessionConfig) -> Result<AcpSession, String> {
        let Launch { args, env: vars, meta, mode } = launch;
        if env::log_enabled() {
            eprintln!("[agent] start {} {} (in {})", exe.display(), args.join(" "), cfg.cwd.display());
        }
        let mut child = Command::new(exe)
            .args(&args)
            .current_dir(&cfg.cwd)
            .env("PATH", env::search_path())
            .envs(vars)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| format!("Couldn't start {name}: {e}"))?;
        let (tx, rx) = mpsc::channel();
        let sh = Arc::new(Shared {
            name: name.to_string(),
            cwd: cfg.cwd.clone(),
            access: cfg.access,
            meta,
            mode,
            sign_in_hint: sign_in_hint.to_string(),
            stdin: Mutex::new(child.stdin.take()),
            next_id: AtomicU64::new(1),
            state: Mutex::new(State::default()),
            tx: Mutex::new(tx),
            stderr: Mutex::new(VecDeque::new()),
        });

        let stderr = child.stderr.take().expect("piped stderr");
        let err_sh = sh.clone();
        thread::Builder::new()
            .name("agent-stderr".into())
            .spawn(move || {
                for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                    if env::log_enabled() {
                        eprintln!("[agent stderr] {line}");
                    }
                    let mut q = err_sh.stderr.lock().unwrap();
                    q.push_back(line);
                    while q.len() > 12 {
                        q.pop_front();
                    }
                }
            })
            .map_err(|e| e.to_string())?;

        let stdout = child.stdout.take().expect("piped stdout");
        let out_sh = sh.clone();
        thread::Builder::new()
            .name("agent-stdout".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    let line = line.trim();
                    if line.is_empty() {
                        continue;
                    }
                    if env::log_enabled() {
                        eprintln!("[agent ->] {line}");
                    }
                    // Agents shouldn't print anything but protocol on stdout; skip anything else.
                    if let Ok(msg) = serde_json::from_str::<Value>(line) {
                        handle(&out_sh, &msg);
                    }
                }
                // stdout closed: the agent is gone. Give stderr a moment to drain.
                thread::sleep(std::time::Duration::from_millis(50));
                let was_busy = {
                    let mut st = out_sh.state.lock().unwrap();
                    let b = st.busy;
                    st.busy = false;
                    st.queue.clear();
                    b
                };
                if was_busy {
                    out_sh.emit(Event::TurnEnd { reason: "error".into() });
                }
                let detail = out_sh.stderr.lock().unwrap().iter().cloned().collect::<Vec<_>>().join("\n");
                out_sh.emit(Event::Exited { detail });
            })
            .map_err(|e| e.to_string())?;

        sh.request(
            "initialize",
            json!({
                "protocolVersion": 1,
                "clientCapabilities": { "fs": { "readTextFile": false, "writeTextFile": false }, "terminal": false },
                "clientInfo": { "name": "tako", "title": "Tako", "version": (env!("CARGO_PKG_VERSION")) }
            }),
            Pending::Initialize,
        );
        Ok(AcpSession { sh, rx, child })
    }
}

impl AgentSession for AcpSession {
    fn prompt(&mut self, text: &str) {
        self.sh.state.lock().unwrap().queue.push_back(text.to_string());
        self.sh.pump();
    }

    fn cancel(&mut self) {
        let (sid, asks, busy) = {
            let mut st = self.sh.state.lock().unwrap();
            st.queue.clear();
            let asks: Vec<Value> = st.asks.drain().map(|(_, id)| id).collect();
            (st.session_id.clone(), asks, st.busy)
        };
        // An open permission request must be answered "cancelled" when the turn is cancelled.
        for id in asks {
            self.sh.respond(&id, json!({ "outcome": { "outcome": "cancelled" } }));
        }
        if let (Some(sid), true) = (sid, busy) {
            self.sh.notify("session/cancel", json!({ "sessionId": sid }));
        }
    }

    fn answer(&mut self, request: u64, option: Option<&str>) {
        let Some(id) = self.sh.state.lock().unwrap().asks.remove(&request) else { return };
        let outcome = match option {
            Some(o) => json!({ "outcome": { "outcome": "selected", "optionId": o } }),
            None => json!({ "outcome": { "outcome": "cancelled" } }),
        };
        self.sh.respond(&id, outcome);
    }

    fn poll(&mut self) -> Vec<Event> {
        self.rx.try_iter().collect()
    }

    fn busy(&self) -> bool {
        let st = self.sh.state.lock().unwrap();
        st.busy || !st.queue.is_empty()
    }

    fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        // Closing stdin lets a well-behaved agent exit on its own; kill makes sure.
        self.sh.stdin.lock().unwrap().take();
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Shared {
    fn emit(&self, e: Event) {
        let _ = self.tx.lock().unwrap().send(e);
    }

    fn write(&self, v: &Value) {
        let line = v.to_string();
        if env::log_enabled() {
            eprintln!("[agent <-] {line}");
        }
        if let Some(w) = self.stdin.lock().unwrap().as_mut() {
            let _ = w.write_all(line.as_bytes()).and_then(|_| w.write_all(b"\n")).and_then(|_| w.flush());
        }
    }

    fn request(&self, method: &str, params: Value, kind: Pending) {
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        self.state.lock().unwrap().pending.insert(id, kind);
        self.write(&json!({ "jsonrpc": "2.0", "id": id, "method": method, "params": params }));
    }

    fn notify(&self, method: &str, params: Value) {
        self.write(&json!({ "jsonrpc": "2.0", "method": method, "params": params }));
    }

    fn respond(&self, id: &Value, result: Value) {
        self.write(&json!({ "jsonrpc": "2.0", "id": (id.clone()), "result": result }));
    }

    fn respond_error(&self, id: &Value, code: i64, message: &str) {
        self.write(&json!({ "jsonrpc": "2.0", "id": (id.clone()), "error": { "code": code, "message": message } }));
    }

    /// Send the next queued prompt if the session is ready and idle.
    fn pump(&self) {
        let next = {
            let mut st = self.state.lock().unwrap();
            match (&st.session_id, st.busy) {
                (Some(sid), false) => {
                    let sid = sid.clone();
                    st.queue.pop_front().map(|text| {
                        st.busy = true;
                        (sid, text)
                    })
                }
                _ => None,
            }
        };
        if let Some((sid, text)) = next {
            self.request("session/prompt", json!({ "sessionId": sid, "prompt": [ { "type": "text", "text": text } ] }), Pending::Prompt);
        }
    }
}

fn handle(sh: &Shared, msg: &Value) {
    let method = msg.get("method").and_then(Value::as_str);
    let id = msg.get("id").filter(|v| !v.is_null());
    let params = msg.get("params").cloned().unwrap_or(Value::Null);
    match (method, id) {
        (Some(m), Some(id)) => on_request(sh, m, id, &params),
        (Some(m), None) => on_notification(sh, m, &params),
        (None, Some(id)) => on_response(sh, id, msg.get("result"), msg.get("error")),
        _ => {}
    }
}

fn error_text(e: &Value) -> String {
    let msg = e.get("message").and_then(Value::as_str).unwrap_or("unknown error");
    match e.get("data") {
        Some(Value::String(d)) => format!("{msg}: {d}"),
        Some(d) if !d.is_null() => format!("{msg}: {d}"),
        _ => msg.to_string(),
    }
}

fn on_response(sh: &Shared, id: &Value, result: Option<&Value>, error: Option<&Value>) {
    let Some(kind) = id.as_u64().and_then(|n| sh.state.lock().unwrap().pending.remove(&n)) else { return };
    match kind {
        Pending::Initialize => {
            if let Some(e) = error {
                sh.emit(Event::Error(format!("{} didn't start: {}", sh.name, error_text(e))));
                return;
            }
            let cwd = sh.cwd.display().to_string();
            let mut params = json!({ "cwd": cwd, "mcpServers": [] });
            if let Some(meta) = &sh.meta {
                params["_meta"] = meta.clone();
            }
            sh.request("session/new", params, Pending::NewSession);
        }
        Pending::NewSession => {
            if let Some(e) = error {
                let text = error_text(e);
                let low = text.to_lowercase();
                sh.emit(Event::Error(if low.contains("auth") || low.contains("login") || low.contains("credential") {
                    format!("{} needs you to sign in. {} ({text})", sh.name, sh.sign_in_hint)
                } else {
                    format!("{} couldn't open a session: {text}", sh.name)
                }));
                return;
            }
            let sid = result.and_then(|r| r.get("sessionId")).and_then(Value::as_str).map(str::to_string);
            let Some(sid) = sid else {
                sh.emit(Event::Error(format!("{} didn't return a session id", sh.name)));
                return;
            };
            // Switch to the wanted mode first if the agent offers it and isn't in it already;
            // prompts wait until that's answered.
            let modes = result.and_then(|r| r.get("modes"));
            let offered = |m: &str| {
                modes.and_then(|m| m.get("availableModes")).and_then(Value::as_array).is_some_and(|a| a.iter().any(|x| x.get("id").and_then(Value::as_str) == Some(m)))
            };
            let current = modes.and_then(|m| m.get("currentModeId")).and_then(Value::as_str);
            match sh.mode.as_deref().filter(|m| offered(m) && current != Some(*m)) {
                Some(mode) => sh.request("session/set_mode", json!({ "sessionId": sid, "modeId": mode }), Pending::SetMode(sid)),
                None => session_ready(sh, sid),
            }
        }
        Pending::SetMode(sid) => {
            // Not fatal: permission requests are still answered according to `access`.
            if let (Some(e), true) = (error, env::log_enabled()) {
                eprintln!("[agent] {} refused session mode {:?}: {}", sh.name, sh.mode, error_text(e));
            }
            session_ready(sh, sid);
        }
        Pending::Prompt => {
            let reason = if let Some(e) = error {
                sh.emit(Event::Error(error_text(e)));
                "error".to_string()
            } else {
                result.and_then(|r| r.get("stopReason")).and_then(Value::as_str).unwrap_or("end_turn").to_string()
            };
            {
                let mut st = sh.state.lock().unwrap();
                st.busy = false;
                st.tools.clear();
            }
            sh.emit(Event::TurnEnd { reason });
            sh.pump();
        }
    }
}

/// The session can take prompts: send whatever was queued.
fn session_ready(sh: &Shared, sid: String) {
    sh.state.lock().unwrap().session_id = Some(sid);
    sh.emit(Event::Ready { agent: sh.name.clone() });
    sh.pump();
}

fn on_request(sh: &Shared, method: &str, id: &Value, params: &Value) {
    if method != "session/request_permission" {
        // We advertise no fs / terminal capabilities, so nothing else should arrive.
        sh.respond_error(id, -32601, &format!("tako doesn't implement {method}"));
        return;
    }
    let call = params.get("toolCall").cloned().unwrap_or(Value::Null);
    let title = call.get("title").and_then(Value::as_str).unwrap_or("Use a tool").to_string();
    let detail = permission_detail(&call);
    let options: Vec<PermissionOption> = params
        .get("options")
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|o| {
                    Some(PermissionOption {
                        id: o.get("optionId")?.as_str()?.to_string(),
                        name: o.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                        kind: o.get("kind").and_then(Value::as_str).unwrap_or("").to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    let pick = |kinds: &[&str]| kinds.iter().find_map(|k| options.iter().find(|o| o.kind == *k)).map(|o| o.id.clone());
    match sh.access {
        Access::Full => match pick(&["allow_once", "allow_always"]) {
            Some(o) => sh.respond(id, json!({ "outcome": { "outcome": "selected", "optionId": o } })),
            None => sh.respond(id, json!({ "outcome": { "outcome": "cancelled" } })),
        },
        Access::ReadOnly => {
            match pick(&["reject_once", "reject_always"]) {
                Some(o) => sh.respond(id, json!({ "outcome": { "outcome": "selected", "optionId": o } })),
                None => sh.respond(id, json!({ "outcome": { "outcome": "cancelled" } })),
            }
            sh.emit(Event::Error(format!("Read-only: refused “{title}”")));
        }
        Access::Ask => {
            let handle = {
                let mut st = sh.state.lock().unwrap();
                st.next_ask += 1;
                let h = st.next_ask;
                st.asks.insert(h, id.clone());
                h
            };
            sh.emit(Event::Permission { request: handle, title, detail, options });
        }
    }
}

/// A one-line hint of what a permission is for: the command, or the file it touches.
fn permission_detail(call: &Value) -> Option<String> {
    let raw = call.get("rawInput");
    for key in ["command", "cmd", "path", "file_path", "filePath"] {
        if let Some(s) = raw.and_then(|r| r.get(key)).and_then(Value::as_str) {
            return Some(s.to_string());
        }
    }
    call.get("locations").and_then(Value::as_array).and_then(|l| l.first()).and_then(|l| l.get("path")).and_then(Value::as_str).map(str::to_string)
}

fn on_notification(sh: &Shared, method: &str, params: &Value) {
    if method != "session/update" {
        return;
    }
    let Some(u) = params.get("update") else { return };
    let kind = u.get("sessionUpdate").and_then(Value::as_str).unwrap_or("");
    let text_of = |u: &Value| u.get("content").filter(|c| c.get("type").and_then(Value::as_str) == Some("text")).and_then(|c| c.get("text")).and_then(Value::as_str).map(str::to_string);
    match kind {
        "agent_message_chunk" => {
            if let Some(t) = text_of(u) {
                sh.emit(Event::Text(t));
            }
        }
        "agent_thought_chunk" => {
            if let Some(t) = text_of(u) {
                sh.emit(Event::Thought(t));
            }
        }
        "plan" => {
            let entries = u.get("entries").and_then(Value::as_array).map(|a| a.iter().map(|e| (text(e, "content"), text(e, "status"))).collect()).unwrap_or_default();
            sh.emit(Event::Plan(entries));
        }
        "available_commands_update" => {
            let list = u.get("availableCommands").and_then(Value::as_array).cloned().unwrap_or_default();
            let cmds = list
                .iter()
                .filter_map(|c| {
                    let name = c.get("name").and_then(Value::as_str)?.trim().trim_start_matches('/').to_string();
                    (!name.is_empty()).then(|| SlashCommand {
                        name,
                        description: text(c, "description"),
                        hint: c.get("input").and_then(|i| i.get("hint")).and_then(Value::as_str).unwrap_or("").trim().to_string(),
                    })
                })
                .collect();
            sh.emit(Event::Commands(cmds));
        }
        "usage_update" => {
            let cost = u.get("cost").and_then(|c| c.get("amount").and_then(Value::as_f64).or(c.as_f64()));
            sh.emit(Event::Usage { used: num(u, "used") as u64, size: num(u, "size") as u64, cost });
        }
        "tool_call" | "tool_call_update" => {
            let Some(id) = u.get("toolCallId").and_then(Value::as_str).map(str::to_string) else { return };
            if subagent_call(sh, &id, u) {
                return;
            }
            let name = u.get("name").and_then(Value::as_str).map(tool_name);
            // the todo tool's list arrives as `plan` updates, shown as the plan card
            {
                let mut st = sh.state.lock().unwrap();
                if matches!(name, Some("todo" | "todowrite")) {
                    st.hidden_calls.insert(id.clone());
                }
                if st.hidden_calls.contains(&id) {
                    return;
                }
            }
            let title = u.get("title").and_then(Value::as_str).map(|t| tool_label(name, t, u.get("rawInput")));
            let status = u.get("status").and_then(Value::as_str).map(tool_status);
            let output = u.get("content").and_then(Value::as_array).map(|c| content_text(c, &sh.cwd)).filter(|s| !s.is_empty());
            let new = sh.state.lock().unwrap().tools.insert(id.clone());
            if new {
                sh.emit(Event::ToolStart {
                    id: id.clone(),
                    title: title.clone().unwrap_or_else(|| "Tool".into()),
                    // the tool's own name when we know it ("read", "bash"…), else ACP's kind
                    kind: name.or(u.get("kind").and_then(Value::as_str)).unwrap_or("other").to_string(),
                });
            }
            let status = status.filter(|s| *s != ToolStatus::Pending);
            if (!new && title.is_some()) || status.is_some() || output.is_some() {
                sh.emit(Event::ToolUpdate { id, title: if new { None } else { title }, status, output });
            }
        }
        _ => {}
    }
}

/// omp's subagent tools: `task` starts subagents and reports their progress in
/// `rawOutput.details.progress`; `wait` polls background jobs (`details.jobs`). Both become
/// `Event::Subagents` instead of tool rows. Returns true if the update was one of these.
fn subagent_call(sh: &Shared, id: &str, u: &Value) -> bool {
    let name = u.get("name").and_then(Value::as_str);
    let details = u.get("rawOutput").and_then(|r| r.get("details"));
    let progress = details.and_then(|d| d.get("progress")).and_then(Value::as_array);
    let jobs = details.and_then(|d| d.get("jobs")).and_then(Value::as_array);
    let known = {
        let mut st = sh.state.lock().unwrap();
        if matches!(name, Some("task") | Some("wait")) || progress.is_some() || jobs.is_some() {
            st.subagent_calls.insert(id.to_string());
        }
        st.subagent_calls.contains(id)
    };
    if !known {
        return false;
    }
    if let Some(p) = progress {
        sh.emit(Event::Subagents { call: id.to_string(), spawned: true, agents: p.iter().map(subagent_from_progress).collect() });
    } else if let Some(j) = jobs {
        let agents: Vec<Subagent> = j.iter().filter(|j| j.get("type").and_then(Value::as_str).is_none_or(|t| t == "task")).map(subagent_from_job).collect();
        if !agents.is_empty() {
            sh.emit(Event::Subagents { call: id.to_string(), spawned: false, agents });
        }
    } else if u.get("status").and_then(Value::as_str) == Some("failed") {
        let why = u.get("content").and_then(Value::as_array).map(|c| content_text(c, &sh.cwd)).unwrap_or_default();
        sh.emit(Event::Error(if why.is_empty() { "Subagents failed to start".into() } else { format!("Subagents failed: {why}") }));
    }
    true
}

fn num(v: &Value, key: &str) -> f64 {
    v.get(key).and_then(Value::as_f64).unwrap_or(0.)
}

fn text(v: &Value, key: &str) -> String {
    v.get(key).and_then(Value::as_str).unwrap_or("").to_string()
}

fn sub_status(s: &str) -> SubStatus {
    match s {
        "running" | "in_progress" | "started" => SubStatus::Running,
        "completed" | "done" | "success" | "succeeded" => SubStatus::Done,
        "failed" | "error" | "aborted" | "cancelled" | "canceled" | "timeout" => SubStatus::Failed,
        _ => SubStatus::Pending,
    }
}

fn subagent_from_progress(p: &Value) -> Subagent {
    let task = if p.get("assignment").and_then(Value::as_str).is_some() { text(p, "assignment") } else { text(p, "task") };
    let current = p.get("currentTool").and_then(Value::as_str).filter(|s| !s.is_empty()).map(|t| SubTool { tool: t.to_string(), args: text(p, "currentToolArgs"), error: false, end_ms: 0 });
    Subagent {
        id: text(p, "id"),
        agent: text(p, "agent"),
        model: p.get("resolvedModel").or(p.get("modelRole")).and_then(Value::as_str).unwrap_or("").to_string(),
        status: sub_status(&text(p, "status")),
        task: task.trim_start_matches("Complete assignment thoroughly:").trim().to_string(),
        current,
        tools: p
            .get("recentTools")
            .and_then(Value::as_array)
            .map(|a| {
                a.iter()
                    .map(|t| SubTool { tool: text(t, "tool"), args: text(t, "args"), error: t.get("isError").and_then(Value::as_bool).unwrap_or(false), end_ms: num(t, "endMs") as u64 })
                    .collect()
            })
            .unwrap_or_default(),
        output: p.get("recentOutput").and_then(Value::as_array).map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect()).unwrap_or_default(),
        tool_count: num(p, "toolCount") as u32,
        requests: num(p, "requests") as u32,
        tokens: num(p, "tokens") as u64,
        cost: num(p, "cost"),
        duration_ms: num(p, "durationMs") as u64,
        context_tokens: num(p, "contextTokens") as u64,
        context_window: num(p, "contextWindow") as u64,
    }
}

fn subagent_from_job(j: &Value) -> Subagent {
    Subagent {
        id: text(j, "id"),
        model: text(j, "resolvedModel"),
        status: sub_status(&text(j, "status")),
        requests: num(j, "requests") as u32,
        cost: num(j, "cost"),
        duration_ms: num(j, "durationMs") as u64,
        context_tokens: num(j, "contextTokens") as u64,
        context_window: num(j, "contextWindow") as u64,
        ..Default::default()
    }
}

/// A tool's name the way omp spells it, so the labels and icons below work for other agents too:
/// Claude Code's "Bash", "Read", "WebFetch", "MultiEdit" → "bash", "read", "web_fetch", "edit".
fn tool_name(name: &str) -> &'static str {
    match name.to_ascii_lowercase().as_str() {
        "webfetch" => "web_fetch",
        "websearch" => "web_search",
        "multiedit" | "notebookedit" => "edit",
        // the rest by name; interned, as there are only a handful of tools
        other => {
            static SET: std::sync::OnceLock<Mutex<HashSet<&'static str>>> = std::sync::OnceLock::new();
            let mut set = SET.get_or_init(Default::default).lock().unwrap();
            match set.get(other) {
                Some(v) => v,
                None => {
                    let v: &'static str = Box::leak(other.to_string().into_boxed_str());
                    set.insert(v);
                    v
                }
            }
        }
    }
}

/// A readable one-line label for a tool call, from its name and input when the agent's own
/// title is terse ("edit"), noisy ("read: x") or multi-line (a whole script).
fn tool_label(name: Option<&str>, title: &str, input: Option<&Value>) -> String {
    let arg = |k: &str| input.and_then(|i| i.get(k)).and_then(Value::as_str).map(str::trim).filter(|s| !s.is_empty());
    let file = |p: &str| p.trim_start_matches("local://").to_string();
    let first_line = title.lines().next().unwrap_or("").trim();
    let label = match name {
        Some("read") => arg("path").or(arg("file_path")).map(|p| format!("Read {}", file(p))),
        Some("write") => arg("path").or(arg("file_path")).map(|p| format!("Write {}", file(p))),
        Some("edit") => arg("path").or(arg("file_path")).or_else(|| arg("input").and_then(|s| s.strip_prefix('[')).and_then(|s| s.split(['#', ']']).next())).map(|p| format!("Edit {}", file(p))),
        Some("grep") => arg("pattern").map(|p| match arg("path") {
            Some(path) => format!("Grep `{p}` in {path}"),
            None => format!("Grep `{p}`"),
        }),
        Some("glob") => arg("path").or(arg("pattern")).map(|p| format!("Find {p}")),
        Some("bash") => arg("command").map(|c| format!("$ {}", c.lines().next().unwrap_or(c))),
        Some("eval") => {
            let lang = match arg("language") {
                Some("py" | "python") => "Python",
                Some("js" | "javascript" | "ts") => "JavaScript",
                Some(l) => l,
                None => "code",
            };
            Some(match arg("title") {
                Some(t) => format!("Run {lang}: {t}"),
                None => format!("Run {lang}"),
            })
        }
        Some("web_search") => arg("query").map(|q| format!("Search the web: {q}")),
        Some("fetch" | "web_fetch") => arg("url").map(|u| format!("Fetch {u}")),
        _ => None,
    };
    label.unwrap_or_else(|| first_line.chars().take(200).collect())
}

#[cfg(test)]
pub fn tool_name_for_test(name: &str) -> &'static str {
    tool_name(name)
}

#[cfg(test)]
pub fn tool_label_for_test(name: Option<&str>, title: &str, input: &Value) -> String {
    tool_label(name, title, Some(input))
}

fn tool_status(s: &str) -> ToolStatus {
    match s {
        "in_progress" => ToolStatus::Running,
        "completed" => ToolStatus::Done,
        "failed" => ToolStatus::Failed,
        _ => ToolStatus::Pending,
    }
}

/// Tool-call content as the feed's body markup ("✓ …" ok, "✗ …" errors, plain otherwise).
fn content_text(items: &[Value], cwd: &Path) -> String {
    let mut out: Vec<String> = vec![];
    for it in items {
        match it.get("type").and_then(Value::as_str) {
            Some("content") => {
                if let Some(t) = it.get("content").and_then(|c| c.get("text")).and_then(Value::as_str) {
                    out.push(t.trim_end().to_string());
                }
            }
            Some("diff") => {
                let path = it.get("path").and_then(Value::as_str).unwrap_or("");
                let shown = relative_to(Path::new(path), cwd);
                let old = it.get("oldText").and_then(Value::as_str).unwrap_or("");
                let new = it.get("newText").and_then(Value::as_str).unwrap_or("");
                let (add, del) = line_delta(old, new);
                out.push(format!("✓ {shown}  +{add} −{del}"));
            }
            Some("terminal") => out.push("(terminal output)".into()),
            _ => {}
        }
    }
    // some agents send the same output as more than one content item
    let mut seen = HashSet::new();
    out.retain(|s| seen.insert(s.clone()));
    out.join("\n")
}

/// `path` relative to `cwd` when it's inside it, even if one of them goes through a symlink
/// (on macOS /var is /private/var, and agents often report resolved paths).
fn relative_to(path: &Path, cwd: &Path) -> String {
    let canon = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let (p, c) = (canon(path), canon(cwd));
    [path.strip_prefix(cwd).ok(), path.strip_prefix(&c).ok(), p.strip_prefix(&c).ok()]
        .into_iter()
        .flatten()
        .next()
        .map(|r| r.display().to_string())
        .unwrap_or_else(|| path.display().to_string())
}

/// Rough added / removed line counts between two versions of a file.
fn line_delta(old: &str, new: &str) -> (usize, usize) {
    let mut count: HashMap<&str, i64> = HashMap::new();
    for l in old.lines() {
        *count.entry(l).or_default() += 1;
    }
    let mut add = 0;
    for l in new.lines() {
        let c = count.entry(l).or_default();
        if *c > 0 {
            *c -= 1;
        } else {
            add += 1;
        }
    }
    let del = count.values().filter(|c| **c > 0).map(|c| *c as usize).sum();
    (add, del)
}
