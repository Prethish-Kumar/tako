# Tako (GPUI port) — developer notes

A 1:1 recreation of the HTML mock (`ref/ade.html`, desktop only) in Rust with
GPUI (`gpui-pre` 0.3.12) + gpui-component via `gpui-kit` 0.10.

## Run / snapshot
- `cargo run` opens the app (1440×900).
- `scripts/snap.sh /tmp/x.png chats "open:2;tab:2" 1500` renders the window
  **offscreen** to a PNG and exits (uses GPUI's `render_to_image`; no window
  appears, no screen-recording permission needed). Read the PNG to check your work.
- Actions (`TAKO_ACT`, `;`-separated): `send:text`, `open:<thread id>`, `fold:<project>`,
  `tab:<n>`, `agent:omp|claude`, `ctx:model`, `theme`, `profile`, `nosidebar`, `noright`, `wait:<ms>`, `scene:<id>`,
  plus anything a module handles in its own `act()` function.
- `scripts/smoke.sh` drives the app with real mouse clicks / keystrokes (`click:x,y`, `key:cmd-]`)
  through GPUI's own hit-testing and prints the state after each step (`dump:<label>`).
  It's slowish: macOS App Nap throttles timers in a window-less app.
- Reference screenshots of the mock at 1440×900 (downscaled to 800×500) are in `ref/`.
  The mock source is `ref/ade.html` — CSS (top) and JS sections are labelled with
  banner comments (`grep -n "^   [A-Z]" ref/ade.html`). Port behaviour and sizes
  from the source; measure px values from the CSS, not from the JPGs.

## Layout of the code
- `app.rs` — root view, window chrome, rail, `View` enum, `run_action`.
- `theme.rs` — tokens + theme engine (`cx.t()` gives the current `Theme`).
  Colours: `t.bg, t.panel_solid, t.surface(_hover/_active), t.border, t.text(_2/_3),
  t.accent(_2), t.green/red/yellow/blue, t.composer_card/foot, t.hero_*`.
- `ui.rs` — `icon(name, size, color)` (SVGs in `assets/icons/`, same names as the
  mock's `#i-*` sprite without the `i-`), `spinner`, `rich_text` (backtick code
  spans), `measurer` + `Tween` + `ease_snappy` (= the mock's cubic-bezier(.2,.8,.2,1))
  for height animations, fonts: `FONT` (Inter), `MONO` (JetBrains Mono),
  `SERIF` (Instrument Serif), `PIXEL` (Silkscreen).
- `pix.rs` — 8×8 pixel project icons: `pix("octo", 14.)`.
- `sidebar.rs`, `chat.rs` — done (reference for style/idioms).
- Module stubs to fill: `home.rs`, `right.rs`, `tools.rs`, `scene/`,
  `pages/{automations,plugins,settings,stats}.rs`,
  `overlays/{theme_pop,profile,usage,onboarding}.rs`.
  Each owns a `…State` struct (held by `TakoApp`), its `render_*` fn(s) and an
  `act()` hook for scripted actions.

## GPUI idioms used here
- `use gpui_kit::prelude::FluentBuilder as _;` for `.when()`/`.when_some()`.
- Interactive elements need `.id(...)` before `.on_click(cx.listener(|this, _, window, cx| …))`.
- Animate by reading a `Tween` in render and calling `window.request_animation_frame()`
  while it runs; repeat animations with `.with_animation(id, Animation::new(d).repeat(), |el, p| …)`.
- Custom drawing: `canvas(prepaint, |bounds, _, window, cx| window.paint_quad(fill(bounds, color)))`,
  `PathBuilder::stroke(px(w))` + `window.paint_path`.
- Images from pixels: `RenderImage::new(vec![image::Frame::new(rgba_image)])` (expects **BGRA**),
  shown with `img(ImageSource::Render(Arc<RenderImage>))` or `window.paint_image`.
  GPUI samples images **linearly**, so upscale pixel art with nearest-neighbour on the CPU first.
- Text inputs: `gpui_kit::component::input::{InputState, Input, TextareaState, Textarea}`.
- Things GPUI can't do (backdrop blur, gradient-clipped text, CSS filters…): approximate,
  and note it in `GAPS.md` (append a bullet under your module's heading).

## Profiling transitions
- `TAKO_FRAMELOG=1` prints every frame gap over 9.5 ms (and `view:` switches) to stderr.
- In a `TAKO_ACT` script, `view:home|chats|…` switches pages and `shot:path.png` captures
  the current frame mid-script. In snapshot mode follow a switch with `draw` so the
  transition starts then, e.g. `view:chats;draw;wait:90;shot:/tmp/f.png`.

## Agents, worktrees and git (real projects)
Demo projects/chats (no path on disk) stay scripted. Projects added through **New project**
(open a folder, clone, or start from scratch) are real repositories, and a prompt from Home on
one of them:
1. creates a git worktree at `~/.tako/worktrees/<project>/<name>` on a new branch
   `<project>/<name>`. It holds what git tracks — `.gitignore`d folders are left out. To give
   agents a warm build, list ignored folders (e.g. `target`, `node_modules`) in
   `.worktreeinclude`; they're cloned with copy-on-write, never copied in full;
2. starts a coding agent in it — the one picked at the top of the model menu (**omp** via
   `omp acp`, or **Claude Code** via its ACP adapter), else the first installed — and streams
   its events into the feed. Each chat remembers its agent (`Thread::agent`, persisted);
3. the right panel shows the worktree's real git state: stage / unstage / discard, commit,
   commit & push, commit & create PR (`gh pr create --fill`), and the PR button opens the PR.

Code:
- `src/agent/` — UI-free core with unit tests (`cargo test agent::`; needs `git` and `python3`).
  - `harness.rs` — the interface: `Harness` (an installable agent) → `AgentSession`
    (prompt / cancel / answer permission / poll events) → `Event`. Registry in `registry()`.
  - `acp.rs` — Agent Client Protocol client. A new ACP agent is one `AcpHarness` entry (program
    + args, or a `fallback` launcher, plus per-session args / env / `session/new` configOptions);
    an agent with its own protocol implements `Harness` + `AgentSession` and maps its frames to
    `Event`. Claude Code (`CLAUDE`) runs `claude-agent-acp`
    (`npm i -g @agentclientprotocol/claude-agent-acp`); without it, if `claude` is installed, it's
    fetched with `npx -y`. Its model goes in `ANTHROPIC_MODEL` (aliases `opus` / `sonnet` /
    `haiku`, `CLAUDE_MODELS`), effort and permission mode as configOptions (`effort`, `mode`).
    It signs in with the same account as `claude` (`claude /login`); `TAKO_CLAUDE_AGENT_ACP`
    overrides the adapter's path.
  - `feed.rs` — builds the chat transcript (`Vec<Block>`) from events.
  - `workspace.rs` — open / clone / init repos, create / remove worktrees, copy-on-write caches.
  - `git.rs` — status with line counts, stage, commit, push, `gh` PRs. All non-interactive.
  - `omp.rs` — omp's model catalog (`omp models --json`, default from `omp config get modelRoles`),
    usage limits per account (`omp usage --json`), provider sign-in through `omp --mode rpc`
    (`get_login_providers`, `login`, `logout`) and `omp config get/set`.
  - `env.rs` — finds `omp` / `git` / `gh` from a GUI app (adds ~/.bun/bin, /opt/homebrew/bin, …);
    `TAKO_OMP=/path/to/omp` etc. override; `TAKO_AGENT_LOG=1` logs protocol traffic to stderr.
- `src/agent_ui.rs` — the app side: starting real chats, pumping events into the feed,
  permission cards, the real source-control panel, adding projects.
- `src/accounts.rs` — the catalog behind the model chip, and connecting providers from
  Settings → Models & usage. A sign-in opens the browser (`open_url`) and asks for a code or
  API key in Settings when omp wants one; providers omp's RPC can't drive fall back to
  `omp login <id>` in a terminal tab. Credentials live in omp's store, so a login in any
  terminal shows up after **Refresh**. Scripted: `connect:<provider>`. The model menu lists only
  models of providers you're signed in to, filtered by provider / thinking / images / 1M context.
- `src/overlays/usage.rs` — the rail's usage rings and popover, from `omp usage`: per account its
  windows and resets, the account in use (omp's `active` account). Picking another writes it to
  omp's `auth.accountPolicies` at priority 1; the switch toggles `retry.usageAwareFallback`.

Access chip → agent: **Full access** runs omp with `--approval-mode yolo` (Claude Code in
`bypassPermissions` mode, and any remaining asks are approved); **Ask before edits**
shows each write / command as a card with the agent's options; **Read-only** refuses them.

Model chip → agent: the exact omp selector (`--model amazon-bedrock/anthropic.claude-…`); nothing
picked means omp's default (`modelRoles.default`). With Claude Code picked, the menu lists Claude
Code's models instead (Default / Opus / Sonnet / Haiku). The model applies when a session starts.
