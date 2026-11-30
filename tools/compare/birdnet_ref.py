"""Test clips and birdnet's own segments for the Rust BirdNET port.

Run with the runtime's Python (birdnet 0.2.16, scipy, soundfile):
    python -I tools/compare/birdnet_ref.py <source.wav (48 kHz)> <out folder>

Writes awkward variants of a 30 s clip (sample rates, bit depths, FLAC, stereo,
3 channels, short and odd lengths) and, for each clip and overlap, the segments
exactly as birdnet makes them (read, mono, resample, pad, band filter) as
<clip>.<case>.f32 (n x 144000 little-endian float32), described in ref.json.
The Rust test `birdnet_segments` (crates/pamflow-core/tests) reads them when
PAMFLOW_BIRDNET_REF points at the folder.
"""
import json
import sys
from pathlib import Path

import numpy as np
import soundfile as sf
from scipy.signal import resample_poly

from birdnet.acoustic.inference.core.producer import get_file_segments_with_overlap
from birdnet.utils.helper import bandpass_signal, fillup_with_silence

SR = 48000
SEG = 144000


def make_clips(source: Path, out: Path):
    x, sr = sf.read(source, dtype="int16")
    assert sr == SR
    x = x[: 30 * SR]
    f = x.astype(np.float64) / 32768
    clips = {}

    def put(name, data, rate, subtype):
        p = out / name
        sf.write(p, data, rate, subtype=subtype)
        clips[name] = p

    put("w48_16.wav", x, SR, "PCM_16")
    put("w441_16.wav", np.clip(np.round(resample_poly(f, 147, 160) * 32767), -32768, 32767).astype(np.int16), 44100, "PCM_16")
    put("w32_16.wav", np.clip(np.round(resample_poly(f, 2, 3) * 32767), -32768, 32767).astype(np.int16), 32000, "PCM_16")
    put("w8_16.wav", np.clip(np.round(resample_poly(f, 1, 6) * 32767), -32768, 32767).astype(np.int16), 8000, "PCM_16")
    put("w48_24.wav", f * 0.9, SR, "PCM_24")
    put("w48_32.wav", f * 0.9, SR, "PCM_32")
    put("w48_f32.wav", (f * 0.9).astype(np.float32), SR, "FLOAT")
    put("w48_f64.wav", f * 0.9, SR, "DOUBLE")
    put("w48_u8.wav", f * 0.9, SR, "PCM_U8")
    put("f48_16.flac", x, SR, "PCM_16")
    put("f32_24.flac", resample_poly(f, 2, 3) * 0.9, 32000, "PCM_24")
    right = np.concatenate([np.zeros(48), f[:-48] * 0.5])
    put("w48_stereo.wav", np.stack([f, right], axis=1), SR, "PCM_16")
    put("w48_3ch.wav", np.stack([f, right, -f * 0.3], axis=1), SR, "PCM_16")
    put("w48_10.37s.wav", x[: int(10.37 * SR)], SR, "PCM_16")
    put("w48_2.2s.wav", x[: int(2.2 * SR)], SR, "PCM_16")
    put("w441_7.01s.wav", np.clip(np.round(resample_poly(f, 147, 160)[: int(7.01 * 44100)] * 32767), -32768, 32767).astype(np.int16),
        44100, "PCM_16")
    return clips


CASES = {
    "ov0": dict(overlap=0.0, fmin=0, fmax=15000),
    "ov1.5": dict(overlap=1.5, fmin=0, fmax=15000),
    "ov0.3": dict(overlap=0.3, fmin=0, fmax=15000),
    "hp500": dict(overlap=0.0, fmin=500, fmax=15000),
    "bp": dict(overlap=0.0, fmin=1000, fmax=8000),
}


def segments(path: Path, overlap, fmin, fmax):
    info = sf.info(path)
    segs = get_file_segments_with_overlap(path, audio_n_samples=int(info.frames), sample_rate=int(info.samplerate),
                                          segment_duration_s=3.0, overlap_duration_s=overlap, speed=1.0,
                                          target_sample_rate=SR)
    out = []
    for s in segs:
        s = fillup_with_silence(s, SEG)
        if (fmin, fmax) != (0, 15000):
            s = bandpass_signal(s, SR, fmin, fmax, 0, 15000)
        out.append(np.asarray(s, dtype=np.float32))
    return np.stack(out) if out else np.zeros((0, SEG), np.float32)


def main():
    source, out = Path(sys.argv[1]), Path(sys.argv[2])
    out.mkdir(parents=True, exist_ok=True)
    clips = make_clips(source, out)
    ref = {}
    for name, path in clips.items():
        for case, kw in CASES.items():
            if case in ("hp500", "bp", "ov0.3") and name not in ("w48_16.wav", "w441_16.wav", "w48_10.37s.wav"):
                continue
            s = segments(path, **kw)
            s.astype("<f4").tofile(out / f"{name}.{case}.f32")
            ref[f"{name}.{case}"] = dict(clip=name, n=int(s.shape[0]), **kw)
            print(name, case, s.shape[0])
    (out / "ref.json").write_text(json.dumps(ref, indent=1))


if __name__ == "__main__":
    main()
