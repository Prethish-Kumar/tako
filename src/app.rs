//! Root view: window chrome, rail, and the layout that hosts every page.

use gpui_kit::prelude::FluentBuilder as _;
use crate::{
    chat::ChatState,
    data::{self, Project, Thread},
    home::HomeState,
    overlays::OverlayState,
    pages::PagesState,
    right::RightState,
    scene::SceneState,
    sidebar::SidebarState,
    theme::{ActiveTheme, ThemeState},
    ui::*,
};
use gpui_kit::*;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum View {
    Home,
    Chats,
    Automations,
    Plugins,
    Settings,
    Stats,
}

actions!(tako, [NextWorktree, PrevWorktree, Dismiss, OpenSettings, ToggleSidebar, ToggleRight, NewChat, FocusSearch, NewTab, CloseTab, NextTab, PrevTab]);

#[derive(Clone, PartialEq, gpui_kit::Action)]
#[action(namespace = tako, no_json)]
pub struct GoTab(pub usize);

pub fn bind_keys(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("cmd-b", ToggleSidebar, None),
        KeyBinding::new("cmd-.", ToggleRight, None),
        KeyBinding::new("cmd-n", NewChat, None),
        KeyBinding::new("cmd-k", FocusSearch, None),
        KeyBinding::new("cmd-t", NewTab, None),
        KeyBinding::new("escape", Dismiss, None),
        KeyBinding::new("cmd-,", OpenSettings, None),
        KeyBinding::new("cmd-w", CloseTab, None),
        KeyBinding::new("cmd-shift-]", NextTab, None),
        KeyBinding::new("cmd-shift-[", PrevTab, None),
        KeyBinding::new("cmd-]", NextTab, None),
        KeyBinding::new("cmd-[", PrevTab, None),
        // Text inputs bind ⌘] / ⌘[ to indent/outdent; switching tabs wins, even while typing.
        KeyBinding::new("cmd-]", NextTab, Some("Input")),
        // ⌘↓ / ⌘↑ step through the worktrees in the sidebar (also while typing; inputs
        // would otherwise use them for start / end of text).
        KeyBinding::new("cmd-down", NextWorktree, None),
        KeyBinding::new("cmd-up", PrevWorktree, None),
        KeyBinding::new("cmd-down", NextWorktree, Some("Input")),
        KeyBinding::new("cmd-up", PrevWorktree, Some("Input")),
        KeyBinding::new("cmd-[", PrevTab, Some("Input")),
    ]);
    for i in 1..=9 {
        cx.bind_keys([KeyBinding::new(Box::leak(format!("cmd-{i}").into_boxed_str()), GoTab(i), None)]);
    }
    // last, so the terminal's Escape outranks the global Dismiss binding
    crate::tools::pty::bind_keys(cx);
}

/// Page-switch motion (the mock's VIEW TRANSITIONS): ~300ms, offsets + opacity only.
/// Home → Chats: the composer glides from Home's centre to the chat's bottom, the side
/// panels slide in and the feed fades up. Back to Home: the composer glides back while the
/// backdrop and stats fade in. Other pages fade up.
pub struct NavFx {
    last: View,
    pub from: View,
    pub at: Option<std::time::Instant>,
    /// Where the composer was laid out on Home / in the chat (unshifted), refreshed every frame.
    pub slot_home: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    pub slot_chat: std::rc::Rc<std::cell::Cell<Option<Bounds<Pixels>>>>,
    /// The composer slot the transition started from.
    pub glide: Option<Bounds<Pixels>>,
    /// True while the outgoing page is being drawn as the fading "ghost" over the new one.
    pub ghost: bool,
}

/// Home ⇄ Chats: the outgoing page fades out over the fully laid-out new one (no empty
/// frames), while the composer glides between its two slots.
pub const GHOST_MS: f32 = 180.;
pub const GLIDE_MS: f32 = 260.;

/// Sidebar / right panel slide: quick, so toggling never feels like waiting.
pub const PANEL_MS: f32 = 150.;
pub const SIDEBAR_W: f32 = 300.;
pub const RIGHT_W: f32 = 340.;

/// Flip a panel and start (or reverse) its slide. Reversing mid-slide continues from
/// roughly where it is instead of jumping.
fn toggle_panel(open: &mut bool, at: &mut Option<std::time::Instant>) {
    *open = !*open;
    if reduced_motion() {
        *at = None;
        return;
    }
    let now = std::time::Instant::now();
    let left_ms = at.map(|t| (PANEL_MS - t.elapsed().as_secs_f32() * 1000.).max(0.)).unwrap_or(0.);
    *at = Some(now.checked_sub(std::time::Duration::from_secs_f32(left_ms / 1000.)).unwrap_or(now));
}

/// 0 (hidden) → 1 (shown) for a panel, eased; keeps frames coming while it moves.
fn panel_k(open: bool, at: &mut Option<std::time::Instant>, window: &mut Window) -> f32 {
    let end = if open { 1. } else { 0. };
    let Some(t0) = *at else { return end };
    let p = t0.elapsed().as_secs_f32() * 1000. / PANEL_MS;
    if p >= 1. {
        *at = None;
        return end;
    }
    window.request_animation_frame();
    let e = ease_snappy(p);
    if open { e } else { 1. - e }
}
impl NavFx {
    fn new(v: View) -> Self {
        NavFx { last: v, from: v, at: None, slot_home: Default::default(), slot_chat: Default::default(), glide: None, ghost: false }
    }
    /// Eased 0 → 1 progress of the running switch for one element; 1 when nothing runs.
    pub fn p(&self, delay_ms: f32, dur_ms: f32) -> f32 {
        match self.at {
            None => 1.,
            Some(at) => ease_snappy(((at.elapsed().as_secs_f32() * 1000. - delay_ms) / dur_ms).clamp(0., 1.)),
        }
    }
    /// A switch from `from` into the current view is running.
    pub fn entering_from(&self, from: View) -> bool {
        self.at.is_some() && self.from == from
    }
    /// The outgoing (ghost) composer's offset: from its own slot towards the new page's slot,
    /// in step with `composer_offset`.
    pub fn ghost_composer_offset(&self, home: bool) -> (f32, f32, bool) {
        let (own, other) = if home { (&self.slot_home, &self.slot_chat) } else { (&self.slot_chat, &self.slot_home) };
        let (Some(src), Some(dst)) = (own.get(), other.get()) else { return (0., 0., true) };
        let k = self.p(0., GLIDE_MS);
        let cx = |b: Bounds<Pixels>| f32::from(b.origin.x) + f32::from(b.size.width) / 2.;
        ((cx(dst) - cx(src)) * k, f32::from(dst.origin.y - src.origin.y) * k, true)
    }
    /// (dx, dy, visible) to add to the composer of the view being entered so it starts where
    /// the old one was. `home` says which composer is asking.
    pub fn composer_offset(&self, home: bool) -> (f32, f32, bool) {
        let (Some(_), Some(g)) = (self.at, self.glide) else { return (0., 0., true) };
        if home == (self.last != View::Home) {
            return (0., 0., true);
        }
        let Some(cur) = (if home { &self.slot_home } else { &self.slot_chat }).get() else { return (0., 0., false) };
        let k = 1. - self.p(0., GLIDE_MS);
        let cx = |b: Bounds<Pixels>| f32::from(b.origin.x) + f32::from(b.size.width) / 2.;
        ((cx(g) - cx(cur)) * k, f32::from(g.origin.y - cur.origin.y) * k, true)
    }
}

pub struct TakoApp {
    pub view: View,
    pub nav: NavFx,
    pub sidebar_open: bool,
    pub right_open: bool,
    /// Slide state of the two side panels (start of the running slide).
    pub sidebar_at: Option<std::time::Instant>,
    pub right_at: Option<std::time::Instant>,
    /// Current slide position of the sidebar, 0 hidden → 1 shown (read by the chat tab bar).
    pub sidebar_k: f32,
    pub threads: Vec<Thread>,
    pub projects: Vec<Project>,
    pub active: usize,
    pub focus: FocusHandle,
    // feature state, one per module
    pub sidebar: SidebarState,
    pub chat: ChatState,
    pub home: HomeState,
    pub right: RightState,
    pub pages: PagesState,
    pub overlays: OverlayState,
    pub scene: SceneState,
    pub ctx: crate::ctx::CtxState,
    pub accounts: crate::accounts::AccountsState,
    animating_theme: bool,
    labels_seen: Vec<(String, String, u32)>,
    pub persist_last: Option<crate::persist::Saved>,
    pub persist_at: Option<std::time::Instant>,
    pub persist_json: String,
    fps: Entity<crate::fps::Fps>,
}

impl TakoApp {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let threads: Vec<Thread> = vec![];
        let mut s = TakoApp {
            view: View::Home,
            nav: NavFx::new(View::Home),
            sidebar_open: true,
            right_open: true,
            sidebar_at: None,
            right_at: None,
            sidebar_k: 1.,
            projects: vec![],
            active: 0,
            focus: cx.focus_handle(),
            sidebar: SidebarState::default(),
            chat: ChatState::new(window, cx),
            home: HomeState::new(window, cx),
            right: RightState::new(window, cx),
            pages: PagesState::new(window, cx),
            overlays: OverlayState::new(window, cx),
            scene: SceneState::new(),
            ctx: crate::ctx::CtxState::new(),
            accounts: crate::accounts::AccountsState::new(window, cx),
            threads,
            animating_theme: false,
            labels_seen: vec![],
            persist_last: None,
            persist_at: None,
            persist_json: String::new(),
            fps: cx.new(|_| crate::fps::Fps::new()),
        };
        s.chat.load(&s.threads, s.active);
        s.restore_state(cx);
        s.refresh_models(cx);
        s.refresh_providers(window, cx); // which providers you're signed in to: the model menu shows only theirs
        s.refresh_usage(false, cx);
        // Shortcuts dispatch along the focused element's path; start with the app root focused.
        window.focus(&s.focus, cx);
        if s.pages.settings.startup == "chats" {
            s.view = View::Chats; // Settings → General → Open on startup
        }
        if std::env::var("TAKO_SNAP").is_err() {
            let marker = std::path::PathBuf::from(std::env::var("HOME").unwrap_or_default()).join(".config/tako/onboarded");
            if !marker.exists() || std::env::var("TAKO_ONBOARDING").is_ok() {
                if let Some(dir) = marker.parent() {
                    let _ = std::fs::create_dir_all(dir);
                }
                let _ = std::fs::write(&marker, "1");
                s.open_onboarding(window, cx);
            }
        }
        crate::snap::setup(&mut s, window, cx);
        s
    }

    /// Scripted actions for snapshots / tests.
    pub fn run_action(&mut self, a: &str, window: &mut Window, cx: &mut Context<Self>) {
        let (k, v) = a.split_once(':').unwrap_or((a, ""));
        match k {
            "send" => {
                let inp = if self.view == View::Home { self.home_input() } else { self.chat.input.clone() };
                inp.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
                self.send(window, cx);
            }
            "fold" => self.fold_project(v, cx),
            "open" => self.open_thread(v.parse().unwrap_or(1), cx),
            "theme" => self.overlays.theme.open = true,
            "view" => self.view = match { if std::env::var_os("TAKO_FRAMELOG").is_some() { eprintln!("-- view:{v} at {:?}", std::time::Instant::now()); } v } {
                "chats" => View::Chats,
                "settings" => View::Settings,
                "auto" => View::Automations,
                "plugins" => View::Plugins,
                _ => View::Home,
            },
            "profile" => self.overlays.profile.open = true,
            "tab" => {
                let i: usize = v.parse().unwrap_or(0);
                if let Some(id) = self.chat.tabs.get(i).map(|t| t.id) {
                    self.activate_tab(id, cx)
                }
            }
            "newtab" => self.open_tab(crate::chat::TabKind::NewTab, "New Tab", cx),
            "slash" => {
                // a picked chip at the caret, as from the "/" menu
                let inp = if self.view == View::Home { self.home_input() } else { self.chat.input.clone() };
                let name = if v.is_empty() { "skill:debug" } else { v };
                inp.update(cx, |s, cx| {
                    if s.replace_with_token(crate::slash::chip_token(name), window, cx).is_ok() {
                        s.insert(" ", window, cx);
                    }
                });
            }
            // snapshots don't load the saved command list: "cmds:skill:debug,compact"
            "cmds" => self.chat.commands = v.split(',').map(|name| crate::agent::harness::Command { name: name.to_string(), description: String::new(), hint: String::new() }).collect(),
            // sign in to an omp provider: "connect:deepseek"
            "connect" => self.connect_provider(v.to_string(), window, cx),
            "type" => {
                let home = self.view == View::Home;
                let inp = if home { self.home_input() } else { self.chat.input.clone() };
                inp.update(cx, |s, cx| s.insert(v.to_string(), window, cx));
                self.slash_changed(home, cx); // `insert` is silent; typing isn't
            }
            "branch" => self.ctx.branch = v.to_string(),
            "project" => self.ctx.project = v.to_string(),
            "nosidebar" => self.sidebar_open = false,
            "dump" => {
                let tab = self.chat.tabs.iter().find(|t| t.id == self.chat.active_tab).map(|t| t.name.clone()).unwrap_or_default();
                eprintln!(
                    "STATE {v}: view={:?} thread={} tab={tab} collapsed={:?} theme_open={} profile_open={} ctx_open={:?} scene={} pal={} sidebar={} right={} np={}",
                    self.view,
                    self.active,
                    self.sidebar.collapsed,
                    self.overlays.theme.open,
                    self.overlays.profile.open,
                    self.ctx.open,
                    self.scene.id,
                    cx.global::<ThemeState>().pal,
                    self.sidebar_open,
                    self.right_open,
                    self.sidebar.np.is_some()
                );
            }
            "search" => {
                self.toggle_search(window, cx);
                if !v.is_empty() {
                    if let Some(s) = self.sidebar.search.clone() {
                        s.update(cx, |s, cx| s.set_value(v.to_string(), window, cx));
                    }
                }
            }
            "group" => self.sidebar.group_by_label = v == "label",
            "ctx" => {
                let k: &'static str = match v { "access" => "access", "env" => "env", "project" => "project", "branch" => "branch", _ => "model" };
                self.open_ctx(k, window, cx);
            }
            "toast" => self.toast(v.to_string(), cx),
            "select" => {
                self.set_sel_mode(true, cx);
                for id in v.split(',').filter_map(|s| s.parse().ok()) {
                    self.sidebar.sel.insert(id);
                }
            }
            "pjmenu" => self.sidebar.menu = Some(v.to_string()),
            "pjpick" => self.sidebar.picker = Some(v.to_string()),
            "rename" => self.start_rename(v, window, cx),
            // a chat's right-click menu, its delete confirmation, rename and delete: "wtmenu:3"
            "wtmenu" => self.open_wt_menu(v.parse().unwrap_or(0), point(px(150.), px(230.)), cx),
            "wtconfirm" => {
                self.open_wt_menu(v.parse().unwrap_or(0), point(px(150.), px(230.)), cx);
                if let Some(m) = self.sidebar.wt_menu.as_mut() {
                    m.confirm = true;
                }
            }
            "wtrename" => self.start_wt_rename(v.parse().unwrap_or(0), window, cx),
            "wtdelete" => self.delete_threads(v.split(',').filter_map(|s| s.parse().ok()).collect(), cx),
            "newproject" => self.open_new_project(window, cx),
            "archive" => {
                let ids: Vec<usize> = v.split(',').filter_map(|s| s.parse().ok()).collect();
                self.archive_threads(ids, "Archived", cx);
            }
            "noright" => self.right_open = false,
            _ => self.run_ext_action(k, v, window, cx),
        }
        cx.notify();
    }

    pub fn thread(&self) -> &Thread {
        // with no chats yet, an empty stand-in keeps the views that ask for "the current chat" simple
        static NONE: std::sync::LazyLock<Thread> = std::sync::LazyLock::new(|| Thread {
            id: 0,
            title: String::new(),
            repo: String::new(),
            pr: 0,
            pr_state: data::PrState::Draft,
            branch: String::new(),
            running: false,
            unread: false,
            ago_min: 0,
            path: None,
        });
        self.threads.iter().find(|t| t.id == self.active).or(self.threads.first()).unwrap_or(&NONE)
    }

    pub fn open_thread(&mut self, id: usize, cx: &mut Context<Self>) {
        self.active = id;
        self.view = View::Chats;
        if let Some(t) = self.threads.iter_mut().find(|t| t.id == id) {
            t.unread = false;
        }
        let threads = self.threads.clone();
        self.chat.load(&threads, id);
        cx.notify();
    }

    pub fn go(&mut self, v: View, cx: &mut Context<Self>) {
        self.view = v;
        cx.notify();
    }

    /// The mock has one label list for the whole app; the sidebar, Settings and
    /// Automations each keep a copy, so propagate whichever one changed.
    fn sync_labels(&mut self) {
        let side: Vec<(String, String, u32)> = self.sidebar.labels.iter().map(|l| (l.id.clone(), l.name.clone(), l.color)).collect();
        let set: Vec<(String, String, u32)> = self.pages.settings.labels.iter().map(|l| (l.id.clone(), l.name.clone(), l.c)).collect();
        let aut: Vec<(String, String, u32)> = self.pages.auto.labels.iter().map(|l| (l.id.clone(), l.name.clone(), l.c)).collect();
        let pick = if self.labels_seen.is_empty() {
            side.clone() // start from the sidebar's (the mock's) defaults
        } else if side != self.labels_seen {
            side.clone()
        } else if set != self.labels_seen {
            set.clone()
        } else if aut != self.labels_seen {
            aut.clone()
        } else {
            return;
        };
        self.sidebar.labels = pick.iter().map(|(id, name, c)| crate::sidebar::LabelDef { id: id.clone(), name: name.clone(), color: *c }).collect();
        self.pages.settings.labels = pick.iter().map(|(id, name, c)| crate::pages::settings::Lbl { id: id.clone(), name: name.clone(), c: *c }).collect();
        self.pages.auto.labels = pick.iter().map(|(id, name, c)| crate::pages::automations::Lbl { id: id.clone(), name: name.clone(), c: *c }).collect();
        self.labels_seen = pick;
    }

    /// Theme colour transitions + anything else that animates app-wide.
    fn tick_theme(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let anim = cx.global_mut::<ThemeState>().tick();
        if anim {
            self.animating_theme = true;
            window.request_animation_frame();
        } else if self.animating_theme {
            self.animating_theme = false;
        }
    }

    fn render_titlebar(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        let full = self.is_empty_layout() || !self.sidebar_open;
        let tb_btn = |id: &'static str, ic: &'static str| {
            div()
                .id(id)
                .p(px(6.))
                .rounded(px(6.))
                .text_color(t.text_3)
                .hover(|s| s.bg(t.surface_hover).text_color(t.text))
                .child(icon(ic, 16., t.text_3))
        };
        div()
            .absolute()
            .top_0()
            .left_0()
            .h(px(44.))
            .when(full, |d| d.right_0())
            .when(!full, |d| d.w(px(52. + 300.)))
            .flex()
            .items_center()
            .gap(px(12.))
            .pl(px(14. + 64.))
            .pr(px(14.))
            .child(tb_btn("tb-sidebar", "sidebar").on_click(cx.listener(|this, _, _, cx| {
                toggle_panel(&mut this.sidebar_open, &mut this.sidebar_at);
                cx.notify();
            })))
            .child(tb_btn("tb-left", "left"))
            .child(tb_btn("tb-right", "right"))
            .when(self.is_empty_layout(), |d| d.child(div().flex_1()).child(self.render_tb_right(cx)))
    }

    pub fn render_tb_right(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        let b = |id: &'static str, ic: &'static str| {
            div().id(id).p(px(6.)).rounded(px(6.)).hover(|s| s.bg(t.surface_hover)).child(icon(ic, 16., t.text_3))
        };
        div()
            .flex()
            .items_center()
            .gap(px(2.))
            .child(b("tb-panel", "panel-r").on_click(cx.listener(|this, _, _, cx| {
                toggle_panel(&mut this.right_open, &mut this.right_at);
                cx.notify();
            })))
    }

    fn render_rail(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        let view = self.view;
        let btn = |id: &'static str, ic: &'static str, active: bool| {
            div()
                .id(id)
                .size(px(36.))
                .rounded(px(9.))
                .flex()
                .items_center()
                .justify_center()
                .when(active, |d| d.bg(t.surface_active))
                .when(!active, |d| d.hover(|s| s.bg(t.surface_hover)))
                .child(icon(ic, 19., if active { t.text } else { t.text_3 }))
        };
        div()
            .w(px(52.))
            .h_full()
            .flex_none()
            .flex()
            .flex_col()
            .items_center()
            .gap(px(6.))
            .pt(px(54.))
            .pb(px(10.))
            .child(btn("rail-home", "home", view == View::Home).on_click(cx.listener(|this, _, _, cx| this.go(View::Home, cx))))
            .child(btn("rail-chats", "inbox", view == View::Chats).on_click(cx.listener(|this, _, _, cx| this.go(View::Chats, cx))))
            .child(btn("rail-auto", "bolt", view == View::Automations).on_click(cx.listener(|this, _, _, cx| this.go(View::Automations, cx))))
            .child(btn("rail-plugins", "plug", view == View::Plugins).on_click(cx.listener(|this, _, _, cx| this.go(View::Plugins, cx))))
            .child(div().flex_1())
            .child(
                btn("rail-theme", "palette", self.overlays.theme.open)
                    .relative()
                    // record the button's bounds so the theme popover anchors beside it
                    .child({
                        let anchor = self.overlays.theme.anchor.clone();
                        canvas(move |bounds, _, _| anchor.set(Some(bounds)), |_, _, _, _| {}).absolute().top_0().left_0().size_full()
                    })
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.overlays.theme.open = !this.overlays.theme.open;
                        cx.notify();
                    })),
            )
            .child(btn("rail-settings", "gear", view == View::Settings).on_click(cx.listener(|this, _, _, cx| this.go(View::Settings, cx))))
            .child(self.render_usage_ring(cx))
            .child(
                div()
                    .id("avatar")
                    .size(px(30.))
                    .rounded_full()
                    .bg(t.accent)
                    // the mock's .on ring while the Stats page is open
                    .when(view == View::Stats, |d| {
                        d.shadow(vec![
                            BoxShadow { color: t.bg, offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(2.), inset: false },
                            BoxShadow { color: t.accent.opacity(0.7), offset: point(px(0.), px(0.)), blur_radius: px(0.), spread_radius: px(4.), inset: false },
                        ])
                    })
                    .flex()
                    .items_center()
                    .justify_center()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(white())
                    .child("P")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.overlays.profile.open = !this.overlays.profile.open;
                        cx.notify();
                    })),
            )
    }

    /// The chat pane's backdrop bleed: the scene's pre-blurred still, under the theme bg
    /// at (1 - bleed) opacity. Not live — GPUI has no backdrop-filter (see scene/blur.rs).
    fn render_bleed(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = cx.t();
        let bleed = cx.global::<ThemeState>().bleed;
        if bleed <= 0.001 {
            return None;
        }
        let im = crate::scene::blur::blurred(self.scene.id, t.light);
        Some(
            div()
                .absolute()
                .inset_0()
                .child(img(ImageSource::Render(im)).absolute().inset_0().size_full().object_fit(ObjectFit::Cover))
                .child(div().absolute().inset_0().bg(t.bg.opacity(1. - bleed)))
                .into_any_element(),
        )
    }

    /// The page being left, drawn over the new one and fading out (Home ⇄ Chats only).
    fn render_nav_ghost(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let at = self.nav.at?;
        let from = self.nav.from;
        if !matches!((from, self.view), (View::Home, View::Chats) | (View::Chats, View::Home)) {
            return None;
        }
        let p = (at.elapsed().as_secs_f32() * 1000. / GHOST_MS).clamp(0., 1.);
        if p >= 1. {
            return None;
        }
        let a = 1. - ease_snappy(p);
        let t = cx.t();
        self.nav.ghost = true;
        let ghost = div().id("nav-ghost").absolute().top_0().bottom_0().left(px(52.)).right_0().bg(t.bg).opacity(a);
        let el = if from == View::Home {
            ghost.pt(px(44.)).pr(px(12.)).pb(px(12.)).child(self.render_home(window, cx)).into_any_element()
        } else {
            let mut row = ghost.flex();
            if self.sidebar_open {
                row = row.child(self.render_sidebar(window, cx));
            }
            row = row.child(div().flex_1().min_w_0().h_full().relative().children(self.render_bleed(cx)).child(self.render_chat(window, cx)));
            if self.right_open {
                row = row.child(self.render_right(window, cx));
            }
            row.into_any_element()
        };
        self.nav.ghost = false;
        Some(el)
    }

    pub fn is_empty_layout(&self) -> bool {
        self.view != View::Chats
    }
}

impl Render for TakoApp {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.tick_theme(window, cx);
        self.sync_labels();
        self.persist_tick(cx);
        let t = cx.t();
        let view = self.view;
        let empty = self.is_empty_layout();
        // While the onboarding covers the window the app behind isn't drawn (the mock
        // hides .app), so the shared backdrop entity is only rendered once.
        let covered = self.onboarding_covers();
        if view != self.nav.last {
            let from = self.nav.last;
            self.nav.last = view;
            if !covered && !reduced_motion() {
                self.nav.from = from;
                self.nav.at = Some(std::time::Instant::now());
                self.nav.glide = match from {
                    View::Home => self.nav.slot_home.get(),
                    View::Chats => self.nav.slot_chat.get(),
                    _ => None,
                };
                self.home.fast = view == View::Home;
            }
        }
        if let Some(at) = self.nav.at {
            if at.elapsed().as_millis() > 420 {
                self.nav.at = None;
            } else {
                window.request_animation_frame();
            }
        }
        let page_p = if matches!(view, View::Automations | View::Plugins | View::Settings | View::Stats) { self.nav.p(0., 260.) } else { 1. };
        let sb_k = panel_k(self.sidebar_open, &mut self.sidebar_at, window);
        let rp_k = panel_k(self.right_open, &mut self.right_at, window);
        self.sidebar_k = sb_k;
        let show_sidebar = !covered && !empty && sb_k > 0.;
        let show_right = !covered && !empty && rp_k > 0.;

        let main: AnyElement = if covered { div().into_any_element() } else { match view {
            View::Home => self.render_home(window, cx).into_any_element(),
            View::Chats => self.render_chat(window, cx).into_any_element(),
            View::Automations => self.render_automations(window, cx).into_any_element(),
            View::Plugins => self.render_plugins(window, cx).into_any_element(),
            View::Settings => self.render_settings(window, cx).into_any_element(),
            View::Stats => self.render_stats(window, cx).into_any_element(),
        } };

        div()
            .id("tako")
            .track_focus(&self.focus)
            .key_context("Tako")
            .on_action(cx.listener(|this, _: &ToggleSidebar, _, cx| {
                toggle_panel(&mut this.sidebar_open, &mut this.sidebar_at);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &ToggleRight, _, cx| {
                toggle_panel(&mut this.right_open, &mut this.right_at);
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &NewChat, _, cx| this.go(View::Home, cx)))
            .on_action(cx.listener(|this, _: &FocusSearch, window, cx| this.toggle_search(window, cx)))
            .on_action(cx.listener(|this, _: &NewTab, _, cx| this.tab_key("t", false, cx)))
            .on_action(cx.listener(|this, _: &OpenSettings, _, cx| this.go(View::Settings, cx)))
            .on_action(cx.listener(|this, _: &NextWorktree, _, cx| this.step_worktree(1, cx)))
            .on_action(cx.listener(|this, _: &PrevWorktree, _, cx| this.step_worktree(-1, cx)))
            // Escape closes whatever menu / popover / dialog is open (the mock's Escape handlers).
            .on_action(cx.listener(|this, _: &Dismiss, _, cx| {
                this.ctx.open = None;
                this.overlays.theme.open = false;
                this.overlays.profile.open = false;
                this.sidebar.menu = None;
                this.sidebar.picker = None;
                this.sidebar.new_label = None;
                this.sidebar.np = None;
                this.sidebar.wt_menu = None;
                this.sidebar.renaming_wt = None;
                if this.sidebar.sel_mode {
                    this.set_sel_mode(false, cx);
                }
                cx.notify();
            }))
            .on_action(cx.listener(|this, _: &CloseTab, _, cx| this.tab_key("w", false, cx)))
            .on_action(cx.listener(|this, _: &NextTab, _, cx| this.tab_key("]", true, cx)))
            .on_action(cx.listener(|this, _: &PrevTab, _, cx| this.tab_key("[", true, cx)))
            .on_action(cx.listener(|this, a: &GoTab, _, cx| this.tab_key(&a.0.to_string(), false, cx)))
            .size_full()
            .relative()
            .bg(t.bg)
            .text_color(t.text)
            .font_family(FONT)
            .text_size(px(14.))
            // Browsers use line-height: normal (~1.2 for Inter); GPUI defaults to 1.618.
            .line_height(relative(1.21))
            .flex()
            .when(!covered, |d| d.child(self.render_rail(cx)))
            .when(show_sidebar, |d| {
                let el = self.render_sidebar(window, cx).into_any_element();
                d.child(slide_panel("sidebar-slide", el, SIDEBAR_W, sb_k, true))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .relative()
                    .when(view == View::Home, |d| d.pt(px(44.)).pr(px(12.)).pb(px(12.)))
                    .when(view == View::Chats && !covered, |d| d.children(self.render_bleed(cx)))
                    .child(div().size_full().relative().top(px(8. * (1. - page_p))).opacity(page_p).child(main)),
            )
            .when(show_right, |d| {
                let el = self.render_right(window, cx).into_any_element();
                d.child(slide_panel("right-slide", el, RIGHT_W, rp_k, false))
            })
            .children((!covered).then(|| self.render_nav_ghost(window, cx)).flatten())
            .when(!covered, |d| d.child(self.render_titlebar(window, cx)))
            .children(self.render_overlays(window, cx))
            .children(self.render_new_project(window, cx))
            .children(self.render_toast(window, cx))
            .child(self.fps.clone())
    }
}

/// Wrap a side panel so it slides: the slot's width follows `k` while the panel keeps its
/// full width inside (no reflow). The left panel slides out to the left, the right one to
/// the right; a light fade rides along.
fn slide_panel(id: &'static str, el: AnyElement, w: f32, k: f32, left: bool) -> AnyElement {
    if k >= 1. {
        return el;
    }
    div()
        .id(id)
        .h_full()
        .flex_none()
        .overflow_hidden()
        .w(px(w * k))
        .child(
            div()
                .h_full()
                .w(px(w))
                .flex_none()
                .when(left, |d| d.ml(px(-w * (1. - k))))
                .opacity(0.35 + 0.65 * k)
                .child(el),
        )
        .into_any_element()
}
