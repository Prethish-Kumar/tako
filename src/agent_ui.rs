//! Glue between the agent core (`crate::agent`, UI-free) and the app:
//!
//! - real chats: a prompt from Home on a real project creates a worktree, starts the agent in
//!   it, and streams the agent's events into the feed;
//! - the source-control panel for real chats (git status / stage / commit / push / PR);
//! - adding projects from disk (open a folder, clone, or `git init`).
//!
//! Demo projects and chats (no path on disk) keep their scripted behaviour.

use crate::{
    agent::{
        env, git,
        feed::{Live, Signal},
        harness::{self, Access, SessionConfig},
        workspace,
    },
    app::{TakoApp, View},
    chat::Setup,
    data::{Block, Change, PrState, Project, Thread},
    right::Mode,
    ui::Tween,
};
use gpui_kit::*;
// gpui_kit exports anyhow's one-parameter `Result`; these are plain two-parameter ones.
use std::result::Result;
use std::{
    collections::{HashMap, HashSet},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        mpsc::{self, TryRecvError},
    },
    time::{Duration, Instant},
};

/// Paths and status letters as `&'static str`, which the source-control panel keys on.
/// Interned, so refreshing the same files doesn't keep allocating.
fn intern(s: &str) -> &'static str {
    static SET: OnceLock<Mutex<HashSet<&'static str>>> = OnceLock::new();
    let mut set = SET.get_or_init(Default::default).lock().unwrap();
    if let Some(v) = set.get(s) {
        return *v;
    }
    let v: &'static str = Box::leak(s.to_string().into_boxed_str());
    set.insert(v);
    v
}

/// Git state of a real chat's worktree, for the right panel.
pub struct RealGit {
    pub changes: Vec<Change>,
    /// Every file in the worktree, for the Files view.
    pub files: Vec<String>,
    pub pr_url: Option<String>,
    pub at: Instant,
    pub loading: bool,
}

/// A git action from the right panel.
pub enum GitOp {
    Stage(Vec<&'static str>),
    Unstage(Vec<&'static str>),
    Discard(Vec<&'static str>),
    StageAll,
    UnstageAll,
    Commit { message: String, then: Mode },
    CreatePr,
}

/// Where a new project comes from.
pub enum ProjectSource {
    /// A repository already on disk.
    Folder(String),
    /// A URL or `owner/repo`, cloned into ~/code.
    Clone(String),
    /// A new, empty repository at ~/code/<name>.
    New(String),
}

enum SetupMsg {
    Step(workspace::Step),
    Done(Result<workspace::Worktree, String>),
}

impl TakoApp {
    /// The worktree folder of a real chat (`None` for demo chats and while it's being created).
    pub fn wt_path(&self, id: usize) -> Option<PathBuf> {
        self.threads.iter().find(|t| t.id == id).and_then(|t| t.path.clone()).filter(|p| !p.is_empty()).map(PathBuf::from)
    }

    fn session_config(&self, cwd: PathBuf) -> SessionConfig {
        // empty: omp's own default
        let model = Some(self.ctx.model.clone()).filter(|m| !m.is_empty());
        SessionConfig { cwd, model, effort: Some(self.ctx.effort.to_string()), access: Access::from_id(self.ctx.access) }
    }

    /// Mirror a live chat's transcript into the feed and its running state into the sidebar.
    fn sync_live(&mut self, id: usize) {
        let Some(l) = self.chat.live.get(&id) else { return };
        let (tab, blocks) = (l.tab, l.blocks.clone());
        let running = crate::data::busy(&blocks);
        self.chat.set_transcript((id, tab), blocks);
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == id) {
            t.running = running;
        }
    }

    /// A prompt from Home on a real project: new chat → new worktree → agent.
    pub fn start_real_chat(&mut self, repo_root: String, text: String, window: &mut Window, cx: &mut Context<Self>) {
        let _ = window;
        let project = self.ctx.project.clone();
        let id = self.threads.iter().map(|t| t.id).max().unwrap_or(0) + 1;
        // the worktree and branch get a random name; the chat is titled by its first message
        let name = workspace::random_name();
        self.threads.insert(
            0,
            Thread {
                id,
                title: text.chars().take(40).collect(),
                repo: project.clone(),
                pr: 0,
                pr_state: PrState::Draft,
                branch: format!("{}/{name}", workspace::slug(&project, 24)),
                running: true,
                unread: false,
                ago_min: 0,
                // "" = real, worktree on its way
                path: Some(String::new()),
            },
        );
        let blocks = vec![Block::User { text: text.clone(), steer: false }, Block::Thinking];
        let mut live = Live::new(0, vec![]);
        live.pending.push(text.clone());
        self.chat.live.insert(id, live);
        self.chat.setup.insert(id, Setup { start: Instant::now(), label: Some("Creating worktree".into()), done: None });
        self.chat.set_transcript((id, 0), vec![]);
        self.active = id;
        self.view = View::Chats;
        let threads = self.threads.clone();
        self.chat.load(&threads, id);
        if let Some(l) = self.chat.live.get_mut(&id) {
            l.blocks = blocks;
        }
        self.sync_live(id);

        let (tx, rx) = mpsc::channel::<SetupMsg>();
        std::thread::spawn(move || {
            let res = workspace::open_repo(Path::new(&repo_root)).and_then(|repo| {
                workspace::create_worktree(&repo, &project, &name, |s| {
                    let _ = tx.send(SetupMsg::Step(s));
                })
            });
            let _ = tx.send(SetupMsg::Done(res));
        });
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(50)).await;
                let mut msgs = vec![];
                let mut gone = false;
                loop {
                    match rx.try_recv() {
                        Ok(m) => msgs.push(m),
                        Err(TryRecvError::Empty) => break,
                        Err(TryRecvError::Disconnected) => {
                            gone = true;
                            break;
                        }
                    }
                }
                if msgs.is_empty() && !gone {
                    continue;
                }
                let finished = this
                    .update(cx, |this, cx| {
                        let mut finished = false;
                        for m in msgs {
                            finished |= this.on_setup(id, m, cx);
                        }
                        if gone && !finished {
                            finished = this.on_setup(id, SetupMsg::Done(Err("worktree setup stopped unexpectedly".into())), cx);
                        }
                        cx.notify();
                        finished
                    })
                    .unwrap_or(true);
                if finished {
                    break;
                }
            }
        })
        .detach();
        cx.notify();
    }

    /// Progress from the worktree thread. Returns true once setup is over.
    fn on_setup(&mut self, id: usize, msg: SetupMsg, cx: &mut Context<Self>) -> bool {
        match msg {
            SetupMsg::Step(step) => {
                let agent = harness::first_available().map(|h| h.name()).unwrap_or("agent");
                if let Some(s) = self.chat.setup.get_mut(&id) {
                    s.label = Some(match step {
                        workspace::Step::Fetching(base) => format!("Fetching {base}"),
                        workspace::Step::CreatingWorktree => "Creating worktree".into(),
                        workspace::Step::Ready => format!("Starting {agent}"),
                    });
                }
                false
            }
            SetupMsg::Done(Ok(wt)) => {
                let Some(t) = self.threads.iter_mut().find(|t| t.id == id) else {
                    // the chat was deleted while its worktree was being made
                    self.remove_worktrees(None, vec![(None, wt.path, wt.branch)], cx);
                    return true;
                };
                t.path = Some(wt.path.display().to_string());
                t.branch = wt.branch.clone();
                if let Some(s) = self.chat.setup.get_mut(&id) {
                    s.done = Some(Instant::now());
                }
                self.start_session(id, cx);
                self.refresh_git(id, cx);
                true
            }
            SetupMsg::Done(Err(e)) => {
                self.chat.setup.remove(&id);
                if let Some(l) = self.chat.live.get_mut(&id) {
                    l.pending.clear();
                    l.thinking(false);
                    l.note(&format!("Couldn't create the worktree: {e}"));
                }
                self.sync_live(id);
                true
            }
        }
    }

    /// Delete chats: stop their agents, take them out of the sidebar, and remove each real chat's
    /// worktree (and its branch, unless that has commits nowhere else) in the background.
    pub fn delete_threads(&mut self, ids: Vec<usize>, cx: &mut Context<Self>) {
        let gone = self.take_threads(&ids, cx);
        if gone.is_empty() {
            return;
        }
        let mut jobs = vec![];
        for t in &gone {
            // dropping the session stops the agent
            self.chat.live.remove(&t.id);
            self.chat.setup.remove(&t.id);
            self.right.real.remove(&t.id);
            if let Some(p) = t.path.clone().filter(|p| !p.is_empty()) {
                let root = self.projects.iter().find(|p| p.id == t.repo).and_then(|p| p.path.clone()).map(PathBuf::from);
                jobs.push((root, PathBuf::from(p), t.branch.clone()));
            }
        }
        let what = match gone.as_slice() {
            [t] => format!("“{}”", t.title),
            many => format!("{} chats", many.len()),
        };
        if jobs.is_empty() {
            self.notice(format!("Deleted {what}"), cx);
        } else {
            self.notice(format!("Deleting {what}…"), cx);
            self.remove_worktrees(Some(what), jobs, cx);
        }
    }

    /// A message in the sidebar's snack bar when the sidebar is on screen (deleting the last chat
    /// leaves Chats for Home, which has none), else as a toast.
    fn notice(&mut self, msg: String, cx: &mut Context<Self>) {
        if self.view == View::Chats && self.sidebar_open {
            self.show_snack(msg, false, cx);
        } else {
            self.toast(msg, cx);
        }
    }

    /// Remove worktrees `(main checkout if known, path, branch)` in the background, then say how it
    /// went for `what` ("“Fix login”"); `None` reports only failures.
    fn remove_worktrees(&mut self, what: Option<String>, jobs: Vec<(Option<PathBuf>, PathBuf, String)>, cx: &mut Context<Self>) {
        let (many, report) = (jobs.len() > 1, what.is_some());
        cx.spawn(async move |this, cx| {
            let results: Vec<(String, Result<bool, String>)> = cx
                .background_executor()
                .spawn(async move {
                    jobs.into_iter()
                        .map(|(root, path, branch)| {
                            // the worktree knows its repository; if its folder is gone, the project does
                            let root = workspace::repo_of_worktree(&path).or_else(|e| root.ok_or(e));
                            let res = root.and_then(|root| workspace::remove_worktree(&root, &path, &branch));
                            (branch, res)
                        })
                        .collect()
                })
                .await;
            this.update(cx, |this, cx| {
                let failed: Vec<&String> = results.iter().filter_map(|(_, r)| r.as_ref().err()).collect();
                let kept: Vec<&str> = results.iter().filter(|(_, r)| matches!(r, Ok(false))).map(|(b, _)| b.as_str()).collect();
                let what = what.as_deref().unwrap_or("the chat");
                let msg = if let Some(e) = failed.first() {
                    format!("Couldn't remove the worktree of {what}: {e}")
                } else if kept.len() == 1 {
                    format!("Kept branch {}: unpushed commits", kept[0])
                } else if !kept.is_empty() {
                    format!("Kept {} branches with unpushed commits", kept.len())
                } else {
                    format!("Deleted {what} and {} worktree{}", if many { "their" } else { "its" }, if many { "s" } else { "" })
                };
                if report || !failed.is_empty() {
                    this.notice(msg, cx);
                }
            })
            .ok();
        })
        .detach();
    }

    /// Start the agent in a real chat's worktree and send whatever was typed meanwhile.
    fn start_session(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(cwd) = self.wt_path(id) else { return };
        let cfg = self.session_config(cwd);
        let tab = self.chat.on_screen().1;
        let Some(l) = self.chat.live.get_mut(&id) else { return };
        match harness::first_available() {
            None => {
                l.pending.clear();
                l.thinking(false);
                let hint = harness::registry().first().map(|h| h.install_hint()).unwrap_or("");
                l.note(&format!("No coding agent found. {hint}"));
            }
            Some(h) => match h.start(&cfg) {
                Ok(mut s) => {
                    for p in l.pending.drain(..) {
                        s.prompt(&p);
                    }
                    l.agent = h.name().to_string();
                    l.session = Some(s);
                    l.thinking(true);
                    if l.blocks.len() <= 1 {
                        l.tab = tab;
                    }
                }
                Err(e) => {
                    l.pending.clear();
                    l.thinking(false);
                    l.note(&e);
                }
            },
        }
        self.sync_live(id);
        self.ensure_pump(id, cx);
    }

    fn ensure_pump(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(l) = self.chat.live.get_mut(&id) else { return };
        if l.pumping || l.session.is_none() {
            return;
        }
        l.pumping = true;
        cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(Duration::from_millis(33)).await;
                let keep = this.update(cx, |this, cx| this.pump_agent(id, cx)).unwrap_or(false);
                if !keep {
                    break;
                }
            }
        })
        .detach();
    }

    /// Apply the agent's new events to its chat. Returns false when there's nothing left to pump.
    fn pump_agent(&mut self, id: usize, cx: &mut Context<Self>) -> bool {
        let Some(l) = self.chat.live.get_mut(&id) else { return false };
        if l.session.is_none() {
            l.pumping = false;
            return false;
        }
        let (events, busy) = match l.session.as_mut() {
            Some(s) => (s.poll(), s.busy()),
            None => (vec![], false),
        };
        if events.is_empty() {
            return true;
        }
        let (mut ended, mut exited) = (false, false);
        for ev in events {
            match l.apply(ev) {
                Signal::TurnEnd => ended = true,
                Signal::Exited => exited = true,
                Signal::None => {}
            }
        }
        if !l.commands.is_empty() && l.commands != self.chat.commands {
            self.chat.commands = l.commands.clone();
        }
        if exited {
            l.session = None;
            l.pumping = false;
            l.thinking(false);
        } else {
            l.thinking(busy);
        }
        self.sync_live(id);
        let on_screen = self.view == View::Chats && self.chat.on_screen().0 == id;
        if ended && !on_screen {
            if let Some(t) = self.threads.iter_mut().find(|t| t.id == id) {
                t.unread = true;
            }
        }
        if ended || exited {
            self.refresh_git(id, cx);
        }
        cx.notify();
        !exited
    }

    /// A message typed into a real chat.
    pub fn send_real(&mut self, id: usize, text: String, cx: &mut Context<Self>) {
        let tab = self.chat.on_screen().1;
        if !self.chat.live.contains_key(&id) {
            // first message since launch: carry on from what's on screen
            let shown = self.chat.shown_blocks();
            self.chat.live.insert(id, Live::new(tab, shown));
        }
        let has_path = self.wt_path(id).is_some();
        let setting_up = self.chat.setup.get(&id).is_some_and(|s| s.done.is_none());
        let Some(l) = self.chat.live.get_mut(&id) else { return };
        let busy = l.session.as_ref().is_some_and(|s| s.busy());
        l.text_open = false;
        l.insert(Block::User { text: text.clone(), steer: busy });
        match l.session.as_mut() {
            Some(s) => {
                s.prompt(&text);
                l.thinking(true);
            }
            None if setting_up => {
                l.pending.push(text);
                l.thinking(true);
            }
            None if has_path => {
                l.pending.push(text);
                self.start_session(id, cx);
            }
            None => l.note("This chat has no worktree, so there's nothing for an agent to work in. Start a new chat from Home."),
        }
        self.sync_live(id);
        cx.notify();
    }

    /// Stop button on a real chat. Returns false for demo chats.
    pub fn cancel_real(&mut self, id: usize, cx: &mut Context<Self>) -> bool {
        let Some(l) = self.chat.live.get_mut(&id) else { return false };
        if let Some(s) = l.session.as_mut() {
            s.cancel(); // the agent answers with TurnEnd { cancelled }
        } else {
            l.pending.clear();
            l.thinking(false);
            l.note("Stopped.");
            self.sync_live(id);
        }
        cx.notify();
        true
    }

    /// A button on a permission card.
    pub fn answer_ask(&mut self, request: u64, option: &str, label: &str, cx: &mut Context<Self>) {
        let id = self.active;
        let Some(l) = self.chat.live.get_mut(&id) else { return };
        if let Some(s) = l.session.as_mut() {
            s.answer(request, Some(option));
        }
        for b in l.blocks.iter_mut() {
            if let Block::Ask { request: r, answer, .. } = b {
                if *r == request && answer.is_none() {
                    *answer = Some(label.to_string());
                }
            }
        }
        self.sync_live(id);
        cx.notify();
    }

    // ── source control ──────────────────────────────────────────────────────────────────

    /// Re-read git status, ahead count and the PR for a real chat (in the background).
    pub fn refresh_git(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(dir) = self.wt_path(id) else { return };
        let entry = self.right.real.entry(id).or_insert_with(|| RealGit { changes: vec![], files: vec![], pr_url: None, at: Instant::now(), loading: false });
        if entry.loading {
            return;
        }
        entry.loading = true;
        cx.spawn(async move |this, cx| {
            let (status, files, ahead, pr) = cx
                .background_executor()
                .spawn(async move {
                    let status = git::status(&dir);
                    let files = git::files(&dir);
                    let ahead = git::ahead(&dir);
                    let pr = if git::gh_available() { git::pr_view(&dir).ok().flatten() } else { None };
                    (status, files, ahead, pr)
                })
                .await;
            this.update(cx, |this, cx| {
                this.apply_git(id, status, files, ahead, pr);
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn apply_git(&mut self, id: usize, status: Result<Vec<git::FileChange>, String>, files: Vec<String>, ahead: u32, pr: Option<git::Pr>) {
        let changed = status.unwrap_or_default();
        let changes: Vec<Change> = changed
            .iter()
            .map(|f| Change { path: intern(&f.path), add: f.add, del: f.del, st: match f.status { 'A' => "A", 'D' => "D", _ => "M" } })
            .collect();
        let staged: HashSet<&'static str> = changed.iter().filter(|f| f.staged).map(|f| intern(&f.path)).collect();
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == id) {
            match &pr {
                Some(p) => {
                    t.pr = p.number;
                    t.pr_state = match p.state.as_str() {
                        "MERGED" => PrState::Merged,
                        "CLOSED" => PrState::Closed,
                        _ => PrState::Open,
                    };
                }
                // "Draft" is what the panel shows as "Create PR"
                None => t.pr_state = PrState::Draft,
            }
        }
        let st = self.right.scm.entry(id).or_default();
        st.staged = staged;
        st.done.clear();
        st.ahead = ahead;
        self.right.real.insert(id, RealGit { changes, files, pr_url: pr.map(|p| p.url), at: Instant::now(), loading: false });
    }

    /// Called while the right panel shows a real chat: re-reads git every few seconds so edits
    /// made by the agent (or anyone else) show up.
    pub fn maybe_refresh_git(&mut self, cx: &mut Context<Self>) {
        let id = self.active;
        if self.wt_path(id).is_none() {
            return;
        }
        let stale = self.right.real.get(&id).is_none_or(|r| !r.loading && r.at.elapsed() > Duration::from_secs(4));
        if stale {
            self.refresh_git(id, cx);
        }
    }

    /// The changed files of the active real chat (minus ones being discarded).
    pub fn real_changes(&self) -> Option<Vec<Change>> {
        let id = self.active;
        self.wt_path(id)?;
        let done = self.right.scm.get(&id).map(|s| s.done.clone()).unwrap_or_default();
        Some(self.right.real.get(&id).map(|r| r.changes.iter().filter(|c| !done.contains(c.path)).cloned().collect()).unwrap_or_default())
    }

    /// Run a git action for the active real chat. Returns false for demo chats, which keep their
    /// scripted behaviour.
    pub fn real_op(&mut self, op: GitOp, cx: &mut Context<Self>) -> bool {
        let id = self.active;
        let Some(dir) = self.wt_path(id) else { return false };
        // optimistic: show the result right away; the refresh afterwards corrects it
        let all: Vec<&'static str> = self.right.real.get(&id).map(|r| r.changes.iter().map(|c| c.path).collect()).unwrap_or_default();
        {
            let st = self.right.scm.entry(id).or_default();
            match &op {
                GitOp::Stage(ps) => st.staged.extend(ps.iter().copied()),
                GitOp::Unstage(ps) => ps.iter().for_each(|p| {
                    st.staged.remove(p);
                }),
                GitOp::StageAll => st.staged.extend(all.iter().copied()),
                GitOp::UnstageAll => st.staged.clear(),
                GitOp::Discard(ps) => st.done.extend(ps.iter().copied()),
                GitOp::Commit { .. } | GitOp::CreatePr => {}
            }
        }
        if let (GitOp::Discard(ps), Some(r)) = (&op, self.right.real.get_mut(&id)) {
            r.changes.retain(|c| !ps.contains(&c.path));
        }
        let pr_url = self.right.real.get(&id).and_then(|r| r.pr_url.clone());
        if let GitOp::CreatePr = op {
            if let Some(url) = pr_url {
                cx.open_url(&url);
                return true;
            }
            self.toast("Pushing and opening a pull request…", cx);
        }
        // busy until the action and the refresh after it are done
        if let Some(r) = self.right.real.get_mut(&id) {
            r.loading = true;
        }
        cx.spawn(async move |this, cx| {
            let res: Result<Option<String>, String> = cx
                .background_executor()
                .spawn(async move {
                    let paths = |ps: &[&str]| ps.iter().map(|p| p.to_string()).collect::<Vec<_>>();
                    match op {
                        GitOp::Stage(ps) => git::stage(&dir, &ps).map(|_| None),
                        GitOp::Unstage(ps) => git::unstage(&dir, &ps).map(|_| None),
                        GitOp::Discard(ps) => paths(&ps).iter().try_for_each(|p| git::discard(&dir, p)).map(|_| None),
                        GitOp::StageAll => git::stage_all(&dir).map(|_| None),
                        GitOp::UnstageAll => git::unstage_all(&dir).map(|_| None),
                        GitOp::Commit { message, then } => {
                            let sha = git::commit(&dir, &message)?;
                            match then {
                                Mode::Commit => Ok(Some(format!("Committed {sha}"))),
                                Mode::Push => git::push(&dir).map(|_| Some(format!("Committed {sha} and pushed"))),
                                Mode::Pr => git::pr_create(&dir, false).map(|pr| Some(format!("Opened pull request #{}", pr.number))),
                            }
                        }
                        GitOp::CreatePr => git::pr_create(&dir, false).map(|pr| Some(format!("Opened pull request #{}", pr.number))),
                    }
                })
                .await;
            this.update(cx, |this, cx| {
                match res {
                    Ok(Some(msg)) => this.toast(msg, cx),
                    Ok(None) => {}
                    Err(e) => this.toast(e, cx),
                }
                if let Some(r) = this.right.real.get_mut(&id) {
                    r.loading = false;
                }
                this.refresh_git(id, cx);
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
        true
    }

    /// A first-draft commit message for a real chat's staged files.
    pub fn real_commit_message(&self) -> Option<String> {
        let id = self.active;
        self.wt_path(id)?;
        let st = self.right.scm.get(&id)?;
        let mut files: Vec<&str> = st.staged.iter().map(|p| p.rsplit('/').next().unwrap_or(p)).collect();
        files.sort();
        Some(match files.len() {
            0 => return None,
            1 => format!("Update {}", files[0]),
            2 => format!("Update {} and {}", files[0], files[1]),
            n => format!("Update {}, {} and {} more", files[0], files[1], n - 2),
        })
    }

    // ── projects ────────────────────────────────────────────────────────────────────────

    /// Add a real project (opening, cloning or creating its repository in the background).
    pub fn add_real_project(&mut self, name: String, icon: &'static str, label: Option<&'static str>, src: ProjectSource, cx: &mut Context<Self>) {
        match &src {
            ProjectSource::Folder(_) => {}
            ProjectSource::Clone(u) => self.toast(format!("Cloning {}…", u.trim()), cx),
            ProjectSource::New(n) => self.toast(format!("Creating ~/code/{n}…"), cx),
        }
        cx.spawn(async move |this, cx| {
            let res = cx
                .background_executor()
                .spawn(async move {
                    match src {
                        ProjectSource::Folder(p) => workspace::open_repo(&env::expand_tilde(&p)),
                        ProjectSource::Clone(u) => workspace::clone_repo(&u),
                        ProjectSource::New(n) => workspace::init_repo(&workspace::code_dir().join(n)),
                    }
                })
                .await;
            this.update(cx, |this, cx| match res {
                Ok(repo) => this.insert_project(name, icon, label, repo, cx),
                Err(e) => this.toast(e, cx),
            })
            .ok();
        })
        .detach();
    }

    fn insert_project(&mut self, name: String, icon: &'static str, label: Option<&'static str>, repo: workspace::Repo, cx: &mut Context<Self>) {
        let root = repo.root.display().to_string();
        if let Some(p) = self.projects.iter().find(|p| p.path.as_deref() == Some(root.as_str())) {
            let (id, n) = (p.id.to_string(), p.name);
            self.ctx.project = id;
            self.toast(format!("{n} is already a project"), cx);
            return;
        }
        let mut id = name.clone();
        let mut i = 2;
        while self.projects.iter().any(|p| p.id == id) {
            id = format!("{name}-{i}");
            i += 1;
        }
        let leak = |s: String| -> &'static str { Box::leak(s.into_boxed_str()) };
        self.projects.insert(0, Project { id: leak(id.clone()), name: leak(name.clone()), icon, label, path: Some(root) });
        self.sidebar.collapsed.remove(&id);
        self.sidebar.flash = Some((id.clone(), Tween::new(1600.)));
        self.ctx.project = id;
        self.ctx.branch = repo.default_branch;
        self.toast(format!("Added {name} · {}", env::tildify(&repo.root)), cx);
        cx.notify();
    }

    /// The native folder picker, for the "Open a folder" field.
    pub fn pick_project_folder(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let rx = cx.prompt_for_paths(PathPromptOptions { files: false, directories: true, multiple: false, prompt: Some("Add project".into()) });
        cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = rx.await else { return };
            let Some(p) = paths.into_iter().next() else { return };
            let shown = env::tildify(&p);
            this.update_in(cx, |this, window, cx| {
                if let Some(n) = &this.sidebar.np {
                    n.path.update(cx, |s, cx| s.set_value(shown, window, cx));
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }
}

impl TakoApp {
    /// Nothing is in flight for the active real chat: no worktree being made, no agent turn,
    /// no git action or refresh. (`untilidle` in TAKO_ACT scripts waits for this.)
    pub fn agent_idle(&self) -> bool {
        let id = self.active;
        let running = self.threads.iter().find(|t| t.id == id).is_some_and(|t| t.running);
        let setting_up = self.chat.setup.get(&id).is_some_and(|s| s.done.is_none());
        let busy = self.chat.live.get(&id).is_some_and(|l| !l.pending.is_empty() || l.session.as_ref().is_some_and(|s| s.busy()));
        let git = self.right.real.get(&id).is_some_and(|r| r.loading);
        !running && !setting_up && !busy && !git
    }

    fn dump_agent(&self, label: &str) {
        let id = self.active;
        let Some(t) = self.threads.iter().find(|t| t.id == id) else { return };
        eprintln!(
            "AGENT {label}: view={:?} project={} thread={id} real={} path={:?} branch={} running={} pr=#{} {:?}",
            self.view,
            self.ctx.project,
            t.is_real(),
            t.path,
            t.branch,
            t.running,
            t.pr,
            t.pr_state
        );
        for p in self.projects.iter().filter(|p| p.path.is_some()) {
            eprintln!("  project {} → {}", p.id, p.path.as_deref().unwrap_or(""));
        }
        let blocks = self.chat.live.get(&id).map(|l| l.blocks.clone()).unwrap_or_else(|| self.chat.shown_blocks());
        for b in &blocks {
            let line = match b {
                Block::User { text, .. } => format!("user: {text}"),
                Block::Text(s) => format!("text: {s}"),
                Block::Tool { label, body, running, .. } => format!("tool{}: {label} | {}", if *running { " (running)" } else { "" }, body.lines().last().unwrap_or("")),
                Block::Thinking => "thinking…".into(),
                Block::Work { steps, open, .. } => format!(
                    "work{}: {}",
                    if *open { " (open)" } else { "" },
                    steps.iter().map(|s| format!("{}{}{}", if s.running { "…" } else { "" }, s.label, if s.error { " ✗" } else { "" })).collect::<Vec<_>>().join(" ; ")
                ),
                Block::Plan { items } => format!("plan: {}", items.iter().map(|(t, s)| format!("[{s:?}] {t}")).collect::<Vec<_>>().join(" ; ")),
                Block::Agents { rows } => format!("agents: {}", rows.iter().map(|r| format!("{} {:?} {} | {}", r.id, r.status, r.stats, r.activity)).collect::<Vec<_>>().join(" ; ")),
                Block::Ask { title, answer, .. } => format!("ask: {title} → {answer:?}"),
            };
            eprintln!("  {}", line.replace('\n', " ⏎ ").chars().take(200).collect::<String>());
        }
        if let Some(r) = self.right.real.get(&id) {
            let staged = self.right.scm.get(&id).map(|s| s.staged.len()).unwrap_or(0);
            let files: Vec<String> = r.changes.iter().map(|c| format!("{} {} +{} -{}", c.st, c.path, c.add, c.del)).collect();
            eprintln!("  git: {} changed, {staged} staged, ahead {}: {files:?} pr_url={:?}", r.changes.len(), self.right.scm.get(&id).map(|s| s.ahead).unwrap_or(0), r.pr_url);
        }
    }
}

/// Scripted actions for real projects and agents (TAKO_ACT "key:value"), used by
/// scripts/verify-app.sh to drive the app end to end without a window:
/// `addproject:<folder>`, `access:full|ask|read`, `gitop:stageall`, `gitop:commit:<msg>`,
/// `gitop:push:<msg>`, `gitop:pr:<msg>`, `agentdump:<label>`. Return true if handled.
pub fn act(app: &mut TakoApp, k: &str, v: &str, _window: &mut Window, cx: &mut Context<TakoApp>) -> bool {
    match k {
        "addproject" => {
            let path = env::expand_tilde(v);
            let name = workspace::slug(&path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default(), 32);
            app.add_real_project(name, "octo", None, ProjectSource::Folder(v.to_string()), cx);
        }
        "access" => {
            app.ctx.access = match v {
                "ask" => "ask",
                "read" => "read",
                _ => "full",
            }
        }
        "gitop" => {
            let (op, msg) = v.split_once(':').unwrap_or((v, ""));
            let then = match op {
                "push" => Mode::Push,
                "pr" => Mode::Pr,
                _ => Mode::Commit,
            };
            if op == "stageall" {
                app.real_op(GitOp::StageAll, cx);
            } else {
                app.real_op(GitOp::Commit { message: msg.to_string(), then }, cx);
            }
        }
        "agentdump" => app.dump_agent(v),
        _ => return false,
    }
    true
}
