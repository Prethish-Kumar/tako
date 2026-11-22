//! Building a chat transcript from a harness's events: streamed text is appended to the reply
//! being written, tool calls become tool rows that update in place, permission requests become
//! cards, and a "Thinking" row trails the transcript while the agent is busy.

use super::harness::{AgentSession, Event, SubStatus, Subagent, ToolStatus};
use crate::data::{AgentRow, AgentStatus, Block, Step};
use std::collections::HashMap;

/// A chat with a real agent attached.
pub struct Live {
    /// `None` while the worktree is still being created, or after the agent exited.
    pub session: Option<Box<dyn AgentSession>>,
    /// Prompts typed before the session existed.
    pub pending: Vec<String>,
    /// The chat tab the agent writes into.
    pub tab: usize,
    /// The transcript; mirrored into the feed after every batch of events.
    pub blocks: Vec<Block>,
    /// Where each tool call's step is: (work block index, step index), by tool-call id.
    pub tools: HashMap<String, (usize, usize)>,
    /// The work row being added to (the last block of the transcript body).
    work: Option<usize>,
    /// The last step of the open work row is reasoning that's still streaming.
    thought_open: bool,
    /// The last block is reply text that's still streaming.
    pub text_open: bool,
    /// The event pump for this chat is running.
    pub pumping: bool,
    /// The agent's name, for messages like "omp stopped".
    pub agent: String,
    /// Every subagent this chat's agent started, with its full merged history.
    pub subagents: Vec<Subagent>,
    /// Subagent cards in the transcript: index → the subagents it shows.
    pub agent_cards: Vec<(usize, Vec<String>)>,
    /// Which tool call started each card, so repeat reports update it.
    card_calls: HashMap<String, usize>,
    /// The plan card of the current turn (later turns get their own).
    plan_card: Option<usize>,
    /// Context used / size and cost of the whole session.
    pub usage: Option<(u64, u64, Option<f64>)>,
    /// The agent's slash commands, as it last advertised them.
    pub commands: Vec<super::harness::Command>,
}

pub enum Signal {
    None,
    TurnEnd,
    Exited,
}

impl Live {
    pub fn new(tab: usize, blocks: Vec<Block>) -> Live {
        Live {
            session: None,
            pending: vec![],
            tab,
            blocks,
            tools: HashMap::new(),
            text_open: false,
            pumping: false,
            agent: "agent".into(),
            subagents: vec![],
            agent_cards: vec![],
            card_calls: HashMap::new(),
            plan_card: None,
            usage: None,
            commands: vec![],
            work: None,
            thought_open: false,
        }
    }

    /// Where new blocks go: before the trailing "Thinking" row.
    pub fn body_end(&self) -> usize {
        if self.blocks.last() == Some(&Block::Thinking) { self.blocks.len() - 1 } else { self.blocks.len() }
    }

    pub fn insert(&mut self, b: Block) -> usize {
        let i = self.body_end();
        self.blocks.insert(i, b);
        i
    }

    pub fn note(&mut self, text: &str) {
        self.close_work();
        self.text_open = false;
        self.insert(Block::Text(format!("_{}_", text.trim())));
    }

    /// Rebuild every subagent card from the merged subagent state.
    fn refresh_cards(&mut self) {
        for (i, ids) in &self.agent_cards {
            let rows = ids.iter().filter_map(|id| self.subagents.iter().find(|s| &s.id == id)).map(agent_row).collect();
            if let Some(b) = self.blocks.get_mut(*i) {
                *b = Block::Agents { rows };
            }
        }
    }

    /// Subagents still pending or running.
    pub fn running_subagents(&self) -> usize {
        self.subagents.iter().filter(|s| matches!(s.status, SubStatus::Pending | SubStatus::Running)).count()
    }

    fn now_ms() -> u64 {
        std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
    }

    /// The open work row, starting one if needed.
    fn work_row(&mut self) -> usize {
        if let Some(i) = self.work {
            return i;
        }
        self.text_open = false;
        let i = self.insert(Block::Work { steps: vec![], open: true, start_ms: Self::now_ms(), end_ms: 0 });
        self.work = Some(i);
        i
    }

    fn push_step(&mut self, step: Step) -> (usize, usize) {
        let w = self.work_row();
        match &mut self.blocks[w] {
            Block::Work { steps, .. } => {
                steps.push(step);
                (w, steps.len() - 1)
            }
            _ => (w, 0),
        }
    }

    /// Finish the open work row (a reply, card or note follows it, or the turn ended).
    fn close_work(&mut self) {
        self.thought_open = false;
        if let Some(i) = self.work.take() {
            if let Some(Block::Work { steps, open, end_ms, .. }) = self.blocks.get_mut(i) {
                *open = false;
                *end_ms = Self::now_ms();
                for s in steps.iter_mut() {
                    s.running = false;
                }
            }
        }
    }

    pub fn thinking(&mut self, on: bool) {
        // an open work row already shows that the agent is busy
        let on = on && self.work.is_none();
        let has = self.blocks.last() == Some(&Block::Thinking);
        if on && !has {
            self.blocks.push(Block::Thinking);
        } else if !on && has {
            self.blocks.pop();
        }
    }

    pub fn apply(&mut self, ev: Event) -> Signal {
        match ev {
            Event::Ready { agent } => self.agent = agent,
            Event::Thought(delta) => {
                let w = self.work_row();
                let appended = self.thought_open
                    && match &mut self.blocks[w] {
                        Block::Work { steps, .. } => match steps.last_mut() {
                            Some(s) if s.thought => {
                                s.body.push_str(&delta);
                                true
                            }
                            _ => false,
                        },
                        _ => false,
                    };
                if !appended {
                    self.push_step(Step { label: "Thinking".into(), body: delta, icon: "stars", running: false, error: false, thought: true });
                    self.thought_open = true;
                }
            }
            Event::Plan(entries) => {
                let items: Vec<(String, AgentStatus)> = entries
                    .into_iter()
                    .map(|(text, st)| {
                        let st = match st.as_str() {
                            "completed" | "done" => AgentStatus::Done,
                            "in_progress" | "running" => AgentStatus::Running,
                            _ => AgentStatus::Pending,
                        };
                        (text, st)
                    })
                    .collect();
                match self.plan_card {
                    Some(i) => self.blocks[i] = Block::Plan { items },
                    None => {
                        self.close_work();
                        self.text_open = false;
                        self.plan_card = Some(self.insert(Block::Plan { items }));
                    }
                }
            }
            Event::Usage { used, size, cost } => self.usage = Some((used, size, cost)),
            Event::Commands(c) => self.commands = c,
            Event::Subagents { call, spawned, agents } => {
                let ids: Vec<String> = agents.iter().map(|a| a.id.clone()).collect();
                for a in agents {
                    match self.subagents.iter_mut().find(|s| s.id == a.id) {
                        Some(s) => merge(s, a),
                        None => self.subagents.push(a),
                    }
                }
                if spawned {
                    match self.card_calls.get(&call) {
                        Some(&c) => {
                            for id in ids {
                                if !self.agent_cards[c].1.contains(&id) {
                                    self.agent_cards[c].1.push(id);
                                }
                            }
                        }
                        None => {
                            self.close_work();
                            self.text_open = false;
                            let i = self.insert(Block::Agents { rows: vec![] });
                            self.card_calls.insert(call, self.agent_cards.len());
                            self.agent_cards.push((i, ids));
                        }
                    }
                }
                self.refresh_cards();
            }
            Event::Text(delta) => {
                let end = self.body_end();
                let appended = self.text_open
                    && match end.checked_sub(1).and_then(|i| self.blocks.get_mut(i)) {
                        Some(Block::Text(s)) => {
                            s.push_str(&delta);
                            true
                        }
                        _ => false,
                    };
                if !appended {
                    self.close_work();
                    self.insert(Block::Text(delta));
                    self.text_open = true;
                }
            }
            Event::ToolStart { id, title, kind } => {
                self.thought_open = false;
                let at = self.push_step(Step { label: title, body: String::new(), icon: tool_icon(&kind), running: true, error: false, thought: false });
                self.tools.insert(id, at);
            }
            Event::ToolUpdate { id, title, status, output } => {
                let Some(&(w, k)) = self.tools.get(&id) else { return Signal::None };
                if let Some(Block::Work { steps, open, .. }) = self.blocks.get_mut(w) {
                    let open = *open;
                    if let Some(step) = steps.get_mut(k) {
                        if let Some(t) = title {
                            step.label = t;
                        }
                        if let Some(s) = status {
                            step.running = open && matches!(s, ToolStatus::Pending | ToolStatus::Running);
                            step.error = s == ToolStatus::Failed;
                        }
                        if let Some(o) = output {
                            step.body = o;
                        }
                    }
                }
            }
            Event::Permission { request, title, detail, options } => {
                self.close_work();
                self.text_open = false;
                let options = options.into_iter().map(|o| {
                    let allows = o.allows();
                    let name = if o.name.is_empty() { o.kind.replace('_', " ") } else { o.name };
                    (o.id, name, allows)
                });
                self.insert(Block::Ask { request, title, detail, options: options.collect(), answer: None });
            }
            Event::TurnEnd { reason } => {
                self.close_work();
                self.text_open = false;
                self.plan_card = None;
                self.tools.clear();
                for b in self.blocks.iter_mut() {
                    match b {
                        Block::Tool { running, .. } => *running = false,
                        Block::Ask { answer, .. } if answer.is_none() => *answer = Some("No answer — the turn ended".into()),
                        _ => {}
                    }
                }
                match reason.as_str() {
                    "cancelled" => self.note("Stopped."),
                    "refusal" => self.note("The agent declined to continue."),
                    "max_tokens" | "max_turn_requests" => self.note("The agent hit its limit for this turn."),
                    _ => {}
                }
                return Signal::TurnEnd;
            }
            Event::Error(m) => self.note(&m),
            Event::Exited { detail } => {
                let last = detail.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("").chars().take(240).collect::<String>();
                let agent = self.agent.clone();
                self.note(&if last.is_empty() { format!("{agent} stopped.") } else { format!("{agent} stopped: {last}") });
                return Signal::Exited;
            }
        }
        Signal::None
    }
}

pub fn tool_icon(kind: &str) -> &'static str {
    // the agent's tool name ("grep") or ACP's kind ("search")
    match kind {
        "read" => "file",
        "write" | "edit" | "delete" | "move" => "edit",
        "search" | "grep" | "glob" | "find" => "search",
        "fetch" | "web_search" | "web_fetch" => "globe",
        _ => "term",
    }
}

/// Fold a partial report into what we know about a subagent: newer status and numbers win,
/// tools and output lines accumulate (reports only carry the last few).
pub fn merge(s: &mut Subagent, u: Subagent) {
    s.status = u.status;
    for (dst, src) in [(&mut s.agent, u.agent), (&mut s.model, u.model), (&mut s.task, u.task)] {
        if !src.is_empty() {
            *dst = src;
        }
    }
    if u.current.is_some() || u.status != SubStatus::Running {
        s.current = u.current;
    }
    for t in u.tools {
        if !s.tools.iter().any(|x| x.tool == t.tool && x.args == t.args && x.end_ms == t.end_ms) {
            s.tools.push(t);
        }
    }
    s.tools.sort_by_key(|t| t.end_ms);
    if s.tools.len() > 300 {
        s.tools.drain(..s.tools.len() - 300);
    }
    for line in u.output {
        if !s.output.contains(&line) {
            s.output.push(line);
        }
    }
    if s.output.len() > 300 {
        s.output.drain(..s.output.len() - 300);
    }
    if u.tool_count > 0 {
        s.tool_count = u.tool_count;
    }
    if u.requests > 0 {
        s.requests = u.requests;
    }
    if u.tokens > 0 {
        s.tokens = u.tokens;
    }
    if u.cost > 0. {
        s.cost = u.cost;
    }
    if u.duration_ms > 0 {
        s.duration_ms = u.duration_ms;
    }
    if u.context_tokens > 0 {
        s.context_tokens = u.context_tokens;
        s.context_window = u.context_window.max(s.context_window);
    }
}

pub fn fmt_duration(ms: u64) -> String {
    let s = ms / 1000;
    if s < 60 { format!("{}.{}s", s, (ms % 1000) / 100) } else { format!("{}m {:02}s", s / 60, s % 60) }
}

pub fn fmt_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        format!("{:.1}M", n as f64 / 1e6)
    } else if n >= 1000 {
        format!("{:.1}K", n as f64 / 1e3)
    } else {
        n.to_string()
    }
}

pub fn fmt_cost(c: f64) -> String {
    if c < 0.01 { "<$0.01".into() } else { format!("${c:.2}") }
}

fn agent_row(s: &Subagent) -> AgentRow {
    let short_model = s.model.rsplit('/').next().unwrap_or(&s.model).split(':').next().unwrap_or("").to_string();
    let kind = [s.agent.clone(), short_model].into_iter().filter(|x| !x.is_empty()).collect::<Vec<_>>().join(" · ");
    let activity = match (&s.current, s.status) {
        (Some(c), SubStatus::Running) => format!("{} {}", c.tool, c.args),
        (_, SubStatus::Pending) => "Waiting to start".into(),
        (_, SubStatus::Running) => s.tools.last().map(|t| format!("{} {}", t.tool, t.args)).unwrap_or_else(|| "Starting".into()),
        _ => s.output.last().cloned().unwrap_or_default(),
    };
    let mut stats = vec![];
    if s.tool_count > 0 {
        stats.push(format!("{} tool{}", s.tool_count, if s.tool_count == 1 { "" } else { "s" }));
    }
    if s.cost > 0. {
        stats.push(fmt_cost(s.cost));
    }
    if s.duration_ms > 0 {
        stats.push(fmt_duration(s.duration_ms));
    }
    AgentRow {
        id: s.id.clone(),
        kind,
        status: match s.status {
            SubStatus::Pending => AgentStatus::Pending,
            SubStatus::Running => AgentStatus::Running,
            SubStatus::Done => AgentStatus::Done,
            SubStatus::Failed => AgentStatus::Failed,
        },
        activity: activity.trim().trim_start_matches("- ").chars().take(160).collect(),
        stats: stats.join(" · "),
    }
}
