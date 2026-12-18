//! The composer's "/" menu: the agent's slash commands and skills, filtered as you type.
//! A picked (or typed-out) one becomes a chip inside the text — an atomic token of the
//! input whose text is "/name" — so the prompt is sent as typed and the agent runs it.

use crate::{agent::harness::Command, app::TakoApp, theme::{ActiveTheme, Theme}, ui::*};
use gpui_kit::component::input::{InlineToken, TextareaState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

actions!(tako_slash, [SlashUp, SlashDown, SlashPick, SlashComplete, SlashClose]);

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
    ]);
}

/// The "/word" the caret ends: (byte offset of its "/", the text after it). It starts the
/// prompt or follows whitespace, so "hi /deb|" asks as well as "/deb|".
pub fn query_at(text: &str, caret: usize) -> Option<(usize, &str)> {
    let before = text.get(..caret)?;
    if text[caret..].starts_with(|c: char| !c.is_whitespace()) {
        return None; // the caret is inside a word
    }
    let start = before.char_indices().rev().find(|(_, c)| c.is_whitespace()).map_or(0, |(i, c)| i + c.len_utf8());
    Some((start, before[start..].strip_prefix('/')?))
}

/// Where chips go: (range of "/name", name). What omp runs: a "/skill:name" anywhere in the
/// prompt, any other "/name" only as its first word (and then no skills after it).
pub fn chip_spans(text: &str) -> Vec<(std::ops::Range<usize>, &str)> {
    let mut out = vec![];
    let words = text.split(char::is_whitespace).filter(|w| !w.is_empty());
    for (i, word) in words.enumerate() {
        let start = word.as_ptr() as usize - text.as_ptr() as usize;
        let Some(name) = word.strip_prefix('/').filter(|n| valid_name(n)) else { continue };
        let skill = name.starts_with("skill:");
        if skill || i == 0 {
            out.push((start..start + word.len(), name));
        }
        if i == 0 && !skill {
            break;
        }
    }
    out
}

fn valid_name(name: &str) -> bool {
    !name.trim_start_matches("skill:").is_empty() && name.chars().all(|c| c.is_alphanumeric() || matches!(c, '-' | '_' | ':' | '.'))
}

/// The input token for a command: its text is what's sent, its label what the chip shows.
pub fn chip_token(name: &str) -> InlineToken {
    InlineToken::new(name.to_string(), format!("/{name}")).with_label(name.trim_start_matches("skill:").to_string())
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

impl TakoApp {
    fn slash_input(&self, home: bool) -> Entity<TextareaState> {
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

    /// The "/query" the caret ends in this composer: (where its "/" is, the query, whether
    /// only skills fit there — anything but the first word can only run a skill).
    fn slash_query(&self, home: bool, cx: &App) -> Option<(usize, String, bool)> {
        let s = self.slash_input(home).read(cx);
        let sel = s.selected_range();
        if !sel.is_empty() {
            return None;
        }
        let text = s.value();
        let (start, q) = query_at(&text, sel.end)?;
        if s.tokens().iter().any(|t| t.range().start == start) {
            return None; // the caret is right after a chip
        }
        let lead = text[..start].trim().is_empty();
        // after a leading plain command nothing else runs
        if !lead && text.split_whitespace().next().is_some_and(|w| w.starts_with('/') && !w.starts_with("/skill:")) {
            return None;
        }
        Some((start, q.to_string(), !lead))
    }

    /// The menu's rows, or None when it's closed.
    pub fn slash_items(&self, home: bool, cx: &App) -> Option<Vec<Command>> {
        if self.chat.slash_closed {
            return None;
        }
        let (_, q, skills_only) = self.slash_query(home, cx)?;
        let cmds = self.slash_commands(home);
        if cmds.is_empty() {
            return q.is_empty().then(Vec::new); // the "not loaded yet" note
        }
        // mid-prompt, by name only: "see /tmp" shouldn't offer a skill whose blurb says "tmp"
        let fits = |c: &&Command| !skills_only || (c.is_skill() && c.name.to_lowercase().contains(&q.to_lowercase()));
        let m: Vec<Command> = matches(cmds, &q).into_iter().filter(fits).cloned().collect();
        (!m.is_empty()).then_some(m)
    }

    /// The input changed: reset the highlight, reopen once the "/query" is gone, and turn
    /// commands typed out in full ("hi /skill:debug ") into chips.
    pub fn slash_changed(&mut self, home: bool, cx: &mut Context<Self>) {
        self.chat.slash_sel = 0;
        if self.slash_query(home, cx).is_none() {
            self.chat.slash_closed = false;
        }
        let input = self.slash_input(home);
        let mut content = input.read(cx).content();
        let text = content.text().clone();
        let mut added = false;
        for (range, name) in chip_spans(&text) {
            let typed_out = text[range.end..].starts_with(char::is_whitespace);
            let chipped = content.tokens().iter().any(|t| t.range().start < range.end && range.start < t.range().end);
            if !typed_out || chipped || !self.slash_commands(home).iter().any(|c| c.name == name) {
                continue;
            }
            if let Ok(next) = content.clone().with_token(range, chip_token(name)) {
                content = next;
                added = true;
            }
        }
        if added {
            input.update(cx, |s, cx| s.set_tokens(content, cx)).ok();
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

    /// Use row `i`: its chip replaces the "/query", then type arguments after it, or send the
    /// prompt now when `run` and it takes none. Returns false when the menu had nothing to pick.
    pub fn slash_pick(&mut self, home: bool, i: usize, run: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.slash_items(home, cx).and_then(|v| v.into_iter().nth(i)) else { return false };
        let Some((start, ..)) = self.slash_query(home, cx) else { return false };
        self.slash_input(home).update(cx, |s, cx| {
            let caret = s.cursor();
            if s.replace_range_with_token(start..caret, chip_token(&c.name), window, cx).is_ok() {
                s.insert(" ", window, cx);
            }
        });
        if run && c.hint.is_empty() {
            self.send(window, cx);
        }
        self.chat.slash_sel = 0;
        cx.notify();
        true
    }

    /// The key handlers for the composer's input wrapper while the menu is open.
    pub fn slash_keys(&mut self, d: Div, home: bool, menu: bool, cx: &mut Context<Self>) -> Div {
        if !menu {
            return d;
        }
        d.key_context("SlashMenu")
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

#[cfg(test)]
mod tests {
    use super::{chip_spans, query_at};

    fn names(text: &str) -> Vec<&str> {
        chip_spans(text).into_iter().map(|(r, n)| {
            assert_eq!(&text[r], format!("/{n}"));
            n
        }).collect()
    }

    #[test]
    fn skills_chip_anywhere_commands_only_first() {
        assert_eq!(names("hi /skill:debug the crash"), ["skill:debug"]);
        assert_eq!(names("/skill:a then /skill:b"), ["skill:a", "skill:b"]);
        assert_eq!(names("/compact keep the plan"), ["compact"]);
        assert_eq!(names("please /compact now"), Vec::<&str>::new());
        // omp runs nothing after a leading plain command
        assert_eq!(names("/compact /skill:debug"), ["compact"]);
        assert_eq!(names("see /usr/bin or /skill: or a/skill:x"), Vec::<&str>::new());
    }

    #[test]
    fn query_is_the_slash_word_the_caret_ends() {
        assert_eq!(query_at("/deb", 4), Some((0, "deb")));
        assert_eq!(query_at("hi /deb", 7), Some((3, "deb")));
        assert_eq!(query_at("hi\n/", 4), Some((3, "")));
        assert_eq!(query_at("hi /deb rest", 7), Some((3, "deb")));
        assert_eq!(query_at("hi /debug", 6), None); // inside the word
        assert_eq!(query_at("hi a/b", 6), None);
        assert_eq!(query_at("hi /deb ", 8), None);
    }
}
