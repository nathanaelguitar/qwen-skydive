# Qwen Skydive for Linux (Rust)

A port of the macOS app: it watches your screen as short H.264 clips, sends them to a Qwen model served by
Basalt, and acts on the replies. Same JSON protocol, prompt, guards and copy as the Swift version.

Status: X11 (including XWayland sessions where the root window is capturable). Native Wayland capture is not
done yet. Tested on aarch64 Ubuntu 24.04 (GNOME, Xorg/Xvfb) against a live Basalt server.

## Needs
`ffmpeg` (clip encoding), an X11 session, and for voice `arecord` or `parec` plus a speech-to-text command
(`stt_command` in `~/.config/qwen-skydive/settings.json`). Tray icon needs the AppIndicator extension on GNOME.

## Build and run
    cargo build --release -p skydive-app          # in this folder
    ./target/release/qwen-skydive                  # panel mode (hotkey Ctrl+Space by default)
    ./target/release/qwen-skydive --goal "Open the Calculator app" --live
    ./target/release/qwen-skydive --probe-server   # check the model server
    ./target/release/qwen-skydive --selftest

Esc twice stops a live run. Actions are logged to `~/.local/state/qwen-skydive/actions.log`.
`LANES.md` describes how the crates map onto the Swift sources.
