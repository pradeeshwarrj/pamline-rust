//! BirdNET on recordings, step for step as the `birdnet` Python package 0.2.16
//! does it for pamflow's `pam_birdnet_predict.py` (custom classifier, TFLite):
//!
//! - segments of `round(3·sr)` samples every `round(3·sr) − round(overlap·sr)`
//!   samples while the start is inside the file (`get_segments_with_overlap`);
//! - each resampled to 48 kHz with `scipy.signal.resample` when needed, then
//!   padded with zeros to 3 s (`fillup_with_silence`);
//! - a 5th-order Butterworth band filter when the limits differ from the
//!   model's 0–15,000 Hz (`bandpass_signal`);
//! - the model's logits through birdnet's sigmoid, species below the threshold
//!   dropped, the best `top_k` kept (`prediction_worker`);
//! - rows ordered by segment, then confidence (`to_structured_array`), with the
//!   times in float32 and the file length in float16 for batches of short files;
//! - written with 3 (times) and 6 (confidence) decimals and read back by R.

use crate::audio_read::Audio;
use crate::tflite::{Interpreter, SEGMENT};
use realfft::num_complex::Complex32;
use realfft::RealFftPlanner;
use std::path::Path;

pub const SR: u32 = 48_000;
pub const SEGMENT_S: f64 = 3.0;
/// The model's own band limits (BirdNET v2.4).
pub const SIG_FMIN: i64 = 0;
pub const SIG_FMAX: i64 = 15_000;

/// What the run asks for (`pam_birdnet_py_args`).
#[derive(Clone, Debug)]
pub struct Settings {
    pub min_confidence: f64,
    pub overlap_s: f64,
    pub fmin: i64,
    pub fmax: i64,
    pub top_k: Option<usize>,
    pub sensitivity: f64,
}

/// birdnet's labels: the file stripped, split into lines, repeated lines dropped.
pub fn read_labels(path: &Path) -> Result<Vec<String>, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let text = String::from_utf8_lossy(&bytes);
    let mut out: Vec<String> = Vec::new();
    for line in text.trim().split('\n').map(|l| l.strip_suffix('\r').unwrap_or(l)) {
        if !out.iter().any(|x| x == line) {
            out.push(line.to_string());
        }
    }
    Ok(out)
}

/// Python's `round()` (ties to even).
fn py_round(x: f64) -> i64 {
    x.round_ties_even() as i64
}

/// `scipy.signal.resample(x, num)` on float32 (rfft, keep the shared bins,
/// halve or double the unpaired one, scale, irfft).
pub fn resample(x: &[f32], num: usize, planner: &mut RealFftPlanner<f32>) -> Vec<f32> {
    let n = x.len();
    if n == num || n == 0 {
        return x.to_vec();
    }
    let fwd = planner.plan_fft_forward(n);
    let mut input = x.to_vec();
    let mut spec = fwd.make_output_vec();
    let _ = fwd.process(&mut input, &mut spec);
    let m = n.min(num);
    let m2 = m / 2 + 1;
    let inv = planner.plan_fft_inverse(num);
    let mut y = inv.make_input_vec();
    y[..m2].copy_from_slice(&spec[..m2]);
    if m.is_multiple_of(2) {
        y[m / 2] *= if num < n { 2.0 } else { 0.5 };
    }
    let s_fac = (n as f64 / num as f64) as f32;
    for v in y.iter_mut() {
        *v = Complex32::new(v.re / s_fac, v.im / s_fac);
    }
    // pocketfft ignores these imaginary parts
    y[0].im = 0.0;
    if num.is_multiple_of(2) {
        let last = y.len() - 1;
        y[last].im = 0.0;
    }
    let mut out = inv.make_output_vec();
    let _ = inv.process(&mut y, &mut out);
    let fct = 1.0 / num as f32;
    for v in out.iter_mut() {
        *v *= fct;
    }
    out
}

// ---- Butterworth (scipy.signal.butter, output="ba") and lfilter -------------------------------

#[derive(Clone, Copy, Debug, PartialEq)]
struct C64 {
    re: f64,
    im: f64,
}

impl C64 {
    fn new(re: f64, im: f64) -> Self {
        C64 { re, im }
    }
    fn add(self, o: C64) -> C64 {
        C64::new(self.re + o.re, self.im + o.im)
    }
    fn sub(self, o: C64) -> C64 {
        C64::new(self.re - o.re, self.im - o.im)
    }
    fn mul(self, o: C64) -> C64 {
        C64::new(self.re * o.re - self.im * o.im, self.re * o.im + self.im * o.re)
    }
    fn scale(self, k: f64) -> C64 {
        C64::new(self.re * k, self.im * k)
    }
    fn div(self, o: C64) -> C64 {
        // numpy's complex division (Smith's method)
        if o.re.abs() >= o.im.abs() {
            let r = o.im / o.re;
            let d = o.re + o.im * r;
            C64::new((self.re + self.im * r) / d, (self.im - self.re * r) / d)
        } else {
            let r = o.re / o.im;
            let d = o.re * r + o.im;
            C64::new((self.re * r + self.im) / d, (self.im * r - self.re) / d)
        }
    }
    fn sqrt(self) -> C64 {
        // principal square root, as numpy
        let m = (self.re * self.re + self.im * self.im).sqrt();
        let re = ((m + self.re) / 2.0).sqrt();
        let im = ((m - self.re) / 2.0).sqrt().copysign(self.im);
        C64::new(re, im)
    }
}

/// `np.poly(roots)`: coefficients of the product of (x − r), real part.
fn poly(roots: &[C64]) -> Vec<f64> {
    let mut a = vec![C64::new(1.0, 0.0)];
    for r in roots {
        let mut next = vec![C64::new(0.0, 0.0); a.len() + 1];
        for (i, c) in a.iter().enumerate() {
            next[i] = next[i].add(*c);
            next[i + 1] = next[i + 1].sub(c.mul(*r));
        }
        a = next;
    }
    a.iter().map(|c| c.re).collect()
}

fn prod(v: &[C64]) -> C64 {
    v.iter().fold(C64::new(1.0, 0.0), |a, b| a.mul(*b))
}

enum Band {
    High(f64),
    Low(f64),
    Pass(f64, f64),
}

/// `scipy.signal.butter(5, Wn, btype)` as (b, a), `Wn` relative to Nyquist.
fn butter(band: Band) -> (Vec<f64>, Vec<f64>) {
    const N: i64 = 5;
    // buttap
    let p: Vec<C64> = (0..N)
        .map(|i| {
            let m = (-N + 1 + 2 * i) as f64;
            let ang = std::f64::consts::PI * m / (2 * N) as f64;
            // -exp(1j*ang)
            C64::new(-ang.cos(), -ang.sin())
        })
        .collect();
    let fs = 2.0;
    let warp = |w: f64| 2.0 * fs * (std::f64::consts::PI * w / fs).tan();
    let (z, p, k): (Vec<C64>, Vec<C64>, f64) = match band {
        Band::Low(w) => {
            let wo = warp(w);
            (Vec::new(), p.iter().map(|x| x.scale(wo)).collect(), wo.powi(N as i32))
        }
        Band::High(w) => {
            let wo = warp(w);
            let p_hp: Vec<C64> = p.iter().map(|x| C64::new(wo, 0.0).div(*x)).collect();
            // k * real(prod(-z) / prod(-p)), no zeros
            let neg_p: Vec<C64> = p.iter().map(|x| x.scale(-1.0)).collect();
            let k = C64::new(1.0, 0.0).div(prod(&neg_p)).re;
            (vec![C64::new(0.0, 0.0); N as usize], p_hp, k)
        }
        Band::Pass(lo, hi) => {
            let (w1, w2) = (warp(lo), warp(hi));
            let bw = w2 - w1;
            let wo = (w1 * w2).sqrt();
            let p_lp: Vec<C64> = p.iter().map(|x| x.scale(bw / 2.0)).collect();
            let wo2 = C64::new(wo * wo, 0.0);
            let mut p_bp: Vec<C64> = p_lp.iter().map(|x| x.add(x.mul(*x).sub(wo2).sqrt())).collect();
            p_bp.extend(p_lp.iter().map(|x| x.sub(x.mul(*x).sub(wo2).sqrt())));
            (vec![C64::new(0.0, 0.0); N as usize], p_bp, bw.powi(N as i32))
        }
    };
    // bilinear_zpk
    let fs2 = C64::new(2.0 * fs, 0.0);
    let mut z_z: Vec<C64> = z.iter().map(|x| fs2.add(*x).div(fs2.sub(*x))).collect();
    let p_z: Vec<C64> = p.iter().map(|x| fs2.add(*x).div(fs2.sub(*x))).collect();
    z_z.extend(std::iter::repeat_n(C64::new(-1.0, 0.0), p.len() - z.len()));
    let fz: Vec<C64> = z.iter().map(|x| fs2.sub(*x)).collect();
    let fp: Vec<C64> = p.iter().map(|x| fs2.sub(*x)).collect();
    let k_z = k * prod(&fz).div(prod(&fp)).re;
    let b: Vec<f64> = poly(&z_z).iter().map(|c| c * k_z).collect();
    (b, poly(&p_z))
}

/// `scipy.signal.lfilter(b, a, x)` (direct form II transposed), in float64.
fn lfilter(b: &[f64], a: &[f64], x: &[f32]) -> Vec<f32> {
    let a0 = a[0];
    let b: Vec<f64> = b.iter().map(|v| v / a0).collect();
    let a: Vec<f64> = a.iter().map(|v| v / a0).collect();
    let n = b.len().max(a.len());
    let (mut b2, mut a2) = (b.clone(), a.clone());
    b2.resize(n, 0.0);
    a2.resize(n, 0.0);
    let mut z = vec![0f64; n - 1];
    let mut out = Vec::with_capacity(x.len());
    for &xn in x {
        let xn = xn as f64;
        let yn = if n > 1 { z[0] + b2[0] * xn } else { b2[0] * xn };
        for i in 0..n.saturating_sub(2) {
            z[i] = z[i + 1] + xn * b2[i + 1] - yn * a2[i + 1];
        }
        if n > 1 {
            z[n - 2] = xn * b2[n - 1] - yn * a2[n - 1];
        }
        out.push(yn as f32);
    }
    out
}

/// birdnet's `bandpass_signal` at 48 kHz (nothing when the limits are the model's).
pub struct BandFilter {
    ba: Option<(Vec<f64>, Vec<f64>)>,
}

impl BandFilter {
    pub fn new(fmin: i64, fmax: i64) -> BandFilter {
        let nyq = (SR / 2) as f64;
        let ba = if fmin > SIG_FMIN && fmax == SIG_FMAX {
            Some(butter(Band::High(fmin as f64 / nyq)))
        } else if fmin == SIG_FMIN && fmax < SIG_FMAX {
            Some(butter(Band::Low(fmax as f64 / nyq)))
        } else if fmin > SIG_FMIN && fmax < SIG_FMAX {
            Some(butter(Band::Pass(fmin as f64 / nyq, fmax as f64 / nyq)))
        } else {
            None
        };
        BandFilter { ba }
    }

    pub fn apply(&self, x: &[f32]) -> Option<Vec<f32>> {
        self.ba.as_ref().map(|(b, a)| lfilter(b, a, x))
    }
}

/// birdnet's `flat_sigmoid_logaddexp_fast(x, sensitivity=-1, bias=sensitivity)` in float32.
pub fn confidence(logit: f32, sensitivity: f64) -> f32 {
    let bias = ((sensitivity - 1.0) * 10.0) as f32;
    let y = -(logit + bias).clamp(-15.0, 15.0);
    let e = (-y.abs()).exp();
    let one_plus = 1.0 + e;
    if y >= 0.0 {
        e / one_plus
    } else {
        1.0 / one_plus
    }
}

/// One detection of one file: segment, species index, confidence.
#[derive(Clone, Debug, PartialEq)]
pub struct Hit {
    pub segment: usize,
    pub species: usize,
    pub confidence: f32,
}

/// What BirdNET made of one file.
#[derive(Debug, Default)]
pub struct FileOut {
    pub ok: bool,
    pub message: String,
    /// frames / sample rate (birdnet's file duration)
    pub duration_s: f64,
    pub hits: Vec<Hit>,
}

pub const MSG_UNSUPPORTED: &str = "file missing or not a supported audio format";
pub const MSG_UNREADABLE: &str = "audio could not be processed (unreadable or corrupt)";

/// The model inputs of one file, in order: `f(index, segment)`; `f` returns false to stop.
/// Err when the audio cannot be read.
pub fn for_each_segment(
    audio: &mut Audio,
    overlap_s: f64,
    segments: std::ops::Range<usize>,
    band: &BandFilter,
    planner: &mut RealFftPlanner<f32>,
    mut f: impl FnMut(usize, &[f32]) -> bool,
) -> Result<(), String> {
    let sr = audio.sample_rate;
    let (seg_len, hop) = segment_samples(sr, overlap_s);
    let (mut start, mut index) = (segments.start as u64 * hop, segments.start);
    while start < audio.frames && index < segments.end {
        let end = (start + seg_len).min(audio.frames);
        let mut seg = audio.read_mono(start, end)?;
        if sr != SR {
            let target = py_round(seg.len() as f64 / sr as f64 * SR as f64) as usize;
            seg = resample(&seg, target, planner);
        }
        seg.resize(SEGMENT, 0.0);
        if let Some(filtered) = band.apply(&seg) {
            seg = filtered;
        }
        if !f(index, &seg) {
            break;
        }
        start += hop;
        index += 1;
    }
    Ok(())
}

/// Segment length and hop in samples at `sr`.
fn segment_samples(sr: u32, overlap_s: f64) -> (u64, u64) {
    let seg_len = py_round(SEGMENT_S * sr as f64) as u64;
    let overlap = py_round(overlap_s * sr as f64) as u64;
    (seg_len, seg_len - overlap)
}

/// How many segments a file of `frames` samples at `sr` has.
pub fn n_segments(frames: u64, sr: u32, overlap_s: f64) -> usize {
    let (_, hop) = segment_samples(sr, overlap_s);
    frames.div_ceil(hop) as usize
}

/// Run the model on one file, or on the segments `segments` of it.
pub fn analyze_file(
    path: &Path,
    segments: std::ops::Range<usize>,
    s: &Settings,
    interp: &mut Interpreter,
    band: &BandFilter,
    planner: &mut RealFftPlanner<f32>,
    stop: &dyn Fn() -> bool,
) -> FileOut {
    if !crate::audio_read::is_supported(path) {
        return FileOut { ok: false, message: MSG_UNSUPPORTED.into(), ..Default::default() };
    }
    let mut audio = match Audio::open(path) {
        Ok(a) => a,
        Err(_) => return FileOut { ok: false, message: MSG_UNREADABLE.into(), ..Default::default() },
    };
    let duration_s = audio.frames as f64 / audio.sample_rate as f64;
    let thr = s.min_confidence as f32;
    let mut hits = Vec::new();
    let (mut logits, mut valid): (Vec<f32>, Vec<(usize, f32)>) = (Vec::new(), Vec::new());
    let mut failed: Option<String> = None;
    let read = for_each_segment(&mut audio, s.overlap_s, segments, band, planner, |index, seg| {
        if stop() {
            failed = Some("stopped".into());
            return false;
        }
        if interp.run(seg, &mut logits).is_err() {
            failed = Some(MSG_UNREADABLE.into());
            return false;
        }
        valid.clear();
        for (i, l) in logits.iter().enumerate() {
            let c = confidence(*l, s.sensitivity);
            // birdnet drops `c < threshold` (a NaN is kept as it compares false)
            if c.partial_cmp(&thr) != Some(std::cmp::Ordering::Less) {
                valid.push((i, c));
            }
        }
        // best first; ties by species index (birdnet's order for ties is arbitrary)
        valid.sort_by(|a, b| b.1.total_cmp(&a.1).then(a.0.cmp(&b.0)));
        if let Some(k) = s.top_k {
            valid.truncate(k);
        }
        hits.extend(valid.iter().map(|&(species, confidence)| Hit { segment: index, species, confidence }));
        true
    });
    if read.is_err() {
        failed = Some(MSG_UNREADABLE.into());
    }
    match failed {
        Some(message) => FileOut { ok: false, message, duration_s, hits: Vec::new() },
        None => FileOut { ok: true, message: String::new(), duration_s, hits },
    }
}

/// The float dtype birdnet keeps the batch's file durations in (by the longest file).
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DurType {
    F16,
    F32,
    F64,
}

pub fn duration_type(durations: &[f64]) -> DurType {
    let max = durations.iter().copied().fold(f64::NEG_INFINITY, f64::max);
    if max <= 2048.0 {
        DurType::F16
    } else if max <= 16_777_216.0 {
        DurType::F32
    } else {
        DurType::F64
    }
}

fn dur_as_f32(d: f64, t: DurType) -> f32 {
    match t {
        DurType::F16 => half::f16::from_f64(d).to_f32(),
        _ => d as f32,
    }
}

/// The dtype numpy gives a value that has to be held losslessly
/// (`get_lossless_float_dtype`).
fn lossless(v: f64) -> DurType {
    if half::f16::from_f64(v).to_f64() == v && v.abs() <= 2048.0 {
        DurType::F16
    } else if (v as f32) as f64 == v && v.abs() <= 16_777_216.0 {
        DurType::F32
    } else {
        DurType::F64
    }
}

fn round_to(v: f64, t: DurType) -> f64 {
    match t {
        DurType::F16 => half::f16::from_f64(v).to_f64(),
        DurType::F32 => v as f32 as f64,
        DurType::F64 => v,
    }
}

/// Start and end (seconds, float32) of segment `k`, as `to_structured_array` computes them.
pub struct Timing {
    hop: f64,
    hop_t: DurType,
}

impl Timing {
    pub fn new(overlap_s: f64) -> Timing {
        // segment (3.0, float16) − overlap (its lossless dtype), times speed 1 (float16)
        let hop_t = lossless(overlap_s);
        let hop = round_to(SEGMENT_S - overlap_s, hop_t);
        Timing { hop, hop_t }
    }

    pub fn start(&self, k: usize) -> f32 {
        match self.hop_t {
            // float32 array times a float16/float32 scalar: float32
            DurType::F16 | DurType::F32 => k as f32 * self.hop as f32,
            // times a float64 scalar: float64, stored as float32
            DurType::F64 => (k as f64 * self.hop) as f32,
        }
    }

    pub fn end(&self, k: usize, duration_s: f64, dur_t: DurType) -> f32 {
        let s = self.start(k);
        let e = s + SEGMENT_S as f32;
        e.min(dur_as_f32(duration_s, dur_t))
    }
}

/// A value as R reads it back from the Python runner's CSV (`%.{d}f`).
pub fn csv_round(x: f32, decimals: usize) -> f64 {
    format!("{:.*}", decimals, x as f64).parse().unwrap_or(f64::NAN)
}

/// `species_name` split at the first `_` (pamflow's `pam_birdnet_normalise`).
pub fn split_label(label: &str) -> (String, Option<String>) {
    match label.split_once('_') {
        Some((sci, common)) => (sci.to_string(), Some(common.to_string())),
        None => (label.to_string(), None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn segments_and_times() {
        let t = Timing::new(0.0);
        assert_eq!(t.start(3), 9.0);
        // a 10.37 s file: float16 holds 10.3671875
        assert_eq!(t.end(3, 10.37, DurType::F16), 10.367_187_5);
        assert_eq!(t.end(3, 10.37, DurType::F32), 10.37_f32);
        let t = Timing::new(1.5);
        assert_eq!(t.start(5), 7.5);
        let t = Timing::new(0.3);
        assert_eq!(t.start(7), (7.0 * 2.7_f64) as f32);
        assert_eq!(py_round(2.5), 2);
        assert_eq!(py_round(3.5), 4);
    }

    #[test]
    fn sigmoid() {
        assert_eq!(confidence(0.0, 1.0), 0.5);
        assert!((confidence(2.0, 1.0) - 0.880_797_1).abs() < 1e-6);
        // clipped at 15
        assert_eq!(confidence(40.0, 1.0), confidence(15.0, 1.0));
        // sensitivity 1.5 adds 5 to the logit
        assert_eq!(confidence(-5.0, 1.5), 0.5);
    }

    #[test]
    fn labels_split() {
        assert_eq!(split_label("Otus bakkamoena_Collared Scops Owl"), ("Otus bakkamoena".into(), Some("Collared Scops Owl".into())));
        assert_eq!(split_label("Noise"), ("Noise".into(), None));
        assert_eq!(split_label("a_b_c"), ("a".into(), Some("b_c".into())));
    }

    #[test]
    fn resample_keeps_a_sine() {
        let mut planner = RealFftPlanner::new();
        let x: Vec<f32> = (0..3200).map(|i| (2.0 * std::f32::consts::PI * 440.0 * i as f32 / 32000.0).sin()).collect();
        let y = resample(&x, 4800, &mut planner);
        assert_eq!(y.len(), 4800);
        for (i, v) in y.iter().enumerate().skip(100).take(100) {
            let want = (2.0 * std::f64::consts::PI * 440.0 * i as f64 / 48000.0).sin() as f32;
            assert!((v - want).abs() < 1e-3, "{i}: {v} vs {want}");
        }
    }

    #[test]
    fn butterworth_like_scipy() {
        // scipy.signal.butter(5, Wn, btype) from the runtime's scipy 1.18.1
        let cases: [(Band, Vec<f64>, Vec<f64>); 3] = [
            (
                Band::High(0.1),
                vec![0.5999402042196302, -2.999701021098151, 5.999402042196302, -5.999402042196302, 2.999701021098151, -0.5999402042196302],
                vec![1.0, -3.984543119612337, 6.434867090275871, -5.25361517035227, 2.165132909724133, -0.35992824506355625],
            ),
            (
                Band::Low(0.5),
                vec![0.052786404500042045, 0.2639320225002102, 0.5278640450004204, 0.5278640450004204, 0.2639320225002102, 0.052786404500042045],
                vec![1.0, -4.163336342344337e-16, 0.6334368540005048, -1.318605337420283e-16, 0.0557280900008412, -3.093530431865843e-18],
            ),
            (
                Band::Pass(0.1, 0.5),
                vec![0.021939620688464175, 0.0, -0.10969810344232087, 0.0, 0.21939620688464173, 0.0, -0.21939620688464173, 0.0, 0.10969810344232087, 0.0, -0.021939620688464175],
                vec![1.0, -4.348593330280229, 8.85849680259554, -11.649724767105972, 11.342500867028832, -8.478854854459971, 4.784089601090752, -2.001473641493722, 0.6092811870831715, -0.12168236182863977, 0.011263512456565877],
            ),
        ];
        for (band, want_b, want_a) in cases {
            let (b, a) = butter(band);
            assert_eq!((b.len(), a.len()), (want_b.len(), want_a.len()));
            for (x, y) in b.iter().zip(&want_b).chain(a.iter().zip(&want_a)) {
                assert!((x - y).abs() < 1e-12, "{x} {y}");
            }
        }
    }
}
