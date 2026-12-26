//! Voice steering on Linux: port of VoiceInputManager.swift.
//!
//! macOS streams the microphone into `SFSpeechRecognizer`. Linux has no system recognizer, so
//! this records with `arecord` (or `parec`), cuts the stream into utterances with a simple energy
//! detector, writes each one to a temporary WAV and hands it to a user-configured
//! speech-to-text command (`stt_command` in settings.json). The semantics stay the Swift ones:
//! only a finished phrase steers the run (`on_steering(phrase, token)`), `stop()` invalidates
//! late results through the token, and a recognizer that fails three times within two seconds
//! gives up and reports instead of spinning.

use skydive_core::actionlog;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

/// Sample rate of the recording.
pub const SAMPLE_RATE: u32 = 16_000;
/// Samples per chunk (100 ms).
pub const CHUNK: usize = 1600;

/// Why listening could not start or had to stop.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Failure {
    /// `stt_command` is empty.
    NoCommand,
    /// Neither `arecord` nor `parec` is installed (or the recorder could not be started).
    NoRecorder(String),
    /// The recognizer failed again and again.
    GaveUp(String),
}

impl Failure {
    /// The line for the panel's speech bubble.
    pub fn panel_message(&self) -> String {
        match self {
            Failure::NoCommand => "Voice needs a speech-to-text command in Settings. Set stt_command in the settings file, then try the mic again.".into(),
            Failure::NoRecorder(why) => format!("Voice needs arecord or parec to record the microphone ({why})."),
            Failure::GaveUp(why) => format!("Speech recognition keeps failing ({why}). Check the stt_command in Settings, then try the mic again."),
        }
    }
}

/// Where audio comes from: a recorder process in production, a script in tests.
pub trait AudioSource: Send {
    /// The next [`CHUNK`] samples; `Ok(None)` when the recorder ended.
    fn read_chunk(&mut self) -> Result<Option<Vec<i16>>, String>;
    /// Stops the recorder (idempotent).
    fn close(&mut self) {}
}

/// `arecord` / `parec` writing raw S16_LE mono 16 kHz to a pipe.
pub struct ProcessSource {
    child: std::process::Child,
    out: std::process::ChildStdout,
}

impl ProcessSource {
    /// The recorder command line for whichever tool exists (`arecord` first).
    pub fn command_for(have: &dyn Fn(&str) -> bool) -> Option<(String, Vec<String>)> {
        let rate = SAMPLE_RATE.to_string();
        if have("arecord") {
            return Some(("arecord".into(), ["-q", "-t", "raw", "-f", "S16_LE", "-r", &rate, "-c", "1", "-"].iter().map(|s| s.to_string()).collect()));
        }
        if have("parec") {
            return Some(("parec".into(), ["--format=s16le", &format!("--rate={rate}"), "--channels=1", "--raw"].iter().map(|s| s.to_string()).collect()));
        }
        None
    }

    /// Starts the recorder.
    pub fn open() -> Result<Box<dyn AudioSource>, String> {
        let (prog, args) = Self::command_for(&|c| skydive_input::desktop::which(c).is_some()).ok_or_else(|| "neither is installed".to_string())?;
        let mut child = Command::new(&prog).args(&args).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().map_err(|e| format!("{prog}: {e}"))?;
        let out = child.stdout.take().ok_or("no recorder output")?;
        Ok(Box::new(ProcessSource { child, out }))
    }
}

impl AudioSource for ProcessSource {
    fn read_chunk(&mut self) -> Result<Option<Vec<i16>>, String> {
        let mut buf = vec![0u8; CHUNK * 2];
        match self.out.read_exact(&mut buf) {
            Ok(()) => Ok(Some(buf.chunks_exact(2).map(|b| i16::from_le_bytes([b[0], b[1]])).collect())),
            Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }
    fn close(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

impl Drop for ProcessSource {
    fn drop(&mut self) {
        self.close();
    }
}

/// Root-mean-square level of a chunk.
pub fn rms(samples: &[i16]) -> f64 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|s| (*s as f64) * (*s as f64)).sum();
    (sum / samples.len() as f64).sqrt()
}

/// Cuts a stream of chunks into utterances: starts on a loud chunk (keeping a short pre-roll),
/// ends after 0.8 s of quiet or 15 s of speech, and drops blips shorter than 0.3 s.
pub struct Segmenter {
    threshold: f64,
    preroll: std::collections::VecDeque<Vec<i16>>,
    current: Vec<i16>,
    speaking: bool,
    quiet_run: usize,
    loud_chunks: usize,
}

impl Segmenter {
    const PREROLL: usize = 3;
    const QUIET_END: usize = 8;
    const MIN_LOUD: usize = 3;
    const MAX_CHUNKS: usize = 150;

    /// `threshold` is an RMS level out of 32768.
    pub fn new(threshold: f64) -> Self {
        Segmenter { threshold, preroll: Default::default(), current: Vec::new(), speaking: false, quiet_run: 0, loud_chunks: 0 }
    }

    /// Feeds one chunk; returns a finished utterance when one just ended.
    pub fn push(&mut self, chunk: &[i16]) -> Option<Vec<i16>> {
        let loud = rms(chunk) >= self.threshold;
        if !self.speaking {
            if loud {
                self.speaking = true;
                self.quiet_run = 0;
                self.loud_chunks = 1;
                self.current.clear();
                for p in self.preroll.drain(..) {
                    self.current.extend(p);
                }
                self.current.extend_from_slice(chunk);
            } else {
                self.preroll.push_back(chunk.to_vec());
                while self.preroll.len() > Self::PREROLL {
                    self.preroll.pop_front();
                }
            }
            return None;
        }
        self.current.extend_from_slice(chunk);
        if loud {
            self.quiet_run = 0;
            self.loud_chunks += 1;
        } else {
            self.quiet_run += 1;
        }
        if self.quiet_run >= Self::QUIET_END || self.current.len() >= Self::MAX_CHUNKS * CHUNK {
            self.speaking = false;
            let done = std::mem::take(&mut self.current);
            let loud_enough = self.loud_chunks >= Self::MIN_LOUD;
            self.loud_chunks = 0;
            self.quiet_run = 0;
            return loud_enough.then_some(done);
        }
        None
    }
}

/// Little-endian mono 16-bit WAV bytes.
pub fn wav_bytes(samples: &[i16], rate: u32) -> Vec<u8> {
    let data_len = (samples.len() * 2) as u32;
    let mut v = Vec::with_capacity(44 + samples.len() * 2);
    v.extend(b"RIFF");
    v.extend((36 + data_len).to_le_bytes());
    v.extend(b"WAVEfmt ");
    v.extend(16u32.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(1u16.to_le_bytes());
    v.extend(rate.to_le_bytes());
    v.extend((rate * 2).to_le_bytes());
    v.extend(2u16.to_le_bytes());
    v.extend(16u16.to_le_bytes());
    v.extend(b"data");
    v.extend(data_len.to_le_bytes());
    for s in samples {
        v.extend(s.to_le_bytes());
    }
    v
}

fn shell_quote(p: &Path) -> String {
    format!("'{}'", p.to_string_lossy().replace('\'', "'\\''"))
}

/// The shell line for `command` and a WAV path: `{wav}` is replaced, otherwise the path is
/// appended as the last argument.
pub fn stt_line(command: &str, wav: &Path) -> String {
    let q = shell_quote(wav);
    if command.contains("{wav}") {
        command.replace("{wav}", &q)
    } else {
        format!("{command} {q}")
    }
}

/// Runs the speech-to-text command on a WAV file and returns the trimmed phrase. A non-zero exit,
/// a spawn error or a timeout is an `Err`.
pub fn run_stt(command: &str, wav: &Path, timeout: Duration) -> Result<String, String> {
    let line = stt_line(command, wav);
    let mut child = Command::new("sh").arg("-c").arg(&line).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().map_err(|e| format!("could not run the speech command: {e}"))?;
    let mut out = child.stdout.take();
    let mut err = child.stderr.take();
    let reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = out.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let err_reader = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(o) = err.as_mut() {
            let _ = o.read_to_string(&mut s);
        }
        s
    });
    let start = Instant::now();
    let status = loop {
        match child.try_wait() {
            Ok(Some(s)) => break s,
            Ok(None) if start.elapsed() > timeout => {
                let _ = child.kill();
                let _ = child.wait();
                return Err("the speech command timed out".into());
            }
            Ok(None) => std::thread::sleep(Duration::from_millis(10)),
            Err(e) => return Err(e.to_string()),
        }
    };
    let text = reader.join().unwrap_or_default();
    let stderr = err_reader.join().unwrap_or_default();
    if !status.success() {
        let why: String = stderr.trim().chars().take(120).collect();
        return Err(format!("the speech command exited with {}{}", status.code().map(|c| c.to_string()).unwrap_or_else(|| "a signal".into()), if why.is_empty() { String::new() } else { format!(": {why}") }));
    }
    Ok(text.trim().to_string())
}

/// The "three quick failures in a row" guard of `receive(...)`.
#[derive(Debug, Default)]
pub struct VoiceGuard {
    rapid: u32,
}

/// What to do after a recognition attempt ended.
#[derive(Debug, PartialEq, Eq)]
pub enum GuardVerdict {
    /// Keep listening (restart the recorder if it ended).
    Continue,
    /// Give up and report.
    GiveUp,
}

impl VoiceGuard {
    /// A recognition attempt ended: `failed` with the age of the attempt.
    pub fn ended(&mut self, failed: bool, got_phrase: bool, age: Duration) -> GuardVerdict {
        if failed {
            if age < Duration::from_secs(2) {
                self.rapid += 1;
            } else {
                self.rapid = 0;
            }
            if self.rapid >= 3 {
                self.rapid = 0;
                return GuardVerdict::GiveUp;
            }
        } else if got_phrase {
            self.rapid = 0;
        }
        GuardVerdict::Continue
    }
}

/// How a [`Voice`] gets its pieces; tests replace them.
#[derive(Clone)]
pub struct VoiceDeps {
    /// The configured speech-to-text command (read each time listening starts).
    pub stt_command: Arc<dyn Fn() -> String + Send + Sync>,
    /// Opens the recorder.
    pub open_source: Arc<dyn Fn() -> Result<Box<dyn AudioSource>, String> + Send + Sync>,
    /// Transcribes a WAV with the command.
    pub transcribe: Arc<dyn Fn(&str, &Path) -> Result<String, String> + Send + Sync>,
    /// RMS threshold for "someone is speaking".
    pub threshold: f64,
    /// Where `VOICE ...` notes go (the action log in production).
    pub log: Arc<dyn Fn(&str) + Send + Sync>,
}

impl VoiceDeps {
    /// The real thing; `stt_command` is looked up on every start.
    pub fn real(stt_command: Arc<dyn Fn() -> String + Send + Sync>) -> Self {
        VoiceDeps { stt_command, open_source: Arc::new(ProcessSource::open), transcribe: Arc::new(|c, p| run_stt(c, p, Duration::from_secs(60))), threshold: 600.0, log: Arc::new(actionlog::note) }
    }
}

struct Inner {
    deps: VoiceDeps,
    wants: AtomicBool,
    listening: AtomicBool,
    token: AtomicU64,
    on_steering: Box<dyn Fn(String, u64) + Send + Sync>,
    on_failure: Box<dyn Fn(Failure) + Send + Sync>,
    seq: AtomicU64,
}

/// Continuous listening that hands finished phrases to `on_steering(phrase, token)`.
#[derive(Clone)]
pub struct Voice {
    inner: Arc<Inner>,
    worker: Arc<Mutex<Option<std::thread::JoinHandle<()>>>>,
}

impl Voice {
    /// `on_steering` gets each finished phrase and the mic generation it was heard in;
    /// `on_failure` is told when listening could not start or had to stop.
    pub fn new(deps: VoiceDeps, on_steering: Box<dyn Fn(String, u64) + Send + Sync>, on_failure: Box<dyn Fn(Failure) + Send + Sync>) -> Self {
        Voice {
            inner: Arc::new(Inner { deps, wants: AtomicBool::new(false), listening: AtomicBool::new(false), token: AtomicU64::new(0), on_steering, on_failure, seq: AtomicU64::new(0) }),
            worker: Arc::new(Mutex::new(None)),
        }
    }

    /// Identifies the current on/off cycle of the mic.
    pub fn generation_token(&self) -> u64 {
        self.inner.token.load(Ordering::SeqCst)
    }

    /// True while the recorder is running.
    pub fn is_listening(&self) -> bool {
        self.inner.listening.load(Ordering::SeqCst)
    }

    /// Starts listening. Safe to call repeatedly: a second call begins a new cycle.
    pub fn start(&self) {
        let inner = self.inner.clone();
        if (inner.deps.stt_command)().trim().is_empty() {
            self.report(Failure::NoCommand);
            return;
        }
        inner.wants.store(true, Ordering::SeqCst);
        let token = inner.token.fetch_add(1, Ordering::SeqCst) + 1;
        let me = self.clone();
        let handle = std::thread::Builder::new().name("skydive-voice".into()).spawn(move || me.work(token)).ok();
        let old = std::mem::replace(&mut *self.worker.lock().unwrap_or_else(|e| e.into_inner()), handle);
        drop(old); // detached: the old cycle sees the new token and ends
    }

    /// Stops listening; late results of the cycle that just ended are dropped.
    pub fn stop(&self) {
        self.inner.wants.store(false, Ordering::SeqCst);
        self.inner.token.fetch_add(1, Ordering::SeqCst);
    }

    /// Stops and waits for the worker (tests and shutdown).
    pub fn stop_and_join(&self) {
        self.stop();
        let h = self.worker.lock().unwrap_or_else(|e| e.into_inner()).take();
        if let Some(h) = h {
            let _ = h.join();
        }
    }

    fn alive(&self, token: u64) -> bool {
        self.inner.wants.load(Ordering::SeqCst) && self.inner.token.load(Ordering::SeqCst) == token
    }

    fn report(&self, f: Failure) {
        eprintln!("skydive: {}", f.panel_message());
        self.inner.wants.store(false, Ordering::SeqCst);
        self.inner.listening.store(false, Ordering::SeqCst);
        (self.inner.on_failure)(f);
    }

    fn tmp_wav(&self) -> PathBuf {
        let n = self.inner.seq.fetch_add(1, Ordering::SeqCst);
        std::env::temp_dir().join(format!("skydive-voice-{}-{}.wav", std::process::id(), n))
    }

    fn work(&self, token: u64) {
        let mut guard = VoiceGuard::default();
        while self.alive(token) {
            let started = Instant::now();
            let mut src = match (self.inner.deps.open_source)() {
                Ok(s) => s,
                Err(e) => {
                    if self.alive(token) {
                        self.report(Failure::NoRecorder(e));
                    }
                    return;
                }
            };
            self.inner.listening.store(true, Ordering::SeqCst);
            let mut seg = Segmenter::new(self.inner.deps.threshold);
            let mut failure: Option<String> = None;
            let mut got_phrase = false;
            while self.alive(token) {
                match src.read_chunk() {
                    Ok(Some(chunk)) => {
                        if let Some(utt) = seg.push(&chunk) {
                            match self.transcribe(&utt) {
                                Ok(phrase) if !phrase.is_empty() => {
                                    got_phrase = true;
                                    // Only a final result steers the run; a stop() that raced the
                                    // recognizer drops it.
                                    if self.alive(token) {
                                        (self.inner.on_steering)(phrase, token);
                                    }
                                }
                                Ok(_) => {}
                                Err(e) => {
                                    failure = Some(e);
                                    break;
                                }
                            }
                        }
                    }
                    Ok(None) => {
                        failure = Some("the audio recorder ended".into());
                        break;
                    }
                    Err(e) => {
                        failure = Some(e);
                        break;
                    }
                }
            }
            src.close();
            self.inner.listening.store(false, Ordering::SeqCst);
            if !self.alive(token) {
                return;
            }
            if let Some(f) = &failure {
                (self.inner.deps.log)(&format!("VOICE recognition ended: {f}"));
            }
            match guard.ended(failure.is_some(), got_phrase, started.elapsed()) {
                GuardVerdict::GiveUp => {
                    self.report(Failure::GaveUp(failure.unwrap_or_default()));
                    return;
                }
                GuardVerdict::Continue => {
                    if failure.is_some() {
                        std::thread::sleep(Duration::from_millis(300));
                    }
                }
            }
        }
    }

    fn transcribe(&self, utterance: &[i16]) -> Result<String, String> {
        let path = self.tmp_wav();
        std::fs::write(&path, wav_bytes(utterance, SAMPLE_RATE)).map_err(|e| format!("could not write the recording: {e}"))?;
        let cmd = (self.inner.deps.stt_command)();
        let r = (self.inner.deps.transcribe)(cmd.trim(), &path);
        let _ = std::fs::remove_file(&path);
        r
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    use std::sync::mpsc;

    fn loud() -> Vec<i16> {
        (0..CHUNK).map(|i| if i % 2 == 0 { 8000 } else { -8000 }).collect()
    }
    fn quiet() -> Vec<i16> {
        vec![0; CHUNK]
    }

    struct Script {
        chunks: VecDeque<Vec<i16>>,
        then_block: bool,
    }
    impl AudioSource for Script {
        fn read_chunk(&mut self) -> Result<Option<Vec<i16>>, String> {
            match self.chunks.pop_front() {
                Some(c) => Ok(Some(c)),
                None if self.then_block => {
                    std::thread::sleep(Duration::from_millis(20));
                    Ok(Some(quiet()))
                }
                None => Ok(None),
            }
        }
    }

    fn utterance_chunks() -> Vec<Vec<i16>> {
        let mut v = vec![quiet(), quiet()];
        v.extend((0..5).map(|_| loud()));
        v.extend((0..9).map(|_| quiet()));
        v
    }

    #[test]
    fn rms_levels() {
        assert_eq!(rms(&[]), 0.0);
        assert_eq!(rms(&quiet()), 0.0);
        assert!((rms(&loud()) - 8000.0).abs() < 1.0);
    }

    #[test]
    fn segmenter_finds_one_utterance_with_preroll() {
        let mut s = Segmenter::new(600.0);
        let mut got = Vec::new();
        for c in utterance_chunks() {
            if let Some(u) = s.push(&c) {
                got.push(u);
            }
        }
        assert_eq!(got.len(), 1);
        // 2 pre-roll + 5 loud + 8 quiet to end
        assert_eq!(got[0].len(), (2 + 5 + 8) * CHUNK);
    }

    #[test]
    fn segmenter_drops_short_blips_and_caps_length() {
        let mut s = Segmenter::new(600.0);
        let mut out = 0;
        for c in [loud(), loud()].into_iter().chain((0..10).map(|_| quiet())) {
            out += s.push(&c).is_some() as usize;
        }
        assert_eq!(out, 0, "0.2 s blip is noise");
        let mut s = Segmenter::new(600.0);
        let mut ended = 0;
        for _ in 0..160 {
            ended += s.push(&loud()).is_some() as usize;
        }
        assert_eq!(ended, 1, "15 s cap ends a never-pausing speaker");
    }

    #[test]
    fn wav_header_is_valid() {
        let w = wav_bytes(&[1, -1, 2], 16_000);
        assert_eq!(&w[0..4], b"RIFF");
        assert_eq!(&w[8..16], b"WAVEfmt ");
        assert_eq!(u32::from_le_bytes(w[40..44].try_into().unwrap()), 6);
        assert_eq!(w.len(), 44 + 6);
    }

    #[test]
    fn stt_line_substitutes_or_appends() {
        let p = Path::new("/tmp/a b'c.wav");
        assert_eq!(stt_line("whisper {wav} --x", p), "whisper '/tmp/a b'\\''c.wav' --x");
        assert_eq!(stt_line("whisper", p), "whisper '/tmp/a b'\\''c.wav'");
    }

    #[test]
    fn run_stt_with_a_fake_command() {
        let dir = std::env::temp_dir().join(format!("skydive-stt-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let wav = dir.join("x.wav");
        std::fs::write(&wav, b"data").unwrap();
        assert_eq!(run_stt("echo '  hello there ' #", &wav, Duration::from_secs(5)).unwrap(), "hello there");
        assert_eq!(run_stt("basename", &wav, Duration::from_secs(5)).unwrap(), "x.wav");
        assert!(run_stt("sh -c 'echo boom >&2; exit 3' #", &wav, Duration::from_secs(5)).unwrap_err().contains("exited with 3: boom"));
        assert!(run_stt("sleep 5 #", &wav, Duration::from_millis(100)).unwrap_err().contains("timed out"));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn guard_gives_up_after_three_quick_failures() {
        let mut g = VoiceGuard::default();
        let quick = Duration::from_millis(100);
        assert_eq!(g.ended(true, false, quick), GuardVerdict::Continue);
        assert_eq!(g.ended(true, false, quick), GuardVerdict::Continue);
        assert_eq!(g.ended(true, false, quick), GuardVerdict::GiveUp);
        assert_eq!(g.ended(true, false, quick), GuardVerdict::Continue, "counter was reset");
    }

    #[test]
    fn guard_resets_on_slow_failure_or_phrase() {
        let mut g = VoiceGuard::default();
        let quick = Duration::from_millis(100);
        g.ended(true, false, quick);
        g.ended(true, false, quick);
        assert_eq!(g.ended(true, false, Duration::from_secs(5)), GuardVerdict::Continue);
        g.ended(true, false, quick);
        g.ended(true, false, quick);
        assert_eq!(g.ended(false, true, quick), GuardVerdict::Continue);
        g.ended(true, false, quick);
        assert_eq!(g.ended(true, false, quick), GuardVerdict::Continue, "only two since the phrase");
    }

    #[test]
    fn recorder_command_prefers_arecord() {
        let (p, a) = ProcessSource::command_for(&|c| c == "arecord" || c == "parec").unwrap();
        assert_eq!(p, "arecord");
        assert!(a.contains(&"S16_LE".to_string()));
        assert_eq!(ProcessSource::command_for(&|c| c == "parec").unwrap().0, "parec");
        assert!(ProcessSource::command_for(&|_| false).is_none());
    }

    fn deps(stt: &str, source: Arc<dyn Fn() -> Result<Box<dyn AudioSource>, String> + Send + Sync>) -> VoiceDeps {
        let cmd = stt.to_string();
        VoiceDeps {
            stt_command: Arc::new(move || cmd.clone()),
            open_source: source,
            // the fake STT command: really runs `sh`, so the shell path is covered
            transcribe: Arc::new(|c, p| run_stt(c, p, Duration::from_secs(5))),
            threshold: 600.0,
            log: Arc::new(|_| {}),
        }
    }

    #[test]
    fn empty_command_reports_and_never_listens() {
        let (tx, rx) = mpsc::channel();
        let v = Voice::new(deps("  ", Arc::new(|| Err("unused".into()))), Box::new(|_, _| panic!("no steering")), Box::new(move |f| tx.send(f).unwrap()));
        v.start();
        let f = rx.recv_timeout(Duration::from_secs(1)).unwrap();
        assert_eq!(f, Failure::NoCommand);
        assert!(f.panel_message().contains("Voice needs a speech-to-text command in Settings"));
        assert!(!v.is_listening());
    }

    #[test]
    fn missing_recorder_reports() {
        let (tx, rx) = mpsc::channel();
        let v = Voice::new(deps("echo x", Arc::new(|| Err("neither is installed".into()))), Box::new(|_, _| {}), Box::new(move |f| tx.send(f).unwrap()));
        v.start();
        assert!(matches!(rx.recv_timeout(Duration::from_secs(2)).unwrap(), Failure::NoRecorder(_)));
    }

    #[test]
    fn a_finished_phrase_reaches_steering_with_the_token() {
        let (tx, rx) = mpsc::channel();
        let src: Arc<dyn Fn() -> Result<Box<dyn AudioSource>, String> + Send + Sync> =
            Arc::new(|| Ok(Box::new(Script { chunks: utterance_chunks().into(), then_block: true })));
        let v = Voice::new(deps("echo open the calculator #", src), Box::new(move |p, t| tx.send((p, t)).unwrap()), Box::new(|f| panic!("{f:?}")));
        v.start();
        let (phrase, token) = rx.recv_timeout(Duration::from_secs(5)).unwrap();
        assert_eq!(phrase, "open the calculator");
        assert_eq!(token, v.generation_token());
        v.stop_and_join();
        assert!(!v.is_listening());
    }

    #[test]
    fn stop_bumps_the_token_so_late_phrases_are_stale() {
        let v = Voice::new(deps("echo x", Arc::new(|| Err("none".into()))), Box::new(|_, _| {}), Box::new(|_| {}));
        let t0 = v.generation_token();
        v.stop();
        assert_ne!(v.generation_token(), t0);
    }

    #[test]
    fn failing_recognizer_gives_up_after_three_quick_failures() {
        let (tx, rx) = mpsc::channel();
        let src: Arc<dyn Fn() -> Result<Box<dyn AudioSource>, String> + Send + Sync> =
            Arc::new(|| Ok(Box::new(Script { chunks: utterance_chunks().into(), then_block: true })));
        let v = Voice::new(deps("false #", src), Box::new(|_, _| panic!("no phrase")), Box::new(move |f| tx.send(f).unwrap()));
        v.start();
        let f = rx.recv_timeout(Duration::from_secs(15)).unwrap();
        assert!(matches!(f, Failure::GaveUp(ref m) if m.contains("exited with 1")), "{f:?}");
        assert!(!v.is_listening());
    }
}
