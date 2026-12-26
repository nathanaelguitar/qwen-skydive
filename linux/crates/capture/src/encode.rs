//! H.264 micro-clip encoding through an `ffmpeg` subprocess (rawvideo on stdin, fragmented MP4 on
//! stdout). No temp files are used, so nothing can be left behind; the child is always killed and
//! reaped, including on errors and timeouts.
use anyhow::{anyhow, bail, Result};
use std::io::{Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::time::{Duration, Instant};

/// The ffmpeg binary: `$SKYDIVE_FFMPEG` or `ffmpeg` from PATH.
pub fn ffmpeg_path() -> String {
    std::env::var("SKYDIVE_FFMPEG").ok().filter(|s| !s.is_empty()).unwrap_or_else(|| "ffmpeg".into())
}

/// True when the ffmpeg binary can be started.
pub fn ffmpeg_available() -> bool {
    Command::new(ffmpeg_path())
        .arg("-version")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map(|s| s.success())
        .unwrap_or(false)
}

/// The ffmpeg argument list for a clip of `w`x`h` BGR24 frames arriving at `rate` fps.
pub fn ffmpeg_args(w: u32, h: u32, rate: f64) -> Vec<String> {
    let s = |x: &str| x.to_string();
    vec![
        s("-hide_banner"), s("-loglevel"), s("error"), s("-nostdin"),
        s("-f"), s("rawvideo"), s("-pixel_format"), s("bgr24"),
        s("-video_size"), format!("{w}x{h}"), s("-framerate"), format!("{rate:.4}"),
        s("-i"), s("pipe:0"), s("-an"),
        s("-c:v"), s("libx264"), s("-preset"), s("ultrafast"), s("-profile:v"), s("main"),
        s("-pix_fmt"), s("yuv420p"), s("-b:v"), s("2500k"), s("-maxrate"), s("2500k"),
        s("-bufsize"), s("5000k"), s("-g"), format!("{}", (rate.round() as u32).max(1) * 2),
        s("-bf"), s("0"), s("-threads"), s("4"),
        s("-movflags"), s("frag_keyframe+empty_moov+default_base_moof"),
        s("-f"), s("mp4"), s("pipe:1"),
    ]
}

struct Guard(Option<Child>);
impl Drop for Guard {
    fn drop(&mut self) {
        if let Some(c) = self.0.as_mut() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}

/// Encodes BGR24 `frames` (each `w*h*3` bytes) at the given effective frame rate into an MP4.
pub fn encode(frames: &[Arc<Vec<u8>>], w: u32, h: u32, rate: f64) -> Result<Vec<u8>> {
    if frames.is_empty() {
        bail!("no frames to encode");
    }
    let child = Command::new(ffmpeg_path())
        .args(ffmpeg_args(w, h, rate))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound { anyhow!("ffmpeg not found") } else { anyhow!("could not start ffmpeg: {e}") })?;
    let mut guard = Guard(Some(child));
    let child = guard.0.as_mut().unwrap();
    let mut stdin = child.stdin.take().ok_or_else(|| anyhow!("ffmpeg stdin unavailable"))?;
    let mut stdout = child.stdout.take().ok_or_else(|| anyhow!("ffmpeg stdout unavailable"))?;
    let mut stderr = child.stderr.take().ok_or_else(|| anyhow!("ffmpeg stderr unavailable"))?;
    let out_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = stdout.read_to_end(&mut v);
        v
    });
    let err_t = std::thread::spawn(move || {
        let mut v = Vec::new();
        let _ = (&mut stderr).take(8192).read_to_end(&mut v);
        let _ = std::io::copy(&mut stderr, &mut std::io::sink());
        String::from_utf8_lossy(&v).trim().to_string()
    });
    let want = (w * h * 3) as usize;
    let mut write_err = None;
    for f in frames {
        if f.len() != want {
            write_err = Some(anyhow!("frame has the wrong size"));
            break;
        }
        if let Err(e) = stdin.write_all(f) {
            write_err = Some(anyhow!("ffmpeg closed its input: {e}"));
            break;
        }
    }
    drop(stdin);
    // Wait (bounded) for ffmpeg to finish.
    let deadline = Instant::now() + Duration::from_secs(30);
    let status = loop {
        match guard.0.as_mut().unwrap().try_wait()? {
            Some(s) => break Some(s),
            None if Instant::now() >= deadline => break None,
            None => std::thread::sleep(Duration::from_millis(5)),
        }
    };
    if status.is_none() {
        drop(guard); // kills and reaps; closes the pipes so the reader threads end
        let _ = out_t.join();
        let _ = err_t.join();
        bail!("ffmpeg timed out");
    }
    guard.0 = None;
    let mp4 = out_t.join().unwrap_or_default();
    let err = err_t.join().unwrap_or_default();
    if let Some(e) = write_err {
        bail!("{e}{}", if err.is_empty() { String::new() } else { format!(" ({err})") });
    }
    if !status.unwrap().success() || mp4.is_empty() {
        bail!("ffmpeg failed: {}", if err.is_empty() { "no output" } else { &err });
    }
    Ok(mp4)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_are_even_dims_pipe_and_fragmented() {
        let a = ffmpeg_args(1280, 720, 3.0).join(" ");
        assert!(a.contains("-video_size 1280x720"));
        assert!(a.contains("frag_keyframe+empty_moov"));
        assert!(a.contains("pipe:0") && a.contains("pipe:1"));
        assert!(a.contains("-framerate 3.0000"));
    }

    #[test]
    fn empty_input_is_an_error() {
        assert!(encode(&[], 2, 2, 3.0).is_err());
    }

    #[test]
    fn wrong_size_frame_is_rejected_or_ffmpeg_missing() {
        let r = encode(&[Arc::new(vec![0u8; 5])], 4, 4, 3.0);
        assert!(r.is_err());
    }
}
