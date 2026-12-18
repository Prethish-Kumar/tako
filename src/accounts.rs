//! Model providers through omp: the catalog behind the composer's model chip, and signing in
//! and out of providers (Settings → Models & usage). The protocol side is `agent::omp`.

use crate::{
    agent::omp::{self, Account, AuthClient, AuthEvent, Model, Provider},
    app::{TakoApp, View},
};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::*;
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

/// A sign-in in progress (one at a time).
pub struct Login {
    pub provider: String,
    pub status: String,
    /// Where the browser was sent, to open it again.
    pub url: Option<String>,
    /// The code omp asked for: (request id, prompt, field).
    pub input: Option<(String, String, Entity<InputState>)>,
}

pub struct AccountsState {
    pub models: Vec<Model>,
    /// The model omp picks when we don't name one.
    pub default_model: Option<String>,
    pub models_loading: bool,
    pub models_error: Option<String>,
    pub providers: Vec<Provider>,
    /// omp has answered with its providers at least once.
    pub providers_known: bool,
    /// Signed-in accounts of connected providers.
    pub accounts: HashMap<String, Vec<Account>>,
    pub providers_requested: bool,
    /// The model menu's filters.
    pub filter: ModelFilter,
    pub login: Option<Login>,
    /// Providers being signed out.
    pub leaving: HashSet<String>,
    pub error: Option<String>,
    /// Filters the provider list in Settings.
    pub query: Entity<InputState>,
    client: Option<AuthClient>,
}

impl AccountsState {
    pub fn new(window: &mut Window, cx: &mut Context<TakoApp>) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Find a provider"));
        cx.subscribe(&query, |_, _, ev: &InputEvent, cx| {
            if let InputEvent::Change = ev {
                cx.notify();
            }
        })
        .detach();
        AccountsState {
            models: vec![],
            default_model: None,
            models_loading: false,
            models_error: None,
            providers: vec![],
            providers_known: false,
            accounts: HashMap::new(),
            providers_requested: false,
            filter: ModelFilter::default(),
            login: None,
            leaving: HashSet::new(),
            error: None,
            query,
            client: None,
        }
    }
}

/// What the model menu narrows to, besides the search text.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ModelFilter {
    /// One provider, or all connected ones.
    pub provider: Option<String>,
    pub thinking: bool,
    pub images: bool,
    /// 1M-token context or more.
    pub long: bool,
}

impl ModelFilter {
    pub fn fits(&self, m: &Model) -> bool {
        self.provider.as_deref().is_none_or(|p| p == m.provider) && (!self.thinking || m.reasoning) && (!self.images || m.images) && (!self.long || m.context >= 1_000_000)
    }
}

impl TakoApp {
    /// Re-read omp's models (in the background): at launch, when the model menu opens, and after
    /// signing in or out.
    pub fn refresh_models(&mut self, cx: &mut Context<Self>) {
        if self.accounts.models_loading {
            return;
        }
        self.accounts.models_loading = true;
        cx.spawn(async move |this, cx| {
            let res = cx.background_executor().spawn(async { omp::catalog() }).await;
            this.update(cx, |this, cx| {
                let a = &mut this.accounts;
                a.models_loading = false;
                match res {
                    Ok(c) => {
                        a.models = c.models;
                        a.default_model = c.default;
                        a.models_error = None;
                    }
                    Err(e) => a.models_error = Some(e),
                }
                cx.notify();
            })
            .ok();
        })
        .detach();
    }

    /// The model new sessions use: the picked one, else omp's default.
    pub fn model_selector(&self) -> Option<&str> {
        Some(self.ctx.model.as_str()).filter(|m| !m.is_empty()).or(self.accounts.default_model.as_deref())
    }

    /// The model chip's text: its catalog name ("Claude Opus 5.5"), else the id. For Claude
    /// Code: "Claude Code", or "Claude Code · Opus" with a model picked.
    pub fn model_label(&self) -> String {
        if self.agent_id() == "claude" {
            return match crate::agent::harness::CLAUDE_MODELS.iter().find(|m| m.0 == self.ctx.claude_model && !m.0.is_empty()) {
                Some(m) => format!("Claude Code · {}", m.1),
                None => "Claude Code".into(),
            };
        }
        let Some(sel) = self.model_selector() else { return "Default model".into() };
        match self.accounts.models.iter().find(|m| m.selector == sel) {
            Some(m) => m.name.clone(),
            None => sel.rsplit('/').next().unwrap_or(sel).to_string(),
        }
    }

    /// Ask omp for its providers (starting the RPC client if needed).
    pub fn refresh_providers(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.accounts.providers_requested = true;
        if let Some(c) = self.auth_client(window, cx) {
            c.list();
        }
    }

    pub fn connect_provider(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.accounts.login.is_some() {
            return;
        }
        let Some(c) = self.auth_client(window, cx) else { return };
        c.login(&id);
        self.accounts.login = Some(Login { provider: id, status: "Starting sign-in…".into(), url: None, input: None });
        cx.notify();
    }

    /// Stop the sign-in. omp waits for the browser for minutes, so its process goes with it.
    pub fn cancel_login(&mut self, cx: &mut Context<Self>) {
        self.accounts.login = None;
        self.accounts.client = None;
        cx.notify();
    }

    pub fn submit_login_code(&mut self, cx: &mut Context<Self>) {
        let Some(l) = self.accounts.login.as_mut() else { return };
        let Some((id, _, field)) = l.input.take() else { return };
        let code = field.read(cx).value().trim().to_string();
        l.status = "Checking…".into();
        if let Some(c) = self.accounts.client.as_mut() {
            c.answer(&id, Some(&code));
        }
        cx.notify();
    }

    /// Sign out of every account of a provider.
    pub fn disconnect_provider(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        let Some(c) = self.auth_client(window, cx) else { return };
        c.accounts(&id);
        self.accounts.leaving.insert(id);
        cx.notify();
    }

    /// `omp login [provider]` in a terminal tab: for providers that want an API key or other
    /// interactive steps omp's RPC can't take. Credentials land in the same store.
    pub fn login_in_terminal(&mut self, id: Option<&str>, window: &mut Window, cx: &mut Context<Self>) {
        let cmd = match id {
            Some(id) => format!("omp login '{}'", id.replace('\'', "")),
            None => "omp login".into(),
        };
        self.run_in_terminal("omp login", &cmd, window, cx);
        // back in Settings the list is re-read, so the new account shows up
        self.accounts.providers_requested = false;
    }

    fn auth_client(&mut self, window: &mut Window, cx: &mut Context<Self>) -> Option<&mut AuthClient> {
        if self.accounts.client.is_none() {
            match AuthClient::spawn() {
                Ok(c) => {
                    self.accounts.client = Some(c);
                    self.accounts.error = None;
                    cx.spawn_in(window, async move |this, cx| loop {
                        cx.background_executor().timer(Duration::from_millis(50)).await;
                        if !matches!(this.update_in(cx, |this, window, cx| this.pump_auth(window, cx)), Ok(true)) {
                            break;
                        }
                    })
                    .detach();
                }
                Err(e) => {
                    self.accounts.error = Some(e);
                    cx.notify();
                }
            }
        }
        self.accounts.client.as_mut()
    }

    /// Apply what omp sent. False once the client is gone (stops the pump): it's let go when
    /// nothing is waiting on it, and started again on demand (it's up in a quarter second).
    fn pump_auth(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(c) = self.accounts.client.as_mut() else { return false };
        // before polling: a reply leaves `pending` only once its event is queued
        let idle = c.idle();
        let events = c.poll();
        let any = !events.is_empty();
        for ev in events {
            self.on_auth(ev, window, cx);
        }
        let a = &mut self.accounts;
        if idle && a.login.is_none() && a.leaving.is_empty() && a.client.as_ref().is_some_and(|c| c.idle()) {
            a.client = None;
        }
        if any {
            cx.notify();
        }
        self.accounts.client.is_some()
    }

    fn on_auth(&mut self, ev: AuthEvent, window: &mut Window, cx: &mut Context<Self>) {
        let a = &mut self.accounts;
        let name = |a: &AccountsState, id: &str| a.providers.iter().find(|p| p.id == id).map_or(id.to_string(), |p| p.name.clone());
        match ev {
            AuthEvent::Providers(list) => {
                a.accounts.retain(|id, _| list.iter().any(|p| p.connected && &p.id == id));
                if let Some(c) = a.client.as_mut() {
                    for p in list.iter().filter(|p| p.connected) {
                        c.accounts(&p.id);
                    }
                }
                if a.filter.provider.as_ref().is_some_and(|f| !list.iter().any(|p| p.connected && &p.id == f)) {
                    a.filter.provider = None;
                }
                a.providers = list;
                a.providers_known = true;
            }
            AuthEvent::Accounts { provider, accounts } => {
                if a.leaving.contains(&provider) {
                    if accounts.is_empty() {
                        a.leaving.remove(&provider);
                    } else if let Some(c) = a.client.as_mut() {
                        for acct in &accounts {
                            c.logout(&provider, acct.credential);
                        }
                    }
                }
                self.overlays.usage.picked_listed(&provider);
                self.accounts.accounts.insert(provider, accounts);
            }
            AuthEvent::OpenUrl { url, instructions } => {
                cx.open_url(&url);
                if let Some(l) = a.login.as_mut() {
                    l.status = instructions.unwrap_or_else(|| "Finish signing in in your browser".into());
                    l.url = Some(url);
                }
            }
            AuthEvent::Input { id, title, placeholder } => {
                let Some(l) = a.login.as_mut() else {
                    if let Some(c) = a.client.as_mut() {
                        c.answer(&id, None);
                    }
                    return;
                };
                // API keys and tokens are typed hidden; one-time codes stay readable
                let t = title.to_lowercase();
                let secret = ["key", "token", "secret", "password"].iter().any(|w| t.contains(w));
                let field = cx.new(|cx| InputState::new(window, cx).masked(secret).placeholder(if placeholder.is_empty() { "Paste the code".to_string() } else { placeholder }));
                cx.subscribe(&field, |this: &mut TakoApp, _, ev: &InputEvent, cx| {
                    if let InputEvent::PressEnter { .. } = ev {
                        this.submit_login_code(cx);
                    }
                })
                .detach();
                field.update(cx, |s, cx| s.focus(window, cx));
                l.input = Some((id, title, field));
            }
            AuthEvent::Status(s) => {
                if let Some(l) = a.login.as_mut() {
                    l.status = s;
                }
            }
            AuthEvent::LoggedIn { provider } => {
                a.login = None;
                let n = name(a, &provider);
                if let Some(c) = a.client.as_mut() {
                    c.list();
                }
                self.toast(format!("Connected {n}"), cx);
                self.refresh_models(cx);
                self.refresh_usage(false, cx);
            }
            AuthEvent::LoggedOut { provider } => {
                if let Some(c) = a.client.as_mut() {
                    c.accounts(&provider); // signs out what's left, then reports none
                    c.list();
                }
                self.refresh_usage(false, cx);
                self.refresh_models(cx);
            }
            AuthEvent::Failed { provider, error, terminal } => {
                a.leaving.remove(&provider);
                let was_login = a.login.as_ref().is_some_and(|l| l.provider == provider);
                if was_login {
                    a.login = None;
                }
                if was_login && terminal {
                    self.login_in_terminal(Some(&provider), window, cx);
                    self.toast("This provider signs in in the terminal", cx);
                } else {
                    a.error = Some(error);
                }
            }
            AuthEvent::Exited => {
                a.client = None;
                if a.login.take().is_some() {
                    a.error = Some("omp stopped during sign-in".into());
                }
                a.leaving.clear();
            }
        }
    }

    /// Providers you've signed in to that omp has models for, in catalog order.
    pub fn model_providers(&self) -> Vec<&str> {
        let a = &self.accounts;
        let mut out: Vec<&str> = vec![];
        for m in &a.models {
            if !out.contains(&m.provider.as_str()) && a.providers.iter().any(|p| p.connected && p.id == m.provider) {
                out.push(&m.provider);
            }
        }
        out
    }

    /// The model menu's rows: models of providers you've signed in to that pass the filters and
    /// hold every word of `q`; the current model's provider first, then catalog order.
    pub fn model_matches(&self, q: &str) -> Vec<&Model> {
        let words: Vec<String> = q.split_whitespace().map(str::to_lowercase).collect();
        let cur = self.model_selector().and_then(|s| s.split_once('/')).map(|(p, _)| p);
        let connected = self.model_providers();
        let mut out: Vec<&Model> = self
            .accounts
            .models
            .iter()
            .filter(|m| connected.contains(&m.provider.as_str()) && self.accounts.filter.fits(m))
            .filter(|m| {
                let (name, sel) = (m.name.to_lowercase(), m.selector.to_lowercase());
                words.iter().all(|w| name.contains(w) || sel.contains(w))
            })
            .collect();
        out.sort_by_key(|m| Some(m.provider.as_str()) != cur);
        out
    }

    /// Settings → Models & usage, from the model menu's "Connect a provider…".
    pub fn open_provider_settings(&mut self, cx: &mut Context<Self>) {
        self.ctx.open = None;
        self.pages.settings.sec = "models";
        self.go(View::Settings, cx);
    }
}
