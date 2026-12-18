# qwen-skydive

A native macOS GUI agent that watches your screen as **video**, not screenshots, and acts on it.
It runs on Qwen4-35B-A3B served by [Basalt](https://github.com/jesdga95/basalt) on a DGX Spark
(GB10, Blackwell NVFP4), so every decision is made by a model running on your own hardware.

Pure Swift 6. One executable target. Apple frameworks only, no third-party dependencies.

> **Coming to [CanopyChat](https://canopychat.app).** qwen-skydive is headed into CanopyChat, so you
> will be able to hand your Mac a task from the same app you already chat in. Follow along and get
> early access at **[canopychat.app](https://canopychat.app)**.

## Why video clips instead of a screenshot loop

The usual desktop agent takes a screenshot, sends it, waits, screenshots again. Every turn pays a
full encode of a 5 MP display and the model sees a single frozen instant. On a busy screen that
means it cannot tell a spinner from a finished state, or which of two windows just changed.

qwen-skydive captures continuously through `SCStream` into a rolling ring buffer, downsampled to
1280×720 in memory, and sends a **1.0–1.5 s H.264 micro-clip at 3–4 fps** only when something
actually changed. The model sees motion, the bytes on the wire are already encoded video rather
than raw frames, and a still screen costs nothing.

The measured win on a DGX Spark, same prompts, is roughly 90 tok/s on a tuned GGUF path against
~170 tok/s with Basalt's NVFP4 pack and its speculative drafter. The clip pipeline adds no work
the GPU was not already good at: VideoToolbox does the encoding on the Mac, the Spark decodes.

## Quickstart

**1. Serve Qwen4 on the Spark.**

```sh
ssh spark 'bash -s' < scripts/start_spark_basalt.sh
```

That launches Basalt on port 8081 with the locally converted pack, int8 KV cache, dynamic vision
and direct ple-io. It mirrors the verified launch on the box; nothing is downloaded.

**2. Build and run on the Mac.** (Needs full Xcode. If `xcode-select -p` points at the Command Line Tools, prefix the commands with `DEVELOPER_DIR=/Applications/Xcode.app/Contents/Developer`.)

```sh
swift build
swift run qwen-skydive --goal "Open the settings window and turn on dark mode"
```

That is a **dry run**. The agent looks, thinks, and draws its intended targets on the HUD, but
never touches the mouse or keyboard. Read the plan in the HUD, then re-run with `--live`:

```sh
swift run qwen-skydive --live --goal "Open the settings window and turn on dark mode"
```

## Install the app (no terminal needed after this)

```sh
scripts/make_app.sh --install     # builds, signs and copies Qwen Skydive.app to ~/Applications
```

Then open **Qwen Skydive** like any Mac app. Settings is a normal app window with a sidebar
(General, Permissions, Model, How to use); it opens on first launch and any time from the
menu bar icon, **Settings…**, and shows in the Dock while it is open.

Permissions work the way ChatGPT's Skydive does: click **Allow…** and System Settings opens
on the right pane while a small card with the Qwen Skydive icon floats under it. Drag the
icon into the list, switch it on, and the card turns into a check mark and goes away.
(Microphone uses the normal macOS prompt.)

Needs full Xcode installed (the setup window is SwiftUI). The script signs with your
"Apple Development" certificate if you have one, so macOS keeps your permissions across
rebuilds; otherwise it signs ad hoc and you will be asked again after each rebuild.

## Using it

- **Summon** with the shortcut you picked (tap **fn**, **⌘ Space**, or **⌃ Space**) or the menu bar icon.
- **Talk or type** a task and press Return, or tap the mic and speak. In preview, typing
  or speaking while it works steers the run. In **live** mode the panel is click-through so
  the agent's own clicks reach the app underneath it: switch the mic on before you start to
  steer by voice.
- **Stop** with the shortcut, the menu bar item, or **Esc twice** (the stop button is
  hidden during live runs for the same reason).
- **Mouse takeover**: move the mouse during a live run and it drops its current step and
  pauses; it resumes about 1.5 s after you stop.
- The model's one-sentence thought appears in a bubble under the panel as it works.
- Before anything irreversible (sending, deleting, buying, posting) the model flags the step
  and you get a three-second countdown to cancel: move the mouse, press Esc twice, or hit stop.
- It starts in **preview mode** (shows what it would do, touches nothing) until you turn on
  "Let Qwen Skydive click and type for me".

The command-line mode still works: `qwen-skydive --goal "..." [--live]` runs one task and exits.

## Safety controls

| Control | What it does |
|---|---|
| **Dry run by default** | `CGEvent`s are never fired without `--live`. Intended clicks render as reticles on the HUD instead. |
| **Double-Esc kill switch** | Press Esc twice within 0.4 s anywhere on the system. In-flight requests are cancelled, the running action batch is cancelled, and the queue is flushed. |
| **No live run without a stop button** | If the kill-switch tap cannot be installed, `--live` refuses to start and says why. Dry run continues. |
| **Click-through HUD** | A borderless always-on-top window that ignores mouse events. It shows target rings, the current status badge, and token/latency telemetry, so you can watch it work. |
| **Voice steering** | `--voice` listens for a spoken instruction, cancels the current batch, and makes the phrase the next instruction. The run continues. |
| **Bounded batches** | Actions execute sequentially with a cancel check between each one, so a kill switch never lands mid-drag. |

## Permissions

Grant these once, in **System Settings → Privacy & Security**:

- **Screen Recording**, for the `SCStream` capture. Without it the app captures nothing.
- **Input Monitoring** (or **Accessibility**), for the global double-Esc tap. Without it the kill
  switch reports itself inactive, a dry run continues, and `--live` refuses to start.
- **Accessibility** is also what lets a live run post synthetic mouse and keyboard events.
- **Microphone** and **Speech Recognition**, only if you pass `--voice`.

The binary embeds an `Info.plist` with the microphone and speech usage strings, so macOS can put
those prompts on screen instead of aborting the process.

## CLI

```
qwen-skydive --goal "<task>" [options]

  --goal <text>         the task to pursue (required)
  --endpoint <url>      Basalt chat-completions URL
                        (env BASALT_ENDPOINT, default http://100.80.87.25:8081/v1/chat/completions)
  --model <name>        served model name (default Qwen4-35B-A3B-local)
  --api-key <key>       bearer token (env BASALT_API_KEY; optional on a tailnet)
  --fps <3|4>           clip frame rate (default 4)
  --reasoning <none|low> reasoning effort (default none)
  --live                actually fire CGEvents (default is dry-run)
  --voice               enable voice steering interrupts
  --selftest            check the clip encoder without screen or network access
```

## Verifying the build

```sh
swift build
swift run qwen-skydive --selftest
```

`--selftest` drives the shipped encoder with five synthetic frames and inspects the resulting MP4:
it checks the byte count, a 1.25 s duration for five frames at 4 fps, and a 1280×720 video track.
It needs no screen permission and no server, so it is the fastest way to confirm the clip pipeline
works on a machine.

## How a turn works

1. `SCStream` feeds a ring buffer at 1280×720. A frame-to-frame pixel delta decides when a clip is
   worth sending; a 1.5 s heartbeat covers slow changes like a progress bar.
2. The last 1.0–1.5 s is encoded to H.264 in memory with VideoToolbox in real-time mode.
3. The clip goes to Basalt as a base64 `video_url` content block, with `reasoning_effort: none`
   and `temperature: 0.1` so the model answers with actions instead of a chain of thought.
4. Qwen4 returns strict JSON: a one-sentence `thought`, a `status` of `acting` / `done` /
   `need_input`, and a batch of `actions` using `point_2d` coordinates on a 0..1000 grid.
5. Coordinates map onto the main display's bounds. In live mode the `CGEvent`s fire in order; in
   dry run each one is logged and drawn on the HUD instead.
6. Older turns are pruned from the conversation so the VRAM prefix cache stays small and the
   request stays fast.

## Source layout

| File | Role |
|---|---|
| `main.swift` | CLI parsing, `AgentLoop` orchestration |
| `Config.swift` | Run configuration and the Qwen4 response schema |
| `ScreenRecorder.swift` | `SCStream` capture, delta detection, H.264 micro-clip encoder |
| `BasaltClient.swift` | OpenAI-compatible `/v1/chat/completions` client with conversation pruning |
| `ActionExecutor.swift` | `point_2d` mapping, `CGEvent` injection, dry-run mode |
| `OverlayHUD.swift` | Click-through transparent HUD with reticles and telemetry |
| `InterruptMonitor.swift` | Global double-Esc kill switch |
| `VoiceInputManager.swift` | On-device `SFSpeechRecognizer` voice steering |
| `SystemPrompt.swift` | System prompt tuned for `point_2d` grounding and batched actions |
| `SelfTest.swift` | `--selftest`: encodes synthetic frames and validates the resulting clip |
| `Resources/Info.plist` | Embedded privacy usage strings and bundle metadata |

## Requirements

- macOS 15 or newer, Swift 6 toolchain.
- A reachable Basalt server with Qwen4's vision path enabled. The default endpoint assumes the
  Spark on your tailnet; override with `--endpoint` or `BASALT_ENDPOINT` for anything else.

## Part of CanopyChat

qwen-skydive is open source (Apache-2.0) and stands on its own, and we are adding it to
[CanopyChat](https://canopychat.app). CanopyChat is where the rest of the story lives: chat, agents
and tools in one app. If you want qwen-skydive without running your own server, or alongside
everything else CanopyChat does, start at **[canopychat.app](https://canopychat.app)**.

## License

Apache License 2.0. See [LICENSE](LICENSE) and [NOTICE](NOTICE).

qwen-skydive is an independent, open-source project. It is not affiliated with, endorsed
by, or sponsored by OpenAI; "Skydive" is the name of a feature in OpenAI's ChatGPT app, and
this project shares no code with it.
