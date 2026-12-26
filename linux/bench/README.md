# Benchmark: task success and speed of the Linux app against the real model

Date 2026-12-26. Binary: the normal **release** `qwen-skydive --live --goal …` (no `test-xtest-input`), built from `main`.
Model: `Qwen4-35B-A3B-local` at `http://100.80.87.25:8081/v1/chat/completions` (the Spark's own server; the Spark had other
load, 1-min load average 2.4 at start). 8 tasks × 3 runs, one run at a time, 120 s timeout. Raw data: `results-2026-12-26.json`
(per run: verifier result and note, wall time, steps, stop reason, model replies, repeat skips, the action list, the tail of the
action log, windows at the end, exit code). `table.py` regenerates the table from it.

## Results

| Task | Success | Median wall s (all runs) | Median wall s (successes) | Median steps | Median replies | Repeat skips | Stops |
|---|---|---|---|---|---|---|---|
| t1_calculator | 3/3 | 4.2 | 4.2 | 1.0 | 2.0 | 0 | done×3 |
| t2_text_editor | 3/3 | 7.2 | 7.2 | 3.0 | 3.0 | 0 | done×3 |
| t3_terminal_echo | 3/3 | 7.9 | 7.9 | 5.0 | 4.0 | 0 | done×3 |
| t4_browser | 0/3 | 120.0 | – | 43.0 | 24.0 | 5 | need_input×1, timeout×2 |
| t5_files_downloads | 3/3 | 8.6 | 8.6 | 3.0 | 4.0 | 0 | done×3 |
| t6_calc_12x34 | 2/3 (+1 unverified) | 64.4 | 59.9 | 30.0 | 11.0 | 3 | done×2, timeout×1 |
| t7_settings | 3/3 | 6.2 | 6.2 | 1.0 | 2.0 | 0 | done×3 |
| t8_chat_hi | 3/3 | 0.6 | 0.6 | 0.0 | 1.0 | 0 | need_input×3 |

**Overall: 20/24 = 83%** verified success (1 runs unverifiable)

Excluding the browser task (an environment problem, see below) the verified rate is 20/21 = 95%.
"Steps" = LIVE action lines in the action log (a batch of 3 actions counts 3). "Wall" = process start to exit, so it includes
start-up (~1 s) and, for timeouts, the full 120 s. Success = the verifier below, checked after the app exited (or timed out).

| Task (goal text) | Verifier (no screenshots needed) |
|---|---|
| t1 Open the Calculator app | a window with WM_CLASS `calculator` exists |
| t2 Open the text editor | a window with class gnome-text-editor / gedit exists |
| t3 Open a terminal and run `echo skydive-ok > /tmp/skydive-bench/t3.txt` | file content is exactly `skydive-ok` |
| t4 Open the browser and go to example.com | a window title contains "Example Domain" |
| t5 Open the Files app and go to the Downloads folder | a Nautilus window titled "Downloads" |
| t6 Open the Calculator and compute 12 times 34 | after the run, Ctrl+C in the Calculator window and read the clipboard: `408`; unreadable = "unverified", counted as not successful |
| t7 Open Settings and tell me which app is open | a gnome-control-center / "Settings" window exists (the reported answer is stored, not graded) |
| t8 "hi" | 0 live actions, no new window, stop reason done or need_input |

## Method

`./run.sh [t1 t2 …]` (env `BENCH_RUNS`, `BENCH_TIMEOUT`, `BENCH_ENDPOINT`, `BENCH_MODEL`) builds the release binary on the Spark
(`spark.sh`, cargo only there), copies it to `~/skydive-bench/bin`, then `remote.sh` starts a docker container (debian
bookworm-slim, `--network host --ipc host`) running Xvfb **:97** 1280x800 + openbox + xcompmgr (the compositor is required: without
it the click-through overlay is opaque black and the model sees a black screen). `bench.py` runs each task in a **fresh private
HOME / XDG dirs / XDG_RUNTIME_DIR / D-Bus session**, with `XDG_CURRENT_DESKTOP=GNOME`, XDG user dirs (Downloads etc.) created,
`GSETTINGS_BACKEND=memory`, and settings.json pointing at the model. Actions log is read from the private XDG_STATE_HOME. After
each run it kills the app, every process carrying that HOME, and every process owning a window on :97, unmounts the portal/gvfs FUSE
mounts, and deletes the temp dirs and `/tmp/skydive-bench`. Teardown at the end: container, X97 socket, temp files; the script
prints a check (containers 0, sockets only X0, no leftover processes, no temp dirs). Nothing touches :0.

## Where the verifiers are weak / what the numbers do not say

* **Firefox cannot run here**: it is a snap and snapd refuses it outside a real login session ("The user cannot run snap applications
  on this system"). t4 therefore depends on the model finding some other browser; the Spark has a Playwright Chromium behind
  `/usr/local/bin/chromium`. In three whole-suite runs while building this harness t4 went 1/3, 1/3 and 0/3 (this table is the last,
  cleanest one): the model usually loses time retrying `open_app "Firefox"`, then uses a terminal. Treat t4 as "does the agent
  recover from a broken browser", not as a normal browser test. A real session (or a deb Firefox) would likely score much higher.
* t6's verifier trusts the Calculator's Ctrl+C copy (works: it returns 408 after "12*34="), but the run that ended mid-edit reads as
  unverified. t6 does not check *how* the number was produced.
* t7 checks only that Settings opened; the spoken answer is not graded. t2/t1 verify a window of the right class, not that it is
  usable. t5 checks the window title, not the file listing. t3 verifies the file, not that a terminal stayed open.
* t8 cannot detect an action that opened nothing visible. Window checks go through the window manager (xprop), so windows that
  never map are invisible.
* Wall times are single runs of a stochastic model on a shared machine; with n=3 the medians are indicative only.
* Typed text is hidden in the action log by design (`SKYDIVE_LOG_TYPED=1` shows it), so "steps" cannot show what was typed.

## Findings about the app

* **Probable defect: crash on exit.** After a run concludes, `terminate()` calls `std::process::exit` while the UI thread is still
  alive: `crates/app/src/agent.rs:1719`. The process then exits with SIGSEGV (exit code -11) in some runs (seen on the quick "hi" runs:
  3 of the 6 "hi" runs in the last two suites, once in the final one). Not fixed (needs a decision on UI shutdown order).
* The `open_app` fallback is wasteful when an app cannot start: the model retried the same `open_app` several times
  (repeat guard fired 5 times in t4), because `open_app` returns nothing the model can see.
