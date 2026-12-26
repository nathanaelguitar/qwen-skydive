//! Pure (X11-free, ffmpeg-free) logic: luma grid, change detection, target box check, frame
//! scaling, ring buffer and clip frame planning. Everything here is unit tested.
use std::collections::VecDeque;
use std::time::{Duration, Instant};

/// Luma grid width (columns), as in the Swift recorder.
pub const GRID_W: usize = 160;
/// Luma grid height (rows).
pub const GRID_H: usize = 90;
/// Mean absolute luma difference (0..255) above which a click target counts as changed.
pub const TARGET_THRESHOLD: f64 = 12.0;
/// Half-width of the target box in grid columns (box is ±12 columns).
pub const TARGET_HALF_W: i64 = 12;
/// Half-height of the target box in grid rows (box is ±7 rows).
pub const TARGET_HALF_H: i64 = 7;

/// Luma of one BGR pixel (BT.601-ish integer approximation, 0..=255).
#[inline]
pub fn luma_bgr(b: u8, g: u8, r: u8) -> u8 {
    ((29 * b as u32 + 150 * g as u32 + 77 * r as u32) >> 8) as u8
}

/// Samples a 160x90 luma grid from a tightly packed BGR24 frame (`w*h*3` bytes).
/// Returns `None` for empty dimensions or a short buffer.
pub fn luma_grid(bgr: &[u8], w: usize, h: usize) -> Option<Vec<u8>> {
    if w == 0 || h == 0 || bgr.len() < w * h * 3 {
        return None;
    }
    let mut grid = vec![0u8; GRID_W * GRID_H];
    for gy in 0..GRID_H {
        let y = (gy * h / GRID_H).min(h - 1);
        for gx in 0..GRID_W {
            let x = (gx * w / GRID_W).min(w - 1);
            let i = (y * w + x) * 3;
            grid[gy * GRID_W + gx] = luma_bgr(bgr[i], bgr[i + 1], bgr[i + 2]);
        }
    }
    Some(grid)
}

/// Mean absolute difference between two equally sized grids; `None` if sizes differ or are empty.
pub fn mean_abs_diff(a: &[u8], b: &[u8]) -> Option<f64> {
    if a.len() != b.len() || a.is_empty() {
        return None;
    }
    let total: u64 = a.iter().zip(b).map(|(x, y)| (*x as i32 - *y as i32).unsigned_abs() as u64).sum();
    Some(total as f64 / a.len() as f64)
}

/// True when the whole-grid mean absolute difference exceeds `threshold`.
pub fn is_significant(previous: &[u8], current: &[u8], threshold: f64) -> bool {
    mean_abs_diff(previous, current).map_or(false, |m| m > threshold)
}

/// Whether the ±12 col × ±7 row box around a 0..1000 point differs between two grids by more
/// than [`TARGET_THRESHOLD`]. Non-finite input -> false; input is clamped to 0..=1000; grids of
/// the wrong size -> true (cannot prove unchanged).
pub fn target_box_changed(before: &[u8], now: &[u8], x: f64, y: f64) -> bool {
    if !x.is_finite() || !y.is_finite() {
        return false;
    }
    let (px, py) = (x.clamp(0.0, 1000.0), y.clamp(0.0, 1000.0));
    if before.len() != now.len() || now.len() != GRID_W * GRID_H {
        return true;
    }
    let cx = (px / 1000.0 * GRID_W as f64).round() as i64;
    let cy = (py / 1000.0 * GRID_H as f64).round() as i64;
    let x0 = (cx - TARGET_HALF_W).max(0);
    let x1 = (cx + TARGET_HALF_W).min(GRID_W as i64 - 1);
    let y0 = (cy - TARGET_HALF_H).max(0);
    let y1 = (cy + TARGET_HALF_H).min(GRID_H as i64 - 1);
    if x0 > x1 || y0 > y1 {
        return false;
    }
    let (mut total, mut count) = (0u64, 0u64);
    for yy in y0..=y1 {
        for xx in x0..=x1 {
            let i = yy as usize * GRID_W + xx as usize;
            total += (now[i] as i32 - before[i] as i32).unsigned_abs() as u64;
            count += 1;
        }
    }
    total as f64 / count.max(1) as f64 > TARGET_THRESHOLD
}

/// Converts a BGRX (4 bytes/pixel, row stride `sw*4`) image to BGR24 at `dw`x`dh`, stretching
/// (never letterboxing: the model's 0..1000 grid maps onto the whole display). Downscaling
/// averages up to 4x4 samples per output pixel.
pub fn scale_bgrx_to_bgr(src: &[u8], sw: usize, sh: usize, dw: usize, dh: usize) -> Option<Vec<u8>> {
    if sw == 0 || sh == 0 || dw == 0 || dh == 0 || src.len() < sw * sh * 4 {
        return None;
    }
    let mut out = vec![0u8; dw * dh * 3];
    if sw == dw && sh == dh {
        for (i, px) in src.chunks_exact(4).take(dw * dh).enumerate() {
            out[i * 3..i * 3 + 3].copy_from_slice(&px[..3]);
        }
        return Some(out);
    }
    // Per-column sample positions, computed once.
    let cols: Vec<(usize, usize, usize)> = (0..dw)
        .map(|dx| {
            let x0 = dx * sw / dw;
            let x1 = ((dx + 1) * sw / dw).max(x0 + 1).min(sw);
            (x0, x1 - x0, (x1 - x0).min(4))
        })
        .collect();
    for dy in 0..dh {
        let y0 = dy * sh / dh;
        let y1 = ((dy + 1) * sh / dh).max(y0 + 1).min(sh);
        let span_y = y1 - y0;
        let ny = span_y.min(4);
        for (dx, &(x0, span_x, nx)) in cols.iter().enumerate() {
            let (mut sb, mut sg, mut sr) = (0u32, 0u32, 0u32);
            for ky in 0..ny {
                let y = y0 + ky * span_y / ny;
                for kx in 0..nx {
                    let x = x0 + kx * span_x / nx;
                    let i = (y * sw + x) * 4;
                    sb += src[i] as u32;
                    sg += src[i + 1] as u32;
                    sr += src[i + 2] as u32;
                }
            }
            let n = (ny * nx) as u32;
            let o = (dy * dw + dx) * 3;
            out[o] = (sb / n) as u8;
            out[o + 1] = (sg / n) as u8;
            out[o + 2] = (sr / n) as u8;
        }
    }
    Some(out)
}

/// Rounds a dimension down to an even number, at least 2 (H.264 4:2:0 needs even sizes).
pub fn even_dim(v: u32) -> u32 {
    (v & !1).max(2)
}

/// Bounded, time-stamped ring of the newest items, oldest first.
#[derive(Debug)]
pub struct Ring<T> {
    entries: VecDeque<(Instant, T)>,
    capacity: usize,
}

#[allow(dead_code)]
impl<T: Clone> Ring<T> {
    /// A ring that keeps at most `capacity` (min 1) items.
    pub fn new(capacity: usize) -> Self {
        Self { entries: VecDeque::new(), capacity: capacity.max(1) }
    }
    /// Appends an item, dropping the oldest beyond capacity.
    pub fn push(&mut self, at: Instant, item: T) {
        self.entries.push_back((at, item));
        while self.entries.len() > self.capacity {
            self.entries.pop_front();
        }
    }
    /// Items from the last `seconds`, oldest first, capped at the newest `max_frames`.
    pub fn snapshot(&self, seconds: f64, max_frames: usize, now: Instant) -> Vec<(Instant, T)> {
        let window = Duration::from_secs_f64(seconds.max(0.0));
        let cutoff = now.checked_sub(window);
        let v: Vec<_> = self.entries.iter().filter(|(t, _)| cutoff.map_or(true, |c| *t >= c)).cloned().collect();
        let skip = v.len().saturating_sub(max_frames);
        v.into_iter().skip(skip).collect()
    }
    /// The newest item.
    pub fn latest(&self) -> Option<(Instant, T)> {
        self.entries.back().cloned()
    }
    /// Removes everything.
    pub fn clear(&mut self) {
        self.entries.clear();
    }
    /// Number of stored items.
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    /// True when empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Chooses the frames of a clip with their offsets (seconds from the first frame). With fewer
/// than 2 real frames the last frame is repeated `max(2, round(clip_min*fps))` times at the
/// capture cadence (static screen still yields a clip). `None` if there is nothing at all.
pub fn plan_frames<T: Clone>(
    frames: Vec<(Instant, T)>,
    latest: Option<(Instant, T)>,
    clip_min_seconds: f64,
    fps: f64,
) -> Option<Vec<(f64, T)>> {
    let fps = if fps.is_finite() && fps > 0.0 { fps } else { 3.0 };
    if frames.len() >= 2 {
        let base = frames[0].0;
        return Some(frames.into_iter().map(|(t, f)| (t.saturating_duration_since(base).as_secs_f64(), f)).collect());
    }
    let (_, last) = frames.into_iter().last().or(latest)?;
    let n = ((clip_min_seconds * fps).round().max(0.0) as usize).max(2);
    Some((0..n).map(|i| (i as f64 / fps, last.clone())).collect())
}

/// Duration (seconds) and effective input frame rate of a planned clip: the span plus one frame.
pub fn clip_timing(offsets: &[f64], fps: f64) -> (f64, f64) {
    let fps = if fps.is_finite() && fps > 0.0 { fps } else { 3.0 };
    let span = offsets.last().copied().unwrap_or(0.0) - offsets.first().copied().unwrap_or(0.0);
    let duration = (span + 1.0 / fps).max(1.0 / fps);
    let rate = (offsets.len() as f64 / duration).clamp(1.0, 60.0);
    (duration, rate)
}

/// True when `last` (a frame/signal time) is more than `limit` seconds before `reference`.
/// Nothing ever seen counts as not stalled (the caller decides), matching Swift.
pub fn is_stalled(last: Option<Instant>, reference: Instant, limit_secs: f64) -> bool {
    match last {
        Some(l) => reference.saturating_duration_since(l).as_secs_f64() > limit_secs,
        None => false,
    }
}

/// A monitor as reported by RandR (reduced to what primary selection needs).
#[derive(Clone, Debug, PartialEq)]
pub struct MonitorLite {
    /// RandR output id of the first output (0 if none).
    pub id: u32,
    /// Flagged primary.
    pub primary: bool,
    /// Left edge.
    pub x: i32,
    /// Top edge.
    pub y: i32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

/// The primary monitor, else the first with a non-empty area.
pub fn pick_primary(monitors: &[MonitorLite]) -> Option<MonitorLite> {
    let ok = |m: &&MonitorLite| m.width > 0 && m.height > 0;
    monitors.iter().filter(ok).find(|m| m.primary).or_else(|| monitors.iter().find(ok)).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn flat(w: usize, h: usize, v: u8) -> Vec<u8> {
        vec![v; w * h * 3]
    }

    #[test]
    fn luma_of_gray_is_gray() {
        assert_eq!(luma_bgr(0, 0, 0), 0);
        assert!(luma_bgr(255, 255, 255) >= 254);
        assert_eq!(luma_bgr(100, 100, 100), ((29 * 100 + 150 * 100 + 77 * 100) >> 8) as u8);
    }

    #[test]
    fn grid_downsamples_and_rejects_bad_input() {
        let g = luma_grid(&flat(1280, 720, 200), 1280, 720).unwrap();
        assert_eq!(g.len(), GRID_W * GRID_H);
        assert!(g.iter().all(|v| *v >= 199));
        assert!(luma_grid(&[0; 10], 1280, 720).is_none());
        assert!(luma_grid(&[], 0, 0).is_none());
        // Tiny frame still works (indices clamp).
        assert_eq!(luma_grid(&flat(3, 2, 50), 3, 2).unwrap().len(), GRID_W * GRID_H);
    }

    #[test]
    fn grid_samples_expected_pixel() {
        let (w, h) = (320, 180);
        let mut f = flat(w, h, 0);
        // grid (10, 20) samples x=10*320/160=20, y=20*180/90=40
        let i = (40 * w + 20) * 3;
        f[i..i + 3].copy_from_slice(&[255, 255, 255]);
        let g = luma_grid(&f, w, h).unwrap();
        assert!(g[20 * GRID_W + 10] >= 254);
        assert_eq!(g[20 * GRID_W + 11], 0);
    }

    #[test]
    fn change_counting_uses_mean_threshold() {
        let a = vec![10u8; GRID_W * GRID_H];
        let mut b = a.clone();
        assert!(!is_significant(&a, &b, 6.0));
        for v in b.iter_mut().take(GRID_W * GRID_H / 2) {
            *v = 10 + 13; // mean diff 6.5
        }
        assert!(is_significant(&a, &b, 6.0));
        assert!(!is_significant(&a, &b, 6.5)); // not strictly greater
        assert!(!is_significant(&a, &a[..10], 6.0)); // size mismatch
        assert_eq!(mean_abs_diff(&[], &[]), None);
    }

    #[test]
    fn target_box_detects_local_change_only() {
        let a = vec![50u8; GRID_W * GRID_H];
        let mut b = a.clone();
        // change a block around grid (80,45) (= point 500,500)
        for y in 35..55 {
            for x in 65..95 {
                b[y * GRID_W + x] = 250;
            }
        }
        assert!(target_box_changed(&a, &b, 500.0, 500.0));
        assert!(!target_box_changed(&a, &b, 50.0, 50.0)); // far corner untouched
        assert!(!target_box_changed(&a, &a, 500.0, 500.0));
    }

    #[test]
    fn target_box_nan_inf_and_clamping() {
        let a = vec![0u8; GRID_W * GRID_H];
        let b = vec![255u8; GRID_W * GRID_H];
        assert!(!target_box_changed(&a, &b, f64::NAN, 5.0));
        assert!(!target_box_changed(&a, &b, 5.0, f64::INFINITY));
        assert!(!target_box_changed(&a, &b, f64::NEG_INFINITY, f64::NAN));
        // out of range inputs clamp to the corners and still see the change
        assert!(target_box_changed(&a, &b, -1e9, 1e9));
        assert!(target_box_changed(&a, &b, 1e9, -1e9));
        assert!(target_box_changed(&a, &b, 0.0, 0.0));
        assert!(target_box_changed(&a, &b, 1000.0, 1000.0));
        // wrong grid size cannot prove unchanged
        assert!(target_box_changed(&a[..10], &b[..10], 500.0, 500.0));
    }

    #[test]
    fn target_box_edge_is_inside_grid() {
        // change only at far bottom-right corner cell; point at (1000,1000) must see it
        let a = vec![0u8; GRID_W * GRID_H];
        let mut b = a.clone();
        for y in GRID_H - 8..GRID_H {
            for x in GRID_W - 13..GRID_W {
                b[y * GRID_W + x] = 255;
            }
        }
        assert!(target_box_changed(&a, &b, 1000.0, 1000.0));
        assert!(!target_box_changed(&a, &b, 0.0, 0.0));
    }

    #[test]
    fn scale_identity_and_down() {
        let mut src = vec![0u8; 4 * 4 * 4];
        for px in src.chunks_exact_mut(4) {
            px.copy_from_slice(&[10, 20, 30, 255]);
        }
        let same = scale_bgrx_to_bgr(&src, 4, 4, 4, 4).unwrap();
        assert_eq!(&same[..3], &[10, 20, 30]);
        let down = scale_bgrx_to_bgr(&src, 4, 4, 2, 2).unwrap();
        assert_eq!(down.len(), 12);
        assert!(down.chunks_exact(3).all(|p| p == [10, 20, 30]));
        // stretch up
        let up = scale_bgrx_to_bgr(&src, 4, 4, 8, 6).unwrap();
        assert_eq!(up.len(), 8 * 6 * 3);
        assert!(scale_bgrx_to_bgr(&src[..8], 4, 4, 2, 2).is_none());
        assert!(scale_bgrx_to_bgr(&src, 4, 4, 0, 2).is_none());
    }

    #[test]
    fn scale_averages_blocks() {
        // 2x1 source: black and white -> 1x1 average ~127
        let src = vec![0, 0, 0, 0, 254, 254, 254, 0];
        let out = scale_bgrx_to_bgr(&src, 2, 1, 1, 1).unwrap();
        assert_eq!(out, vec![127, 127, 127]);
    }

    #[test]
    fn even_dims() {
        assert_eq!(even_dim(1281), 1280);
        assert_eq!(even_dim(720), 720);
        assert_eq!(even_dim(0), 2);
        assert_eq!(even_dim(1), 2);
    }

    #[test]
    fn ring_caps_and_windows() {
        let t0 = Instant::now();
        let mut r: Ring<u32> = Ring::new(3);
        assert!(r.is_empty() && r.latest().is_none());
        for i in 0..5u32 {
            r.push(t0 + Duration::from_millis(i as u64 * 100), i);
        }
        assert_eq!(r.len(), 3);
        let now = t0 + Duration::from_millis(400);
        let all: Vec<u32> = r.snapshot(10.0, 10, now).into_iter().map(|e| e.1).collect();
        assert_eq!(all, vec![2, 3, 4]);
        let win: Vec<u32> = r.snapshot(0.15, 10, now).into_iter().map(|e| e.1).collect();
        assert_eq!(win, vec![3, 4]);
        let cap: Vec<u32> = r.snapshot(10.0, 2, now).into_iter().map(|e| e.1).collect();
        assert_eq!(cap, vec![3, 4]);
        assert_eq!(r.latest().unwrap().1, 4);
        r.clear();
        assert!(r.is_empty());
        // zero capacity is bumped to 1
        let mut z: Ring<u8> = Ring::new(0);
        z.push(t0, 1);
        z.push(t0, 2);
        assert_eq!(z.len(), 1);
    }

    #[test]
    fn plan_uses_real_frames_with_offsets() {
        let t0 = Instant::now();
        let f = vec![(t0, 'a'), (t0 + Duration::from_millis(330), 'b'), (t0 + Duration::from_millis(660), 'c')];
        let p = plan_frames(f, None, 1.0, 3.0).unwrap();
        assert_eq!(p.len(), 3);
        assert_eq!(p[0].0, 0.0);
        assert!((p[2].0 - 0.66).abs() < 1e-6);
    }

    #[test]
    fn plan_repeats_last_frame_when_static() {
        let t0 = Instant::now();
        let p = plan_frames(vec![(t0, 'x')], None, 1.0, 3.0).unwrap();
        assert_eq!(p.len(), 3);
        assert!(p.iter().all(|(_, c)| *c == 'x'));
        let p = plan_frames(vec![], Some((t0, 'y')), 0.0, 3.0).unwrap();
        assert_eq!(p.len(), 2); // never below 2
        assert!(plan_frames::<char>(vec![], None, 1.0, 3.0).is_none());
        // garbage fps falls back
        assert_eq!(plan_frames(vec![(t0, 1)], None, 1.0, f64::NAN).unwrap().len(), 3);
    }

    #[test]
    fn timing_spans_plus_one_frame() {
        let (d, r) = clip_timing(&[0.0, 0.33, 0.66], 3.0);
        assert!((d - (0.66 + 1.0 / 3.0)).abs() < 1e-9);
        assert!((r - 3.0 / d).abs() < 1e-9);
        let (d, r) = clip_timing(&[0.0], 3.0);
        assert!(d > 0.0 && r >= 1.0);
        let (_, r) = clip_timing(&[0.0, 0.0001], 3.0);
        assert!(r <= 60.0);
    }

    #[test]
    fn stall_detection() {
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(31);
        assert!(is_stalled(Some(t0), later, 30.0));
        assert!(!is_stalled(Some(t0), t0 + Duration::from_secs(29), 30.0));
        assert!(!is_stalled(None, later, 30.0));
        assert!(!is_stalled(Some(later), t0, 30.0)); // last after reference
    }

    #[test]
    fn primary_selection() {
        let m = |id, primary, w| MonitorLite { id, primary, x: 0, y: 0, width: w, height: 100 };
        assert_eq!(pick_primary(&[m(1, false, 10), m(2, true, 20)]).unwrap().id, 2);
        assert_eq!(pick_primary(&[m(1, false, 0), m(2, false, 20)]).unwrap().id, 2);
        assert!(pick_primary(&[m(1, true, 0)]).is_none());
        assert!(pick_primary(&[]).is_none());
    }
}
