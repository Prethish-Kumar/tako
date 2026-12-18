//! Usage rings in the rail + usage popover: every account you're signed in to through omp, with
//! its usage windows (`omp usage --json`), the one new sessions use, and omp's switch to another
//! account of the same provider before a limit (`retry.usageAwareFallback`).
use crate::{
    agent::omp,
    app::TakoApp,
    overlays::theme_pop::{escape_closer, pop_progress},
    pages::settings::tgl,
    theme::{ActiveTheme, Theme, alpha},
    ui::*,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::json;
use std::{
    cell::Cell,
    collections::HashSet,
    rc::Rc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

/// Re-read on opening the popover when older than this.
const STALE: Duration = Duration::from_secs(60);

pub struct UsageState {
    pub open: bool,
    /// One entry per signed-in account, grouped by provider in omp's order.
    pub reports: Vec<omp::Usage>,
    pub loading: bool,
    /// A refresh that asked the providers again (spinner on the sync button).
    refreshing: bool,
    pub error: Option<String>,
    synced: Option<Instant>,
    /// omp's `retry.usageAwareFallback`; None until read.
    pub auto: Option<bool>,
    /// The account just picked, shown as in use until omp reports its accounts again.
    pending_pick: Option<(String, i64)>,
    expanded: HashSet<String>,
    shown: bool,
    tween: Option<(bool, Tween)>,
    /// bars grow from 0 each time the popover opens
    bars: Option<Tween>,
    rings: Tween,
    btn: Rc<Cell<Option<Bounds<Pixels>>>>,
    hover_btn: bool,
    hover_pop: bool,
}

impl UsageState {
    pub fn new(_window: &mut Window, _cx: &mut Context<TakoApp>) -> Self {
        UsageState {
            open: false,
            reports: vec![],
            loading: false,
            refreshing: false,
            error: None,
            synced: None,
            auto: None,
            pending_pick: None,
            expanded: HashSet::new(),
            shown: false,
            tween: None,
            bars: None,
            rings: if std::env::var("TAKO_SNAP").is_ok() { Tween::delayed(0., 0.) } else { Tween::delayed(1200., 300.) },
            btn: Rc::default(),
            hover_btn: false,
            hover_pop: false,
        }
    }

    /// Providers with accounts, in omp's order.
    fn providers(&self) -> Vec<&str> {
        let mut out: Vec<&str> = vec![];
        for r in &self.reports {
            if !out.contains(&r.provider.as_str()) {
                out.push(&r.provider);
            }
        }
        out
    }

    /// A report has been picked up by omp's next account listing: drop the optimistic pick.
    pub fn picked_listed(&mut self, provider: &str) {
        if self.pending_pick.as_ref().is_some_and(|(p, _)| p == provider) {
            self.pending_pick = None;
        }
    }
}

/// An account's key in `expanded`.
fn key(u: &omp::Usage) -> String {
    format!("{}#{}", u.provider, u.credential.map_or_else(|| u.email.clone().unwrap_or_default(), |c| c.to_string()))
}

/// What an account is called: its email, else its org.
fn label(u: &omp::Usage) -> String {
    u.email.clone().or_else(|| u.org.clone()).unwrap_or_else(|| "Account".into())
}

/// How a provider looks: its short name, mark and colour.
fn look(app: &TakoApp, provider: &str, i: usize, t: &Theme) -> (String, &'static str, Hsla) {
    match provider {
        "anthropic" => ("Claude".into(), "spark", t.accent),
        "openai-codex" => ("Codex".into(), "code", t.blue),
        _ => {
            let name = app.accounts.providers.iter().find(|p| p.id == provider).map_or(provider, |p| p.name.as_str());
            // "Z.AI (GLM Coding Plan)" → "Z.AI"
            let short = name.split(" (").next().unwrap_or(name).to_string();
            (short, "spark", [t.green, t.yellow, t.red, t.blue][i % 4])
        }
    }
}

fn now_ms() -> i64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

/// "in 3d 4h", "in 2h 10m", "in 5m".
fn until(ms: i64) -> String {
    let m = ((ms - now_ms()) / 60_000).max(0);
    match (m / 1440, (m % 1440) / 60, m % 60) {
        (0, 0, m) => format!("in {m}m"),
        (0, h, m) => format!("in {h}h {m}m"),
        (d, h, _) => format!("in {d}d {h}h"),
    }
}

/// "just now", "3 min ago", "2 h ago", "4 d ago".
fn ago(ms: i64) -> String {
    let m = ((now_ms() - ms) / 60_000).max(0);
    match m {
        0 => "just now".into(),
        1..=59 => format!("{m} min ago"),
        60..=1439 => format!("{} h ago", m / 60),
        _ => format!("{} d ago", m / 1440),
    }
}

impl TakoApp {
    /// Re-read every account's usage (and the auto-switch setting) in the background. `fresh`
    /// asks the providers instead of omp's cache.
    pub fn refresh_usage(&mut self, fresh: bool, cx: &mut Context<Self>) {
        let u = &mut self.overlays.usage;
        if u.loading {
            return;
        }
        u.loading = true;
        u.refreshing = fresh;
        cx.spawn(async move |this, cx| {
            let (res, auto) = cx
                .background_executor()
                .spawn(async move { (omp::usage(fresh), omp::config_get("retry.usageAwareFallback").and_then(|v| v.as_bool())) })
                .await;
            this.update(cx, |this, cx| {
                let u = &mut this.overlays.usage;
                u.loading = false;
                u.refreshing = false;
                u.synced = Some(Instant::now());
                match res {
                    Ok(r) => {
                        u.reports = r;
                        u.error = None;
                    }
                    Err(e) => u.error = Some(e),
                }
                if auto.is_some() {
                    u.auto = auto;
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
        cx.notify();
    }

    fn open_usage(&mut self, cx: &mut Context<Self>) {
        let u = &mut self.overlays.usage;
        u.open = true;
        if u.synced.is_none_or(|s| s.elapsed() > STALE) {
            self.refresh_usage(false, cx);
        }
        cx.notify();
    }

    /// The account new sessions of `provider` go to: the one just picked, else what omp reports
    /// as active, else the only one.
    fn in_use(&self, provider: &str) -> Option<i64> {
        if let Some((p, c)) = &self.overlays.usage.pending_pick {
            if p == provider {
                return Some(*c);
            }
        }
        if let Some(a) = self.accounts.accounts.get(provider).and_then(|l| l.iter().find(|a| a.active)) {
            return Some(a.credential);
        }
        let mut of = self.overlays.usage.reports.iter().filter(|r| r.provider == provider);
        match (of.next(), of.next()) {
            (Some(only), None) => only.credential,
            _ => None,
        }
    }

    /// Send new sessions of a provider to this account: omp's `auth.accountPolicies` gets it at
    /// the highest priority.
    fn use_account(&mut self, u: omp::Usage, window: &mut Window, cx: &mut Context<Self>) {
        let Some(cred) = u.credential else { return };
        let name = label(&u);
        self.overlays.usage.pending_pick = Some((u.provider.clone(), cred));
        self.overlays.usage.expanded.clear();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let provider = u.provider.clone();
            let res = cx
                .background_executor()
                .spawn(async move {
                    let policies = omp::prefer_account(omp::config_get("auth.accountPolicies"), &u.provider, u.email.as_deref(), u.account_id.as_deref());
                    omp::config_set("auth.accountPolicies", &policies)
                })
                .await;
            this.update_in(cx, |this, window, cx| {
                match res {
                    Ok(()) => {
                        this.toast(format!("New sessions use {name}"), cx);
                        this.refresh_providers(window, cx); // re-reads which account is active
                    }
                    Err(e) => {
                        this.overlays.usage.picked_listed(&provider);
                        this.toast(e, cx);
                    }
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn set_auto_switch(&mut self, on: bool, cx: &mut Context<Self>) {
        self.overlays.usage.auto = Some(on);
        cx.notify();
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async move { omp::config_set("retry.usageAwareFallback", &json!(on)) }).await;
            this.update(cx, |this, cx| {
                if let Err(e) = res {
                    this.overlays.usage.auto = Some(!on);
                    this.toast(e, cx);
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    fn usage_hover_out(&mut self, cx: &mut Context<Self>) {
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(Duration::from_millis(160)).await;
            this.update(cx, |this, cx| {
                let u = &mut this.overlays.usage;
                if !u.hover_btn && !u.hover_pop {
                    u.open = false;
                    cx.notify();
                }
            })
            .ok();
        })
        .detach();
    }

    /// Returns the overlay element when visible (absolutely positioned over the window).
    pub fn render_usage_pop(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = cx.t();
        let u = &mut self.overlays.usage;
        let was = u.shown;
        let vis = pop_progress(u.open, &mut u.shown, &mut u.tween, 220., window)?;
        if u.open && !was && std::env::var("TAKO_SNAP").is_err() {
            u.bars = Some(Tween::delayed(900., 30.));
        }
        let bar_p = match &u.bars {
            Some(tw) => {
                if !tw.done() {
                    window.request_animation_frame();
                }
                ease_snappy(tw.raw())
            }
            None => 1.,
        };
        let vh = f32::from(window.viewport_size().height);
        let btn = u.btn.get().unwrap_or(Bounds::new(point(px(8.), px(vh - 82.)), size(px(36.), px(36.))));
        // place(): left = btn.right + 10, top = btn.bottom - popH + 4 (clamped to 8px)
        let left = f32::from(btn.right()) + 10. - 6. * (1. - vis);
        let bottom = (vh - f32::from(btn.bottom()) - 4.).max(8.);

        let bar = |v: f32, c: Hsla| {
            div()
                .h(px(5.))
                .w_full()
                .rounded(px(5.))
                .bg(t.surface_active)
                .overflow_hidden()
                .child(div().h_full().w(relative(v.min(1.) * bar_p)).rounded(px(5.)).bg(if v >= 1. { t.yellow } else { c }))
        };
        let pct = |v: f32| {
            div()
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_right()
                .text_color(if v >= 1. { t.yellow } else { t.text })
                .child(format!("{}%", (v * 100.).round() as u32))
        };

        let u = &self.overlays.usage;
        let mut provs: Vec<AnyElement> = vec![];
        for (pi, provider) in u.providers().into_iter().enumerate() {
            let (name, mark, m) = look(self, provider, pi, &t);
            let list: Vec<omp::Usage> = u.reports.iter().filter(|r| r.provider == provider).cloned().collect();
            let using = self.in_use(provider);
            let active = list.iter().find(|a| a.credential.is_some() && a.credential == using);
            let pid = provider.to_string();
            let mut sec = div()
                .pt(px(10.))
                .pb(px(4.))
                .border_t_1()
                .border_color(t.border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(8.))
                        .text_size(px(13.))
                        .px(px(2.))
                        .pb(px(6.))
                        .child(div().size(px(20.)).rounded(px(6.)).bg(m).flex().items_center().justify_center().child(icon(mark, 12., white())))
                        .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                        .child(div().text_size(px(11.5)).text_color(t.text_3).child(format!("{} account{}", list.len(), if list.len() == 1 { "" } else { "s" })))
                        .child(div().flex_1())
                        .child(
                            div()
                                .id(SharedString::from(format!("up-add-{provider}")))
                                .size(px(22.))
                                .rounded(px(6.))
                                .flex()
                                .items_center()
                                .justify_center()
                                .hover(|s| s.bg(t.surface_hover))
                                .child(icon("plus", 13., t.text_3))
                                .tooltip(|window, cx| gpui_kit::component::tooltip::Tooltip::new("Sign in to another account").build(window, cx))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    // the sign-in shows its progress in Settings
                                    this.overlays.usage.open = false;
                                    this.open_provider_settings(cx);
                                    this.connect_provider(pid.clone(), window, cx);
                                })),
                        ),
                );
            // omp moves new sessions off a capped account when the switch is on
            let capped = list.iter().find(|a| a.credential != using && a.capped());
            if let (Some(capped), Some(active), Some(true)) = (capped, active, u.auto) {
                sec = sec.child(
                    div()
                        .mx(px(2.))
                        .mb(px(6.))
                        .px(px(8.))
                        .py(px(6.))
                        .rounded(px(7.))
                        .bg(alpha(t.yellow, 0.12))
                        .text_size(px(11.5))
                        .text_color(t.text_2)
                        .child(format!("{} hit its limit, so new sessions use {}.", label(capped), label(active))),
                );
            }
            for a in &list {
                let on = a.credential.is_some() && a.credential == using;
                let full = a.capped();
                let k = key(a);
                let open = on || u.expanded.contains(&k);
                let updated = a.fetched_at.map_or_else(|| "no usage numbers".to_string(), |f| format!("updated {}", ago(f)));
                let plan = a.plan.clone().unwrap_or_else(|| a.org.clone().unwrap_or_default());
                let pick = {
                    let a = a.clone();
                    div()
                        .id(SharedString::from(format!("ua-pick-{k}")))
                        .size(px(14.))
                        .flex_none()
                        .rounded_full()
                        .border(px(1.5))
                        .border_color(if on { m } else { t.text_3 })
                        .flex()
                        .items_center()
                        .justify_center()
                        .when(on, |d| d.child(div().size(px(6.)).rounded_full().bg(m)))
                        .when(!on && list.len() > 1, |d| {
                            d.on_click(cx.listener(move |this, _, window, cx| {
                                cx.stop_propagation();
                                this.use_account(a.clone(), window, cx);
                            }))
                        })
                };
                let toggle = {
                    let k = k.clone();
                    cx.listener(move |this: &mut TakoApp, _: &ClickEvent, _, cx: &mut Context<TakoApp>| {
                        let e = &mut this.overlays.usage.expanded;
                        if !e.remove(&k) {
                            e.insert(k.clone());
                        }
                        cx.notify();
                    })
                };
                let titles = |sub: String| {
                    div()
                        .flex()
                        .flex_col()
                        .min_w_0()
                        .child(div().text_size(px(12.5)).font_weight(FontWeight::SEMIBOLD).truncate().child(label(a)))
                        .child(div().text_size(px(11.)).text_color(t.text_3).truncate().child(sub))
                };
                let sub = |rest: String| if plan.is_empty() { rest } else { format!("{plan} · {rest}") };
                if !open {
                    let peak = a.peak();
                    sec = sec.child(
                        div()
                            .id(SharedString::from(format!("ua-{k}")))
                            .mx(px(-6.))
                            .px(px(8.))
                            .py(px(7.))
                            .rounded(px(9.))
                            .mt(px(2.))
                            .hover(|s| s.bg(t.surface_hover))
                            .flex()
                            .items_center()
                            .gap(px(9.))
                            .child(pick)
                            .child(titles(sub(if full { "limit reached".into() } else { updated.clone() })))
                            .child(div().flex_1())
                            .when(!a.limits.is_empty(), |d| d.child(div().flex().items_center().gap(px(8.)).child(div().w(px(70.)).child(bar(peak, alpha(m, 0.7)))).child(div().w(px(34.)).child(pct(peak)))))
                            .on_click(toggle),
                    );
                    continue;
                }
                let bar_c = if on { m } else { alpha(m, 0.7) };
                let status = if full { "limit reached".to_string() } else if on { "in use".into() } else { updated.clone() };
                let mut card = div()
                    .mx(px(-6.))
                    .pt(px(8.))
                    .px(px(8.))
                    .pb(px(6.))
                    .mt(px(2.))
                    .rounded(px(9.))
                    .when(on, |d| d.bg(alpha(m, 0.08)))
                    .child(
                        div()
                            .id(SharedString::from(format!("ua-h-{k}")))
                            .flex()
                            .items_center()
                            .gap(px(9.))
                            .mb(px(6.))
                            .child(pick)
                            .child(titles(sub(updated.clone())))
                            .child(div().flex_1())
                            .child(div().flex_none().text_size(px(11.)).text_color(if full { t.yellow } else if on { m } else { t.text_3 }).child(status))
                            .when(!on, |d| d.on_click(toggle)),
                    );
                if a.limits.is_empty() {
                    card = card.child(div().pl(px(23.)).pb(px(2.)).text_size(px(11.)).text_color(t.text_3).child("omp has no usage numbers for this account"));
                }
                for l in &a.limits {
                    // "Claude 7 Day (Fable)" → "7 Day (Fable)": the provider is the heading
                    let short = l.label.strip_prefix("Claude ").unwrap_or(&l.label).to_string();
                    let reset = l.resets_at.map_or_else(String::new, |r| format!("resets {}", until(r)));
                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(10.))
                            .py(px(3.))
                            .pl(px(23.))
                            .child(
                                div()
                                    .w(px(120.))
                                    .flex_none()
                                    .flex()
                                    .flex_col()
                                    .min_w_0()
                                    .child(div().text_size(px(12.)).truncate().text_color(if on { t.text_2 } else { t.text_3 }).child(short))
                                    .child(div().text_size(px(10.5)).text_color(t.text_3).truncate().child(reset)),
                            )
                            .child(div().flex_1().child(bar(l.used, bar_c)))
                            .child(div().w(px(38.)).flex_none().child(pct(l.used))),
                    );
                }
                if a.resets > 0 {
                    let next = a.reset_expires.map_or_else(String::new, |e| format!(" · next expires {}", until(e)));
                    card = card.child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .mt(px(4.))
                            .ml(px(23.))
                            .text_size(px(11.))
                            .text_color(t.text_2)
                            .child(icon("spark", 11., m))
                            .child(format!("{} free full reset{}{next}", a.resets, if a.resets == 1 { "" } else { "s" })),
                    );
                }
                sec = sec.child(card);
            }
            provs.push(sec.into_any_element());
        }
        if provs.is_empty() {
            let msg = if u.loading { "Reading usage from omp…".to_string() } else if let Some(e) = &u.error { e.clone() } else { "No accounts yet".to_string() };
            provs.push(
                div()
                    .border_t_1()
                    .border_color(t.border)
                    .py(px(12.))
                    .px(px(2.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .text_size(px(12.))
                    .text_color(t.text_3)
                    .child(msg)
                    .when(!u.loading, |d| {
                        d.child(
                            div()
                                .id("up-connect")
                                .px(px(8.))
                                .py(px(4.))
                                .rounded(px(7.))
                                .border_1()
                                .border_color(t.border)
                                .text_color(t.text)
                                .hover(|s| s.bg(t.surface_hover))
                                .child("Connect a provider")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.overlays.usage.open = false;
                                    this.open_provider_settings(cx);
                                })),
                        )
                    })
                    .into_any_element(),
            );
        } else if let Some(e) = &u.error {
            provs.push(div().pt(px(6.)).px(px(2.)).text_size(px(11.)).text_color(t.red).child(e.clone()).into_any_element());
        }

        let refreshing = u.refreshing;
        let synced = match u.reports.iter().filter_map(|r| r.fetched_at).min() {
            _ if refreshing => "syncing…".to_string(),
            Some(f) => format!("synced {}", ago(f)),
            None => String::new(),
        };
        let auto = u.auto;
        let btn_b = u.btn.clone();
        let el = div()
            .id("usage-pop")
            .occlude()
            .absolute()
            .left(px(left))
            .bottom(px(bottom))
            // the mock's scale(.98) → 1, approximated by growing the box
            .w(px(340. * (0.98 + 0.02 * vis)))
            .max_h(px(vh - 16.))
            .overflow_y_scroll()
            .pt(px(14.))
            .px(px(14.))
            .pb(px(10.))
            .rounded(px(14.))
            .bg(t.panel_solid) // flat style: solid popovers
            .border_1()
            .border_color(t.border)
            .shadow(vec![BoxShadow { color: hsla(0., 0., 0., 0.18), offset: point(px(0.), px(8.)), blur_radius: px(24.), spread_radius: px(0.), inset: false }])
            .opacity(vis)
            .text_color(t.text)
            .on_hover(cx.listener(|this, h: &bool, _, cx| {
                this.overlays.usage.hover_pop = *h;
                if !*h {
                    this.usage_hover_out(cx);
                }
            }))
            .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                if btn_b.get().is_some_and(|b| b.contains(&ev.position)) {
                    return;
                }
                this.overlays.usage.open = false;
                cx.notify();
            }))
            .child(escape_closer(cx.entity().downgrade(), |a| a.overlays.usage.open = false))
            .child(
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .px(px(2.))
                    .pb(px(8.))
                    .child("Usage")
                    .child(
                        div()
                            .id("up-ref")
                            .flex()
                            .items_center()
                            .gap(px(5.))
                            .px(px(4.))
                            .py(px(2.))
                            .rounded(px(6.))
                            .font_weight(FontWeight::NORMAL)
                            .text_color(t.text_3)
                            .hover(|s| s.text_color(t.text))
                            .child(if refreshing { spinner("up-spin", 12., t.text_3).into_any_element() } else { icon("refresh", 12., t.text_3).into_any_element() })
                            .child(div().text_size(px(11.)).child(synced))
                            .on_click(cx.listener(|this, _, _, cx| this.refresh_usage(true, cx))),
                    ),
            )
            .children(provs)
            .child(
                div()
                    .id("up-auto")
                    .border_t_1()
                    .border_color(t.border)
                    .pt(px(10.))
                    .px(px(2.))
                    .pb(px(2.))
                    .text_size(px(12.))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(10.))
                    .text_color(t.text_2)
                    .child("Switch accounts when a limit is hit")
                    .child(tgl(auto == Some(true), 0.85, &t).when(auto.is_none(), |d| d.opacity(0.45)))
                    .when_some(auto, |d, on| d.on_click(cx.listener(move |this, _, _, cx| this.set_auto_switch(!on, cx)))),
            );
        Some(el.into_any_element())
    }
}

/// Scripted actions for this module (TAKO_ACT "key:value"); return true if handled.
/// `usage` opens the popover, `usage:<provider>#<credential>` also expands that account.
pub fn act(app: &mut TakoApp, k: &str, v: &str, _window: &mut Window, cx: &mut Context<TakoApp>) -> bool {
    if k != "usage" {
        return false;
    }
    app.open_usage(cx);
    if !v.is_empty() {
        app.overlays.usage.expanded.insert(v.to_string());
    }
    true
}

/// The rail button: a ring per provider (the first two), filled to how much of its fullest
/// window the account in use has spent. Clicking toggles the popover.
pub fn usage_ring(app: &mut TakoApp, cx: &mut Context<TakoApp>) -> impl IntoElement {
    let t = cx.t();
    let u = &app.overlays.usage;
    let e = ease_snappy(u.rings.raw());
    let animating = !u.rings.done();
    // dashoffset transitions: the second ring starts .1s later
    let e2 = ease_snappy(((u.rings.start.elapsed().as_secs_f32() * 1000. - 400.) / 1200.).clamp(0., 1.));
    let mut vals: Vec<(f32, Hsla)> = vec![];
    let mut hot = false;
    for (i, p) in u.providers().into_iter().take(2).enumerate() {
        let using = app.in_use(p);
        let a = u.reports.iter().find(|r| r.provider == p && r.credential.is_some() && r.credential == using);
        hot |= a.is_some_and(|a| a.capped());
        let (_, _, col) = look(app, p, i, &t);
        vals.push((a.map_or(0., |a| a.peak()) * if i == 0 { e } else { e2 }, col));
    }
    let trk = t.surface_active;
    let btn_cell = u.btn.clone();
    let open = u.open;
    div()
        .id("usage")
        .relative()
        .size(px(36.))
        .rounded(px(9.))
        .flex()
        .items_center()
        .justify_center()
        .when(open, |d| d.bg(t.surface_hover))
        .hover(|s| s.bg(t.surface_hover))
        .child(
            canvas(
                move |b, _, _| btn_cell.set(Some(b)),
                move |b, _, window, _| {
                    if animating {
                        window.request_animation_frame();
                    }
                    // 26px svg with a 36-unit viewBox
                    let k = 26. / 36.;
                    let c = b.center();
                    for (i, r) in [13f32, 8.5].iter().enumerate() {
                        let r = r * k;
                        let w = 3. * k;
                        ring_arc(window, c, r, w, 1., trk);
                        if let Some(&(v, col)) = vals.get(i) {
                            if v > 0.001 {
                                ring_arc(window, c, r, w, v, col);
                            }
                        }
                    }
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .size_full(),
        )
        .when(hot, |d| {
            d.child(div().absolute().top(px(3.)).right(px(3.)).rounded_full().bg(t.yellow).border(px(2.)).border_color(t.bg).size(px(10.)))
        })
        .on_hover(cx.listener(|this, h: &bool, _, cx| {
            this.overlays.usage.hover_btn = *h;
            if *h {
                this.open_usage(cx);
            } else {
                this.usage_hover_out(cx);
            }
        }))
        .on_click(cx.listener(|this, _, _, cx| {
            if this.overlays.usage.open {
                this.overlays.usage.open = false;
                cx.notify();
            } else {
                this.open_usage(cx);
            }
        }))
}

/// A round-capped arc starting at 12 o'clock, clockwise, covering `frac` of the circle.
fn ring_arc(window: &mut Window, c: Point<Pixels>, r: f32, w: f32, frac: f32, col: Hsla) {
    let full = frac >= 0.999;
    let n = ((64. * frac).ceil() as usize).max(2);
    let pt = |a: f32| point(c.x + px(r * a.sin()), c.y - px(r * a.cos()));
    let mut pb = PathBuilder::stroke(px(w));
    let tau = std::f32::consts::TAU;
    let end = if full { tau } else { tau * frac };
    pb.move_to(pt(0.));
    for i in 1..=n {
        pb.line_to(pt(end * i as f32 / n as f32));
    }
    if full {
        pb.close();
    }
    if let Ok(p) = pb.build() {
        window.paint_path(p, col);
    }
    if !full {
        // round line caps
        for a in [0., end] {
            let p = pt(a);
            let h = w / 2.;
            window.paint_quad(fill(Bounds::new(point(p.x - px(h), p.y - px(h)), size(px(w), px(w))), col).corner_radii(px(h)));
        }
    }
}
