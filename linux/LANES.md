# Linux (Rust) port of Qwen Skydive — working contract

Goal: **full parity with the Swift macOS app** in `../Sources/QwenSkydive/` (read the Swift as the spec;
port its behaviour, guards and copy, not just its shape). Target: Linux, X11 first (Wayland later, via
XWayland where possible), aarch64 and x86_64. Tested on the Spark (aarch64, GNOME on Xorg, `DISPLAY=:0`).

## Rules for everyone
* **Build/test only on the Spark** with `linux/spark.sh <your-crate> <cargo args>` (it rsyncs only your
  crate, then runs cargo there). Never run cargo on the Mac. One shared target dir; cargo's lock serialises
  builds, so do not start two cargo commands at once. Use `check`/`test -p <your crate>` only (no workspace
  builds, no clippy over the workspace).
* **Do not commit or push.** The coordinator commits. Edit files only inside your own crate directory
  (plus `linux/Cargo.toml` `[workspace.dependencies]` additions, kept minimal). Never touch `../Sources`.
* The Spark also serves the model (basalt/ollama on it): do not kill, restart or tune anything you did not
  start; no sudo (there is none). Input-injection tests may only target a window **your test created**
  (e.g. an x11rb window), never other apps. Clean up processes, temp files, windows you made.
* Disk: do not download models or big files. Crates from crates.io are fine.
* Keep the public API below stable (names, signatures); you may add items. If you must change a
  signature, say so loudly in your final report.
* Keep copy (user-facing strings) identical to the Swift app unless it says "Mac"/"macOS" things; then
  translate sensibly (⌘ -> Ctrl/Super, Accessibility -> n/a, Keychain -> Secret Service/0600 file).
* Public API must be documented with `///` and have unit tests for all pure logic.

## Crates and public API (the contract)
All crates depend on `skydive-core::types` (done: ActionKind, AgentAction, Status, AgentResponse, Clip,
Config, ReasoningEffort).

### skydive-core  (lane A)  — modules
* `prompt::system_prompt(default_browser: Option<&str>) -> String`  (port of SystemPrompt.swift; Linux
  wording: ctrl/super/alt instead of cmd; `open_app` action; Terminal lookups; same JSON schema).
* `client::BasaltClient` — port of BasaltClient.swift:
  `new(Config) -> Self`, `seed(&self, goal:&str)`, `inject_user_text(&self,&str)`,
  `inject_steering(&self,&str)`, `next(&self, clip: Option<&Clip>, note: Option<&str>) -> Result<Reply>`
  where `Reply { response: AgentResponse, latency_ms: u64 }` (blocking; ureq). Includes: `<think>`
  stripping, `extract_json_object`, malformed-reply placeholder commit, bare "Done" shortcut,
  `enable_thinking`, history pruning/steering, `SKYDIVE_DEBUG=1` raw logging, request cancellation:
  `cancel_handle(&self) -> CancelHandle` (`cancel()` aborts the in-flight request promptly).
* `settings::Settings` — port of Settings.swift (JSON in `~/.config/qwen-skydive/settings.json`):
  `Settings::shared() -> &'static Settings`; getters/setters `endpoint()`, `set_endpoint()`, `model()`,
  `live()`, `set_live()`, `hotkey() -> HotkeyChoice`, `set_hotkey()`, `api_key()`, `set_api_key()`
  (per-origin; Secret-Service-free: 0600 file `~/.config/qwen-skydive/keys.json`), `endpoint_confirmed()`,
  `endpoint_problem() -> Option<String>`, `verify_server() -> Result<(), String>` (GET /models, confirms
  the saved address on success), `revoke_confirmation(tested)`, `on_change(Box<dyn Fn()+Send+Sync>)`,
  `onboarded()/set_onboarded()`, `enum HotkeyChoice { CtrlSpace, SuperSpace, AltSpace, F13 }` with
  `label()`. All endpoint rules from Swift (ATS-like http/https allowance, tailnet default, etc.).
* `actionlog::{record(action:&AgentAction, live:bool, app:&str), note(text:&str)}` — port of ActionLog.swift
  (`~/.local/state/qwen-skydive/actions.log`, 0600/0700, 1 MB rotate, clamp coordinates, hide typed text
  when `secure` is true: add a `record(..., secure: bool)` param), plus `messaging_classes()`.
* `repeat_guard::RepeatGuard` — port of the Swift repeat signature logic (3 -> skip, 6 -> stop).
* `selftest` helpers as the Swift SelfTest where portable.

### skydive-capture (lane B) — port of ScreenRecorder.swift
`Recorder::start() -> Result<Recorder>`; `stop()`; `restart()`; `capture_clip(&self) -> Result<Clip>`
(ring buffer of frames at `Config.fps`, encode the most recent 1.0–1.5 s as H.264 MP4 via an `ffmpeg`
subprocess (rawvideo on stdin, `-movflags frag_keyframe+empty_moov`, even dims, 1280x720 scaling));
`significant_change_count() -> u64`; `snapshot_luma()` (== Swift `snapshotLuma` set with the clip);
`target_changed_around(x:f64,y:f64) -> bool` (±12 col × ±7 row box of the 160x90 luma grid vs the
snapshot, threshold 12, inputs finite-checked + clamped 0..=1000); `seconds_since_frame() -> f64`;
`screen_unavailable() -> bool`; `main_display() -> DisplayInfo { id: u32, x:i32, y:i32, width:u32,
height:u32 }`; `display_changed_since(&DisplayInfo) -> bool`. Capture via x11rb `GetImage` (use MIT-SHM if
it is easy) of the root window on the **primary** output (RandR), never a mix of monitors. Idle heartbeat,
H264 temp-file/handle hygiene, ffmpeg missing -> clear error `ffmpeg not found`.

### skydive-input (lane C) — ActionExecutor.swift, InterruptMonitor.swift, Hotkey.swift, Permissions bits
* `Executor::new(live: bool) -> Self`; `execute(&self, actions:&[AgentAction], hooks:&dyn ExecHooks)`;
  `cancel()` / `rearm()` / `flush_and_cancel()`; trait `ExecHooks { fn may_continue(&self,
  follows_own_input:bool, after_confirm:bool, point:Option<[f64;2]>) -> bool; fn confirm(&self, reason:&str)
  -> bool /* runs the 3 s countdown UI; false = cancelled */; fn front_app(&self)->Option<AppInfo>; }`.
  Real XTest input (x11rb `xtest::fake_input`): click/double/right with the same timing as Swift,
  type (chunked, any Unicode via keysym remap of a spare keycode), `key_press` with modifier combos
  (`ctrl+l`, `ctrl+shift+n`, `alt+tab`, `super`, `super+space` ... letters a–z, named keys, `cmd`/`command`
  mapped to `ctrl`), scroll (buttons 4/5, clamped), wait (cancellable), `open_app` (see below), the
  Return-in-a-messaging-app forced confirm, ActionLog calls, point→pixel mapping on the main display with
  clamping. Dry run (`live=false`) only logs.
* `desktop::open_app(name:&str)->bool` (parse `.desktop` files in XDG data dirs, match Name/Exec
  /StartupWMClass case-insensitively, launch via `gtk-launch`/`gio launch`/spawn Exec stripped of field
  codes; "browser" → default browser via `xdg-settings`/`xdg-mime`), `desktop::default_browser()->Option<String>`,
  `desktop::frontmost_app()->Option<AppInfo{name:String, class:String}>` (`_NET_ACTIVE_WINDOW`,
  `WM_CLASS`, `_NET_WM_NAME`), `desktop::raise_app`.
* `KillSwitch::start(on_trigger:Box<dyn Fn()+Send+Sync>) -> KillSwitch`: Esc pressed twice within
  the Swift window, via XInput2 raw key events on the root; ignores events whose source device is
  XTEST (our own, same purpose as `SyntheticEvent.marker`); `healthy()->bool`; auto-rebuild if the
  X connection dies; `is_secure_input_blocked()` returns false (no equivalent) but keep the API.
* `InputMonitor::start(on_user_input:Box<dyn Fn()+Send+Sync>)`: any real (non-XTEST) mouse/key event
  (used to cancel only the single 3 s countdown).
* `GlobalHotkey::start(choice:HotkeyChoice, on_trigger)` via `XGrabKey` (all lock-mask combos);
  `set_choice`; rebuild if lost. (HotkeyChoice is defined in core::settings: until it lands use a local
  enum and adapt.)

### skydive-ui (lane D) — ControlPanel.swift, OverlayHUD.swift, SetupWindow.swift, DragHelper (n/a)
egui/eframe (glow or wgpu: pick what builds on Spark aarch64 with no extra system packages), X11.
`run(opts: UiOptions, events: Sender<UiEvent>, commands: Receiver<UiCommand>)` blocks on the main thread.
`UiCommand::{Show,Hide,Toggle,Present{status,points,telemetry,message,seconds},ClearHud,SetRunning{running,
live},SetPaused(bool),SetMic(bool),SetPlaceholder(String),SetText(String),RestoreDraft(String),
Countdown{reason,seconds},CancelCountdown,ShowSettings{pane:Option<String>},Quit}`;
`UiEvent::{Submit(String),Stop,TogglePause,Mic(bool),ShowSettings,Dismissed,CountdownCancelled,Quit,
SettingsChanged}`. Visuals must match the Swift app: the 280×36 dark pill (status dot, one-line text, preview
tag, mic/pause/stop/close buttons, same states), always-on-top, top-centre of the primary display,
transparent, no taskbar entry; a full-screen **click-through** transparent HUD overlay drawing the numbered
target rings, the status pill is NOT drawn in panel mode, and the speech bubble under the pill, 3 s
countdown bubble; a settings window with the same panes/copy (Model pane: address, model, API key, Test
connection, Live toggle; shortcut pane; About/CanopyChat link) bound to `skydive_core::settings`. Tray icon via
`ksni` (StatusNotifierItem, works with GNOME's appindicator extension): Show / Pause|Resume / Stop /
Settings / Quit. Mic button emits `Mic(on)`; the app wires voice. When the panel is click-through (live run) the
panel ignores mouse events exactly like the Swift one. Provide a `--ui-demo` binary/example that cycles
all states for visual checks, and render screenshots on the Spark with `import`/ffmpeg x11grab to check.

### skydive-app (coordinator) — main.swift AgentLoop + CLI
Wires everything; all guards from main.swift (stall/restart, replan caps, display-change, repeat guard,
confirm countdown, settingsDrifted, verifying server, takeover removal, pause/resume, messaging confirm,
voice steering).

## Verification
Each lane: `cargo test -p <crate>` passes on the Spark, plus a real-X11 smoke test described in its
report. Final report (under 300 words): what was ported, what is not (and why), the public API as built,
test results, anything the coordinator must know.
