//! Right panel → Agents: the chat's usage, the subagents its agent started, and each
//! subagent's session (task, live activity, output, stats).

use crate::{
    agent::{
        feed::{fmt_cost, fmt_duration, fmt_tokens, tool_icon},
        harness::{SubStatus, Subagent},
    },
    app::TakoApp,
    theme::{ActiveTheme, Theme},
    ui::*,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

fn status_icon(s: SubStatus, id: impl Into<ElementId>, t: Theme) -> AnyElement {
    match s {
        SubStatus::Done => icon("check", 14., t.green).into_any_element(),
        SubStatus::Failed => icon("x", 14., t.red).into_any_element(),
        SubStatus::Running => spinner(id, 13., t.text_2).into_any_element(),
        SubStatus::Pending => div().size(px(13.)).flex_none().rounded_full().border_1().border_color(t.text_3).into_any_element(),
    }
}

fn status_label(s: SubStatus) -> &'static str {
    match s {
        SubStatus::Pending => "Waiting",
        SubStatus::Running => "Running",
        SubStatus::Done => "Done",
        SubStatus::Failed => "Failed",
    }
}

fn short_model(m: &str) -> String {
    m.rsplit('/').next().unwrap_or(m).split(':').next().unwrap_or("").to_string()
}

fn section(t: Theme, title: &str) -> Div {
    div().mt(px(18.)).mb(px(8.)).text_color(t.text_3).font_weight(FontWeight::SEMIBOLD).child(tracked(&title.to_uppercase(), 11., 0.06))
}

impl TakoApp {
    /// Open a subagent's session in the right panel (from the chat's subagent card).
    pub fn show_subagent(&mut self, id: &str, cx: &mut Context<Self>) {
        self.right.view = crate::right::RpView::Agents;
        self.right.agent_sel = Some(id.to_string());
        self.right_open = true;
        cx.notify();
    }

    /// Subagents of the active chat that are still pending or running (the panel badge).
    pub fn running_subagents(&self) -> usize {
        self.chat.live.get(&self.active).map(|l| l.running_subagents()).unwrap_or(0)
    }

    pub fn render_agents(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = cx.t();
        let live = self.chat.live.get(&self.active);
        let subs: Vec<Subagent> = live.map(|l| l.subagents.clone()).unwrap_or_default();
        let usage = live.and_then(|l| l.usage);
        let sel = self.right.agent_sel.clone().and_then(|id| subs.iter().find(|a| a.id == id).cloned());

        let usage_row = usage.map(|(used, size, cost)| {
            div()
                .flex()
                .items_center()
                .gap(px(8.))
                .px(px(16.))
                .py(px(10.))
                .border_b_1()
                .border_color(t.border)
                .text_size(px(12.))
                .text_color(t.text_2)
                .child(icon("chart", 14., t.text_3))
                .child("This chat")
                .child(div().flex_1())
                .child(div().font_family(MONO).child(format!("{} / {} ctx", fmt_tokens(used), fmt_tokens(size))))
                .children(cost.map(|c| div().font_family(MONO).child(format!("· {}", fmt_cost(c)))))
        });

        let body: AnyElement = if let Some(a) = sel {
            self.render_subagent(&a, t, cx).into_any_element()
        } else if subs.is_empty() {
            div()
                .flex()
                .flex_col()
                .items_center()
                .gap(px(8.))
                .px(px(28.))
                .pt(px(64.))
                .text_center()
                .child(icon("bot", 22., t.text_3))
                .child(div().text_size(px(13.5)).font_weight(FontWeight::MEDIUM).child("No subagents in this chat"))
                .child(div().text_size(px(12.5)).text_color(t.text_3).line_height(relative(1.5)).child("When the agent splits work across subagents, each one shows up here with its live progress."))
                .into_any_element()
        } else {
            div()
                .flex()
                .flex_col()
                .py(px(6.))
                .children(subs.iter().enumerate().map(|(i, a)| {
                    let id = a.id.clone();
                    let doing = match (&a.current, a.status) {
                        (Some(c), SubStatus::Running) => format!("{} {}", c.tool, c.args),
                        (_, SubStatus::Running) => a.tools.last().map(|c| format!("{} {}", c.tool, c.args)).unwrap_or_else(|| "Starting".into()),
                        (_, SubStatus::Pending) => "Waiting to start".into(),
                        _ => a.output.last().cloned().unwrap_or_default().trim_start_matches("- ").to_string(),
                    };
                    div()
                        .id(("rp-sub", i))
                        .flex()
                        .items_start()
                        .gap(px(10.))
                        .px(px(16.))
                        .py(px(9.))
                        .hover(|d| d.bg(t.surface_hover))
                        .child(div().pt(px(3.)).child(status_icon(a.status, ("rp-sub-spin", i), t)))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .flex()
                                .flex_col()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .flex()
                                        .items_center()
                                        .gap(px(6.))
                                        .child(div().text_size(px(13.)).font_weight(FontWeight::SEMIBOLD).child(a.id.clone()))
                                        .child(div().flex_1().min_w_0().truncate().text_size(px(11.5)).text_color(t.text_3).child(a.agent.clone())),
                                )
                                .child(div().truncate().text_size(px(12.)).text_color(t.text_2).child(doing))
                                .child(
                                    div()
                                        .font_family(MONO)
                                        .text_size(px(11.))
                                        .text_color(t.text_3)
                                        .child(format!("{} tools · {} · {}", a.tool_count, fmt_cost(a.cost), if a.duration_ms > 0 { fmt_duration(a.duration_ms) } else { status_label(a.status).to_lowercase() })),
                                ),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.right.agent_sel = Some(id.clone());
                            cx.notify();
                        }))
                }))
                .into_any_element()
        };

        div().id("rp-agents").size_full().overflow_y_scroll().flex().flex_col().children(usage_row).child(body)
    }

    fn render_subagent(&mut self, a: &Subagent, t: Theme, cx: &mut Context<Self>) -> impl IntoElement {
        let stat = |label: &'static str, value: String| {
            div()
                .flex()
                .items_center()
                .py(px(3.))
                .text_size(px(12.5))
                .child(div().w(px(84.)).flex_none().text_color(t.text_3).child(label))
                .child(div().flex_1().min_w_0().truncate().font_family(MONO).text_size(px(12.)).child(value))
        };
        let mut steps: Vec<(String, String, bool, bool)> = a.tools.iter().rev().map(|s| (s.tool.clone(), s.args.clone(), s.error, false)).collect();
        if let (Some(c), SubStatus::Running) = (&a.current, a.status) {
            steps.insert(0, (c.tool.clone(), c.args.clone(), false, true));
        }
        let output = a.output.join("\n");
        div()
            .flex()
            .flex_col()
            .px(px(16.))
            .pt(px(10.))
            .pb(px(24.))
            .child(
                div()
                    .id("rp-sub-back")
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .mx(px(-6.))
                    .px(px(6.))
                    .py(px(4.))
                    .rounded(px(6.))
                    .text_size(px(12.5))
                    .text_color(t.text_2)
                    .hover(|d| d.bg(t.surface_hover).text_color(t.text))
                    .child(icon("left", 14., t.text_2))
                    .child("All subagents")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.right.agent_sel = None;
                        cx.notify();
                    })),
            )
            .child(
                div()
                    .mt(px(12.))
                    .flex()
                    .items_center()
                    .gap(px(9.))
                    .child(status_icon(a.status, "rp-sub-head", t))
                    .child(div().text_size(px(16.)).font_weight(FontWeight::SEMIBOLD).child(a.id.clone())),
            )
            .child(
                div()
                    .mt(px(2.))
                    .text_size(px(12.))
                    .text_color(t.text_3)
                    .child([a.agent.clone(), short_model(&a.model)].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")),
            )
            .child(section(t, "Stats"))
            .child(stat("Status", status_label(a.status).into()))
            .when(a.duration_ms > 0, |d| d.child(stat("Time", fmt_duration(a.duration_ms))))
            .child(stat("Tools", a.tool_count.to_string()))
            .child(stat("Requests", a.requests.to_string()))
            .child(stat("Tokens", fmt_tokens(a.tokens)))
            .child(stat("Cost", fmt_cost(a.cost)))
            .when(a.context_window > 0, |d| d.child(stat("Context", format!("{} / {}", fmt_tokens(a.context_tokens), fmt_tokens(a.context_window)))))
            .when(!a.task.is_empty(), |d| {
                d.child(section(t, "Task")).child(div().text_size(px(13.)).text_color(t.text_2).child(crate::chat::md_view(&a.task, t)))
            })
            .child(section(t, "Activity"))
            .when(steps.is_empty(), |d| d.child(div().text_size(px(12.5)).text_color(t.text_3).child("Nothing yet")))
            .children(steps.into_iter().enumerate().map(|(i, (tool, args, error, now))| {
                let c = if error { t.red } else if now { t.text } else { t.text_2 };
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .py(px(3.))
                    .text_size(px(12.))
                    .child(if now { spinner(("rp-step", i), 12., t.text_2).into_any_element() } else { icon(tool_icon(&tool), 13., if error { t.red } else { t.text_3 }).into_any_element() })
                    .child(div().flex_none().font_family(MONO).text_color(c).child(tool))
                    .child(div().flex_1().min_w_0().truncate().font_family(MONO).text_color(t.text_3).child(args))
            }))
            .when(!output.is_empty(), |d| {
                d.child(section(t, if a.status == SubStatus::Done { "Result" } else { "Latest output" }))
                    .child(div().text_size(px(13.)).child(crate::chat::md_view(&output, t)))
            })
    }
}
