//! Persistence between launches — the native stand-in for the mock's localStorage
//! (forge-theme, forge-pixel-scene, forge-collapsed, forge-groupby, forge-projects,
//! forge-labels, forge-ctx and the settings keys). Stored as JSON in
//! `~/.config/tako/state.json`, written (throttled) whenever it changes.

use crate::{app::TakoApp, data, sidebar::LabelDef, theme::ThemeState};
use gpui_kit::*;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::PathBuf};

#[derive(Serialize, Deserialize, Default, Clone)]
#[serde(default)]
pub struct Saved {
    pub pal: String,
    pub light: bool,
    pub bleed: Option<f32>,
    pub scene: String,
    pub sidebar_open: bool,
    pub right_open: bool,
    pub collapsed: Vec<String>,
    pub group_by_label: bool,
    pub labels: Vec<(String, String, u32)>,
    pub projects: Vec<(String, String, String, Option<String>)>,
    pub ctx: BTreeMap<String, String>,
    pub startup: String,
    pub bools: BTreeMap<String, bool>,
    pub sels: BTreeMap<String, String>,
    pub effort: String,
    pub automations: Option<Vec<crate::pages::automations::Automation>>,
    pub auto_next_id: usize,
    pub plugins: Option<Vec<String>>,
    /// Repository folders of real projects, by project id.
    pub project_paths: BTreeMap<String, String>,
    /// Chats backed by real worktrees (the demo chats are rebuilt from data.rs every launch).
    pub real_threads: Vec<SavedThread>,
    /// The agent's slash commands (name, description, hint), for the "/" menu at launch.
    pub commands: Vec<(String, String, String)>,
}

#[derive(Serialize, Deserialize, Default, Clone, PartialEq)]
#[serde(default)]
pub struct SavedThread {
    pub id: usize,
    pub title: String,
    pub repo: String,
    pub branch: String,
    pub path: String,
    pub pr: u32,
    pub pr_state: String,
    /// The harness id of the chat's agent; "" in state saved before there was a choice.
    pub agent: String,
}

fn pr_state_name(s: data::PrState) -> &'static str {
    match s {
        data::PrState::Open => "open",
        data::PrState::Merged => "merged",
        data::PrState::Draft => "draft",
        data::PrState::Closed => "closed",
    }
}

fn pr_state_from(s: &str) -> data::PrState {
    match s {
        "open" => data::PrState::Open,
        "merged" => data::PrState::Merged,
        "closed" => data::PrState::Closed,
        _ => data::PrState::Draft,
    }
}

fn path() -> PathBuf {
    PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/tako/state.json")
}

/// Snapshot runs stay deterministic: no reading or writing state.
fn enabled() -> bool {
    (std::env::var("TAKO_SNAP").is_err() || std::env::var("TAKO_PERSIST").is_ok()) && std::env::var("TAKO_NO_PERSIST").is_err()
}

fn leak(s: &str) -> &'static str {
    Box::leak(s.to_string().into_boxed_str())
}

/// Find `v` among `options` so `&'static str` fields keep pointing at constants.
fn pick(options: &[&'static str], v: &str) -> Option<&'static str> {
    options.iter().copied().find(|o| *o == v)
}

impl TakoApp {
    pub fn saved_state(&self, cx: &App) -> Saved {
        let ts = cx.global::<ThemeState>();
        let s = &self.pages.settings;
        Saved {
            pal: ts.pal.clone(),
            light: ts.light,
            bleed: Some(ts.bleed),
            scene: self.scene.id.to_string(),
            sidebar_open: self.sidebar_open,
            right_open: self.right_open,
            collapsed: { let mut v: Vec<String> = self.sidebar.collapsed.iter().cloned().collect(); v.sort(); v },
            group_by_label: self.sidebar.group_by_label,
            labels: self.sidebar.labels.iter().map(|l| (l.id.clone(), l.name.clone(), l.color)).collect(),
            projects: self.projects.iter().map(|p| (p.id.into(), p.name.into(), p.icon.into(), p.label.map(String::from))).collect(),
            ctx: BTreeMap::from([
                ("access".into(), self.ctx.access.into()),
                ("env".into(), self.ctx.env.into()),
                ("model".into(), self.ctx.model.clone()),
                ("agent".into(), self.ctx.agent.clone()),
                ("claude_model".into(), self.ctx.claude_model.clone()),
                ("effort".into(), self.ctx.effort.into()),
                ("project".into(), self.ctx.project.clone()),
                ("branch".into(), self.ctx.branch.clone()),
            ]),
            startup: s.startup.into(),
            bools: s.bools.iter().map(|(k, v)| (k.to_string(), *v)).collect(),
            sels: s.sels.iter().map(|(k, v)| (k.to_string(), v.clone())).collect(),
            effort: s.effort.into(),
            automations: Some(self.pages.auto.autos.clone()),
            auto_next_id: self.pages.auto.next_id,
            plugins: Some(self.pages.plugins.installed_order.iter().map(|s| s.to_string()).collect()),
            project_paths: self.projects.iter().filter_map(|p| p.path.clone().map(|path| (p.id.to_string(), path))).collect(),
            real_threads: self
                .threads
                .iter()
                .filter_map(|t| {
                    Some(SavedThread {
                        id: t.id,
                        title: t.title.clone(),
                        repo: t.repo.clone(),
                        branch: t.branch.clone(),
                        path: t.path.clone()?,
                        pr: t.pr,
                        pr_state: pr_state_name(t.pr_state).into(),
                        agent: t.agent.clone(),
                    })
                })
                .collect(),
            commands: self.chat.commands.iter().map(|c| (c.name.clone(), c.description.clone(), c.hint.clone())).collect(),
        }
    }

    /// Load saved state (if any) into a freshly built app.
    pub fn restore_state(&mut self, cx: &mut Context<Self>) {
        if !enabled() {
            return;
        }
        let Ok(text) = std::fs::read_to_string(path()) else { return };
        let Ok(sv) = serde_json::from_str::<Saved>(&text) else { return };
        {
            let ts = cx.global_mut::<ThemeState>();
            if let Some(b) = sv.bleed {
                ts.bleed = b.clamp(0., 1.);
            }
            if !sv.pal.is_empty() {
                ts.pal = sv.pal.clone();
                ts.light = sv.light;
                ts.apply();
            }
        }
        if let Some(sc) = crate::scene::SCENES.iter().find(|s| s.id == sv.scene) {
            self.scene.id = sc.id;
        }
        self.sidebar_open = sv.sidebar_open;
        self.right_open = sv.right_open;
        self.sidebar.collapsed = sv.collapsed.iter().cloned().collect();
        self.sidebar.group_by_label = sv.group_by_label;
        if !sv.labels.is_empty() {
            self.sidebar.labels = sv.labels.iter().map(|(id, name, c)| LabelDef { id: id.clone(), name: name.clone(), color: *c }).collect();
        }
        if !sv.projects.is_empty() {
            self.projects = sv
                .projects
                .iter()
                // projects saved before the demo data went away have no folder: drop them
                .filter(|(id, ..)| sv.project_paths.contains_key(id))
                .map(|(id, name, icon, label)| data::Project {
                    id: leak(id),
                    name: leak(name),
                    icon: crate::pix::icon_ids().find(|i| i == icon).unwrap_or("star"),
                    label: label.as_deref().map(leak),
                    path: sv.project_paths.get(id).cloned(),
                })
                .collect();
        }
        self.chat.commands = sv.commands.iter().map(|(name, description, hint)| crate::agent::harness::Command { name: name.clone(), description: description.clone(), hint: hint.clone() }).collect();
        // real chats whose worktree still exists come back (their transcript doesn't, yet)
        for st in &sv.real_threads {
            if !std::path::Path::new(&st.path).is_dir() || self.threads.iter().any(|t| t.path.as_deref() == Some(st.path.as_str())) {
                continue;
            }
            let id = if self.threads.iter().any(|t| t.id == st.id) { self.threads.iter().map(|t| t.id).max().unwrap_or(0) + 1 } else { st.id };
            self.threads.insert(
                0,
                data::Thread {
                    id,
                    title: st.title.clone(),
                    repo: st.repo.clone(),
                    pr: st.pr,
                    pr_state: pr_state_from(&st.pr_state),
                    branch: st.branch.clone(),
                    running: false,
                    unread: false,
                    ago_min: 0,
                    path: Some(st.path.clone()),
                    agent: st.agent.clone(),
                },
            );
            self.chat.set_transcript(
                (id, 0),
                vec![data::Block::Text(format!("_Worktree `{}` · send a message to keep going._", st.branch))],
            );
        }
        let c = &sv.ctx;
        if let Some(v) = c.get("access").and_then(|v| crate::ctx::ACCESS.iter().find(|a| a.id == v)) {
            self.ctx.access = v.id;
        }
        if let Some(v) = c.get("env") {
            self.ctx.env = crate::ctx::env(v).id;
        }
        // an omp selector ("provider/id"); names from before the catalog ("Opus 5.5") are dropped
        if let Some(v) = c.get("model").filter(|v| v.contains('/')) {
            self.ctx.model = v.clone();
        }
        if let Some(v) = c.get("effort").and_then(|v| pick(crate::ctx::EFFORT, v)) {
            self.ctx.effort = v;
        }
        if let Some(v) = c.get("agent").filter(|v| crate::agent::harness::find(v).is_some()) {
            self.ctx.agent = v.clone();
        }
        if let Some(v) = c.get("claude_model").filter(|v| crate::agent::harness::CLAUDE_MODELS.iter().any(|m| m.0 == v.as_str())) {
            self.ctx.claude_model = v.clone();
        }
        if let Some(v) = c.get("project").filter(|v| self.projects.iter().any(|p| p.id == v.as_str())) {
            self.ctx.project = v.clone();
        } else if let Some(p) = self.projects.first() {
            self.ctx.project = p.id.to_string();
        }
        if let Some(v) = c.get("branch") {
            self.ctx.branch = v.clone();
        }
        let s = &mut self.pages.settings;
        if let Some(v) = pick(&["home", "chats"], &sv.startup) {
            s.startup = v;
        }
        for (k, v) in &sv.bools {
            if let Some(slot) = s.bools.iter_mut().find(|(kk, _)| **kk == k.as_str()) {
                *slot.1 = *v;
            }
        }
        for (k, v) in &sv.sels {
            if let Some(slot) = s.sels.iter_mut().find(|(kk, _)| **kk == k.as_str()) {
                *slot.1 = v.clone();
            }
        }
        if let Some(v) = pick(crate::ctx::EFFORT, &sv.effort) {
            s.effort = v;
        }
        if let Some(a) = sv.automations.clone() {
            self.pages.auto.autos = a;
            self.pages.auto.next_id = self.pages.auto.next_id.max(sv.auto_next_id);
        }
        if let Some(ids) = &sv.plugins {
            let ids: Vec<&'static str> = ids.iter().filter_map(|i| crate::pages::plugins::plugin_id(i)).collect();
            self.pages.plugins.installed = ids.iter().copied().collect();
            self.pages.plugins.installed_order = ids;
        }
        self.persist_json = serde_json::to_string_pretty(&self.saved_state(cx)).unwrap_or_default();
        self.persist_last = Some(sv);
    }

    /// Called every render; writes at most every 400ms and only when something changed.
    pub fn persist_tick(&mut self, cx: &mut Context<Self>) {
        if !enabled() {
            return;
        }
        if self.persist_at.is_some_and(|t| t.elapsed().as_millis() < 400) {
            return;
        }
        self.persist_at = Some(std::time::Instant::now());
        let now = self.saved_state(cx);
        let json = serde_json::to_string_pretty(&now).unwrap_or_default();
        if self.persist_json == json {
            return;
        }
        let p = path();
        if let Some(dir) = p.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        let _ = std::fs::write(&p, &json);
        self.persist_json = json;
        self.persist_last = Some(now);
    }
}
