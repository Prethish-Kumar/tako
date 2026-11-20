//! The app's data types: projects, chats (threads), transcript blocks and changed files.

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum PrState {
    Open,
    Merged,
    Draft,
    Closed,
}

#[derive(Clone, Debug)]
pub struct Thread {
    pub id: usize,
    pub title: String,
    pub repo: String,
    pub pr: u32,
    pub pr_state: PrState,
    pub branch: String,
    pub running: bool,
    pub unread: bool,
    /// minutes ago (for the "5m / 1h / 2d" stamp)
    pub ago_min: u32,
    /// The chat's real git worktree on disk. `None` for the built-in demo chats.
    pub path: Option<String>,
}

impl Thread {
    pub fn wt(&self) -> &str {
        self.branch.rsplit('/').next().unwrap_or(&self.branch)
    }
    /// Backed by a real worktree (and agent), not demo data.
    pub fn is_real(&self) -> bool {
        self.path.is_some()
    }
}

pub fn ago(min: u32) -> String {
    if min < 60 {
        format!("{}m", min.max(1))
    } else if min < 60 * 24 {
        format!("{}h", min / 60)
    } else {
        format!("{}d", min / (60 * 24))
    }
}

#[derive(Clone, Debug)]
pub struct Project {
    pub id: &'static str,
    pub name: &'static str,
    pub icon: &'static str,
    pub label: Option<&'static str>,
    /// The repository root on disk. `None` for the built-in demo projects.
    pub path: Option<String>,
}

pub struct Label {
    pub id: &'static str,
    pub name: &'static str,
    pub color: u32,
}
pub const LABELS: &[Label] = &[
    Label { id: "work", name: "Work", color: 0x7aa7e8 },
    Label { id: "oss", name: "Open source", color: 0x5fc48a },
    Label { id: "personal", name: "Personal", color: 0xe2b75a },
];

/// Transcript blocks. `body` uses a tiny markup: lines starting with "$ " are
/// commands, "✓" ok, "✗" errors; `text` supports `code` spans with backticks.
#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    User { text: String, steer: bool },
    Text(String),
    Tool { label: String, body: String, running: bool, icon: &'static str },
    Thinking,
    /// The agent asks for approval. `options` are (option id, label, allows);
    /// `answer` is the chosen label once answered.
    Ask { request: u64, title: String, detail: Option<String>, options: Vec<(String, String, bool)>, answer: Option<String> },
}

#[derive(Clone, Debug)]
pub struct Change {
    pub path: &'static str,
    pub add: u32,
    pub del: u32,
    pub st: &'static str, // M | A | D
}
