//! `--selftest` and `--probe-server`: port of SelfTest.swift. The clip pipeline is exercised with
//! the same encoder the agent uses (`skydive-capture`, ffmpeg) and inspected with `ffprobe`; the
//! model protocol checks are the shared ones from `skydive-core`.

use crate::cli::ProbeArgs;
use skydive_core::client::BasaltClient;
use skydive_core::selftest as core_selftest;
use skydive_core::{Clip, Config};
use std::sync::Arc;

const W: u32 = 1280;
const H: u32 = 720;
const FPS: f64 = 4.0;

/// A moving gradient (BGR24), like the Swift `syntheticFrame`.
pub fn synthetic_frame(width: u32, height: u32, phase: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity((width * height * 3) as usize);
    for row in 0..height as usize {
        let value = (16 + ((row + phase * 10) % 200)) as u8;
        for _ in 0..width {
            v.extend_from_slice(&[value, 128, value]);
        }
    }
    v
}

/// Five frames over one second encoded to MP4 with the agent's encoder.
pub fn synthetic_clip() -> Result<Vec<u8>, String> {
    let frames: Vec<Arc<Vec<u8>>> = (0..5).map(|i| Arc::new(synthetic_frame(W, H, i))).collect();
    skydive_capture::encode_clip(&frames, W, H, FPS).map_err(|e| e.to_string())
}

/// What `ffprobe` said about a clip.
#[derive(Debug, Default, PartialEq)]
pub struct ClipInfo {
    /// Codec name (`h264`).
    pub codec: String,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
    /// Decoded frame count.
    pub frames: u32,
    /// Container duration in seconds, when reported.
    pub duration: Option<f64>,
}

/// Parses `ffprobe -of default=nw=1` output.
pub fn parse_ffprobe(out: &str) -> ClipInfo {
    let mut i = ClipInfo::default();
    for line in out.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        match k.trim() {
            "codec_name" => i.codec = v.trim().into(),
            "width" => i.width = v.trim().parse().unwrap_or(0),
            "height" => i.height = v.trim().parse().unwrap_or(0),
            "nb_read_frames" => i.frames = v.trim().parse().unwrap_or(0),
            "duration" => i.duration = v.trim().parse().ok(),
            _ => {}
        }
    }
    i
}

/// Failures of a decoded clip against the expectation (5 frames, 1280x720, h264).
pub fn clip_failures(i: &ClipInfo) -> Vec<String> {
    let mut f = Vec::new();
    if i.codec != "h264" {
        f.push(format!("codec is {}, expected h264", if i.codec.is_empty() { "none" } else { &i.codec }));
    }
    if (i.width, i.height) != (W, H) {
        f.push(format!("track size {}x{}, expected {W}x{H}", i.width, i.height));
    }
    if i.frames != 5 {
        f.push(format!("{} samples decoded, expected 5", i.frames));
    }
    if let Some(d) = i.duration {
        let expected = 4.0 / FPS + 1.0 / FPS;
        if (d - expected).abs() > 0.3 {
            f.push(format!("duration {d:.3}s, expected about {expected:.3}s"));
        }
    }
    f
}

fn inspect(bytes: &[u8]) -> Result<ClipInfo, String> {
    let path = std::env::temp_dir().join(format!("skydive-selftest-{}.mp4", std::process::id()));
    std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
    let ffprobe = skydive_capture::ffmpeg_path().replace("ffmpeg", "ffprobe");
    let out = std::process::Command::new(ffprobe)
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=codec_name,width,height,nb_read_frames", "-show_entries", "format=duration", "-of", "default=nw=1"])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let out = out.map_err(|e| format!("ffprobe: {e}"))?;
    if !out.status.success() {
        return Err(format!("ffprobe failed: {}", String::from_utf8_lossy(&out.stderr).trim()));
    }
    Ok(parse_ffprobe(&String::from_utf8_lossy(&out.stdout)))
}

/// Pure-logic checks of this crate that need no display.
pub fn logic_failures() -> Vec<String> {
    use crate::logic::*;
    use std::time::Instant;
    let mut f = Vec::new();
    let mut paused = false;
    if toggle_pause(true, false, &mut paused) != Some(PauseChange::Paused) || toggle_pause(true, false, &mut paused) != Some(PauseChange::Resumed) {
        f.push("pause: toggle did not alternate".into());
    }
    let mut until = None;
    if takeover_step(true, false, true, false, &mut until, Instant::now()) != Takeover::Ignore {
        f.push("takeover: input outside a countdown must be ignored".into());
    }
    let mut n = 0;
    if stall_step(&mut n, true) != StallAction::Restart {
        f.push("stall: first stall must restart capture".into());
    }
    f
}

/// `--selftest`: encodes synthetic frames through the agent's encoder and inspects the MP4.
pub fn run() -> i32 {
    let mut failures: Vec<String> = Vec::new();
    if !skydive_capture::ffmpeg_available() {
        println!("selftest: encoder setup failed — ffmpeg not found");
        return 1;
    }
    let bytes = match synthetic_clip() {
        Ok(b) => b,
        Err(e) => {
            println!("selftest: encoding failed — {e}");
            return 1;
        }
    };
    if bytes.is_empty() {
        failures.push("clip is empty".into());
    }
    let info = match inspect(&bytes) {
        Ok(i) => {
            failures.extend(clip_failures(&i));
            Some(i)
        }
        Err(e) => {
            failures.push(e);
            None
        }
    };
    failures.extend(core_selftest::schema_failures());
    failures.extend(core_selftest::extraction_failures());
    failures.extend(core_selftest::repeat_guard_failures());
    failures.extend(logic_failures());
    match &info {
        Some(i) => println!("selftest: clip {} bytes, duration {}, track {}x{}, {} samples, codec {}", bytes.len(), i.duration.map(|d| format!("{d:.3}s")).unwrap_or_else(|| "n/a".into()), i.width, i.height, i.frames, i.codec),
        None => println!("selftest: clip {} bytes", bytes.len()),
    }
    if failures.is_empty() {
        println!("selftest: OK — encoder produces a valid timed H.264 clip");
        0
    } else {
        for f in &failures {
            println!("selftest: FAIL — {f}");
        }
        1
    }
}

/// `--probe-server`: sends a synthetic 5-frame clip through the real client to the server and
/// prints the parsed reply: proves the video request format, auth and JSON schema end to end.
pub fn probe(p: &ProbeArgs) -> i32 {
    let go = || -> Result<(), String> {
        let bytes = synthetic_clip()?;
        let goal = "Describe the moving shapes in the clip in your thought, then set status done.";
        let config = Config { endpoint: p.endpoint.clone(), api_key: p.api_key.clone(), model: p.model.clone(), goal: goal.into(), fps: FPS, ..Config::default() };
        let client = BasaltClient::new(config);
        client.seed(goal);
        let clip = Clip { mp4: bytes.clone(), duration_ms: 1250, significant_changes: 0 };
        let started = std::time::Instant::now();
        let reply = client.next(Some(&clip), None).map_err(|e| e.to_string())?;
        println!("probe: HTTP ok in {:.1}s, clip {} bytes", started.elapsed().as_secs_f64(), bytes.len());
        println!("probe: status={} actions={}", reply.response.status.as_str(), reply.response.actions.len());
        println!("probe: thought — {}", reply.response.thought);
        Ok(())
    };
    match go() {
        Ok(()) => 0,
        Err(e) => {
            println!("probe: FAILED — {e}");
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_have_the_right_size_and_move() {
        let a = synthetic_frame(8, 4, 0);
        let b = synthetic_frame(8, 4, 1);
        assert_eq!(a.len(), 8 * 4 * 3);
        assert_ne!(a, b);
    }

    #[test]
    fn ffprobe_output_parses() {
        let i = parse_ffprobe("codec_name=h264\nwidth=1280\nheight=720\nnb_read_frames=5\nduration=1.250000\n");
        assert_eq!(i, ClipInfo { codec: "h264".into(), width: 1280, height: 720, frames: 5, duration: Some(1.25) });
        assert!(clip_failures(&i).is_empty());
    }

    #[test]
    fn clip_failures_are_reported() {
        let f = clip_failures(&ClipInfo { codec: "vp9".into(), width: 640, height: 360, frames: 3, duration: Some(3.0) });
        assert_eq!(f.len(), 4);
        assert!(clip_failures(&ClipInfo { codec: "h264".into(), width: 1280, height: 720, frames: 5, duration: None }).is_empty());
    }

    #[test]
    fn logic_checks_pass() {
        assert!(logic_failures().is_empty());
        assert!(core_selftest::schema_failures().is_empty());
    }
}
