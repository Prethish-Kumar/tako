//! Building a chat transcript from a harness's events: streamed text is appended to the reply
//! being written, tool calls become tool rows that update in place, permission requests become
//! cards, and a "Thinking" row trails the transcript while the agent is busy.

use super::harness::{AgentSession, Event, ToolStatus};
use crate::data::Block;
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
    /// Transcript index of each tool call, by the agent's tool-call id.
    pub tools: HashMap<String, usize>,
    /// The last block is reply text that's still streaming.
    pub text_open: bool,
    /// The event pump for this chat is running.
    pub pumping: bool,
    /// The agent's name, for messages like "omp stopped".
    pub agent: String,
}

pub enum Signal {
    None,
    TurnEnd,
    Exited,
}

impl Live {
    pub fn new(tab: usize, blocks: Vec<Block>) -> Live {
        Live { session: None, pending: vec![], tab, blocks, tools: HashMap::new(), text_open: false, pumping: false, agent: "agent".into() }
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
        self.text_open = false;
        self.insert(Block::Text(format!("_{}_", text.trim())));
    }

    pub fn thinking(&mut self, on: bool) {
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
            Event::Thought(_) => {} // the "Thinking" row already says so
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
                    self.insert(Block::Text(delta));
                    self.text_open = true;
                }
            }
            Event::ToolStart { id, title, kind } => {
                self.text_open = false;
                let i = self.insert(Block::Tool { label: title, body: String::new(), running: true, icon: tool_icon(&kind) });
                self.tools.insert(id, i);
            }
            Event::ToolUpdate { id, title, status, output } => {
                if let Some(Block::Tool { label, body, running, .. }) = self.tools.get(&id).and_then(|&i| self.blocks.get_mut(i)) {
                    if let Some(t) = title {
                        *label = t;
                    }
                    if let Some(s) = status {
                        *running = matches!(s, ToolStatus::Pending | ToolStatus::Running);
                        if s == ToolStatus::Failed && output.is_none() && body.is_empty() {
                            *body = "✗ failed".into();
                        }
                    }
                    if let Some(o) = output {
                        *body = o;
                    }
                }
            }
            Event::Permission { request, title, detail, options } => {
                self.text_open = false;
                let options = options.into_iter().map(|o| {
                    let allows = o.allows();
                    let name = if o.name.is_empty() { o.kind.replace('_', " ") } else { o.name };
                    (o.id, name, allows)
                });
                self.insert(Block::Ask { request, title, detail, options: options.collect(), answer: None });
            }
            Event::TurnEnd { reason } => {
                self.text_open = false;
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

fn tool_icon(kind: &str) -> &'static str {
    match kind {
        "read" => "file",
        "edit" | "delete" | "move" => "edit",
        "search" => "search",
        "fetch" => "globe",
        _ => "term",
    }
}
