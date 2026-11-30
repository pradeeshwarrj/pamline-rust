//! Reading recordings as float32 the way libsndfile does (`soundfile.read(...,
//! dtype="float32")` in birdnet): integers scaled by 2^-(bits-1) (8-bit WAV is
//! unsigned, centred on 128), floats as they are; several channels averaged in
//! float32 (`np.mean(axis=1, dtype=float32)`).
//!
//! WAV is read by seeking to each segment; FLAC is decoded front to back (the
//! segments only move forward).

use std::collections::VecDeque;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};
use std::path::Path;

/// File formats birdnet accepts (by extension); pamflow only lists wav and flac.
pub fn is_supported(path: &Path) -> bool {
    const FORMATS: [&str; 26] = [
        "AIFC", "AIFF", "AU", "AVR", "CAF", "FLAC", "HTK", "IFF", "MAT", "MAT4", "MAT5", "MPC2K", "MP3", "OGG", "PAF", "PVF",
        "RAW", "RF64", "SD2", "SDS", "SF", "VOC", "W64", "WAV", "WAVEX", "WVE",
    ];
    path.is_file()
        && path.extension().map(|e| e.to_string_lossy().to_uppercase()).is_some_and(|e| FORMATS.contains(&e.as_str()))
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Sample {
    U8,
    I16,
    I24,
    I32,
    F32,
    F64,
}

impl Sample {
    fn bytes(self) -> usize {
        match self {
            Sample::U8 => 1,
            Sample::I16 => 2,
            Sample::I24 => 3,
            Sample::I32 | Sample::F32 => 4,
            Sample::F64 => 8,
        }
    }
}

enum Source {
    Wav { file: BufReader<File>, data_offset: u64, kind: Sample },
    Flac { blocks: Box<claxon::FlacReader<BufReader<File>>>, bits: u32, buf: VecDeque<f32>, buf_start: u64, done: bool },
}

/// An open recording.
pub struct Audio {
    pub sample_rate: u32,
    pub channels: usize,
    pub frames: u64,
    src: Source,
}

fn err<T>(msg: impl Into<String>) -> Result<T, String> {
    Err(msg.into())
}

impl Audio {
    pub fn open(path: &Path) -> Result<Audio, String> {
        let is_flac = path.extension().is_some_and(|e| e.eq_ignore_ascii_case("flac"));
        if is_flac {
            Self::open_flac(path)
        } else {
            Self::open_wav(path)
        }
    }

    fn open_flac(path: &Path) -> Result<Audio, String> {
        let file = File::open(path).map_err(|e| e.to_string())?;
        let reader = claxon::FlacReader::new(BufReader::new(file)).map_err(|e| e.to_string())?;
        let info = reader.streaminfo();
        Ok(Audio {
            sample_rate: info.sample_rate,
            channels: info.channels as usize,
            frames: info.samples.unwrap_or(0),
            src: Source::Flac { blocks: Box::new(reader), bits: info.bits_per_sample, buf: VecDeque::new(), buf_start: 0, done: false },
        })
    }

    fn open_wav(path: &Path) -> Result<Audio, String> {
        let mut file = File::open(path).map_err(|e| e.to_string())?;
        let file_len = file.metadata().map_err(|e| e.to_string())?.len();
        let mut head = [0u8; 12];
        file.read_exact(&mut head).map_err(|_| "file too short".to_string())?;
        if &head[0..4] != b"RIFF" || &head[8..12] != b"WAVE" {
            return err("not a RIFF/WAVE file");
        }
        let mut pos = 12u64;
        // fmt: (format tag, channels, sample rate, block align, bits); data: (offset, length)
        type Fmt = (u16, usize, u32, u16, u16);
        let mut fmt: Option<Fmt> = None;
        let mut data: Option<(u64, u64)> = None;
        while pos + 8 <= file_len {
            file.seek(SeekFrom::Start(pos)).map_err(|e| e.to_string())?;
            let mut ch = [0u8; 8];
            file.read_exact(&mut ch).map_err(|e| e.to_string())?;
            let size = u32::from_le_bytes([ch[4], ch[5], ch[6], ch[7]]) as u64;
            let body = pos + 8;
            match &ch[0..4] {
                b"fmt " => {
                    let mut f = vec![0u8; size.min(40) as usize];
                    file.read_exact(&mut f).map_err(|_| "broken fmt chunk".to_string())?;
                    if f.len() < 16 {
                        return err("broken fmt chunk");
                    }
                    let mut tag = u16::from_le_bytes([f[0], f[1]]);
                    let channels = u16::from_le_bytes([f[2], f[3]]) as usize;
                    let rate = u32::from_le_bytes([f[4], f[5], f[6], f[7]]);
                    let align = u16::from_le_bytes([f[12], f[13]]);
                    let bits = u16::from_le_bytes([f[14], f[15]]);
                    if tag == 0xFFFE && f.len() >= 26 {
                        tag = u16::from_le_bytes([f[24], f[25]]);
                    }
                    fmt = Some((tag, channels, rate, align, bits));
                }
                b"data" => {
                    // a size past the end of the file (an unfinished recording): what is there
                    let avail = file_len.saturating_sub(body);
                    let len = if size == 0 || size == 0xFFFF_FFFF || size > avail { avail } else { size };
                    data = Some((body, len));
                    break;
                }
                _ => {}
            }
            pos = body + size + (size & 1);
        }
        let Some((tag, channels, rate, _align, bits)) = fmt else { return err("no fmt chunk") };
        let Some((data_offset, data_len)) = data else { return err("no data chunk") };
        let kind = match (tag, bits) {
            (1, 8) => Sample::U8,
            (1, 16) => Sample::I16,
            (1, 24) => Sample::I24,
            (1, 32) => Sample::I32,
            (3, 32) => Sample::F32,
            (3, 64) => Sample::F64,
            _ => return err(format!("unsupported WAV format (tag {tag}, {bits} bits)")),
        };
        if channels == 0 || rate == 0 {
            return err("WAV header without channels or sample rate");
        }
        let frames = data_len / (channels * kind.bytes()) as u64;
        Ok(Audio { sample_rate: rate, channels, frames, src: Source::Wav { file: BufReader::new(file), data_offset, kind } })
    }

    /// Frames `start..end` as mono float32.
    pub fn read_mono(&mut self, start: u64, end: u64) -> Result<Vec<f32>, String> {
        let end = end.min(self.frames);
        if start >= end {
            return Ok(Vec::new());
        }
        let ch = self.channels;
        match &mut self.src {
            Source::Wav { file, data_offset, kind } => {
                let bps = kind.bytes();
                let n = (end - start) as usize;
                let mut raw = vec![0u8; n * ch * bps];
                file.seek(SeekFrom::Start(*data_offset + start * (ch * bps) as u64)).map_err(|e| e.to_string())?;
                file.read_exact(&mut raw).map_err(|e| e.to_string())?;
                let mut frame = vec![0f32; ch];
                let mut out = Vec::with_capacity(n);
                for f in raw.chunks_exact(ch * bps) {
                    for (c, s) in f.chunks_exact(bps).enumerate() {
                        frame[c] = match kind {
                            Sample::U8 => (s[0] as i32 - 128) as f32 * (1.0 / 128.0),
                            Sample::I16 => i16::from_le_bytes([s[0], s[1]]) as f32 * (1.0 / 32768.0),
                            Sample::I24 => (i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8) as f32 * (1.0 / 8_388_608.0),
                            Sample::I32 => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 * (1.0 / 2_147_483_648.0),
                            Sample::F32 => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                            Sample::F64 => f64::from_le_bytes([s[0], s[1], s[2], s[3], s[4], s[5], s[6], s[7]]) as f32,
                        };
                    }
                    out.push(mono(&frame));
                }
                Ok(out)
            }
            Source::Flac { blocks, bits, buf, buf_start, done } => {
                if start < *buf_start {
                    return err("FLAC segments must move forward");
                }
                let drop = ((start - *buf_start) as usize).min(buf.len());
                buf.drain(..drop);
                *buf_start += drop as u64;
                let scale = 1.0 / (1u64 << (*bits - 1)) as f32;
                let mut frame = vec![0f32; ch];
                let mut block_buf = Vec::new();
                while !*done && *buf_start + (buf.len() as u64) < end {
                    let mut frames = blocks.blocks();
                    match frames.read_next_or_eof(std::mem::take(&mut block_buf)) {
                        Ok(Some(block)) => {
                            let skip = start.saturating_sub(*buf_start + buf.len() as u64);
                            for i in 0..block.duration() {
                                for (c, v) in frame.iter_mut().enumerate() {
                                    *v = block.sample(c as u32, i) as f32 * scale;
                                }
                                if (i as u64) >= skip {
                                    buf.push_back(mono(&frame));
                                } else {
                                    *buf_start += 1;
                                }
                            }
                            block_buf = block.into_buffer();
                        }
                        Ok(None) => *done = true,
                        Err(e) => return Err(e.to_string()),
                    }
                }
                let have = (*buf_start + buf.len() as u64).min(end);
                if have < end {
                    return err("the FLAC file ended early");
                }
                let a = (start - *buf_start) as usize;
                Ok(buf.range(a..a + (end - start) as usize).copied().collect())
            }
        }
    }
}

/// `np.mean(frame, dtype=float32)`: summed in float32, then divided.
fn mono(frame: &[f32]) -> f32 {
    if frame.len() == 1 {
        return frame[0];
    }
    let mut s = 0f32;
    for v in frame {
        s += v;
    }
    s / frame.len() as f32
}
