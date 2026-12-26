//! Real-X11 smoke test: needs DISPLAY (skips quietly without one) and ffmpeg/ffprobe.
use skydive_capture::{display_changed_since, main_display, Recorder};
use std::process::Command;
use std::time::{Duration, Instant};

fn cpu_ticks() -> u64 {
    let s = std::fs::read_to_string("/proc/self/stat").unwrap_or_default();
    let rest = s.rsplit(')').next().unwrap_or("");
    let f: Vec<&str> = rest.split_whitespace().collect();
    // after ")": state is f[0]; utime = field 14 -> f[11], stime -> f[12]
    f.get(11).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0) + f.get(12).and_then(|v| v.parse::<u64>().ok()).unwrap_or(0)
}

#[test]
fn live_capture_clip_validates_with_ffprobe() {
    if std::env::var("DISPLAY").is_err() || !skydive_capture::ffmpeg_available() {
        eprintln!("SKIP: no DISPLAY or no ffmpeg");
        return;
    }
    let d = main_display();
    eprintln!("main display: {d:?}");
    assert!(d.width > 0 && d.height > 0);
    assert!(!display_changed_since(&d));

    let cpu0 = cpu_ticks();
    let t0 = Instant::now();
    let rec = Recorder::start().expect("start");
    std::thread::sleep(Duration::from_millis(3200));
    let frames = rec.frames_captured();
    let wall = t0.elapsed().as_secs_f64();
    let cpu = (cpu_ticks() - cpu0) as f64 / 100.0;
    eprintln!("capture: {frames} frames in {wall:.2}s = {:.2} fps; capture CPU {cpu:.2}s ({:.1}% of one core)", frames as f64 / wall, cpu / wall * 100.0);
    assert!(frames >= 6, "too few frames: {frames}");
    assert!(rec.is_capture_alive() && !rec.screen_unavailable());
    assert!(rec.seconds_since_frame() < 1.0);
    assert!(!rec.stalled_at(Instant::now()));

    let t1 = Instant::now();
    let clip = rec.capture_clip().expect("clip");
    eprintln!("clip: {} bytes, {} ms, {} significant; encode took {:.2}s", clip.mp4.len(), clip.duration_ms, clip.significant_changes, t1.elapsed().as_secs_f64());
    assert!(clip.mp4.len() > 1000, "mp4 too small");
    assert!((1000..=1700).contains(&clip.duration_ms), "duration {}", clip.duration_ms);
    assert!(rec.snapshot_luma().is_some());
    assert!(!rec.target_changed_around(f64::NAN, 3.0));

    let path = std::env::temp_dir().join(format!("skydive-capture-smoke-{}.mp4", std::process::id()));
    std::fs::write(&path, &clip.mp4).unwrap();
    let out = Command::new("ffprobe")
        .args(["-v", "error", "-count_frames", "-select_streams", "v:0", "-show_entries", "stream=codec_name,width,height,pix_fmt,nb_read_frames:format=format_name", "-of", "default=nw=1"])
        .arg(&path)
        .output();
    let dur = Command::new("ffprobe")
        .args(["-v", "error", "-show_entries", "packet=pts_time", "-of", "csv=p=0"])
        .arg(&path)
        .output();
    let _ = std::fs::remove_file(&path);
    let out = out.expect("ffprobe");
    let text = String::from_utf8_lossy(&out.stdout).to_string();
    eprintln!("ffprobe:\n{text}{}", String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success());
    assert!(text.contains("codec_name=h264"));
    assert!(text.contains("width=1280") && text.contains("height=720"));
    let n: u32 = text.lines().find_map(|l| l.strip_prefix("nb_read_frames=")).and_then(|v| v.parse().ok()).unwrap_or(0);
    assert!(n >= 3, "frames in clip: {n}");
    let pts: Vec<f64> = String::from_utf8_lossy(&dur.expect("ffprobe").stdout).lines().filter_map(|l| l.trim().parse().ok()).collect();
    eprintln!("packet pts: {pts:?}");
    assert!(pts.len() >= 3);

    // restart + stop hygiene
    rec.restart().expect("restart");
    std::thread::sleep(Duration::from_millis(500));
    assert!(rec.frames_captured() >= 1);
    rec.stop();
    assert!(!rec.is_capture_alive());
    assert!(rec.capture_clip().is_err());
}
