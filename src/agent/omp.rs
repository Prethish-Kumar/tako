//! omp's model catalog and provider accounts.
//!
//! - Models: `omp models --json` lists every model of the providers you're signed in to;
//!   `omp config get modelRoles --json` names the default. A model is picked by its exact
//!   selector ("anthropic/claude-opus-5-5"), which `--model` accepts as is.
//! - Accounts: `omp --mode rpc` lists the providers it can sign in to (`get_login_providers`),
//!   runs their sign-in (`login`, which asks us to open a URL and, for some, to paste a code)
//!   and signs out (`get_logout_accounts` + `logout`). Credentials stay in omp's own store, so a
//!   `omp login` in a terminal counts just the same.
//! - Worktrees: `omp worktree add` makes a chat's worktree as a copy-on-write clone of the main
//!   checkout (APFS `clonefile`, Linux reflinks), then rewrites only the files that differ from
//!   the target commit. Ignored folders (`node_modules`, build caches) come along for free.

use super::env;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    io::{BufRead, BufReader, Write},
    process::{Child, ChildStdin, Stdio},
    sync::{Arc, Mutex, mpsc},
    thread,
};

#[derive(Clone, Debug, PartialEq)]
pub struct Model {
    /// What `--model` takes: "provider/id".
    pub selector: String,
    pub provider: String,
    pub name: String,
    /// Supports thinking levels.
    pub reasoning: bool,
    /// Takes images.
    pub images: bool,
    /// Context window in tokens (0 = unknown).
    pub context: u64,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Catalog {
    pub models: Vec<Model>,
    /// The selector omp uses when none is given.
    pub default: Option<String>,
}

/// The models of every signed-in provider, and omp's default. Runs two quick omp commands.
pub fn catalog() -> Result<Catalog, String> {
    let out = env::command("omp").args(["models", "--json"]).stdin(Stdio::null()).output().map_err(|e| format!("Couldn't run omp: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    let models = parse_models(&String::from_utf8_lossy(&out.stdout))?;
    let roles = env::command("omp").args(["config", "get", "modelRoles", "--json"]).stdin(Stdio::null()).output().ok();
    let default = roles.filter(|o| o.status.success()).and_then(|o| parse_default(&String::from_utf8_lossy(&o.stdout)));
    Ok(Catalog { models, default })
}

/// `omp models --json`: `{ "models": [{ "provider", "id", "selector", "name", … }] }`.
pub fn parse_models(json: &str) -> Result<Vec<Model>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("omp models: {e}"))?;
    let list = v.get("models").and_then(Value::as_array).ok_or("omp models: no \"models\" list")?;
    Ok(list
        .iter()
        .filter(|m| m.get("kind").and_then(Value::as_str).is_none_or(|k| k == "chat"))
        .filter_map(|m| {
            let provider = m.get("provider")?.as_str()?.to_string();
            let id = m.get("id").and_then(Value::as_str);
            let selector = m.get("selector").and_then(Value::as_str).map(str::to_string).or_else(|| id.map(|id| format!("{provider}/{id}")))?;
            let name = m.get("name").and_then(Value::as_str).or(id).unwrap_or(&selector).to_string();
            let reasoning = m.get("reasoning").and_then(Value::as_bool).unwrap_or(false);
            let images = m.get("input").and_then(Value::as_array).is_some_and(|i| i.iter().any(|x| x == "image"));
            let context = m.get("contextWindow").and_then(Value::as_u64).unwrap_or(0);
            Some(Model { selector, provider, name, reasoning, images, context })
        })
        .collect())
}

/// `omp config get modelRoles --json`: `{ "value": { "default": "anthropic/claude-opus-5-5:high", … } }`
/// → the selector without its thinking level (ids can hold ':' too: "…-v1:0").
pub fn parse_default(json: &str) -> Option<String> {
    let v: Value = serde_json::from_str(json).ok()?;
    let d = v.get("value").unwrap_or(&v).get("default")?.as_str()?.trim();
    let sel = match d.rsplit_once(':') {
        Some((m, level)) if THINKING.contains(&level) => m,
        _ => d,
    };
    (!sel.is_empty()).then(|| sel.to_string())
}

const THINKING: &[&str] = &["off", "minimal", "low", "medium", "high", "xhigh", "max", "auto"];

#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub connected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Account {
    pub credential: i64,
    pub label: String,
    /// The account omp sends new sessions to.
    pub active: bool,
}

/// One usage window of an account ("Claude 7 Day": 16% used, resets Sat 22:00).
#[derive(Clone, Debug, PartialEq)]
pub struct Limit {
    pub label: String,
    /// The window's own name ("5 Hour", "7 Day").
    pub window: String,
    /// 0 … 1.
    pub used: f32,
    /// Unix ms.
    pub resets_at: Option<i64>,
}

/// A signed-in account and what it has used, from `omp usage --json`.
#[derive(Clone, Debug, PartialEq)]
pub struct Usage {
    pub provider: String,
    pub credential: Option<i64>,
    pub email: Option<String>,
    pub account_id: Option<String>,
    pub org: Option<String>,
    pub plan: Option<String>,
    pub limits: Vec<Limit>,
    pub limit_reached: bool,
    /// Saved full resets: how many, and when the soonest expires (unix ms).
    pub resets: u32,
    pub reset_expires: Option<i64>,
    /// Unix ms; None for accounts omp has no usage numbers for.
    pub fetched_at: Option<i64>,
}

impl Usage {
    /// The fullest window (what a ring or a single bar shows).
    pub fn peak(&self) -> f32 {
        self.limits.iter().map(|l| l.used).fold(0., f32::max)
    }
    pub fn capped(&self) -> bool {
        self.limit_reached || self.limits.iter().any(|l| l.used >= 1.)
    }
}

/// Every signed-in account's usage limits. `fresh` asks the providers again instead of
/// omp's cache.
pub fn usage(fresh: bool) -> Result<Vec<Usage>, String> {
    if fresh {
        let _ = env::command("omp").args(["usage", "invalidate"]).stdin(Stdio::null()).output();
    }
    let out = env::command("omp").args(["usage", "--json"]).stdin(Stdio::null()).output().map_err(|e| format!("Couldn't run omp: {e}"))?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).trim().to_string());
    }
    parse_usage(&String::from_utf8_lossy(&out.stdout))
}

/// `omp usage --json`: `reports` (accounts with numbers) and `accountsWithoutUsage`.
pub fn parse_usage(json: &str) -> Result<Vec<Usage>, String> {
    let v: Value = serde_json::from_str(json).map_err(|e| format!("omp usage: {e}"))?;
    let str_of = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_string);
    let ms = |s: &str| chrono_ms(s);
    let mut out = vec![];
    for r in v.get("reports").and_then(Value::as_array).into_iter().flatten() {
        let Some(provider) = str_of(r, "provider") else { continue };
        let meta = r.get("metadata").cloned().unwrap_or(Value::Null);
        let limits = r
            .get("limits")
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(|l| {
                let amount = l.get("amount")?;
                let used = amount.get("usedFraction").and_then(Value::as_f64).or_else(|| Some(amount.get("used")?.as_f64()? / amount.get("limit")?.as_f64()?.max(1.)))?;
                let window = l.get("window");
                Some(Limit {
                    label: str_of(l, "label").unwrap_or_default(),
                    window: window.and_then(|w| str_of(w, "label")).unwrap_or_default(),
                    used: used.clamp(0., 1.) as f32,
                    resets_at: window.and_then(|w| w.get("resetsAt")).and_then(Value::as_i64),
                })
            })
            .collect();
        let credits = r.get("resetCredits");
        let available: Vec<&Value> = credits
            .and_then(|c| c.get("credits"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter(|c| c.get("status").and_then(Value::as_str) == Some("available"))
            .collect();
        out.push(Usage {
            provider,
            credential: meta.get("credentialId").and_then(Value::as_i64),
            email: str_of(&meta, "email"),
            account_id: str_of(&meta, "accountId"),
            org: str_of(&meta, "orgName"),
            plan: str_of(&meta, "subscriptionPlan").or_else(|| str_of(&meta, "planType")),
            limits,
            limit_reached: meta.get("limitReached").and_then(Value::as_bool).unwrap_or(false),
            resets: credits.and_then(|c| c.get("availableCount")).and_then(Value::as_u64).map_or(available.len() as u32, |n| n as u32),
            reset_expires: available.iter().filter_map(|c| c.get("expiresAt").and_then(Value::as_str).and_then(ms)).min(),
            fetched_at: r.get("fetchedAt").and_then(Value::as_i64),
        });
    }
    for a in v.get("accountsWithoutUsage").and_then(Value::as_array).into_iter().flatten() {
        let Some(provider) = str_of(a, "provider") else { continue };
        out.push(Usage {
            provider,
            credential: a.get("credentialId").and_then(Value::as_i64),
            email: str_of(a, "email"),
            account_id: str_of(a, "accountId"),
            org: str_of(a, "orgName"),
            plan: None,
            limits: vec![],
            limit_reached: false,
            resets: 0,
            reset_expires: None,
            fetched_at: None,
        });
    }
    Ok(out)
}

/// "2026-11-30T19:49:55.581097Z" → unix ms (UTC; enough for "expires Thu 29 Oct").
fn chrono_ms(s: &str) -> Option<i64> {
    let (date, time) = s.split_once('T')?;
    let mut d = date.split('-').map(|x| x.parse::<i64>().ok());
    let (y, m, day) = (d.next()??, d.next()??, d.next()??);
    let mut t = time.trim_end_matches('Z').split(':');
    let (h, min) = (t.next()?.parse::<i64>().ok()?, t.next()?.parse::<i64>().ok()?);
    let sec = t.next().and_then(|s| s.split('.').next()?.parse::<i64>().ok()).unwrap_or(0);
    // days from civil (Howard Hinnant)
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146097 + doe - 719468;
    Some(((days * 24 + h) * 60 + min) * 60_000 + sec * 1000)
}

/// Read an omp setting as JSON.
pub fn config_get(key: &str) -> Option<Value> {
    let out = env::command("omp").args(["config", "get", key, "--json"]).stdin(Stdio::null()).output().ok()?;
    let v: Value = serde_json::from_str(&String::from_utf8_lossy(&out.stdout)).ok()?;
    v.get("value").cloned()
}

/// `omp worktree add -b <branch> <path> <base>` from the repository at `root`. omp falls back
/// to a plain checkout itself when the disk can't clone (or `worktree.clone` is off).
pub fn worktree_add(root: &std::path::Path, path: &std::path::Path, branch: &str, base: &str) -> Result<(), String> {
    let out = env::command("omp")
        .args(["worktree", "add", "-q", "-b", branch])
        .arg(path)
        .arg(base)
        .current_dir(root)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("Couldn't run omp: {e}"))?;
    let err = String::from_utf8_lossy(&out.stderr);
    if env::log_enabled() && !err.trim().is_empty() {
        eprintln!("[omp worktree add] {}", err.trim());
    }
    if out.status.success() { Ok(()) } else { Err(err.trim().to_string()) }
}

/// Write an omp setting (global config); `value` is JSON (`true`, `[…]`).
pub fn config_set(key: &str, value: &Value) -> Result<(), String> {
    let out = env::command("omp").args(["config", "set", key, &value.to_string()]).stdin(Stdio::null()).output().map_err(|e| format!("Couldn't run omp: {e}"))?;
    if out.status.success() { Ok(()) } else { Err(String::from_utf8_lossy(&out.stderr).trim().to_string()) }
}

/// `auth.accountPolicies` with `provider`'s accounts replaced by one preferred account: omp
/// sends new sessions to the highest priority account first.
pub fn prefer_account(policies: Option<Value>, provider: &str, email: Option<&str>, account_id: Option<&str>) -> Value {
    let mut list: Vec<Value> = policies.and_then(|v| v.as_array().cloned()).unwrap_or_default();
    list.retain(|p| p.get("provider").and_then(Value::as_str) != Some(provider));
    let mut account = serde_json::Map::new();
    if let Some(e) = email {
        account.insert("email".into(), json!(e));
    }
    if let Some(a) = account_id {
        account.insert("accountId".into(), json!(a));
    }
    list.push(json!({ "provider": provider, "account": account, "priority": 1 }));
    Value::Array(list)
}

#[derive(Clone, Debug, PartialEq)]
pub enum AuthEvent {
    Providers(Vec<Provider>),
    Accounts { provider: String, accounts: Vec<Account> },
    /// Sign-in continues in the browser at this URL.
    OpenUrl { url: String, instructions: Option<String> },
    /// The sign-in needs text from the user (an authorization code…); answer with `AuthClient::answer`.
    Input { id: String, title: String, placeholder: String },
    /// Progress from the sign-in.
    Status(String),
    LoggedIn { provider: String },
    LoggedOut { provider: String },
    /// `terminal`: this provider can only sign in interactively (`omp login <id>` in a terminal).
    Failed { provider: String, error: String, terminal: bool },
    Exited,
}

/// A request we're waiting on: (command, provider).
type Pending = Arc<Mutex<HashMap<String, (String, String)>>>;

/// omp in RPC mode, for signing in and out. Requests go out as JSON lines; replies and the
/// sign-in's UI requests come back as `AuthEvent`s through `poll`.
pub struct AuthClient {
    stdin: ChildStdin,
    child: Child,
    rx: mpsc::Receiver<AuthEvent>,
    pending: Pending,
    next: u64,
}

impl AuthClient {
    pub fn spawn() -> Result<AuthClient, String> {
        let mut child = env::command("omp")
            .args(["--mode", "rpc", "--no-session"])
            .current_dir(env::home())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("Couldn't start omp: {e}"))?;
        let stdin = child.stdin.take().expect("piped stdin");
        let stdout = child.stdout.take().expect("piped stdout");
        let pending: Pending = Arc::default();
        let (tx, rx) = mpsc::channel();
        let p = pending.clone();
        thread::Builder::new()
            .name("omp-auth".into())
            .spawn(move || {
                for line in BufReader::new(stdout).lines().map_while(Result::ok) {
                    if env::log_enabled() {
                        eprintln!("[omp rpc ->] {line}");
                    }
                    let Ok(msg) = serde_json::from_str::<Value>(&line) else { continue };
                    let id = msg.get("id").and_then(Value::as_str).map(str::to_string);
                    let req = id.as_ref().and_then(|id| p.lock().unwrap().get(id).cloned());
                    if let Some(ev) = event(&msg, req.as_ref().map(|(c, p)| (c.as_str(), p.as_str()))) {
                        if tx.send(ev).is_err() {
                            return;
                        }
                    }
                    // only now, so an idle client has nothing left unread (see `idle`)
                    if let (Some(id), Some(_)) = (id, req) {
                        p.lock().unwrap().remove(&id);
                    }
                }
                let _ = tx.send(AuthEvent::Exited);
            })
            .map_err(|e| e.to_string())?;
        Ok(AuthClient { stdin, child, rx, pending, next: 0 })
    }

    fn send(&mut self, command: &str, provider: &str, mut body: Value) {
        self.next += 1;
        let id = format!("tako-{}", self.next);
        self.pending.lock().unwrap().insert(id.clone(), (command.to_string(), provider.to_string()));
        body["id"] = json!(id);
        body["type"] = json!(command);
        self.write(&body);
    }

    fn write(&mut self, msg: &Value) {
        if env::log_enabled() {
            eprintln!("[omp rpc <-] {msg}");
        }
        let _ = writeln!(self.stdin, "{msg}").and_then(|_| self.stdin.flush());
    }

    pub fn list(&mut self) {
        self.send("get_login_providers", "", json!({}));
    }
    pub fn accounts(&mut self, provider: &str) {
        self.send("get_logout_accounts", provider, json!({ "providerId": provider }));
    }
    pub fn login(&mut self, provider: &str) {
        self.send("login", provider, json!({ "providerId": provider }));
    }
    pub fn logout(&mut self, provider: &str, credential: i64) {
        self.send("logout", provider, json!({ "providerId": provider, "credentialId": credential }));
    }
    /// Reply to an `AuthEvent::Input`; `None` cancels the sign-in.
    pub fn answer(&mut self, id: &str, value: Option<&str>) {
        let msg = match value {
            Some(v) => json!({ "type": "extension_ui_response", "id": id, "value": v }),
            None => json!({ "type": "extension_ui_response", "id": id, "cancelled": true }),
        };
        self.write(&msg);
    }
    /// No request is waiting on omp.
    pub fn idle(&self) -> bool {
        self.pending.lock().unwrap().is_empty()
    }
    pub fn poll(&mut self) -> Vec<AuthEvent> {
        self.rx.try_iter().collect()
    }
}

impl Drop for AuthClient {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One line from omp → an event. `req` is the (command, provider) of the request a response
/// answers.
fn event(msg: &Value, req: Option<(&str, &str)>) -> Option<AuthEvent> {
    let s = |v: &Value, k: &str| v.get(k).and_then(Value::as_str).unwrap_or("").to_string();
    match msg.get("type")?.as_str()? {
        "response" => {
            let (command, provider) = req?;
            let data = msg.get("data").cloned().unwrap_or(Value::Null);
            if msg.get("success").and_then(Value::as_bool) != Some(true) {
                let error = s(msg, "error");
                // omp's RPC can't take secrets or interactive prompts; its TUI can
                let terminal = error.contains("terminal UI");
                return Some(AuthEvent::Failed { provider: provider.to_string(), error, terminal });
            }
            Some(match command {
                "get_login_providers" => AuthEvent::Providers(
                    data.get("providers")?
                        .as_array()?
                        .iter()
                        .filter(|p| p.get("available").and_then(Value::as_bool) != Some(false))
                        .map(|p| Provider { id: s(p, "id"), name: s(p, "name"), connected: p.get("authenticated").and_then(Value::as_bool) == Some(true) })
                        .collect(),
                ),
                "get_logout_accounts" => AuthEvent::Accounts {
                    provider: provider.to_string(),
                    accounts: data
                        .get("accounts")?
                        .as_array()?
                        .iter()
                        .filter_map(|a| Some(Account { credential: a.get("credentialId")?.as_i64()?, label: s(a, "label"), active: a.get("active").and_then(Value::as_bool) == Some(true) }))
                        .collect(),
                },
                "login" => AuthEvent::LoggedIn { provider: provider.to_string() },
                "logout" => AuthEvent::LoggedOut { provider: provider.to_string() },
                _ => return None,
            })
        }
        "extension_ui_request" => match msg.get("method")?.as_str()? {
            "open_url" => Some(AuthEvent::OpenUrl { url: s(msg, "url"), instructions: msg.get("instructions").and_then(Value::as_str).map(str::to_string) }),
            "input" => Some(AuthEvent::Input { id: s(msg, "id"), title: s(msg, "title"), placeholder: s(msg, "placeholder") }),
            "notify" => Some(AuthEvent::Status(s(msg, "message"))).filter(|e| !matches!(e, AuthEvent::Status(m) if m.is_empty())),
            _ => None,
        },
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_keep_omp_selectors_and_names() {
        let j = r#"{"models":[
            {"provider":"anthropic","kind":"chat","id":"claude-opus-5-5","selector":"anthropic/claude-opus-5-5","name":"Claude Opus 5.5","reasoning":true,"input":["text","image"],"contextWindow":1000000},
            {"provider":"amazon-bedrock","kind":"chat","id":"anthropic.claude-3-5-haiku-20241022-v1:0","name":"Claude Haiku 3.5","input":["text"]},
            {"provider":"x","kind":"embedding","id":"e","selector":"x/e","name":"E"}]}"#;
        let m = parse_models(j).unwrap();
        assert_eq!(m.len(), 2, "only chat models");
        assert_eq!(
            m[0],
            Model { selector: "anthropic/claude-opus-5-5".into(), provider: "anthropic".into(), name: "Claude Opus 5.5".into(), reasoning: true, images: true, context: 1_000_000 }
        );
        assert_eq!(m[1].selector, "amazon-bedrock/anthropic.claude-3-5-haiku-20241022-v1:0");
        assert!(!m[1].reasoning && !m[1].images && m[1].context == 0);
        assert!(parse_models("{}").is_err());
    }

    #[test]
    fn default_model_drops_the_thinking_level() {
        let roles = r#"{"key":"modelRoles","value":{"default":"anthropic/claude-opus-5-5:high","smol":"x/y"},"type":"record"}"#;
        assert_eq!(parse_default(roles).as_deref(), Some("anthropic/claude-opus-5-5"));
        assert_eq!(parse_default(r#"{"default":"openai/gpt-5.2"}"#).as_deref(), Some("openai/gpt-5.2"));
        // a ':' inside the id isn't a thinking level
        assert_eq!(parse_default(r#"{"default":"amazon-bedrock/anthropic.claude-3-5-haiku-20241022-v1:0"}"#).as_deref(), Some("amazon-bedrock/anthropic.claude-3-5-haiku-20241022-v1:0"));
        assert_eq!(parse_default(r#"{"value":{"smol":"x/y"}}"#), None);
    }

    #[test]
    fn rpc_lines_become_events() {
        let providers = json!({"id":"tako-1","type":"response","command":"get_login_providers","success":true,"data":{"providers":[
            {"id":"anthropic","name":"Anthropic (Claude Pro/Max)","available":true,"authenticated":true},
            {"id":"zai","name":"Z.AI","available":true,"authenticated":false},
            {"id":"gone","name":"Gone","available":false,"authenticated":false}]}});
        assert_eq!(
            event(&providers, Some(("get_login_providers", ""))),
            Some(AuthEvent::Providers(vec![
                Provider { id: "anthropic".into(), name: "Anthropic (Claude Pro/Max)".into(), connected: true },
                Provider { id: "zai".into(), name: "Z.AI".into(), connected: false },
            ]))
        );
        let accounts = json!({"id":"tako-2","type":"response","success":true,"data":{"accounts":[{"credentialId":2,"provider":"anthropic","label":"me@x.io","active":true}]}});
        assert_eq!(
            event(&accounts, Some(("get_logout_accounts", "anthropic"))),
            Some(AuthEvent::Accounts { provider: "anthropic".into(), accounts: vec![Account { credential: 2, label: "me@x.io".into(), active: true }] })
        );
        let secret = json!({"id":"tako-3","type":"response","success":false,"error":"Provider 'xai' requires secret input, which is not supported in RPC mode. Use the terminal UI to log in."});
        assert!(matches!(event(&secret, Some(("login", "xai"))), Some(AuthEvent::Failed { terminal: true, .. })));
        let other = json!({"id":"tako-4","type":"response","success":false,"error":"Unknown OAuth provider: nope"});
        assert!(matches!(event(&other, Some(("login", "nope"))), Some(AuthEvent::Failed { terminal: false, .. })));
        let url = json!({"type":"extension_ui_request","id":"u1","method":"open_url","url":"https://x/auth","instructions":"Paste the code"});
        assert_eq!(event(&url, None), Some(AuthEvent::OpenUrl { url: "https://x/auth".into(), instructions: Some("Paste the code".into()) }));
        let input = json!({"type":"extension_ui_request","id":"u2","method":"input","title":"Code","placeholder":"abc"});
        assert_eq!(event(&input, None), Some(AuthEvent::Input { id: "u2".into(), title: "Code".into(), placeholder: "abc".into() }));
        // a response to nothing we asked, and UI chatter, are dropped
        assert_eq!(event(&providers, None), None);
        assert_eq!(event(&json!({"type":"extension_ui_request","id":"w","method":"setWidget"}), None), None);
    }

    #[test]
    fn usage_reports_become_accounts_with_limits() {
        let j = r#"{"generatedAt":1,"reports":[
            {"provider":"anthropic","fetchedAt":1795517516796,
             "limits":[{"label":"Claude 7 Day","window":{"label":"7 Day","resetsAt":1795989600000},"amount":{"used":16,"limit":100,"usedFraction":0.16}},
                       {"label":"Claude 5 Hour","window":{"label":"5 Hour"},"amount":{"used":50,"limit":40}}],
             "metadata":{"email":"a@x.io","accountId":"acc-1","orgName":"Org","subscriptionPlan":"Max 20x","credentialId":2},
             "resetCredits":{"availableCount":0,"credits":[]}},
            {"provider":"openai-codex","fetchedAt":5,
             "limits":[{"label":"30 days","window":{"label":"30 days"},"amount":{"usedFraction":1}}],
             "metadata":{"planType":"free","limitReached":false,"email":"b@x.io","credentialId":1},
             "resetCredits":{"availableCount":2,"credits":[
               {"expiresAt":"2026-12-01T22:24:59.398919Z","status":"available"},
               {"expiresAt":"2026-11-30T19:49:55Z","status":"available"},
               {"expiresAt":"2026-11-01T00:00:00Z","status":"spent"}]}}],
          "accountsWithoutUsage":[{"provider":"anthropic","type":"oauth","email":"c@x.io","credentialId":3}]}"#;
        let u = parse_usage(j).unwrap();
        assert_eq!(u.len(), 3);
        let a = &u[0];
        assert_eq!((a.credential, a.email.as_deref(), a.account_id.as_deref(), a.plan.as_deref()), (Some(2), Some("a@x.io"), Some("acc-1"), Some("Max 20x")));
        assert_eq!(a.limits[0], Limit { label: "Claude 7 Day".into(), window: "7 Day".into(), used: 0.16, resets_at: Some(1795989600000) });
        assert_eq!(a.limits[1].used, 1., "over the limit clamps to full");
        assert!(a.capped() && (a.peak() - 1.).abs() < 1e-6);
        let b = &u[1];
        assert_eq!((b.plan.as_deref(), b.resets), (Some("free"), 2));
        // the soonest of the available credits: 2026-11-30T19:49:55Z
        assert_eq!(b.reset_expires, Some(1_796_068_195_000));
        assert!(u[2].limits.is_empty() && u[2].fetched_at.is_none() && u[2].credential == Some(3));
        assert!(parse_usage("nope").is_err());
    }

    #[test]
    fn preferring_an_account_replaces_that_providers_policies_only() {
        let old = json!([{"provider":"anthropic","account":{"email":"old@x.io"},"priority":5},{"provider":"openai-codex","account":{"email":"k@x.io"},"priority":2}]);
        let v = prefer_account(Some(old), "anthropic", Some("new@x.io"), Some("acc-9"));
        assert_eq!(
            v,
            json!([{"provider":"openai-codex","account":{"email":"k@x.io"},"priority":2},{"provider":"anthropic","account":{"email":"new@x.io","accountId":"acc-9"},"priority":1}])
        );
        assert_eq!(prefer_account(None, "x", Some("e"), None), json!([{"provider":"x","account":{"email":"e"},"priority":1}]));
    }
}
