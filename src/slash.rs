//! The composer's "/" menu: the agent's slash commands and skills, filtered as you type.
//! Picking one fills in "/name " (or sends it straight away when it takes no arguments);
//! the agent runs it when the prompt arrives.

use crate::{agent::harness::Command, app::TakoApp, theme::{ActiveTheme, Theme}, ui::*};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

actions!(tako_slash, [SlashUp, SlashDown, SlashPick, SlashComplete, SlashClose, SlashUntoken]);

/// While the menu is open its wrapper has the "SlashMenu" context, so these win over the
/// text input's own arrows / Enter / Tab / Esc (bound later = higher precedence).
pub fn bind_keys(cx: &mut App) {
    let ctx = Some("SlashMenu > Input");
    cx.bind_keys([
        KeyBinding::new("up", SlashUp, ctx),
        KeyBinding::new("down", SlashDown, ctx),
        KeyBinding::new("ctrl-p", SlashUp, ctx),
        KeyBinding::new("ctrl-n", SlashDown, ctx),
        KeyBinding::new("enter", SlashPick, ctx),
        KeyBinding::new("tab", SlashComplete, ctx),
        KeyBinding::new("escape", SlashClose, ctx),
        // Backspace in an empty composer takes the command chip off
        KeyBinding::new("backspace", SlashUntoken, Some("SlashToken > Input")),
    ]);
}

/// "/que" → Some("que"): the menu is for the first word only.
pub fn query(text: &str) -> Option<&str> {
    let rest = text.strip_prefix('/')?;
    (!rest.contains(char::is_whitespace)).then_some(rest)
}

/// Commands matching `q`: name prefix first (a skill's name counts without "skill:"),
/// then name contains, then description contains. Original order within each.
pub fn matches<'a>(cmds: &'a [Command], q: &str) -> Vec<&'a Command> {
    let q = q.to_lowercase();
    let mut ranked: Vec<(u8, usize, &Command)> = cmds
        .iter()
        .enumerate()
        .filter_map(|(i, c)| {
            let name = c.name.to_lowercase();
            let bare = name.strip_prefix("skill:").unwrap_or(&name);
            let rank = if name.starts_with(&q) || bare.starts_with(&q) {
                0
            } else if name.contains(&q) {
                1
            } else if c.description.to_lowercase().contains(&q) {
                2
            } else {
                return None;
            };
            Some((rank, i, c))
        })
        .collect();
    ranked.sort_by_key(|&(r, i, _)| (r, i));
    ranked.into_iter().map(|(.., c)| c).collect()
}

/// A command or skill as a chip: in the composer once picked, and in sent messages.
pub fn command_chip(name: &str, t: Theme) -> Div {
    let skill = name.starts_with("skill:");
    let shown = name.trim_start_matches("skill:");
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(5.))
        .px(px(8.))
        .h(px(24.))
        .rounded(px(7.))
        .bg(t.accent.opacity(0.14))
        .border_1()
        .border_color(t.accent.opacity(0.35))
        .text_size(px(13.))
        .text_color(t.accent)
        .child(icon(if skill { "spark" } else { "term" }, 13., t.accent))
        .child(div().font_weight(FontWeight::MEDIUM).child(if skill { shown.to_string() } else { format!("/{shown}") }))
}

/// "/name rest" → ("name", "rest") for a message that starts with a command.
pub fn split_command(text: &str) -> Option<(&str, &str)> {
    let rest = text.strip_prefix('/')?;
    let (name, args) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
    let ok = !name.is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'));
    ok.then(|| (name, args.trim()))
}

impl TakoApp {
    /// The chip waiting in a composer (the picked command), if any.
    pub fn slash_token(&mut self, home: bool) -> &mut Option<Command> {
        if home { &mut self.chat.token_home } else { &mut self.chat.token_chat }
    }

    fn slash_input(&self, home: bool) -> Entity<gpui_kit::component::input::TextareaState> {
        if home { self.chat.home_input.clone() } else { self.chat.input.clone() }
    }

    /// The commands to offer: the active chat's, else the last list any agent sent.
    pub fn slash_commands(&self, home: bool) -> &[Command] {
        if !home {
            if let Some(l) = self.chat.live.get(&self.active).filter(|l| !l.commands.is_empty()) {
                return &l.commands;
            }
        }
        &self.chat.commands
    }

    /// The menu's rows, or None when it's closed.
    pub fn slash_items(&self, home: bool, cx: &App) -> Option<Vec<Command>> {
        if self.chat.slash_closed {
            return None;
        }
        let text = self.slash_input(home).read(cx).value().to_string();
        let q = query(&text)?;
        let cmds = self.slash_commands(home);
        if cmds.is_empty() {
            return q.is_empty().then(Vec::new); // the "not loaded yet" note
        }
        let m: Vec<Command> = matches(cmds, q).into_iter().cloned().collect();
        (!m.is_empty()).then_some(m)
    }

    /// The input changed: reset the highlight, and reopen once the "/" is gone.
    pub fn slash_changed(&mut self, home: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.chat.slash_sel = 0;
        let text = self.slash_input(home).read(cx).value().to_string();
        if !text.starts_with('/') {
            self.chat.slash_closed = false;
        }
        // typed out in full ("/compact "): it becomes a chip too
        if self.slash_token(home).is_none() && text.contains(char::is_whitespace) {
            if let Some((name, _)) = split_command(&text) {
                if let Some(c) = self.slash_commands(home).iter().find(|c| c.name == name).cloned() {
                    let rest = text[1 + name.len()..].trim_start().to_string();
                    *self.slash_token(home) = Some(c);
                    self.slash_input(home).update(cx, |s, cx| s.set_value(rest, window, cx));
                }
            }
        }
    }

    fn slash_move(&mut self, home: bool, by: isize, cx: &mut Context<Self>) {
        let n = self.slash_items(home, cx).map(|v| v.len()).unwrap_or(0);
        if n == 0 {
            return;
        }
        self.chat.slash_sel = (self.chat.slash_sel as isize + by).rem_euclid(n as isize) as usize;
        self.chat.slash_scroll.scroll_to_item(self.chat.slash_sel);
        cx.notify();
    }

    /// Use row `i`: "/name " to type arguments after, or send it now when `run` and it
    /// takes none. Returns false when the menu had nothing to pick.
    pub fn slash_pick(&mut self, home: bool, i: usize, run: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.slash_items(home, cx).and_then(|v| v.into_iter().nth(i)) else { return false };
        let input = self.slash_input(home);
        if run && c.hint.is_empty() {
            input.update(cx, |s, cx| s.set_value(format!("/{}", c.name), window, cx));
            self.send(window, cx);
        } else {
            *self.slash_token(home) = Some(c);
            input.update(cx, |s, cx| s.set_value("", window, cx));
        }
        self.chat.slash_sel = 0;
        cx.notify();
        true
    }

    /// The key handlers for the composer's input wrapper while the menu is open.
    pub fn slash_keys(&mut self, d: Div, home: bool, menu: bool, untoken: bool, cx: &mut Context<Self>) -> Div {
        let d = match (menu, untoken) {
            (true, true) => d.key_context("SlashMenu SlashToken"),
            (true, false) => d.key_context("SlashMenu"),
            (false, true) => d.key_context("SlashToken"),
            (false, false) => return d,
        };
        d.on_action(cx.listener(move |this, _: &SlashUntoken, _, cx| {
            *this.slash_token(home) = None;
            cx.notify();
        }))
            .on_action(cx.listener(move |this, _: &SlashUp, _, cx| this.slash_move(home, -1, cx)))
            .on_action(cx.listener(move |this, _: &SlashDown, _, cx| this.slash_move(home, 1, cx)))
            .on_action(cx.listener(move |this, _: &SlashPick, window, cx| {
                let i = this.chat.slash_sel;
                if !this.slash_pick(home, i, true, window, cx) {
                    this.send(window, cx);
                }
            }))
            .on_action(cx.listener(move |this, _: &SlashComplete, window, cx| {
                let i = this.chat.slash_sel;
                this.slash_pick(home, i, false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SlashClose, _, cx| {
                this.chat.slash_closed = true;
                cx.notify();
            }))
    }

    /// The menu, laid out above the composer card (its parent must be `relative`).
    pub fn render_slash_menu(&mut self, home: bool, items: Vec<Command>, cx: &mut Context<Self>) -> AnyElement {
        let t = cx.t();
        let sel = self.chat.slash_sel.min(items.len().saturating_sub(1));
        let n = items.len();
        let skills = items.iter().filter(|c| c.is_skill()).count();
        let foot = if n == 0 {
            "Commands appear once the agent has started in a chat".to_string()
        } else {
            format!("{} command{}{} · ↑↓ to move · ↵ to run · ⇥ to fill in · esc", n - skills, if n - skills == 1 { "" } else { "s" }, if skills > 0 { format!(" · {skills} skill{}", if skills == 1 { "" } else { "s" }) } else { String::new() })
        };
        div()
            .absolute()
            .left(px(32.))
            .right(px(32.))
            .bottom(relative(1.))
            .pb(px(8.))
            .child(
                div()
                    .occlude()
                    .flex()
                    .flex_col()
                    .rounded(px(12.))
                    .border_1()
                    .border_color(t.border)
                    .bg(t.composer_card)
                    .shadow_lg()
                    .overflow_hidden()
                    .when(n > 0, |d| {
                        d.child(
                            div()
                                .id("slash-menu")
                                .track_scroll(&self.chat.slash_scroll)
                                .max_h(px(330.))
                                .overflow_y_scroll()
                                .py(px(4.))
                                .children(items.into_iter().enumerate().map(|(i, c)| {
                                    let on = i == sel;
                                    let skill = c.is_skill();
                                    let name = if skill { c.name.trim_start_matches("skill:").to_string() } else { c.name.clone() };
                                    div()
                                        .id(("slash", i))
                                        .flex()
                                        .items_center()
                                        .gap(px(10.))
                                        .mx(px(4.))
                                        .px(px(10.))
                                        .py(px(6.))
                                        .rounded(px(8.))
                                        .text_size(px(13.))
                                        .when(on, |d| d.bg(t.surface_hover))
                                        .hover(|d| d.bg(t.surface_hover))
                                        .child(icon(if skill { "spark" } else { "term" }, 14., if on { t.text } else { t.text_3 }))
                                        .child(div().flex_none().font_family(MONO).text_color(t.text).child(format!("/{name}")))
                                        .when(!c.hint.is_empty() && !skill, |d| d.child(div().flex_none().max_w(px(180.)).truncate().font_family(MONO).text_size(px(12.)).text_color(t.text_3).child(c.hint.clone())))
                                        .child(div().flex_1().min_w_0().truncate().text_color(t.text_2).child(c.description.clone()))
                                        .when(skill, |d| d.child(div().flex_none().px(px(6.)).py(px(1.)).rounded(px(5.)).bg(t.surface_active).text_size(px(11.)).text_color(t.text_2).child("skill")))
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.slash_pick(home, i, false, window, cx);
                                        }))
                                })),
                        )
                    })
                    .child(div().px(px(14.)).py(px(7.)).border_t_1().border_color(t.border).text_size(px(11.5)).text_color(t.text_3).child(foot)),
            )
            .into_any_element()
    }
}
