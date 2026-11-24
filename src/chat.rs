//! Chat view: session tab strip, the transcript feed (with the smooth
//! "open space, then fade in" animation) and the two-tier composer.

use gpui_kit::prelude::FluentBuilder as _;
use crate::{
    app::TakoApp,
    data::{self, Block, Thread},
    pix::pix,
    theme::{ActiveTheme, Theme},
    ui::*,
};
use gpui_kit::{
    component::input::{InputEvent, Textarea, TextareaState},
    *,
};
use std::{cell::Cell, collections::{HashMap, HashSet}, rc::Rc, time::Duration};

pub struct FeedItem {
    pub key: usize,
    pub block: Block,
    pub enter: Option<(Tween, usize)>, // tween + stagger index
    pub leave: Option<Tween>,
    pub h: Rc<Cell<f32>>,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TabKind {
    Chat,
    NewTab,
    Browser,
    Editor,
    Terminal,
    Diff,
    Markdown,
    Whiteboard,
    Emulator,
}

#[derive(Clone)]
pub struct Tab {
    pub id: usize,
    pub kind: TabKind,
    pub name: String,
}

/// A tab being dragged in the strip (also its drag preview).
#[derive(Clone)]
pub struct DraggedTab {
    pub id: usize,
    pub name: String,
    pub icon: &'static str,
    pub bg: Hsla,
    pub fg: Hsla,
    pub border: Hsla,
}
impl Render for DraggedTab {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .h(px(30.))
            .pl(px(10.))
            .pr(px(12.))
            .rounded(px(8.))
            .flex()
            .items_center()
            .gap(px(7.))
            .bg(self.bg)
            .border_1()
            .border_color(self.border)
            .shadow_lg()
            .text_size(px(12.5))
            .text_color(self.fg)
            .font_family(FONT)
            .opacity(0.92)
            .child(icon(self.icon, 14., self.fg))
            .child(self.name.clone())
    }
}

/// One worktree's tabs.
#[derive(Clone)]
pub struct Session {
    pub tabs: Vec<Tab>,
    pub active: usize,
    pub last_chat: usize,
}

pub struct ChatState {
    pub items: Vec<FeedItem>,
    next_key: usize,
    pub open_tools: HashSet<usize>,
    pub scroll: ScrollHandle,
    scroll_anim: Option<(Tween, f32)>,
    pub input: Entity<TextareaState>,
    /// Home has its own composer text ("Ask anything, @ to mention…").
    pub home_input: Entity<TextareaState>,
    /// Tabs of the current worktree (mirrors `sessions[thread]`).
    pub tabs: Vec<Tab>,
    pub active_tab: usize,
    pub running: bool,
    thread_id: usize,
    /// Which chat tab the feed shows.
    chat_tab: usize,
    sessions: HashMap<usize, Session>,
    /// Transcripts of chat sessions not on screen, by (thread, tab).
    stored: HashMap<(usize, usize), Vec<Block>>,
    next_tab: usize,
    pub entering_tab: Option<(usize, Tween)>,
    pub tab_scroll: ScrollHandle,
    tab_scrolled_to: Option<(usize, usize)>,
    pending_send: bool,
    /// Worktrees still being set up, by thread id.
    pub setup: HashMap<usize, Setup>,
    /// Chats with a real agent attached, by thread id.
    pub live: HashMap<usize, crate::agent::feed::Live>,
    /// The slash commands an agent last advertised (kept between launches), for the "/" menu
    /// before a chat's own agent has started.
    pub commands: Vec<crate::agent::harness::Command>,
    pub slash_sel: usize,
    /// Esc closed the "/" menu; it reopens once the "/" is deleted.
    pub slash_closed: bool,
    pub slash_scroll: ScrollHandle,
    /// A picked command shown as a chip in front of the composer's text (chat, Home).
    pub token_chat: Option<crate::agent::harness::Command>,
    pub token_home: Option<crate::agent::harness::Command>,
}

/// The "Setting up worktree" strip's state. `label: None` is the demo, which runs on a timer;
/// real setups carry the current step and say when they finished.
pub struct Setup {
    pub start: std::time::Instant,
    pub label: Option<String>,
    pub done: Option<std::time::Instant>,
}

/// Mock worktree setup: how long "Setting up worktree" runs before the agent starts,
/// and how long the strip takes to tuck away once it's done.
pub const SETUP_MS: f32 = 2600.;
const SETUP_OUT_MS: f32 = 220.;

impl ChatState {
    pub fn new(window: &mut Window, cx: &mut Context<TakoApp>) -> Self {
        let input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Ask for follow-up changes"));
        cx.subscribe_in(&input, window, |this: &mut TakoApp, _, ev: &InputEvent, window, cx| {
            if let InputEvent::Change = ev {
                this.slash_changed(false, window, cx);
            }
            if let InputEvent::PressEnter { secondary: false, shift: false } = ev {
                let i = this.chat.slash_sel;
                if this.slash_items(false, cx).is_some_and(|v| !v.is_empty()) && this.slash_pick(false, i, true, window, cx) {
                    return;
                }
                this.chat.pending_send = true;
                this.send(window, cx);
            }
            cx.notify();
        })
        .detach();
        let home_input = cx.new(|cx| TextareaState::new(window, cx).auto_grow(1, 8).placeholder("Ask anything, @ to mention…"));
        cx.subscribe_in(&home_input, window, |this: &mut TakoApp, _, ev: &InputEvent, window, cx| {
            if let InputEvent::Change = ev {
                this.slash_changed(true, window, cx);
            }
            if let InputEvent::PressEnter { secondary: false, shift: false } = ev {
                let i = this.chat.slash_sel;
                if this.slash_items(true, cx).is_some_and(|v| !v.is_empty()) && this.slash_pick(true, i, true, window, cx) {
                    return;
                }
                this.send(window, cx);
            }
            cx.notify();
        })
        .detach();
        ChatState {
            home_input,
            items: vec![],
            next_key: 0,
            open_tools: HashSet::new(),
            scroll: ScrollHandle::new(),
            scroll_anim: None,
            input,
            tabs: vec![],
            active_tab: 0,
            running: false,
            thread_id: 0,
            chat_tab: 0,
            sessions: HashMap::new(),
            stored: HashMap::new(),
            next_tab: 100,
            entering_tab: None,
            tab_scroll: ScrollHandle::new(),
            setup: HashMap::new(),
            live: HashMap::new(),
            commands: vec![],
            slash_sel: 0,
            slash_closed: false,
            slash_scroll: ScrollHandle::new(),
            token_chat: None,
            token_home: None,
            tab_scrolled_to: None,
            pending_send: false,
        }
    }

    fn session_for(&mut self, id: usize) -> Session {
        self.sessions
            .entry(id)
            .or_insert_with(|| {
                let tabs = vec![Tab { id: 0, kind: TabKind::Chat, name: "Chat".into() }];
                Session { tabs, active: 0, last_chat: 0 }
            })
            .clone()
    }

    fn save_session(&mut self) {
        if self.thread_id == 0 {
            return;
        }
        self.sessions.insert(self.thread_id, Session { tabs: self.tabs.clone(), active: self.active_tab, last_chat: self.chat_tab });
        let blocks: Vec<Block> = self.items.iter().filter(|i| i.leave.is_none()).map(|i| i.block.clone()).collect();
        self.stored.insert((self.thread_id, self.chat_tab), blocks);
    }

    /// Show worktree `id` (its tabs and its last chat session).
    pub fn load(&mut self, threads: &[Thread], id: usize) {
        self.save_session();
        let s = self.session_for(id);
        self.thread_id = id;
        self.tabs = s.tabs;
        self.active_tab = s.active;
        self.chat_tab = s.last_chat;
        let tab = self.chat_tab;
        self.show_chat(id, tab);
    }

    fn show_chat(&mut self, id: usize, tab: usize) {
        self.chat_tab = tab;
        let blocks = self.stored.remove(&(id, tab)).unwrap_or_default();
        self.items.clear();
        self.open_tools.clear();
        for b in blocks {
            let k = self.key();
            self.items.push(FeedItem { key: k, block: b, enter: None, leave: None, h: Rc::default() });
        }
        self.running = crate::data::busy(&self.items.iter().map(|i| i.block.clone()).collect::<Vec<_>>());
        self.scroll_anim = None;
        self.scroll.scroll_to_bottom();
    }

    fn key(&mut self) -> usize {
        self.next_key += 1;
        self.next_key
    }

    /// The blocks the feed is showing (without ones animating out).
    pub fn shown_blocks(&self) -> Vec<Block> {
        self.items.iter().filter(|i| i.leave.is_none()).map(|i| i.block.clone()).collect()
    }

    /// The (thread, chat tab) the feed is showing.
    pub fn on_screen(&self) -> (usize, usize) {
        (self.thread_id, self.chat_tab)
    }

    /// Replace a chat session's transcript. On screen, the feed is updated in place: changed
    /// blocks are swapped, new ones animate in, removed ones animate out.
    pub fn set_transcript(&mut self, sess: (usize, usize), blocks: Vec<Block>) {
        if sess != self.on_screen() {
            self.stored.insert(sess, blocks);
            return;
        }
        let near = self.near_bottom() || self.items.is_empty();
        let live: Vec<usize> = (0..self.items.len()).filter(|&i| self.items[i].leave.is_none()).collect();
        let mut stagger = 0;
        for (j, b) in blocks.iter().enumerate() {
            if let Some(&i) = live.get(j) {
                if self.items[i].block != *b {
                    self.items[i].block = b.clone();
                }
            } else {
                let k = self.key();
                self.items.push(FeedItem { key: k, block: b.clone(), enter: Some((Tween::new(300.), stagger)), leave: None, h: Rc::default() });
                stagger += 1;
            }
        }
        for &i in live.iter().skip(blocks.len()) {
            self.items[i].leave = Some(Tween::new(260.));
        }
        self.running = crate::data::busy(&blocks);
        if near && self.scroll_anim.is_none() {
            self.scroll_anim = Some((Tween::new(520.), -f32::from(self.scroll.offset().y)));
        }
    }

    fn near_bottom(&self) -> bool {
        let off = -f32::from(self.scroll.offset().y);
        let max = f32::from(self.scroll.max_offset().y);
        max - off < 140.
    }

    /// Insert blocks before the trailing Thinking row (or at the end).
    fn insert_blocks(&mut self, blocks: Vec<Block>) {
        let near = self.near_bottom();
        let pos = self.items.iter().rposition(|i| i.leave.is_none() && i.block == Block::Thinking).unwrap_or(self.items.len());
        for (j, b) in blocks.into_iter().enumerate() {
            let k = self.key();
            self.items.insert(pos + j, FeedItem { key: k, block: b, enter: Some((Tween::new(300.), j)), leave: None, h: Rc::default() });
        }
        if near {
            self.scroll_anim = Some((Tween::new(520.), -f32::from(self.scroll.offset().y)));
        }
    }

    fn remove_thinking(&mut self) {
        for i in self.items.iter_mut() {
            if i.block == Block::Thinking && i.leave.is_none() {
                i.leave = Some(Tween::new(260.));
            }
        }
    }

    /// Apply an agent step to a session that may not be on screen.
    fn step_offscreen(&mut self, sess: (usize, usize), block: Block, last: bool) {
        let v = self.stored.entry(sess).or_default();
        let pos = v.iter().rposition(|b| *b == Block::Thinking).unwrap_or(v.len());
        v.insert(pos, block);
        if last {
            v.retain(|b| *b != Block::Thinking);
        }
    }
}

impl TakoApp {
    /// Width of the conversation column and its composer (Settings → Appearance → Wider chat).
    pub fn chat_max_w(&self) -> f32 {
        if self.pages.settings.bools.get("wideChat").copied().unwrap_or(false) { 1120. } else { 760. }
    }

    /// The composer input used on Home (shared with chat).
    pub fn home_input(&self) -> Entity<TextareaState> {
        self.chat.home_input.clone()
    }

    pub fn send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let home = self.view == crate::app::View::Home;
        let input = if home { self.home_input() } else { self.chat.input.clone() };
        let typed = input.read(cx).value().trim().to_string();
        let token = self.slash_token(home).clone();
        let text = match &token {
            Some(c) => format!("/{} {typed}", c.name).trim_end().to_string(),
            None => typed,
        };
        if text.is_empty() {
            return;
        }
        if home {
            // a prompt from Home starts a new chat in a new worktree of the composer's project
            let project = self.projects.iter().find(|p| p.id == self.ctx.project).or(self.projects.first()).map(|p| (p.id.to_string(), p.path.clone()));
            let Some((id, Some(root))) = project else {
                self.toast("Add a project first — New project in the sidebar", cx);
                return; // keep what was typed
            };
            self.ctx.project = id;
            *self.slash_token(home) = None;
            input.update(cx, |s, cx| s.set_value("", window, cx));
            self.start_real_chat(root, text, window, cx);
        } else if self.thread().is_real() {
            *self.slash_token(home) = None;
            input.update(cx, |s, cx| s.set_value("", window, cx));
            let id = self.active;
            self.send_real(id, text, cx);
        }
    }

    fn stop(&mut self, cx: &mut Context<Self>) {
        let id = self.active;
        self.cancel_real(id, cx);
    }

    pub fn activate_tab(&mut self, id: usize, cx: &mut Context<Self>) {
        let Some(tab) = self.chat.tabs.iter().find(|t| t.id == id).cloned() else { return };
        self.chat.active_tab = id;

        if tab.kind == TabKind::Chat && tab.id != self.chat.chat_tab {
            self.chat.save_session();
            let tid = self.chat.thread_id;
            self.chat.show_chat(tid, id);
        }
        cx.notify();
    }

    /// Open a tab of `kind` after the current one (the ⌘T launcher turns into what you pick).
    pub fn open_tab(&mut self, kind: TabKind, name: &str, cx: &mut Context<Self>) {
        if self.view != crate::app::View::Chats {
            self.view = crate::app::View::Chats;
        }
        let c = &mut self.chat;
        let cur = c.tabs.iter().position(|t| t.id == c.active_tab).unwrap_or(0);
        if kind != TabKind::NewTab && c.tabs[cur].kind == TabKind::NewTab {
            c.tabs[cur].kind = kind;
            c.tabs[cur].name = name.into();
            let id = c.tabs[cur].id;
            if kind == TabKind::Chat {
                c.stored.insert((c.thread_id, id), vec![]);
            }
            self.activate_tab(id, cx);
            return;
        }
        c.next_tab += 1;
        let id = c.next_tab;
        if kind == TabKind::Chat {
            c.stored.insert((c.thread_id, id), vec![]);
        }
        c.tabs.insert(cur + 1, Tab { id, kind, name: name.into() });
        c.entering_tab = Some((id, Tween::new(320.)));
        self.activate_tab(id, cx);
    }

    /// Drag-reorder: drop `id` before/after `target` (the first Chat tab stays first).
    pub fn move_tab(&mut self, id: usize, target: usize, after: bool, cx: &mut Context<Self>) {
        let c = &mut self.chat;
        if id == target {
            return;
        }
        let Some(from) = c.tabs.iter().position(|t| t.id == id) else { return };
        if from == 0 {
            return;
        }
        let tab = c.tabs.remove(from);
        let mut to = c.tabs.iter().position(|t| t.id == target).unwrap_or(c.tabs.len());
        if after {
            to += 1;
        }
        c.tabs.insert(to.max(1), tab);
        cx.notify();
    }

    pub fn close_tab(&mut self, id: usize, cx: &mut Context<Self>) {
        let c = &mut self.chat;
        let Some(i) = c.tabs.iter().position(|t| t.id == id) else { return };
        if i == 0 {
            return;
        }
        c.tabs.remove(i);
        c.stored.remove(&(c.thread_id, id));
        if c.active_tab == id {
            let next = c.tabs.get(i).or(c.tabs.get(i - 1)).map(|t| t.id).unwrap_or(0);
            if c.chat_tab == id {
                c.chat_tab = 0;
                let tid = self.chat.thread_id;
                self.chat.show_chat(tid, 0);
            }
            self.activate_tab(next, cx);
        }
        cx.notify();
    }

    pub fn tab_key(&mut self, key: &str, shift: bool, cx: &mut Context<Self>) {
        if key == "t" {
            self.open_tab(TabKind::NewTab, "New Tab", cx);
            return;
        }
        if self.view != crate::app::View::Chats {
            return;
        }
        let tabs: Vec<usize> = self.chat.tabs.iter().map(|t| t.id).collect();
        let i = tabs.iter().position(|t| *t == self.chat.active_tab).unwrap_or(0);
        match key {
            "w" => self.close_tab(self.chat.active_tab, cx),
            "]" if shift => self.activate_tab(tabs[(i + 1) % tabs.len()], cx),
            "[" if shift => self.activate_tab(tabs[(i + tabs.len() - 1) % tabs.len()], cx),
            d if d.len() == 1 && d.as_bytes()[0].is_ascii_digit() && d != "0" => {
                let n: usize = d.parse().unwrap();
                let t = if n == 9 { *tabs.last().unwrap() } else if n <= tabs.len() { tabs[n - 1] } else { return };
                self.activate_tab(t, cx);
            }
            _ => {}
        }
    }

    pub fn render_chat(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let tab = self.chat.tabs.iter().find(|t| t.id == self.chat.active_tab).cloned().unwrap_or(self.chat.tabs[0].clone());
        let body: AnyElement = if tab.kind == TabKind::Chat {
            let empty = self.chat.items.is_empty();
            let t = cx.t();
            let branch = self.thread().branch.clone();
            div()
                .flex_1()
                .min_h_0()
                .flex()
                .flex_col()
                .when(empty, |d| {
                    d.child(
                        div()
                            .flex_1()
                            .flex()
                            .flex_col()
                            .items_center()
                            .gap(px(6.))
                            .pt(relative(0.18))
                            .text_color(t.text_3)
                            .child(icon("spark", 22., t.accent).mb(px(6.)))
                            .child(div().text_color(t.text).font_weight(FontWeight::MEDIUM).text_size(px(15.)).child(format!("New session in {branch}")))
                            .child("Same worktree, same files — a fresh agent with its own context."),
                    )
                })
                .when(!empty, |d| {
                    // coming from Home the conversation fades up behind the gliding composer
                    let e = if self.nav.entering_from(crate::app::View::Home) && !self.nav.ghost { self.nav.p(0., 220.) } else { 1. };
                    d.child(div().flex_1().min_h_0().flex().flex_col().relative().top(px(6. * (1. - e))).opacity(0.4 + 0.6 * e).child(self.render_feed(window, cx)))
                })
                .child(self.render_composer(false, window, cx))
                .into_any_element()
        } else {
            div().flex_1().min_h_0().flex().child(self.render_tool_tab(&tab, window, cx)).into_any_element()
        };
        div().size_full().flex().flex_col().child(self.render_tabbar(window, cx)).child(body)
    }

    fn render_tabbar(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        let active = self.chat.active_tab;
        let tabs = self.chat.tabs.clone();
        let live = self.chat.running;
        let chat_tab = self.chat.chat_tab;
        let entering = self.chat.entering_tab.clone();
        // keep the active tab in view whenever it (or the tab count) changes
        let want = (active, tabs.len());
        if self.chat.tab_scrolled_to != Some(want) {
            if let Some(ix) = tabs.iter().position(|t| t.id == active) {
                self.chat.tab_scroll.scroll_to_item(ix);
            }
            self.chat.tab_scrolled_to = Some(want);
        }
        if let Some((_, tw)) = &entering {
            if tw.done() {
                self.chat.entering_tab = None;
            } else {
                window.request_animation_frame();
            }
        }
        div()
            .flex_none()
            .flex()
            .items_center()
            .gap(px(2.))
            .pt(px(8.))
            .pb(px(6.))
            .px(px(12.))
            .border_b_1()
            .border_color(t.border)
            // room for the title-bar buttons once the sidebar slides away; follows the slide
            .when(self.sidebar_k < 1., |d| d.pl(px(12. + 138. * (1. - self.sidebar_k))))
            .child(
                // The tabs scroll sideways when they don't fit (trackpad swipe, or the mouse wheel).
                div()
                    .id("tab-strip")
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .gap(px(2.))
                    .overflow_x_scroll()
                    .track_scroll(&self.chat.tab_scroll)
                    .on_scroll_wheel(cx.listener(|this, ev: &ScrollWheelEvent, _, cx| {
                        let d = ev.delta.pixel_delta(px(20.));
                        if d.y.abs() > d.x.abs() {
                            let h = &this.chat.tab_scroll;
                            let max = h.max_offset();
                            let mut o = h.offset();
                            o.x = (o.x + d.y).clamp(-max.x, px(0.));
                            h.set_offset(o);
                            cx.notify();
                        }
                    }))
            .children(tabs.into_iter().enumerate().map(|(i, tab)| {
                let on = tab.id == active;
                let id = tab.id;
                let ic = match tab.kind {
                    TabKind::Chat => "spark",
                    TabKind::NewTab => "plus",
                    TabKind::Browser => "globe",
                    TabKind::Editor => "code",
                    TabKind::Terminal => "term",
                    TabKind::Diff => "diff",
                    TabKind::Markdown => "doc",
                    TabKind::Whiteboard => "pen",
                    TabKind::Emulator => "phone",
                };
                let is_live = live && tab.kind == TabKind::Chat && tab.id == chat_tab;
                let tab_icon: AnyElement = if is_live {
                    svg()
                        .path("icons/spark.svg")
                        .size(px(14.))
                        .text_color(t.accent)
                        .with_animation(("tab-live", id), Animation::new(Duration::from_millis(2400)).repeat(), |s, p| s.with_transformation(Transformation::rotate(percentage(p))))
                        .into_any_element()
                } else {
                    icon(ic, 14., if tab.kind == TabKind::Chat { t.accent } else { t.text_3 }).into_any_element()
                };
                let enter = entering.as_ref().filter(|(e, _)| *e == id).map(|(_, tw)| ease_snappy(tw.raw()));
                div()
                    .id(("tab", id))
                    .group("tab")
                    .h(px(30.))
                    .pl(px(10.))
                    .pr(px(if i == 0 { 12. } else { 5. }))
                    .flex_none()
                    .max_w(px(210.))
                    .min_w(px(44.))
                    .rounded(px(8.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .text_size(px(12.5))
                    .text_color(if on { t.text } else { t.text_3 })
                    .when(on, |d| d.bg(t.surface_active))
                    .when(!on, |d| d.hover(|s| s.bg(t.surface_hover).text_color(t.text_2)))
                    .when_some(enter, |d, e| d.opacity(e).relative().top(px(4. * (1. - e))))
                    .child(tab_icon)
                    .child(div().min_w_0().truncate().child(tab.name.clone()))
                    .when(i > 0, |d| {
                        d.child(
                            div()
                                .id(("tab-x", id))
                                .size(px(18.))
                                .rounded(px(5.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .when(!on, |d| d.invisible().group_hover("tab", |s| s.visible()))
                                .hover(|s| s.bg(t.surface_active))
                                .child(icon("x", 11., t.text_3))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.close_tab(id, cx);
                                })),
                        )
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.activate_tab(id, cx)))
                    .when(i > 0, |d| {
                        let dt = DraggedTab { id, name: tab.name.clone(), icon: ic, bg: t.panel_solid, fg: t.text, border: t.border };
                        d.on_drag(dt, |d, _, _, cx| cx.new(|_| d.clone()))
                    })
                    .drag_over::<DraggedTab>(move |s, _, _, _| s.bg(t.surface_hover))
                    .on_drop(cx.listener(move |this, d: &DraggedTab, window, cx| {
                        // after the target when dropped on its right half, like the mock
                        let after = window.mouse_position().x > px(0.) && this.chat.tabs.iter().position(|x| x.id == d.id).unwrap_or(0) < i;
                        this.move_tab(d.id, id, after, cx);
                    }))
            }))
            )
            .child(
                div()
                    .id("tab-add")
                    .size(px(28.))
                    .ml(px(2.))
                    .rounded(px(8.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .hover(|s| s.bg(t.surface_hover))
                    .child(icon("plus", 14., t.text_3))
                    .on_click(cx.listener(|this, _, _, cx| this.open_tab(TabKind::NewTab, "New Tab", cx))),
            )
            .child(div().flex_none().ml(px(4.)).mr(px(4.)).text_size(px(11.)).text_color(t.text_3).opacity(0.6).child("⌘T"))
            .child(div().flex_none().pl(px(12.)).child(self.render_tb_right(cx)))
    }

    fn render_feed(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        // retire finished animations
        self.chat.items.retain(|i| !i.leave.as_ref().is_some_and(|l| l.done()));
        let mut animating = false;
        for i in self.chat.items.iter_mut() {
            if let Some((tw, j)) = &i.enter {
                if tw.ms() > 300. + 40. * *j as f32 + 400. {
                    i.enter = None;
                } else {
                    animating = true;
                }
            }
            if i.leave.is_some() {
                animating = true;
            }
        }
        // eased scroll that keeps chasing the bottom while blocks grow
        if let Some((tw, from)) = &self.chat.scroll_anim {
            let p = tw.raw();
            let e = ease_out(p);
            let to = f32::from(self.chat.scroll.max_offset().y);
            let y = from + (to - from) * e;
            self.chat.scroll.set_offset(point(px(0.), px(-y)));
            if p >= 1. {
                self.chat.scroll_anim = None;
            } else {
                animating = true;
            }
        }
        if animating {
            window.request_animation_frame();
        }

        let open = self.chat.open_tools.clone();
        // CSS collapses adjacent vertical margins; GPUI doesn't, so do it here:
        // the gap above a block is max(prev.margin-bottom, this.margin-top).
        let margins = |b: &Block| -> (f32, f32) {
            match b {
                Block::User { .. } => (22., 28.),
                Block::Text(_) => (14., 14.),
                Block::Tool { .. } => (4., 4.),
                Block::Work { .. } => (6., 6.),
                Block::Thinking => (0., 0.),
                Block::Ask { .. } => (8., 10.),
                Block::Plan { .. } | Block::Agents { .. } => (8., 10.),
            }
        };
        let mut prev_mb = 0.;
        let n_items = self.chat.items.len();
        let gaps: Vec<(f32, f32)> = self
            .chat
            .items
            .iter()
            .enumerate()
            .map(|(i, it)| {
                let (mt, mb) = margins(&it.block);
                let top = if i == 0 { mt } else { mt.max(prev_mb) };
                prev_mb = mb;
                (top, if i + 1 == n_items { mb } else { 0. })
            })
            .collect();
        let items: Vec<AnyElement> = self
            .chat
            .items
            .iter()
            .zip(gaps)
            .map(|(it, (gt, gb))| {
                let el = block_view(&it.block, it.key, &open, t, cx).into_any_element();
                let natural = it.h.clone();
                let inner = div().relative().flex_none().pt(px(gt)).pb(px(gb)).child(el).child(measurer(natural.clone()));
                if let Some((tw, j)) = &it.enter {
                    let ms = tw.ms();
                    let hp = ease_snappy(((ms - 40. * *j as f32) / 300.).clamp(0., 1.));
                    let op = ease_snappy(((ms - 120. - 60. * *j as f32) / 320.).clamp(0., 1.));
                    let h = natural.get();
                    div()
                        .when(h > 0., |d| d.h(px(h * hp)))
                        .when(h == 0., |d| d.h(px(0.)))
                        .overflow_hidden()
                        .child(inner.opacity(op).top(px(6. * (1. - op))))
                        .into_any_element()
                } else if let Some(lv) = &it.leave {
                    let e = ease_snappy(lv.raw());
                    let h = natural.get();
                    div().h(px(h * (1. - e))).overflow_hidden().opacity(1. - e).child(inner).into_any_element()
                } else {
                    inner.into_any_element()
                }
            })
            .collect();

        div()
            .id("transcript")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.chat.scroll)
            .child(
                div()
                    .max_w(px(self.chat_max_w()))
                    .mx_auto()
                    .px(px(32.))
                    .pt(px(28.))
                    .pb(px(40.))
                    .flex()
                    .flex_col()
                    .children(items),
            )
    }

    /// "Setting up worktree" strip that sits on top of the chat composer while a new
    /// worktree is created (mock: timed, no git). A bar in the theme accent fills with a light sweeping
    /// across it; when done it says ready, then tucks away.
    fn render_wt_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let id = self.chat.thread_id;
        let branch = self.threads.iter().find(|th| th.id == id).map(|th| th.branch.clone()).unwrap_or_default();
        let setup = self.chat.setup.get(&id)?;
        let ms = setup.start.elapsed().as_secs_f32() * 1000.;
        // (fill 0–1, finished, ms since it finished, step text)
        let (fill, done, after, stage): (f32, bool, f32, SharedString) = match &setup.label {
            // real: git reports steps, not percentages, so creep towards 90% until it's done
            Some(label) => match setup.done {
                Some(d) => (1., true, d.elapsed().as_secs_f32() * 1000., "Ready".into()),
                None => (0.06 + 0.84 * (1. - (-ms / 4000.).exp()), false, 0., label.clone().into()),
            },
            // demo: quick start, slows near the end
            None => {
                let p = (ms / SETUP_MS).min(1.);
                let stage: SharedString = if p >= 1. {
                    "Ready".into()
                } else if p < 0.3 {
                    "Creating worktree".into()
                } else if p < 0.65 {
                    format!("Checking out {branch}").into()
                } else {
                    "Running setup command".into()
                };
                (if p >= 1. { 1. } else { 0.04 + 0.96 * (1. - (1. - p).powf(2.2)) }, p >= 1., (ms - SETUP_MS).max(0.), stage)
            }
        };
        if done && after >= 900. + SETUP_OUT_MS {
            self.chat.setup.remove(&id);
            return None;
        }
        window.request_animation_frame();
        let t = cx.t();
        let out = ((after - 900.) / SETUP_OUT_MS).clamp(0., 1.);
        let k = 1. - ease_snappy(out);
        // follows the theme, both while loading and when ready
        let accent = t.accent;
        let sweep = (ms % 1100.) / 1100.;
        let pulse = 0.55 + 0.45 * (ms / 1000. * std::f32::consts::TAU).sin().abs();
        let h = 34.;
        Some(
            div()
                .id("wt-setup")
                .mx(px(14.))
                .h(px(h * k))
                .opacity(k)
                .overflow_hidden()
                .child(
                    div()
                        .relative()
                        .h(px(h))
                        .px(px(12.))
                        .flex()
                        .items_center()
                        .gap(px(9.))
                        .rounded_t(px(10.))
                        .border_1()
                        .border_b_0()
                        .border_color(t.border)
                        .bg(t.composer_foot)
                        .text_size(px(12.5))
                        .overflow_hidden()
                        .child(if done {
                            icon("check", 13., accent).into_any_element()
                        } else {
                            div().size(px(7.)).rounded_full().bg(accent).opacity(pulse).into_any_element()
                        })
                        .child(div().font_weight(FontWeight::MEDIUM).text_color(t.text).child(if done { "Worktree ready" } else { "Setting up worktree" }))
                        .child(div().flex_1().min_w_0().truncate().text_color(t.text_3).child(stage))
                        .child(div().font_family(MONO).text_size(px(11.5)).text_color(t.text_3).child(format!("{:>3}%", (fill * 100.).round() as u32)))
                        // progress bar along the bottom edge
                        .child(
                            div()
                                .absolute()
                                .left_0()
                                .right_0()
                                .bottom_0()
                                .h(px(2.))
                                .bg(crate::theme::alpha(accent, 0.15))
                                .child(
                                    div()
                                        .relative()
                                        .h_full()
                                        .w(relative(fill))
                                        .bg(accent)
                                        .overflow_hidden()
                                        .when(!done, |d| {
                                            d.child(
                                                div()
                                                    .absolute()
                                                    .top_0()
                                                    .bottom_0()
                                                    .left(relative(sweep * 1.2 - 0.2))
                                                    .w(relative(0.2))
                                                    .bg(gpui_kit::white().opacity(0.55)),
                                            )
                                        }),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    pub fn render_composer(&mut self, home: bool, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        let running = !home && self.chat.running;
        let input = if home { self.chat.home_input.clone() } else { self.chat.input.clone() };
        let empty = input.read(cx).value().is_empty();
        let token = if home { self.chat.token_home.clone() } else { self.chat.token_chat.clone() };
        let ready = !input.read(cx).value().trim().is_empty() || token.is_some();
        let send_bg = if running || ready { t.text } else { t.surface_active };
        let send_fg = if running || ready { t.bg } else { t.text_3 };
        // Record where this composer is laid out (unshifted) and, during a page switch,
        // start it where the other page's composer was.
        let slot = if home { self.nav.slot_home.clone() } else { self.nav.slot_chat.clone() };
        // In the fading ghost, this (outgoing) composer travels the same path as the one gliding
        // into the new page, so the two overlap and the copy simply fades off it.
        let strip = if home || self.nav.ghost { None } else { self.render_wt_setup(window, cx) };
        let slash = if self.nav.ghost { None } else { self.slash_items(home, cx) };
        let slash_open = slash.is_some();
        let menu = slash.map(|items| self.render_slash_menu(home, items, cx));
        let has_strip = strip.is_some();
        let (gx, gy, shown) = if self.nav.ghost { self.nav.ghost_composer_offset(home) } else { self.nav.composer_offset(home) };
        if !shown {
            window.request_animation_frame(); // not measured yet: hide for one frame
        }
        div().w_full().flex_none().pb(px(16.)).relative()
            .child(canvas(move |b, _, _| slot.set(Some(b)), |_, _, _, _| {}).absolute().top_0().left_0().size_full())
            .child(
            div().max_w(px(if home { 760. } else { self.chat_max_w() })).mx_auto().px(px(32.)).relative().left(px(gx)).top(px(gy)).when(!shown, |d| d.opacity(0.)).when(has_strip, |d| d.flex().flex_col()).children(strip).child(
                div()
                    .rounded(px(14.))
                    .bg(t.composer_foot)
                    // Home's `rise` blur(8px) → 0, imitated by a halo that clears as the card lands
                    .when_some(if home { self.home_rise_halo(80.) } else { None }, |d, k| d.shadow(vec![BoxShadow { color: t.composer_card.opacity(0.85 * k), offset: point(px(0.), px(0.)), blur_radius: px(14. * k), spread_radius: px(3. * k), inset: false }]))
                    .overflow_hidden()
                    .child(
                        div()
                            .rounded(px(14.))
                            .bg(t.composer_card)
                            .pt(px(14.))
                            .pr(px(12.))
                            .pb(px(12.))
                            .pl(px(16.))
                            .child({
                                let field = div().flex_1().min_w_0().child(Textarea::new(&input).appearance(false).bordered(false).text_size(px(15.)).p_0());
                                let d = div()
                                    .min_h(px(44.))
                                    .text_size(px(15.))
                                    .flex()
                                    .items_start()
                                    .gap(px(8.))
                                    .when_some(token.clone(), |d, c| {
                                        d.child(
                                            div()
                                                .id("slash-token")
                                                // The pill is shorter than the input's first line; center it
                                                // on that line so it sits inline with the text (not riding high).
                                                .flex_none()
                                                .flex()
                                                .items_center()
                                                .h(px(32.))
                                                .child(crate::slash::command_chip(&c.name, t))
                                                .tooltip({
                                                    let tip = if c.hint.is_empty() || c.is_skill() { c.description.clone() } else { format!("{} — {}", c.description, c.hint) };
                                                    move |window, cx| gpui_kit::component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                                                })
                                                .on_click(cx.listener(move |this, _, _, cx| {
                                                    *this.slash_token(home) = None;
                                                    cx.notify();
                                                })),
                                        )
                                    })
                                    .child(field);
                                self.slash_keys(d, home, slash_open, token.is_some() && empty, cx)
                            })
                            .child(
                                div()
                                    .mt(px(10.))
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(div().id("attach").size(px(34.)).rounded_full().bg(t.surface_active).flex().items_center().justify_center().child(icon("plus", 18., t.text)))
                                    .child(div().flex_1())
                                    .child(div().id("mic").size(px(34.)).rounded_full().flex().items_center().justify_center().hover(|s| s.bg(t.surface_hover)).child(icon("mic", 16., t.text_2)))
                                    .child(
                                        div()
                                            .id("send")
                                            .size(px(34.))
                                            .rounded_full()
                                            .bg(send_bg)
                                            .flex()
                                            .items_center()
                                            .justify_center()
                                            .when(running, |d| d.child(div().size(px(10.)).rounded(px(2.)).bg(send_fg)))
                                            .when(!running, |d| d.child(icon("up", 16., send_fg)))
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if running {
                                                    this.stop(cx)
                                                } else {
                                                    this.send(window, cx)
                                                }
                                            })),
                                    ),
                            ),
                    )
                    .child(self.render_ctx_chips(window, cx)),
            ).children(menu),
        )
    }
}

fn ctx_ring(t: Theme, frac: f32) -> impl IntoElement {
    canvas(
        |_, _, _| (),
        move |b, _, window, _| {
            let c = b.center();
            let r = px(5.5);
            let ring = |a0: f32, a1: f32, col: Hsla, window: &mut Window| {
                let mut pb = PathBuilder::stroke(px(2.));
                let n = 40;
                for i in 0..=n {
                    let a = a0 + (a1 - a0) * i as f32 / n as f32 - std::f32::consts::FRAC_PI_2;
                    let p = point(c.x + r * a.cos(), c.y + r * a.sin());
                    if i == 0 { pb.move_to(p) } else { pb.line_to(p) }
                }
                if let Ok(path) = pb.build() {
                    window.paint_path(path, col);
                }
            };
            ring(0., std::f32::consts::TAU, t.surface_active, window);
            ring(0., std::f32::consts::TAU * frac, t.text_2, window);
        },
    )
    .size(px(14.))
    .ml(px(4.))
    .mr(px(4.))
}

/// An agent reply rendered from Markdown: headings, paragraphs, lists, quotes, code, tables.
pub(crate) fn md_view(src: &str, t: Theme) -> Div {
    use crate::{md::MdBlock, tools::md_inline};
    let mut col = div().flex().flex_col().text_size(px(14.)).line_height(px(14. * 1.7)).text_color(t.text);
    let mut prev_list = false;
    for (i, b) in crate::md::parse(src).into_iter().enumerate() {
        let list = matches!(b, MdBlock::Bullet { .. } | MdBlock::Numbered { .. });
        let mt = if i == 0 { 0. } else if list && prev_list { 2. } else if matches!(b, MdBlock::Heading(..)) { 16. } else { 10. };
        prev_list = list;
        let item = |depth: usize, marker: String, text: &str, w: f32| {
            div()
                .flex()
                .pl(px(depth as f32 * 18.))
                .child(div().w(px(w)).flex_none().text_color(t.text_3).child(marker))
                .child(div().flex_1().min_w_0().child(md_inline(text, t.text, t)))
        };
        let el: AnyElement = match b {
            MdBlock::Heading(level, text) => div()
                .text_size(px(match level {
                    1 => 19.,
                    2 => 16.5,
                    _ => 14.5,
                }))
                .font_weight(FontWeight::SEMIBOLD)
                .child(md_inline(&text, t.text, t))
                .into_any_element(),
            MdBlock::Para(text) => div().child(md_inline(&text, t.text, t)).into_any_element(),
            MdBlock::Bullet { depth, text } => item(depth, "•".into(), &text, 16.).into_any_element(),
            MdBlock::Numbered { depth, n, text } => item(depth, format!("{n}."), &text, 22.).into_any_element(),
            MdBlock::Quote(text) => div().pl(px(12.)).border_l_2().border_color(t.accent).child(md_inline(&text, t.text_2, t)).into_any_element(),
            MdBlock::Rule => div().my(px(4.)).h(px(1.)).bg(t.border).into_any_element(),
            MdBlock::Code { text, .. } => div()
                .px(px(14.))
                .py(px(12.))
                .bg(if t.light { hsla(0., 0., 0., 0.04) } else { hsla(0., 0., 0., 0.28) })
                .border_1()
                .border_color(t.border)
                .rounded(px(10.))
                .font_family(MONO)
                .text_size(px(12.5))
                .line_height(relative(1.6))
                .overflow_hidden()
                .children(text.split('\n').map(|l| div().whitespace_nowrap().child(if l.is_empty() { " ".to_string() } else { l.to_string() })))
                .into_any_element(),
            MdBlock::Table { head, rows } => {
                let row = |cells: &[String], header: bool, last: bool| {
                    div()
                        .flex()
                        .w_full()
                        .when(!last, |d| d.border_b_1().border_color(t.border))
                        .when(header, |d| d.bg(t.surface))
                        .children(cells.iter().map(|c| {
                            div()
                                .flex_1()
                                .min_w_0()
                                .px(px(10.))
                                .py(px(6.))
                                .text_size(px(13.))
                                .line_height(px(13. * 1.5))
                                .when(header, |d| d.font_weight(FontWeight::SEMIBOLD))
                                .child(md_inline(c, t.text, t))
                        }))
                };
                let n = rows.len();
                div()
                    .w_full()
                    .border_1()
                    .border_color(t.border)
                    .rounded(px(8.))
                    .overflow_hidden()
                    .child(row(&head, true, n == 0))
                    .children(rows.iter().enumerate().map(|(k, r)| row(r, false, k + 1 == n)))
                    .into_any_element()
            }
        };
        col = col.child(div().mt(px(mt)).child(el));
    }
    col
}

fn block_view(b: &Block, key: usize, opened: &HashSet<usize>, t: Theme, cx: &mut Context<TakoApp>) -> impl IntoElement {
    let open = opened.contains(&key);
    match b {
        Block::User { text, steer } => div()
            .flex()
            .flex_col()
            .items_end()
            .when(*steer, |d| d.child(div().flex().items_center().gap(px(6.)).mb(px(8.)).text_size(px(13.)).text_color(t.text_2).child(icon("steer", 14., t.text_2)).child("Steering conversation")))
            .child(
                div()
                    .max_w(relative(0.85))
                    .bg(t.surface_active)
                    .border_1()
                    .border_color(t.border)
                    .rounded(px(14.))
                    .px(px(18.))
                    .py(px(12.))
                    .line_height(relative(1.6))
                    .map(|d| match crate::slash::split_command(text) {
                        Some((name, args)) => d
                            .flex()
                            .flex_wrap()
                            .items_center()
                            .gap(px(8.))
                            .child(crate::slash::command_chip(name, t))
                            .when(!args.is_empty(), |d| d.child(args.to_string())),
                        None => d.child(text.clone()),
                    }),
            )
            .into_any_element(),
        Block::Text(s) => {
            // "_…_" is tako's own note (Stopped., errors); anything else is the agent's Markdown
            if s.len() > 1 && s.starts_with('_') && s.ends_with('_') {
                rich_par(s.trim_matches('_'), t.text_3, t, 14., 1.7).italic().into_any_element()
            } else {
                md_view(s, t).into_any_element()
            }
        }
        Block::Tool { label, body, running, icon: ic } => {
            let body = body.clone();
            div()
                .flex()
                .flex_col()
                .child(
                    div()
                        .id(("tool", key))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(8.))
                        .py(px(6.))
                        .mx(px(-8.))
                        .rounded(px(8.))
                        .text_color(t.text_2)
                        .hover(|s| s.bg(t.surface).text_color(t.text))
                        .when(*running, |d| d.child(spinner(("tool-spin", key), 13., t.text_3)))
                        .when(!*running, |d| d.child(icon(ic, 16., t.text_2)))
                        .child(div().flex_1().min_w_0().truncate().child(label.clone()))
                        .child(svg().path("icons/chev-r.svg").size(px(16.)).text_color(t.text_3).with_transformation(Transformation::rotate(gpui_kit::radians(if open { std::f32::consts::FRAC_PI_2 } else { 0. }))))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if !this.chat.open_tools.remove(&key) {
                                this.chat.open_tools.insert(key);
                            }
                            cx.notify();
                        })),
                )
                .when(open, |d| {
                    d.child(
                        div()
                            .mt(px(2.))
                            .mb(px(10.))
                            .ml(px(26.))
                            .px(px(14.))
                            .py(px(12.))
                            .bg(if t.light { hsla(0., 0., 0., 0.04) } else { hsla(0., 0., 0., 0.28) })
                            .border_1()
                            .border_color(t.border)
                            .rounded(px(10.))
                            .font_family(MONO)
                            .text_size(px(12.))
                            .line_height(relative(1.65))
                            .children(body.lines().map(|l| {
                                let c = if l.starts_with('$') { t.text } else if l.starts_with('✓') { t.green } else if l.starts_with('✗') { t.red } else { t.text_2 };
                                div().text_color(c).child(l.to_string())
                            })),
                    )
                })
                .into_any_element()
        }
        Block::Work { steps, open: working, start_ms, end_ms } => work_view(steps, *working, *start_ms, *end_ms, key, opened, t, cx),
        Block::Plan { items } => {
            use crate::data::AgentStatus;
            let done = items.iter().filter(|(_, s)| *s == AgentStatus::Done).count();
            div()
                .flex()
                .flex_col()
                .gap(px(3.))
                .px(px(14.))
                .py(px(10.))
                .rounded(px(12.))
                .border_1()
                .border_color(t.border)
                .child(div().flex().items_center().gap(px(8.)).mb(px(4.)).text_size(px(12.5)).text_color(t.text_2).child(icon("checks", 15., t.text_2)).child(format!("Plan · {done}/{} done", items.len())))
                .children(items.iter().map(|(text, st)| {
                    let (mark, c) = match st {
                        AgentStatus::Done => ("☑", t.green),
                        AgentStatus::Running => ("◐", t.accent),
                        AgentStatus::Failed => ("☒", t.red),
                        AgentStatus::Pending => ("☐", t.text_3),
                    };
                    div()
                        .flex()
                        .items_start()
                        .gap(px(8.))
                        .text_size(px(13.))
                        .line_height(px(13. * 1.6))
                        .child(div().flex_none().w(px(16.)).text_color(c).child(mark))
                        .child(div().flex_1().min_w_0().text_color(if *st == AgentStatus::Done { t.text_3 } else { t.text }).when(*st == AgentStatus::Done, |d| d.line_through()).child(text.clone()))
                }))
                .into_any_element()
        }
        Block::Agents { rows } => {
            use crate::data::AgentStatus;
            let running = rows.iter().filter(|r| matches!(r.status, AgentStatus::Pending | AgentStatus::Running)).count();
            let n = rows.len();
            let head = format!("{n} subagent{}{}", if n == 1 { "" } else { "s" }, if running > 0 { format!(" · {running} running") } else { " · done".to_string() });
            div()
                .flex()
                .flex_col()
                .rounded(px(12.))
                .border_1()
                .border_color(t.border)
                .bg(t.surface)
                .overflow_hidden()
                .child(div().flex().items_center().gap(px(8.)).px(px(14.)).py(px(9.)).border_b_1().border_color(t.border).text_size(px(12.5)).text_color(t.text_2).child(icon("bot", 15., t.text_2)).child(head))
                .children(rows.iter().enumerate().map(|(i, r)| {
                    let id = r.id.clone();
                    let status: AnyElement = match r.status {
                        AgentStatus::Done => icon("check", 14., t.green).into_any_element(),
                        AgentStatus::Failed => icon("x", 14., t.red).into_any_element(),
                        AgentStatus::Running => spinner(("agent-spin", key * 64 + i), 13., t.text_2).into_any_element(),
                        AgentStatus::Pending => div().size(px(13.)).flex_none().rounded_full().border_1().border_color(t.text_3).into_any_element(),
                    };
                    div()
                        .id(("agent-row", key * 64 + i))
                        .flex()
                        .items_center()
                        .gap(px(10.))
                        .px(px(14.))
                        .py(px(9.))
                        .when(i + 1 < n, |d| d.border_b_1().border_color(t.border))
                        .hover(|d| d.bg(t.surface_hover))
                        .child(status)
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(8.))
                                        .child(div().flex_none().text_size(px(13.5)).font_weight(FontWeight::SEMIBOLD).child(r.id.clone()))
                                        .child(div().flex_1().min_w_0().truncate().text_size(px(12.)).text_color(t.text_3).child(r.kind.clone())),
                                )
                                .child(div().truncate().text_size(px(12.5)).text_color(t.text_2).child(r.activity.clone())),
                        )
                        .child(div().flex_none().font_family(MONO).text_size(px(11.5)).text_color(t.text_3).child(r.stats.clone()))
                        .child(icon("chev-r", 14., t.text_3))
                        .on_click(cx.listener(move |this, _, _, cx| this.show_subagent(&id, cx)))
                }))
                .into_any_element()
        }
        Block::Ask { request, title, detail, options, answer } => {
            let request = *request;
            let answered = answer.is_some();
            div()
                .flex()
                .flex_col()
                .gap(px(10.))
                .px(px(14.))
                .py(px(12.))
                .rounded(px(12.))
                .border_1()
                .border_color(if answered { t.border } else { t.accent.opacity(0.55) })
                .bg(t.surface)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .child(icon("shield", 15., if answered { t.text_3 } else { t.accent }))
                        .child(div().flex_1().min_w_0().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).child(title.clone())),
                )
                .when_some(detail.clone(), |d, s| d.child(div().font_family(MONO).text_size(px(12.)).text_color(t.text_2).truncate().child(s)))
                .child(match answer {
                    Some(a) => div().text_size(px(12.5)).text_color(t.text_3).child(format!("You chose: {a}")).into_any_element(),
                    None => div()
                        .flex()
                        .flex_wrap()
                        .gap(px(6.))
                        .children(options.iter().enumerate().map(|(i, (oid, label, allows))| {
                            let (oid, label, allows) = (oid.clone(), label.clone(), *allows);
                            div()
                                .id(("ask-opt", key * 16 + i))
                                .px(px(12.))
                                .py(px(6.))
                                .rounded(px(8.))
                                .text_size(px(12.5))
                                .font_weight(FontWeight::MEDIUM)
                                .when(allows, |d| d.bg(t.accent).text_color(white()).hover(|d| d.bg(t.accent_2)))
                                .when(!allows, |d| d.border_1().border_color(t.border).text_color(t.text).hover(|d| d.bg(t.surface_hover)))
                                .child(label.clone())
                                .on_click(cx.listener(move |this, _, _, cx| this.answer_ask(request, &oid, &label, cx)))
                        }))
                        .into_any_element(),
                })
                .into_any_element()
        }
        Block::Thinking => div()
            .flex()
            .items_center()
            .gap(px(10.))
            .py(px(6.))
            .text_color(t.text_3)
            .child(icon("clock", 16., t.text_3))
            .child(
                div().with_animation(("think", key), Animation::new(Duration::from_millis(1600)).repeat(), move |d, p| {
                    // The mock's shimmer: a text-3 → text → text-3 gradient (200% wide) slides across
                    // the word. GPUI can't clip a gradient to glyphs, so colour each glyph by where
                    // it sits under the moving band.
                    let word = "Thinking";
                    let n = word.chars().count() as f32;
                    let (c0, c1) = (Rgba::from(t.text_3), Rgba::from(t.text));
                    let centre = 1.5 - 2. * p;
                    let runs: Vec<TextRun> = word
                        .chars()
                        .enumerate()
                        .map(|(i, ch)| {
                            let x = (i as f32 + 0.5) / n;
                            let k = (1. - (x - centre).abs()).clamp(0., 1.);
                            let col = Rgba { r: c0.r + (c1.r - c0.r) * k, g: c0.g + (c1.g - c0.g) * k, b: c0.b + (c1.b - c0.b) * k, a: 1. };
                            TextRun { len: ch.len_utf8(), font: font(FONT), color: col.into(), background_color: None, underline: None, strikethrough: None }
                        })
                        .collect();
                    d.child(StyledText::new(word).with_runs(runs))
                }),
            )
            .into_any_element(),
    }
}

/// One step's label: tool label, or the first line of a stretch of reasoning.
fn step_label(s: &crate::data::Step) -> String {
    if s.thought {
        let line = s.body.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or("Thinking");
        line.trim_matches(|c| c == '*' || c == '#' || c == ' ').chars().take(160).collect()
    } else {
        s.label.clone()
    }
}

/// The agent's work between two replies as one row: "Worked for 12s · 6 tool calls", or the
/// current step while it runs. Click to list the steps; click a step to see its output.
fn work_view(steps: &[crate::data::Step], working: bool, start_ms: u64, end_ms: u64, key: usize, opened: &HashSet<usize>, t: Theme, cx: &mut Context<TakoApp>) -> AnyElement {
    let open = opened.contains(&key);
    let tools = steps.iter().filter(|s| !s.thought).count();
    let errors = steps.iter().filter(|s| s.error).count();
    let head: String = if working {
        steps.iter().rev().find(|s| s.running).or(steps.last()).map(step_label).unwrap_or_else(|| "Working".into())
    } else {
        let secs = end_ms.saturating_sub(start_ms);
        let mut parts = vec![if secs >= 1000 { format!("Worked for {}", crate::agent::feed::fmt_duration(secs)) } else { "Worked".to_string() }];
        if tools > 0 {
            parts.push(format!("{tools} tool call{}", if tools == 1 { "" } else { "s" }));
        } else {
            parts.push("thought".into());
        }
        if errors > 0 {
            parts.push(format!("{errors} failed"));
        }
        parts.join(" · ")
    };
    let chev = |o: bool, size: f32| svg().path("icons/chev-r.svg").size(px(size)).flex_none().text_color(t.text_3).with_transformation(Transformation::rotate(gpui_kit::radians(if o { std::f32::consts::FRAC_PI_2 } else { 0. })));
    let opened: Vec<bool> = (0..steps.len()).map(|k| opened.contains(&step_key(key, k))).collect();
    div()
        .flex()
        .flex_col()
        .child(
            div()
                .id(("work", key))
                .flex()
                .items_center()
                .gap(px(10.))
                .px(px(8.))
                .py(px(6.))
                .mx(px(-8.))
                .rounded(px(8.))
                .text_color(t.text_3)
                .hover(|s| s.bg(t.surface).text_color(t.text_2))
                .child(if working { spinner(("work-spin", key), 13., t.text_3).into_any_element() } else { icon(if errors > 0 { "x" } else { "stars" }, 15., if errors > 0 { t.red } else { t.text_3 }).into_any_element() })
                .child(div().flex_shrink(1.).min_w_0().truncate().child(head))
                .child(chev(open, 15.))
                .child(div().flex_1())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if !this.chat.open_tools.remove(&key) {
                        this.chat.open_tools.insert(key);
                    }
                    cx.notify();
                })),
        )
        .when(open, |d| {
            d.child(
                div()
                    .mt(px(4.))
                    .mb(px(6.))
                    .ml(px(6.))
                    .pl(px(14.))
                    .border_l_1()
                    .border_color(t.border)
                    .flex()
                    .flex_col()
                    .children(steps.iter().enumerate().map(|(k, s)| {
                        let sub = step_key(key, k);
                        let o = opened[k];
                        let has_body = !s.body.trim().is_empty() && !(s.thought && s.body.trim() == step_label(s));
                        let ic: AnyElement = if s.running {
                            spinner(("step-spin", sub), 12., t.text_3).into_any_element()
                        } else {
                            icon(if s.error { "x" } else { s.icon }, 14., if s.error { t.red } else { t.text_3 }).into_any_element()
                        };
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .id(("step", sub))
                                    .flex()
                                    .items_center()
                                    .gap(px(9.))
                                    .px(px(6.))
                                    .py(px(4.))
                                    .rounded(px(6.))
                                    .text_size(px(13.))
                                    .text_color(if s.thought { t.text_3 } else { t.text_2 })
                                    .when(s.thought, |d| d.italic())
                                    .when(has_body, |d| d.hover(|h| h.bg(t.surface).text_color(t.text)))
                                    .child(ic)
                                    .child(div().flex_shrink(1.).min_w_0().truncate().child(step_label(s)))
                                    .when(has_body, |d| d.child(chev(o, 13.)))
                                    .when(has_body, |d| {
                                        d.on_click(cx.listener(move |this, _, _, cx| {
                                            if !this.chat.open_tools.remove(&sub) {
                                                this.chat.open_tools.insert(sub);
                                            }
                                            cx.notify();
                                        }))
                                    }),
                            )
                            .when(o && has_body, |d| {
                                if s.thought {
                                    d.child(div().ml(px(29.)).mb(px(6.)).text_size(px(13.)).text_color(t.text_3).child(md_view(&s.body, t)))
                                } else {
                                    d.child(
                                        div()
                                            .mt(px(2.))
                                            .mb(px(8.))
                                            .ml(px(29.))
                                            .px(px(12.))
                                            .py(px(10.))
                                            .max_h(px(320.))
                                            .overflow_hidden()
                                            .bg(if t.light { hsla(0., 0., 0., 0.04) } else { hsla(0., 0., 0., 0.28) })
                                            .border_1()
                                            .border_color(t.border)
                                            .rounded(px(8.))
                                            .font_family(MONO)
                                            .text_size(px(11.5))
                                            .line_height(relative(1.6))
                                            .children(s.body.lines().take(60).map(|l| {
                                                let c = if l.starts_with('$') { t.text } else if l.starts_with('✓') { t.green } else if l.starts_with('✗') { t.red } else { t.text_2 };
                                                div().text_color(c).child(l.to_string())
                                            })),
                                    )
                                }
                            })
                    })),
            )
        })
        .into_any_element()
}

/// `open_tools` key of step `k` inside the work row with feed key `key`.
fn step_key(key: usize, k: usize) -> usize {
    (1 << 40) | (key << 12) | k
}
