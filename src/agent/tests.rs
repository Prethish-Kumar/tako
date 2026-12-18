//! Tests for the agent core against real git and a scripted ACP agent (python3).
//! Run with `cargo test agent::`.

use super::{
    git,
    harness::{Access, AgentSession, Event, SessionConfig, ToolStatus},
    workspace,
};
use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
    time::{Duration, Instant},
};

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!("tako-test-{}-{}-{}", name, std::process::id(), Instant::now().elapsed().as_nanos()));
    let _ = fs::remove_dir_all(&d);
    fs::create_dir_all(&d).unwrap();
    d
}

fn sh(dir: &Path, cmd: &str) {
    let ok = Command::new("sh").arg("-c").arg(cmd).current_dir(dir).status().unwrap().success();
    assert!(ok, "failed: {cmd}");
}

fn identity(dir: &Path) {
    sh(dir, "git config user.name Test && git config user.email test@example.com");
}

/// A tiny ACP agent: streams a thought, text and a tool call, really writes a file when the
/// prompt says "write", asks permission when it says "ask", and honours session/cancel.
const FAKE_AGENT: &str = r###"
import json, sys, os, threading
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def update(sid, u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})
waiting = {}
pending_prompt = [None]
mode = [None]
env_model = os.environ.get("ANTHROPIC_MODEL", "")
for line in sys.stdin:
    m = json.loads(line)
    meth, mid = m.get("method"), m.get("id")
    if meth is None and mid in waiting:          # response to our permission request
        sid, pid, path = waiting.pop(mid)
        out = m["result"]["outcome"]
        if out.get("outcome") == "selected" and out["optionId"] == "allow":
            open(path, "w").write("approved\n")
            update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "approved"}})
        else:
            update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "refused"}})
        send({"jsonrpc": "2.0", "id": pid, "result": {"stopReason": "end_turn"}})
        continue
    if meth == "initialize":
        assert m["params"]["protocolVersion"] == 1
        send({"jsonrpc": "2.0", "id": mid, "result": {"protocolVersion": 1, "agentCapabilities": {}, "authMethods": []}})
    elif meth == "session/new":
        assert os.path.isabs(m["params"]["cwd"])
        meta = m["params"].get("_meta")
        res = {"sessionId": "s1"}
        if meta is not None:                      # a launch with options: offer modes
            res["modes"] = {"currentModeId": "default", "availableModes": [{"id": "default", "name": "Manual"}, {"id": "bypassPermissions", "name": "Bypass"}]}
        send({"jsonrpc": "2.0", "id": mid, "result": res})
        update("s1", {"sessionUpdate": "available_commands_update", "availableCommands": [
            {"name": "compact", "description": "Compact the conversation", "input": {"hint": "[focus]"}},
            {"name": "skill:debug", "description": "Fix bugs", "input": {"hint": "arguments"}},
            {"name": "tools", "description": "Show available tools", "input": None}]})
    elif meth == "session/prompt":
        sid = m["params"]["sessionId"]; text = m["params"]["prompt"][0]["text"]
        if "slow" in text:
            pending_prompt[0] = mid; continue
        if "subagents" in text:
            def prog(st_a, st_b, tools_a, out_a, cur=None):
                a = {"index": 0, "id": "Alpha", "agent": "scout", "modelRole": "smol", "resolvedModel": "prov/model-x:high", "status": st_a,
                     "task": "Complete assignment thoroughly:\n\nMap the UI", "assignment": "Map the UI",
                     "recentTools": tools_a, "recentOutput": out_a, "toolCount": len(tools_a), "requests": 2, "tokens": 1500, "cost": 0.004,
                     "durationMs": 0, "contextTokens": 1200, "contextWindow": 272000}
                if cur: a["currentTool"] = cur[0]; a["currentToolArgs"] = cur[1]
                b = {"index": 1, "id": "Beta", "agent": "scout", "status": st_b, "task": "Map the API", "recentTools": [], "recentOutput": []}
                return {"content": [{"type": "text", "text": "Running agent Alpha..."}], "details": {"progress": [a, b], "results": []}}
            update(sid, {"sessionUpdate": "tool_call", "toolCallId": "task1", "name": "task", "title": "task", "kind": "other", "status": "pending", "rawInput": {"tasks": []}})
            t1 = {"tool": "read", "args": "README.md", "isError": False, "endMs": 10}
            t2 = {"tool": "grep", "args": "src", "isError": True, "endMs": 20}
            update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "task1", "status": "in_progress", "rawOutput": prog("running", "pending", [t1], ["- first line"], ("grep", "src"))})
            update(sid, {"sessionUpdate": "tool_call", "toolCallId": "wait1", "name": "wait", "title": "wait", "kind": "other", "status": "pending", "rawInput": {}})
            update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "wait1", "status": "completed", "content": [{"type": "content", "content": {"type": "text", "text": "## Still Running (2)"}}],
                         "rawOutput": {"details": {"op": "wait", "jobs": [{"id": "Beta", "type": "task", "status": "running", "durationMs": 6400, "requests": 1, "cost": 0.001}]}}})
            update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "task1", "status": "completed", "rawOutput": prog("completed", "failed", [t2], ["- second line"])})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}}); continue
        if "mode?" in text:                       # report what the launch set up
            update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": f"mode={mode[0]} model={env_model}"}})
            send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}}); continue
        update(sid, {"sessionUpdate": "agent_thought_chunk", "content": {"type": "text", "text": "hmm"}})
        update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "Hello "}})
        update(sid, {"sessionUpdate": "agent_message_chunk", "content": {"type": "text", "text": "world"}})
        if "write" in text:
            path = os.path.join(os.getcwd(), "hello.txt")
            open(path, "w").write("hi\nthere\n")
            update(sid, {"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Write hello.txt", "kind": "edit", "status": "pending"})
            update(sid, {"sessionUpdate": "tool_call_update", "toolCallId": "t1", "status": "completed",
                         "content": [{"type": "diff", "path": path, "oldText": None, "newText": "hi\nthere\n"},
                                     {"type": "diff", "path": path, "oldText": None, "newText": "hi\nthere\n"}]})
        if "ask" in text:
            path = os.path.join(os.getcwd(), "asked.txt")
            waiting["perm-1"] = (sid, mid, path)
            send({"jsonrpc": "2.0", "id": "perm-1", "method": "session/request_permission", "params": {
                "sessionId": sid, "toolCall": {"toolCallId": "t2", "title": "Write asked.txt", "rawInput": {"path": path}},
                "options": [{"optionId": "allow", "name": "Allow once", "kind": "allow_once"},
                            {"optionId": "deny", "name": "Reject", "kind": "reject_once"}]}})
            continue
        send({"jsonrpc": "2.0", "id": mid, "result": {"stopReason": "end_turn"}})
    elif meth == "session/set_mode":
        assert m["params"]["sessionId"] == "s1"
        mode[0] = m["params"]["modeId"]
        send({"jsonrpc": "2.0", "id": mid, "result": {}})
    elif meth == "session/cancel":
        if pending_prompt[0] is not None:
            send({"jsonrpc": "2.0", "id": pending_prompt[0], "result": {"stopReason": "cancelled"}}); pending_prompt[0] = None
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "nope"}})
"###;

fn start_fake(dir: &Path, access: Access) -> Box<dyn AgentSession> {
    let script = dir.join("fake_agent.py");
    fs::write(&script, FAKE_AGENT).unwrap();
    let cfg = SessionConfig { cwd: dir.to_path_buf(), model: None, effort: None, access };
    let python = super::env::which("python3").expect("python3");
    Box::new(super::acp::AcpSession::spawn("fake", &python, &[script.display().to_string()], &cfg).unwrap())
}

/// Poll until `done` says so (or 5s pass); returns everything seen.
fn collect(s: &mut Box<dyn AgentSession>, done: impl Fn(&[Event]) -> bool) -> Vec<Event> {
    let mut all = vec![];
    let t = Instant::now();
    while t.elapsed() < Duration::from_secs(5) {
        all.extend(s.poll());
        if done(&all) {
            return all;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    panic!("timed out; saw {all:?}");
}

fn turn_end(ev: &[Event]) -> bool {
    ev.iter().any(|e| matches!(e, Event::TurnEnd { .. }))
}

#[test]
fn acp_streams_text_tools_and_edits_files() {
    let dir = tmp("acp");
    let mut s = start_fake(&dir, Access::Full);
    s.prompt("please write a file"); // sent before the session exists: queued
    assert!(s.busy());
    let ev = collect(&mut s, turn_end);
    assert!(matches!(ev[0], Event::Ready { .. }), "{ev:?}");
    assert!(ev.contains(&Event::Thought("hmm".into())));
    let cmd = |name: &str, description: &str, hint: &str| super::harness::Command { name: name.into(), description: description.into(), hint: hint.into() };
    assert!(
        ev.contains(&Event::Commands(vec![cmd("compact", "Compact the conversation", "[focus]"), cmd("skill:debug", "Fix bugs", "arguments"), cmd("tools", "Show available tools", "")])),
        "slash commands: {ev:?}"
    );
    let text: String = ev.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect();
    assert_eq!(text, "Hello world");
    assert!(ev.contains(&Event::ToolStart { id: "t1".into(), title: "Write hello.txt".into(), kind: "edit".into() }));
    let upd = ev.iter().find_map(|e| if let Event::ToolUpdate { status, output, .. } = e { Some((status.clone(), output.clone())) } else { None }).unwrap();
    assert_eq!(upd.0, Some(ToolStatus::Done));
    assert_eq!(upd.1.as_deref(), Some("✓ hello.txt  +2 −0"));
    assert_eq!(ev.last(), Some(&Event::TurnEnd { reason: "end_turn".into() }));
    assert_eq!(fs::read_to_string(dir.join("hello.txt")).unwrap(), "hi\nthere\n");
    assert!(!s.busy());
    // a second prompt reuses the session
    s.prompt("again");
    let ev = collect(&mut s, turn_end);
    assert!(!ev.iter().any(|e| matches!(e, Event::Ready { .. })));
    assert!(s.alive());
}

#[test]
fn acp_permission_ask_allow_and_deny() {
    let dir = tmp("perm");
    let mut s = start_fake(&dir, Access::Ask);
    s.prompt("ask me");
    let ev = collect(&mut s, |e| e.iter().any(|e| matches!(e, Event::Permission { .. })));
    let Some(Event::Permission { request, title, detail, options }) = ev.iter().find(|e| matches!(e, Event::Permission { .. })).cloned() else { unreachable!() };
    assert_eq!(title, "Write asked.txt");
    assert!(detail.unwrap().ends_with("asked.txt"));
    assert_eq!(options.len(), 2);
    assert!(options[0].allows() && !options[1].allows());
    s.answer(request, Some("allow"));
    let ev = collect(&mut s, turn_end);
    assert!(ev.contains(&Event::Text("approved".into())));
    assert!(dir.join("asked.txt").exists());

    s.prompt("ask again");
    let ev = collect(&mut s, |e| e.iter().any(|e| matches!(e, Event::Permission { .. })));
    let Some(Event::Permission { request, .. }) = ev.into_iter().find(|e| matches!(e, Event::Permission { .. })) else { unreachable!() };
    s.answer(request, Some("deny"));
    let ev = collect(&mut s, turn_end);
    assert!(ev.contains(&Event::Text("refused".into())));
}

#[test]
fn acp_full_access_auto_allows_and_read_only_refuses() {
    let dir = tmp("auto");
    let mut s = start_fake(&dir, Access::Full);
    s.prompt("ask");
    let ev = collect(&mut s, turn_end);
    assert!(!ev.iter().any(|e| matches!(e, Event::Permission { .. })));
    assert!(ev.contains(&Event::Text("approved".into())));

    let dir = tmp("ro");
    let mut s = start_fake(&dir, Access::ReadOnly);
    s.prompt("ask");
    let ev = collect(&mut s, turn_end);
    assert!(ev.contains(&Event::Text("refused".into())));
    assert!(ev.iter().any(|e| matches!(e, Event::Error(m) if m.starts_with("Read-only"))));
    assert!(!dir.join("asked.txt").exists());
}

#[test]
fn acp_cancel_and_exit() {
    let dir = tmp("cancel");
    let mut s = start_fake(&dir, Access::Full);
    s.prompt("slow task");
    s.prompt("queued behind it");
    collect(&mut s, |e| e.iter().any(|e| matches!(e, Event::Ready { .. })));
    std::thread::sleep(Duration::from_millis(100));
    s.cancel();
    let ev = collect(&mut s, turn_end);
    assert_eq!(ev.last(), Some(&Event::TurnEnd { reason: "cancelled".into() }));
    std::thread::sleep(Duration::from_millis(100));
    assert!(s.poll().is_empty(), "the queued prompt must have been dropped");
    assert!(!s.busy());

    // an agent that dies reports Exited with its stderr
    let cfg = SessionConfig { cwd: dir.clone(), model: None, effort: None, access: Access::Full };
    let shp = super::env::which("sh").unwrap();
    let mut d: Box<dyn AgentSession> = Box::new(super::acp::AcpSession::spawn("dead", &shp, &["-c".into(), "echo boom >&2; exit 3".into()], &cfg).unwrap());
    let ev = collect(&mut d, |e| e.iter().any(|e| matches!(e, Event::Exited { .. })));
    assert!(ev.iter().any(|e| matches!(e, Event::Exited { detail } if detail.contains("boom"))));
}

#[test]
fn harness_args_and_registry() {
    let reg = super::harness::registry();
    assert_eq!(reg[0].id(), "omp");
    assert!(super::harness::find("omp").is_some());
    let cfg = SessionConfig { cwd: "/tmp".into(), model: Some("amazon-bedrock/anthropic.claude-3-5-haiku-20241022-v1:0".into()), effort: Some("High".into()), access: Access::Ask };
    let a = (super::harness::OMP.launch)(&cfg).args;
    assert_eq!(a, ["--approval-mode", "always-ask", "--model", "amazon-bedrock/anthropic.claude-3-5-haiku-20241022-v1:0", "--thinking", "high"]);
    // no model: omp's own default
    let cfg = SessionConfig { model: None, effort: None, access: Access::Full, ..cfg };
    assert_eq!((super::harness::OMP.launch)(&cfg).args, ["--approval-mode", "yolo"]);
}

#[test]
fn claude_code_tool_names_get_readable_labels() {
    use serde_json::json;
    let label = |name: &str, title: &str, input: serde_json::Value| super::acp::tool_label_for_test(Some(super::acp::tool_name_for_test(name)), title, &input);
    assert_eq!(label("Read", "Read File", json!({ "file_path": "src/main.rs" })), "Read src/main.rs");
    assert_eq!(label("Edit", "Edit", json!({ "file_path": "a.txt" })), "Edit a.txt");
    assert_eq!(label("Bash", "Terminal", json!({ "command": "cargo test\nmore" })), "$ cargo test");
    assert_eq!(label("WebFetch", "Fetch", json!({ "url": "https://x.dev" })), "Fetch https://x.dev");
    assert_eq!(super::feed::tool_icon(super::acp::tool_name_for_test("Grep")), "search");
}

#[test]
fn claude_code_harness_launch() {
    use super::harness::{CLAUDE, claude_model};
    assert!(super::harness::find("claude").is_some_and(|h| h.name() == "Claude Code"));
    assert_eq!(claude_model("anthropic/claude-opus-5-5").as_deref(), Some("claude-opus-5-5"));
    assert_eq!(claude_model("amazon-bedrock/us.anthropic.claude-sonnet-5-5-v1:0").as_deref(), Some("claude-sonnet-5-5"));
    assert_eq!(claude_model("amazon-bedrock/anthropic.claude-3-5-haiku-20241022-v1:0").as_deref(), Some("claude-3-5-haiku-20241022"));
    assert_eq!(claude_model("openai/gpt-5"), None);

    let cfg = SessionConfig { cwd: "/tmp".into(), model: Some("anthropic/claude-opus-5-5".into()), effort: Some("Max".into()), access: Access::Full };
    let l = (CLAUDE.launch)(&cfg);
    assert!(l.args.is_empty());
    assert_eq!(l.env, [("ANTHROPIC_MODEL".to_string(), "claude-opus-5-5".to_string())]);
    assert_eq!(l.meta, Some(serde_json::json!({ "claudeCode": { "options": { "effort": "max" } } })));
    assert_eq!(l.mode.as_deref(), Some("bypassPermissions"));
    // Ask / Read-only: Claude Code asks, and tako shows or refuses; a non-Claude model is left out
    let cfg = SessionConfig { model: Some("openai/gpt-5".into()), effort: None, access: Access::Ask, ..cfg };
    let l = (CLAUDE.launch)(&cfg);
    assert!(l.env.is_empty() && l.meta.is_none());
    assert_eq!(l.mode.as_deref(), Some("default"));
}

#[test]
fn acp_launch_sets_env_meta_and_mode_before_prompting() {
    let dir = tmp("launch");
    let script = dir.join("fake_agent.py");
    fs::write(&script, FAKE_AGENT).unwrap();
    let python = super::env::which("python3").expect("python3");
    let cfg = SessionConfig { cwd: dir.clone(), model: Some("anthropic/claude-opus-5-5".into()), effort: Some("High".into()), access: Access::Full };
    let mut launch = (super::harness::CLAUDE.launch)(&cfg);
    launch.args = vec![script.display().to_string()];
    let mut s: Box<dyn AgentSession> = Box::new(super::acp::AcpSession::launch("fake", &python, launch, "sign in", &cfg).unwrap());
    s.prompt("mode?"); // queued until the mode is set
    let ev = collect(&mut s, turn_end);
    let text: String = ev.iter().filter_map(|e| if let Event::Text(t) = e { Some(t.as_str()) } else { None }).collect();
    assert_eq!(text, "mode=bypassPermissions model=claude-opus-5-5");

    // a mode the agent doesn't offer isn't requested
    let cfg = SessionConfig { access: Access::Ask, ..cfg };
    let mut launch = (super::harness::CLAUDE.launch)(&cfg);
    launch.args = vec![script.display().to_string()];
    launch.mode = Some("plan".into());
    let mut s: Box<dyn AgentSession> = Box::new(super::acp::AcpSession::launch("fake", &python, launch, "sign in", &cfg).unwrap());
    s.prompt("mode?");
    let ev = collect(&mut s, turn_end);
    assert!(ev.iter().any(|e| matches!(e, Event::Text(t) if t.starts_with("mode=None"))), "{ev:?}");
}

#[test]
fn projects_worktrees_and_git() {
    let home = tmp("home");
    // keep everything inside the temp dir
    unsafe { std::env::set_var("HOME", &home) };

    // a project with a build cache that git ignores
    let repo_dir = home.join("code/demo");
    let repo = workspace::init_repo(&repo_dir).unwrap();
    identity(&repo.root);
    assert_eq!(repo.default_branch, "main");
    sh(&repo.root, "printf 'target/\\n' > .gitignore && mkdir -p target/debug && echo cached > target/debug/x && echo one > a.txt && git add -A && git commit -qm base");
    assert!(workspace::open_repo(&home).is_err(), "home isn't a repo");
    // ignored folders stay out of worktrees unless .worktreeinclude asks for them
    assert!(workspace::cache_dirs(&repo).is_empty());
    let plain = workspace::create_worktree(&repo, "demo", "plain", |_| {}).unwrap();
    assert!(!plain.path.join("target").exists(), "target/ is gitignored");
    fs::write(repo.root.join(".worktreeinclude"), "# warm builds\ntarget/\nnot-there\nREADME.md\n").unwrap();
    assert_eq!(workspace::cache_dirs(&repo), vec!["target".to_string()], "only existing, ignored folders");

    let mut steps = vec![];
    let wt = workspace::create_worktree(&repo, "demo", "Fix the login bug!", |s| steps.push(s)).unwrap();
    assert_eq!(wt.branch, "demo/fix-the-login-bug");
    assert_eq!(wt.path, home.join(".tako/worktrees/demo/fix-the-login-bug"));
    assert_eq!(steps.first(), Some(&workspace::Step::CreatingWorktree));
    assert_eq!(steps.last(), Some(&workspace::Step::Ready));
    assert!(steps.contains(&workspace::Step::CloningCache("target".into())));
    assert!(wt.path.join("a.txt").exists());
    // a second chat with the same name gets its own branch and folder
    let wt2 = workspace::create_worktree(&repo, "demo", "Fix the login bug!", |_| {}).unwrap();
    assert_eq!(wt2.branch, "demo/fix-the-login-bug-2");
    workspace::remove_worktree(&repo.root, &plain.path, &plain.branch).unwrap();

    // edits show up in status with line counts
    let w = &wt.path;
    sh(w, "echo two >> a.txt && printf 'x\\ny\\nz\\n' > new.txt");
    let st = git::status(w).unwrap();
    assert_eq!(st.len(), 2, "{st:?}");
    assert_eq!((st[0].path.as_str(), st[0].status, st[0].add, st[0].del, st[0].staged), ("a.txt", 'M', 1, 0, false));
    assert_eq!((st[1].path.as_str(), st[1].status, st[1].add), ("new.txt", 'A', 3));
    assert!(git::diff(w, "a.txt").contains("+two"));
    assert_eq!(git::files(w), vec![".gitignore", "a.txt", "new.txt"]);
    assert!(git::diff(w, "new.txt").contains("+y"));

    git::stage(w, &["new.txt"]).unwrap();
    assert!(git::status(w).unwrap().iter().any(|f| f.path == "new.txt" && f.staged));
    git::unstage(w, &["new.txt"]).unwrap();
    git::discard(w, "new.txt").unwrap();
    git::discard(w, "a.txt").unwrap();
    assert!(git::status(w).unwrap().is_empty());

    sh(w, "echo three >> a.txt");
    git::stage_all(w).unwrap();
    assert!(git::commit(w, " ").is_err());
    let sha = git::commit(w, "Add three").unwrap();
    assert!(sha.len() >= 7);
    assert!(git::status(w).unwrap().is_empty());
    assert_eq!(git::current_branch(w).as_deref(), Some("demo/fix-the-login-bug"));

    // push to a local "remote"
    assert!(git::push(w).is_err(), "no remote yet");
    let remote = home.join("remote.git");
    sh(&home, &format!("git init -q --bare -b main {}", remote.display()));
    sh(&repo.root, &format!("git remote add origin {}", remote.display()));
    git::push(w).unwrap();
    assert_eq!(git::ahead(w), 0);
    sh(w, "echo four >> a.txt && git commit -qam four");
    assert_eq!(git::ahead(w), 1);

    // pull requests through a fake gh
    let bin = home.join("bin");
    fs::create_dir_all(&bin).unwrap();
    fs::write(
        bin.join("gh"),
        "#!/bin/sh\ncase \"$1 $2\" in\n\"pr create\") echo https://github.com/o/r/pull/7; touch \"$HOME/created\";;\n\"pr view\") if [ -f \"$HOME/created\" ]; then echo '{\"number\":7,\"state\":\"OPEN\",\"isDraft\":true,\"url\":\"https://github.com/o/r/pull/7\"}'; else echo 'no pull requests found for branch' >&2; exit 1; fi;;\nesac\n",
    )
    .unwrap();
    sh(&bin, "chmod +x gh");
    unsafe { std::env::set_var("TAKO_GH", bin.join("gh")) };
    assert_eq!(git::pr_view(w).unwrap(), None);
    let pr = git::pr_create(w, true).unwrap();
    assert_eq!((pr.number, pr.state.as_str(), pr.draft), (7, "OPEN", true));
    assert_eq!(git::ahead(w), 0, "pr_create pushes first");

    // cloning and folder names
    assert_eq!(workspace::clone_url("octo/tako"), "https://github.com/octo/tako");
    assert_eq!(workspace::clone_url("github.com/octo/tako"), "https://github.com/octo/tako");
    assert_eq!(workspace::clone_url("git@github.com:octo/tako.git"), "git@github.com:octo/tako.git");
    assert_eq!(workspace::repo_name("git@github.com:octo/tako.git"), "tako");
    sh(&repo.root, "git push -q origin main");
    let cloned = workspace::clone_repo(&remote.display().to_string()).unwrap();
    assert_eq!(fs::canonicalize(&cloned.root).unwrap(), fs::canonicalize(home.join("code/remote")).unwrap());
    assert!(workspace::clone_repo(&remote.display().to_string()).is_err(), "already exists");

    workspace::remove_worktree(&repo.root, &wt2.path, &wt2.branch).unwrap();
    assert!(!wt2.path.exists());
    assert_eq!(workspace::slug("  Hello, World! ", 32), "hello-world");
    assert_eq!(workspace::slug("!!!", 32), "task");
}

#[test]
fn feed_builds_transcript_from_events() {
    use super::{
        feed::{Live, Signal},
        harness::PermissionOption,
    };
    use crate::data::Block;
    let mut l = Live::new(0, vec![Block::User { text: "fix it".into(), steer: false }]);
    l.thinking(true);
    l.apply(Event::Ready { agent: "omp".into() });
    l.apply(Event::Text("Looking ".into()));
    l.apply(Event::Text("now.".into()));
    l.apply(Event::ToolStart { id: "a".into(), title: "Read main.rs".into(), kind: "read".into() });
    l.apply(Event::ToolUpdate { id: "a".into(), title: None, status: Some(ToolStatus::Running), output: None });
    // text after a tool starts a new paragraph
    l.apply(Event::Text("Found it.".into()));
    l.apply(Event::ToolUpdate { id: "a".into(), title: Some("Read src/main.rs".into()), status: Some(ToolStatus::Done), output: Some("src/main.rs".into()) });
    l.apply(Event::ToolStart { id: "b".into(), title: "Edit".into(), kind: "edit".into() });
    l.apply(Event::ToolUpdate { id: "b".into(), title: None, status: Some(ToolStatus::Failed), output: None });
    l.apply(Event::Permission {
        request: 1,
        title: "Run tests".into(),
        detail: Some("cargo test".into()),
        options: vec![
            PermissionOption { id: "y".into(), name: "Allow".into(), kind: "allow_once".into() },
            PermissionOption { id: "n".into(), name: "".into(), kind: "reject_once".into() },
        ],
    });
    assert_eq!(l.blocks.last(), Some(&Block::Thinking), "Thinking stays last while busy");
    assert!(matches!(l.apply(Event::TurnEnd { reason: "end_turn".into() }), Signal::TurnEnd));
    l.thinking(false);
    // tool calls fold into work rows between the replies; times aside, the transcript is:
    let mut b = l.blocks.clone();
    for x in b.iter_mut() {
        if let Block::Work { start_ms, end_ms, .. } = x {
            assert!(*end_ms >= *start_ms && *start_ms > 0);
            (*start_ms, *end_ms) = (0, 0);
        }
    }
    let step = |label: &str, body: &str, icon: &'static str, error: bool| crate::data::Step { label: label.into(), body: body.into(), icon, running: false, error, thought: false };
    assert_eq!(
        b,
        vec![
            Block::User { text: "fix it".into(), steer: false },
            Block::Text("Looking now.".into()),
            Block::Work { steps: vec![step("Read src/main.rs", "src/main.rs", "file", false)], open: false, start_ms: 0, end_ms: 0 },
            Block::Text("Found it.".into()),
            Block::Work { steps: vec![step("Edit", "", "edit", true)], open: false, start_ms: 0, end_ms: 0 },
            Block::Ask {
                request: 1,
                title: "Run tests".into(),
                detail: Some("cargo test".into()),
                options: vec![("y".into(), "Allow".into(), true), ("n".into(), "reject once".into(), false)],
                answer: Some("No answer — the turn ended".into()),
            },
        ]
    );
    assert_eq!(l.agent, "omp");
    l.apply(Event::TurnEnd { reason: "cancelled".into() });
    assert_eq!(l.blocks.last(), Some(&Block::Text("_Stopped._".into())));
    l.apply(Event::Error("rate limited".into()));
    assert_eq!(l.blocks.last(), Some(&Block::Text("_rate limited_".into())));
    assert!(matches!(l.apply(Event::Exited { detail: "warming up\nError: not logged in\n".into() }), Signal::Exited));
    assert_eq!(l.blocks.last(), Some(&Block::Text("_omp stopped: Error: not logged in_".into())));
}

/// End to end with the real omp: a fresh repo → a worktree → omp edits a file in it → git sees
/// the change and it commits. Needs omp installed and signed in, so it's opt-in:
/// `cargo test omp_edits_a_file -- --ignored --nocapture` (or scripts/verify-agents.sh).
#[test]
#[ignore]
fn omp_edits_a_file_in_a_worktree() {
    use super::harness::{Harness, OMP};
    let exe = OMP.program().expect("omp isn't installed (or not on PATH); set TAKO_OMP=/path/to/omp");
    println!("omp: {}", exe.display());

    let root = tmp("omp-e2e").join("e2e-demo");
    let repo = workspace::init_repo(&root).unwrap();
    identity(&repo.root);
    sh(&repo.root, "printf 'Demo\\n' > README.md && git add -A && git commit -qm readme");
    let wt = workspace::create_worktree(&repo, "e2e-demo", "omp end to end check", |s| println!("setup: {s:?}")).unwrap();
    println!("worktree: {} on {}", wt.path.display(), wt.branch);

    let cfg = SessionConfig { cwd: wt.path.clone(), model: None, effort: None, access: Access::Full };
    let mut s = OMP.start(&cfg).unwrap();
    s.prompt("Create a file named hello.txt in the current directory containing exactly the line: hello from omp. Then append a second line to README.md that says: Edited by omp. Do not touch any other files and do not commit.");
    let t = Instant::now();
    let mut all = vec![];
    while t.elapsed() < Duration::from_secs(300) {
        let ev = s.poll();
        for e in &ev {
            match e {
                Event::Text(t) => print!("{t}"),
                other => println!("\n[{other:?}]"),
            }
        }
        all.extend(ev);
        if all.iter().any(|e| matches!(e, Event::TurnEnd { .. } | Event::Exited { .. })) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!();
    assert!(all.iter().any(|e| matches!(e, Event::Ready { .. })), "omp never opened a session: {all:?}");
    assert!(all.iter().any(|e| matches!(e, Event::TurnEnd { reason } if reason == "end_turn")), "the turn didn't finish: {all:?}");

    let hello = fs::read_to_string(wt.path.join("hello.txt")).expect("omp didn't create hello.txt");
    assert_eq!(hello.trim(), "hello from omp");
    let readme = fs::read_to_string(wt.path.join("README.md")).unwrap();
    assert!(readme.contains("Edited by omp"), "README.md: {readme}");
    // the main checkout is untouched: the edit happened in the worktree
    assert!(!repo.root.join("hello.txt").exists());

    let st = git::status(&wt.path).unwrap();
    println!("git status: {st:?}");
    assert!(st.iter().any(|f| f.path == "hello.txt" && f.status == 'A'));
    assert!(st.iter().any(|f| f.path == "README.md" && f.status == 'M' && f.add >= 1));
    git::stage_all(&wt.path).unwrap();
    let sha = git::commit(&wt.path, "omp end to end check").unwrap();
    println!("committed {sha} on {}", wt.branch);
    assert!(git::status(&wt.path).unwrap().is_empty());

    drop(s);
    workspace::remove_worktree(&repo.root, &wt.path, &wt.branch).ok();
    println!("OMP END TO END: PASS");
}

/// The same end-to-end check with the real Claude Code (through `claude-agent-acp`). Needs the
/// adapter installed and Claude Code signed in, so it's opt-in:
/// `cargo test claude_code_edits_a_file -- --ignored --nocapture`.
#[test]
#[ignore]
fn claude_code_edits_a_file_in_a_worktree() {
    use super::harness::{CLAUDE, Harness};
    let exe = CLAUDE.program().expect("claude-agent-acp isn't installed: npm install -g @agentclientprotocol/claude-agent-acp, or set TAKO_CLAUDE_AGENT_ACP=/path/to/it");
    println!("claude-agent-acp: {}", exe.display());

    let root = tmp("claude-e2e").join("e2e-demo");
    let repo = workspace::init_repo(&root).unwrap();
    identity(&repo.root);
    sh(&repo.root, "printf 'Demo\\n' > README.md && git add -A && git commit -qm readme");
    let wt = workspace::create_worktree(&repo, "e2e-demo", "claude code end to end check", |s| println!("setup: {s:?}")).unwrap();
    println!("worktree: {} on {}", wt.path.display(), wt.branch);

    let cfg = SessionConfig { cwd: wt.path.clone(), model: None, effort: None, access: Access::Full };
    let mut s = CLAUDE.start(&cfg).unwrap();
    s.prompt("Create a file named hello.txt in the current directory containing exactly the line: hello from claude. Then append a second line to README.md that says: Edited by Claude Code. Do not touch any other files and do not commit.");
    let t = Instant::now();
    let mut all = vec![];
    while t.elapsed() < Duration::from_secs(300) {
        let ev = s.poll();
        for e in &ev {
            match e {
                Event::Text(t) => print!("{t}"),
                other => println!("\n[{other:?}]"),
            }
        }
        all.extend(ev);
        if all.iter().any(|e| matches!(e, Event::TurnEnd { .. } | Event::Exited { .. })) {
            break;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    println!();
    assert!(all.iter().any(|e| matches!(e, Event::Ready { .. })), "Claude Code never opened a session: {all:?}");
    assert!(all.iter().any(|e| matches!(e, Event::TurnEnd { reason } if reason == "end_turn")), "the turn didn't finish: {all:?}");

    let hello = fs::read_to_string(wt.path.join("hello.txt")).expect("Claude Code didn't create hello.txt");
    assert_eq!(hello.trim(), "hello from claude");
    let readme = fs::read_to_string(wt.path.join("README.md")).unwrap();
    assert!(readme.contains("Edited by Claude Code"), "README.md: {readme}");
    // the main checkout is untouched: the edit happened in the worktree
    assert!(!repo.root.join("hello.txt").exists());

    let st = git::status(&wt.path).unwrap();
    println!("git status: {st:?}");
    assert!(st.iter().any(|f| f.path == "hello.txt" && f.status == 'A'));
    assert!(st.iter().any(|f| f.path == "README.md" && f.status == 'M' && f.add >= 1));
    git::stage_all(&wt.path).unwrap();
    let sha = git::commit(&wt.path, "claude code end to end check").unwrap();
    println!("committed {sha} on {}", wt.branch);
    assert!(git::status(&wt.path).unwrap().is_empty());

    drop(s);
    workspace::remove_worktree(&repo.root, &wt.path, &wt.branch).ok();
    println!("CLAUDE CODE END TO END: PASS");
}

#[test]
fn acp_subagents_become_events_not_tool_rows() {
    use super::harness::{SubStatus, Subagent};
    let dir = tmp("sub");
    let mut s = start_fake(&dir, Access::Full);
    s.prompt("use subagents");
    let ev = collect(&mut s, turn_end);
    assert!(!ev.iter().any(|e| matches!(e, Event::ToolStart { .. } | Event::ToolUpdate { .. })), "task / wait aren't tool rows: {ev:?}");
    let subs: Vec<(String, bool, Vec<Subagent>)> = ev.iter().filter_map(|e| if let Event::Subagents { call, spawned, agents } = e { Some((call.clone(), *spawned, agents.clone())) } else { None }).collect();
    assert_eq!(subs.len(), 3);
    let (call, spawned, a) = &subs[0];
    assert_eq!((call.as_str(), *spawned), ("task1", true));
    assert_eq!(a[0].id, "Alpha");
    assert_eq!(a[0].task, "Map the UI");
    assert_eq!(a[0].model, "prov/model-x:high");
    assert_eq!(a[0].status, SubStatus::Running);
    assert_eq!(a[0].current.as_ref().map(|c| (c.tool.as_str(), c.args.as_str())), Some(("grep", "src")));
    assert_eq!(a[0].tools[0].tool, "read");
    assert_eq!((a[0].tokens, a[0].cost, a[0].context_window), (1500, 0.004, 272000));
    assert_eq!(a[1].status, SubStatus::Pending);
    let (call, spawned, a) = &subs[1];
    assert_eq!((call.as_str(), *spawned, a.len()), ("wait1", false, 1));
    assert_eq!((a[0].id.as_str(), a[0].status, a[0].duration_ms), ("Beta", SubStatus::Running, 6400));
    assert_eq!(subs[2].2[1].status, SubStatus::Failed);
}

#[test]
fn feed_subagent_card_merges_history() {
    use super::{
        feed::Live,
        harness::{SubStatus, SubTool, Subagent},
    };
    use crate::data::{AgentStatus, Block};
    let tool = |t: &str, ms: u64| SubTool { tool: t.into(), args: "x".into(), error: false, end_ms: ms };
    let mut l = Live::new(0, vec![Block::User { text: "go".into(), steer: false }]);
    l.thinking(true);
    let a = Subagent { id: "Alpha".into(), agent: "scout".into(), model: "prov/model-x:high".into(), status: SubStatus::Running, task: "Map".into(), tools: vec![tool("read", 1)], output: vec!["one".into()], tool_count: 1, current: Some(tool("grep", 0)), ..Default::default() };
    let b = Subagent { id: "Beta".into(), status: SubStatus::Pending, ..Default::default() };
    l.apply(Event::Subagents { call: "t".into(), spawned: true, agents: vec![a.clone(), b] });
    l.apply(Event::Text("Waiting on them.".into()));
    // a poll with only timing for Beta, then a later report with newer tools for Alpha
    l.apply(Event::Subagents { call: "w".into(), spawned: false, agents: vec![Subagent { id: "Beta".into(), status: SubStatus::Running, duration_ms: 6400, ..Default::default() }] });
    let a2 = Subagent { status: SubStatus::Done, tools: vec![tool("read", 1), tool("edit", 2)], output: vec!["one".into(), "two".into()], tool_count: 2, cost: 0.02, duration_ms: 72_000, current: None, ..a };
    l.apply(Event::Subagents { call: "t".into(), spawned: true, agents: vec![a2] });

    assert_eq!(l.blocks.len(), 4, "one card, not one per report: {:?}", l.blocks);
    let Block::Agents { rows } = &l.blocks[1] else { panic!("{:?}", l.blocks[1]) };
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].id.as_str(), rows[0].kind.as_str(), rows[0].status), ("Alpha", "scout · model-x", AgentStatus::Done));
    assert_eq!(rows[0].activity, "two");
    assert_eq!(rows[0].stats, "2 tools · $0.02 · 1m 12s");
    assert_eq!((rows[1].status, rows[1].stats.as_str()), (AgentStatus::Running, "6.4s"));
    assert_eq!(l.blocks[2], Block::Text("Waiting on them.".into()));
    let alpha = &l.subagents[0];
    assert_eq!(alpha.tools.iter().map(|t| t.tool.as_str()).collect::<Vec<_>>(), ["read", "edit"], "history accumulates");
    assert_eq!(alpha.output, ["one", "two"]);
    assert_eq!(alpha.task, "Map", "empty fields don't wipe what we know");
    assert_eq!(l.running_subagents(), 1);
}

#[test]
fn acp_plan_usage_and_tool_labels() {
    use super::acp::tool_label_for_test as label;
    use serde_json::json;
    assert_eq!(label(Some("read"), "read: package.json", &json!({"path": "package.json"})), "Read package.json");
    assert_eq!(label(Some("write"), "local://scratch.ts", &json!({"path": "local://scratch.ts", "content": "x"})), "Write scratch.ts");
    assert_eq!(label(Some("edit"), "edit", &json!({"input": "[local://scratch.ts#5EA9]\nPUT 5"})), "Edit scratch.ts");
    assert_eq!(label(Some("grep"), "grep: src", &json!({"pattern": "listen\\(", "path": "src"})), "Grep `listen\\(` in src");
    assert_eq!(label(Some("eval"), "[py] probe\nimport sys", &json!({"language": "py", "title": "probe", "code": "import sys"})), "Run Python: probe");
    assert_eq!(label(Some("web_search"), "web_search: q", &json!({"query": "elysia docs"})), "Search the web: elysia docs");
    assert_eq!(label(Some("bash"), "$ ls", &json!({"command": "ls -la\npwd"})), "$ ls -la");
    assert_eq!(label(None, "Write hello.txt\nmore", &json!({})), "Write hello.txt");

    use super::feed::Live;
    use crate::data::{AgentStatus, Block};
    let mut l = Live::new(0, vec![]);
    l.thinking(true);
    l.apply(Event::Plan(vec![("read".into(), "in_progress".into()), ("edit".into(), "pending".into())]));
    l.apply(Event::Text("Reading.".into()));
    l.apply(Event::Plan(vec![("read".into(), "completed".into()), ("edit".into(), "in_progress".into())]));
    assert_eq!(l.blocks[0], Block::Plan { items: vec![("read".into(), AgentStatus::Done), ("edit".into(), AgentStatus::Running)] }, "updated in place");
    l.apply(Event::Usage { used: 39195, size: 1_000_000, cost: Some(0.46) });
    assert_eq!(l.usage, Some((39195, 1_000_000, Some(0.46))));
    l.apply(Event::TurnEnd { reason: "end_turn".into() });
    l.apply(Event::Plan(vec![("next".into(), "pending".into())]));
    assert!(matches!(l.blocks[2], Block::Plan { .. }) && l.blocks.len() == 4, "a new turn gets its own plan card: {:?}", l.blocks);
}

#[test]
fn feed_folds_reasoning_and_tools_into_one_work_row() {
    use super::feed::Live;
    use crate::data::{busy, Block};
    let mut l = Live::new(0, vec![Block::User { text: "go".into(), steer: false }]);
    l.thinking(true);
    l.apply(Event::Thought("**Planning** the ".into()));
    l.apply(Event::Thought("change".into()));
    l.apply(Event::ToolStart { id: "a".into(), title: "Read a.rs".into(), kind: "read".into() });
    l.apply(Event::ToolStart { id: "b".into(), title: "$ ls".into(), kind: "bash".into() });
    l.apply(Event::Thought("Now edit.".into()));
    l.thinking(true);
    assert!(busy(&l.blocks), "an open work row means busy");
    assert_eq!(l.blocks.len(), 2, "one row, no separate Thinking: {:?}", l.blocks);
    let Block::Work { steps, open: true, .. } = &l.blocks[1] else { panic!("{:?}", l.blocks[1]) };
    assert_eq!(steps.len(), 4);
    assert!(steps[0].thought && steps[0].body == "**Planning** the change");
    assert!(steps[1].running && steps[2].running && steps[3].thought);
    l.apply(Event::Text("Done.".into()));
    let Block::Work { steps, open: false, .. } = &l.blocks[1] else { panic!("{:?}", l.blocks[1]) };
    assert!(steps.iter().all(|s| !s.running), "closing a row stops its spinners");
    assert_eq!(l.blocks[2], Block::Text("Done.".into()));
}
