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
const FAKE_AGENT: &str = r#"
import json, sys, os, threading
def send(o):
    sys.stdout.write(json.dumps(o) + "\n"); sys.stdout.flush()
def update(sid, u):
    send({"jsonrpc": "2.0", "method": "session/update", "params": {"sessionId": sid, "update": u}})
waiting = {}
pending_prompt = [None]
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
        send({"jsonrpc": "2.0", "id": mid, "result": {"sessionId": "s1"}})
    elif meth == "session/prompt":
        sid = m["params"]["sessionId"]; text = m["params"]["prompt"][0]["text"]
        if "slow" in text:
            pending_prompt[0] = mid; continue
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
    elif meth == "session/cancel":
        if pending_prompt[0] is not None:
            send({"jsonrpc": "2.0", "id": pending_prompt[0], "result": {"stopReason": "cancelled"}}); pending_prompt[0] = None
    elif mid is not None:
        send({"jsonrpc": "2.0", "id": mid, "error": {"code": -32601, "message": "nope"}})
"#;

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
    let cfg = SessionConfig { cwd: "/tmp".into(), model: Some("Opus 5.5".into()), effort: Some("High".into()), access: Access::Ask };
    let a = (super::harness::OMP.extra_args)(&cfg);
    assert_eq!(a, ["--approval-mode", "always-ask", "--model", "opus", "--thinking", "high"]);
    let cfg = SessionConfig { model: Some("Codex".into()), effort: None, access: Access::Full, ..cfg };
    assert_eq!((super::harness::OMP.extra_args)(&cfg), ["--approval-mode", "yolo"]);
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
    assert_eq!(
        l.blocks,
        vec![
            Block::User { text: "fix it".into(), steer: false },
            Block::Text("Looking now.".into()),
            Block::Tool { label: "Read src/main.rs".into(), body: "src/main.rs".into(), running: false, icon: "file" },
            Block::Text("Found it.".into()),
            Block::Tool { label: "Edit".into(), body: "✗ failed".into(), running: false, icon: "edit" },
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
