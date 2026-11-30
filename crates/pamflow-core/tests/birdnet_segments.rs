//! The model inputs against birdnet's own (tools/compare/birdnet_ref.py).
//! Runs when PAMFLOW_BIRDNET_REF names the folder that script wrote.

use pamflow_core::audio_read::Audio;
use pamflow_core::birdnet::{for_each_segment, BandFilter};
use realfft::RealFftPlanner;
use std::path::PathBuf;

#[test]
fn birdnet_segments() {
    let Ok(dir) = std::env::var("PAMFLOW_BIRDNET_REF") else {
        eprintln!("PAMFLOW_BIRDNET_REF not set: skipped");
        return;
    };
    let dir = PathBuf::from(dir);
    let reference: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.join("ref.json")).unwrap()).unwrap();
    let mut planner = RealFftPlanner::new();
    let mut bad = 0;
    for (key, r) in reference.as_object().unwrap() {
        let clip = r["clip"].as_str().unwrap();
        let want: Vec<f32> = std::fs::read(dir.join(format!("{key}.f32")))
            .unwrap()
            .as_chunks::<4>()
            .0
            .iter()
            .map(|c| f32::from_le_bytes(*c))
            .collect();
        let n = r["n"].as_u64().unwrap() as usize;
        let band = BandFilter::new(r["fmin"].as_i64().unwrap(), r["fmax"].as_i64().unwrap());
        let mut audio = Audio::open(&dir.join(clip)).unwrap();
        let (mut got_n, mut worst, mut exact) = (0usize, 0f32, true);
        for_each_segment(&mut audio, r["overlap"].as_f64().unwrap(), 0..usize::MAX, &band, &mut planner, |i, seg| {
            got_n += 1;
            if let Some(w) = want.get(i * 144_000..(i + 1) * 144_000) {
                for (a, b) in seg.iter().zip(w) {
                    if a != b {
                        exact = false;
                        worst = worst.max((a - b).abs());
                    }
                }
            }
            true
        })
        .unwrap();
        let ok = got_n == n && worst < 1e-4;
        if !ok {
            bad += 1;
        }
        println!("{} {key}: {got_n}/{n} segments, {}", if ok { "ok  " } else { "FAIL" }, if exact { "identical".to_string() } else { format!("max diff {worst:.2e}") });
    }
    assert_eq!(bad, 0);
}
