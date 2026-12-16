//! OS-neutral audio conversion for Freefall's wire format:
//! 24 kHz mono 16-bit little-endian PCM (`MediaKind::AudioIn` and `MediaKind::VoiceOut`).
//!
//! Pure DSP with zero OS calls so resampling, channel downmix/upmix, chunking
//! and RMS level metering are unit-tested on any OS.

/// Wire sample rate (Hz) shared by all Freefall clients and the brain.
pub const WIRE_SAMPLE_RATE: u32 = 24_000;

/// Default push-to-talk / Live audio chunk duration in milliseconds (matches macOS).
pub const DEFAULT_CHUNK_MS: u32 = 40;

/// Device PCM sample encoding reported by WASAPI's mix format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SampleFormat {
    /// 32-bit IEEE float in `[-1.0, 1.0]`.
    F32,
    /// Signed 16-bit integer little-endian.
    I16,
}

/// Converts raw device-format interleaved capture bytes into 24 kHz mono `i16` samples.
pub struct CaptureConverter {
    in_rate: u32,
    channels: usize,
    format: SampleFormat,
    /// Fractional sample position carried across buffers for continuous linear resampling.
    phase: f64,
    prev_sample: Option<f32>,
}

impl CaptureConverter {
    pub fn new(in_rate: u32, channels: u16, format: SampleFormat) -> Result<Self, String> {
        if in_rate == 0 || channels == 0 {
            return Err("invalid capture audio format (zero rate or channels)".into());
        }
        Ok(CaptureConverter {
            in_rate,
            channels: channels as usize,
            format,
            phase: 0.0,
            prev_sample: None,
        })
    }

    /// Decode interleaved device bytes to mono `f32` in `[-1.0, 1.0]`, then resample to 24 kHz `i16`.
    pub fn push_bytes(&mut self, bytes: &[u8]) -> Vec<i16> {
        let mono = decode_to_mono_f32(bytes, self.channels, self.format);
        self.push_mono_f32(&mono)
    }

    pub fn push_mono_f32(&mut self, mono: &[f32]) -> Vec<i16> {
        if mono.is_empty() {
            return Vec::new();
        }
        if self.in_rate == WIRE_SAMPLE_RATE {
            self.prev_sample = mono.last().copied();
            return mono.iter().map(|&s| f32_to_i16(s)).collect();
        }
        let step = self.in_rate as f64 / WIRE_SAMPLE_RATE as f64;
        let len = mono.len();
        let est = ((len as f64 / step).ceil() as usize).saturating_add(4);
        let mut out = Vec::with_capacity(est);
        let prev = self.prev_sample.unwrap_or(mono[0]);

        while self.phase < len as f64 {
            let s = if self.phase < 0.0 {
                // Interpolate between last sample of previous buffer (-1.0) and mono[0] (0.0).
                let frac = (self.phase + 1.0) as f32;
                prev + (mono[0] - prev) * frac
            } else {
                let idx = self.phase as usize;
                let frac = (self.phase - idx as f64) as f32;
                let a = mono[idx];
                let b = if idx + 1 < len { mono[idx + 1] } else { a };
                a + (b - a) * frac
            };
            out.push(f32_to_i16(s));
            self.phase += step;
        }
        self.phase -= len as f64;
        self.prev_sample = Some(mono[len - 1]);
        out
    }
}

/// Converts incoming 24 kHz mono PCM16 little-endian wire bytes into the render
/// device's interleaved format (`out_rate`, `channels`, `format`).
pub struct RenderConverter {
    out_rate: u32,
    channels: usize,
    format: SampleFormat,
    phase: f64,
    prev_sample: Option<f32>,
}

impl RenderConverter {
    pub fn new(out_rate: u32, channels: u16, format: SampleFormat) -> Result<Self, String> {
        if out_rate == 0 || channels == 0 {
            return Err("invalid render audio format (zero rate or channels)".into());
        }
        Ok(RenderConverter {
            out_rate,
            channels: channels as usize,
            format,
            phase: 0.0,
            prev_sample: None,
        })
    }

    /// Reset resampler state (e.g. after playback stop/flush).
    pub fn reset(&mut self) {
        self.phase = 0.0;
        self.prev_sample = None;
    }

    /// Convert wire PCM16 LE bytes into interleaved device-format bytes.
    pub fn convert_wire_bytes(&mut self, pcm16_le: &[u8]) -> Vec<u8> {
        let mono: Vec<f32> = pcm16_le
            .chunks_exact(2)
            .map(|b| i16::from_le_bytes([b[0], b[1]]) as f32 / 32768.0)
            .collect();
        if mono.is_empty() {
            return Vec::new();
        }
        let resampled = if self.out_rate == WIRE_SAMPLE_RATE {
            self.prev_sample = mono.last().copied();
            mono
        } else {
            let step = WIRE_SAMPLE_RATE as f64 / self.out_rate as f64;
            let len = mono.len();
            let est = ((len as f64 / step).ceil() as usize).saturating_add(4);
            let mut r = Vec::with_capacity(est);
            let prev = self.prev_sample.unwrap_or(mono[0]);
            while self.phase < len as f64 {
                let s = if self.phase < 0.0 {
                    let frac = (self.phase + 1.0) as f32;
                    prev + (mono[0] - prev) * frac
                } else {
                    let idx = self.phase as usize;
                    let frac = (self.phase - idx as f64) as f32;
                    let a = mono[idx];
                    let b = if idx + 1 < len { mono[idx + 1] } else { a };
                    a + (b - a) * frac
                };
                r.push(s);
                self.phase += step;
            }
            self.phase -= len as f64;
            self.prev_sample = Some(mono[len - 1]);
            r
        };
        encode_interleaved(&resampled, self.channels, self.format)
    }
}

/// Collects 24 kHz mono `i16` samples into fixed-size little-endian byte chunks
/// (default 40 ms = 960 samples = 1,920 bytes, matching `Audio.swift`).
pub struct PcmChunker {
    samples_per_chunk: usize,
    pending: Vec<i16>,
}

impl PcmChunker {
    pub fn new(chunk_ms: u32) -> Self {
        let clamped = chunk_ms.clamp(20, 40);
        let samples_per_chunk = (WIRE_SAMPLE_RATE * clamped / 1000) as usize;
        PcmChunker {
            samples_per_chunk,
            pending: Vec::with_capacity(samples_per_chunk * 2),
        }
    }

    pub fn samples_per_chunk(&self) -> usize {
        self.samples_per_chunk
    }

    /// Push samples and return any complete little-endian PCM16 chunks.
    pub fn push(&mut self, samples: &[i16]) -> Vec<Vec<u8>> {
        self.pending.extend_from_slice(samples);
        let mut out = Vec::new();
        while self.pending.len() >= self.samples_per_chunk {
            let chunk: Vec<i16> = self.pending.drain(..self.samples_per_chunk).collect();
            out.push(to_le_bytes(&chunk));
        }
        out
    }

    /// Emit any remaining samples at end-of-utterance.
    pub fn flush(&mut self) -> Option<Vec<u8>> {
        if self.pending.is_empty() {
            return None;
        }
        let rest = std::mem::take(&mut self.pending);
        Some(to_le_bytes(&rest))
    }
}

/// RMS audio level mapped linearly from -50..0 dBFS to `0.0..=1.0`, matching
/// macOS `AudioLevel.level` (drives listening rings in the UI).
pub fn rms_level(samples: &[i16]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum_sq: f64 = samples
        .iter()
        .map(|&s| {
            let f = s as f64 / 32768.0;
            f * f
        })
        .sum();
    let rms = (sum_sq / samples.len() as f64).sqrt();
    if rms <= 0.0 {
        return 0.0;
    }
    let db = 20.0 * rms.log10();
    ((db + 50.0) / 50.0).clamp(0.0, 1.0) as f32
}

pub fn to_le_bytes(samples: &[i16]) -> Vec<u8> {
    let mut out = Vec::with_capacity(samples.len() * 2);
    for &s in samples {
        out.extend_from_slice(&s.to_le_bytes());
    }
    out
}

fn decode_to_mono_f32(bytes: &[u8], channels: usize, format: SampleFormat) -> Vec<f32> {
    match format {
        SampleFormat::F32 => {
            let frame_bytes = channels * 4;
            let mut out = Vec::with_capacity(bytes.len() / frame_bytes);
            for frame in bytes.chunks_exact(frame_bytes) {
                let mut acc = 0.0f32;
                for ch in frame.chunks_exact(4) {
                    acc += f32::from_le_bytes([ch[0], ch[1], ch[2], ch[3]]);
                }
                out.push(acc / channels as f32);
            }
            out
        }
        SampleFormat::I16 => {
            let frame_bytes = channels * 2;
            let mut out = Vec::with_capacity(bytes.len() / frame_bytes);
            for frame in bytes.chunks_exact(frame_bytes) {
                let mut acc = 0.0f32;
                for ch in frame.chunks_exact(2) {
                    acc += i16::from_le_bytes([ch[0], ch[1]]) as f32 / 32768.0;
                }
                out.push(acc / channels as f32);
            }
            out
        }
    }
}

fn encode_interleaved(mono: &[f32], channels: usize, format: SampleFormat) -> Vec<u8> {
    match format {
        SampleFormat::F32 => {
            let mut out = Vec::with_capacity(mono.len() * channels * 4);
            for &s in mono {
                let b = s.clamp(-1.0, 1.0).to_le_bytes();
                for _ in 0..channels {
                    out.extend_from_slice(&b);
                }
            }
            out
        }
        SampleFormat::I16 => {
            let mut out = Vec::with_capacity(mono.len() * channels * 2);
            for &s in mono {
                let b = f32_to_i16(s).to_le_bytes();
                for _ in 0..channels {
                    out.extend_from_slice(&b);
                }
            }
            out
        }
    }
}

fn f32_to_i16(s: f32) -> i16 {
    (s.clamp(-1.0, 1.0) * 32767.0).round() as i16
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn downsamples_48khz_stereo_float_to_24khz_mono_i16() {
        let mut conv = CaptureConverter::new(48_000, 2, SampleFormat::F32).unwrap();
        // 480 stereo f32 frames (10 ms at 48 kHz) -> 240 mono samples at 24 kHz.
        let mut raw = Vec::new();
        for _ in 0..480 {
            raw.extend_from_slice(&0.5f32.to_le_bytes());
            raw.extend_from_slice(&0.5f32.to_le_bytes());
        }
        let out = conv.push_bytes(&raw);
        assert_eq!(out.len(), 240);
        assert!(out.iter().all(|&s| (s - 16384).abs() <= 2));
    }

    #[test]
    fn upsamples_24khz_mono_wire_to_48khz_stereo_float() {
        let mut conv = RenderConverter::new(48_000, 2, SampleFormat::F32).unwrap();
        let samples = vec![16384i16; 240];
        let wire = to_le_bytes(&samples);
        let rendered = conv.convert_wire_bytes(&wire);
        // 480 stereo f32 frames = 480 * 2 * 4 bytes.
        assert_eq!(rendered.len(), 480 * 8);
        let first = f32::from_le_bytes(rendered[0..4].try_into().unwrap());
        let second = f32::from_le_bytes(rendered[4..8].try_into().unwrap());
        assert!((first - 0.5).abs() < 0.01 && (second - 0.5).abs() < 0.01);
    }

    #[test]
    fn chunker_emits_40ms_chunks_and_flushes_tail() {
        let mut chunker = PcmChunker::new(DEFAULT_CHUNK_MS);
        assert_eq!(chunker.samples_per_chunk(), 960);
        let chunks = chunker.push(&vec![100i16; 2000]);
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks[0].len(), 960 * 2);
        let tail = chunker.flush().unwrap();
        assert_eq!(tail.len(), 80 * 2);
        assert!(chunker.flush().is_none());
    }

    #[test]
    fn rms_level_maps_silence_and_full_scale() {
        assert_eq!(rms_level(&[]), 0.0);
        assert_eq!(rms_level(&[0; 100]), 0.0);
        assert!(rms_level(&[32767; 100]) > 0.99);
        let mid = rms_level(&[3276; 100]); // ~ -20 dBFS -> ~ 0.6
        assert!(mid > 0.55 && mid < 0.65, "mid={mid}");
    }
}
