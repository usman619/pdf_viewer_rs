//! Gapless speech output.
//!
//! One audio stream stays open for the whole read-aloud session; decoded
//! clips are queued back-to-back with exact pauses between them. Opening a
//! new stream per sentence costs 0.1–2 s (much more on Bluetooth), so this is
//! what makes read-aloud continuous.

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SizedSample};
use std::collections::VecDeque;
use std::path::Path;
use std::sync::{Arc, Mutex};

/// Mono PCM at the output device's sample rate.
pub struct Pcm {
    pub samples: Vec<f32>,
    /// Speech boundaries (sample indices); Edge pads clips with silence.
    pub speech: (usize, usize),
}

/// Decode an audio clip (MP3 or WAV) to mono f32, resample to `out_rate` and locate the speech.
pub fn load_clip(path: &Path, out_rate: u32) -> Result<Pcm, String> {
    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("wav")) {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let (mono, rate) = decode_wav(&bytes)?;
        if mono.is_empty() {
            return Err("Empty audio".into());
        }
        let samples = resample(&mono, rate, out_rate);
        let speech = speech_bounds(&samples, out_rate);
        return Ok(Pcm { samples, speech });
    }
    load_mp3(path, out_rate)
}

/// Pure RIFF/WAVE PCM/IEEE-float decoder returning `(mono_samples, sample_rate)`.
pub fn decode_wav(bytes: &[u8]) -> Result<(Vec<f32>, u32), String> {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WAVE" {
        return Err("Invalid WAV header".into());
    }
    let mut pos = 12usize;
    let mut format_tag = 0u16;
    let mut channels = 0u16;
    let mut sample_rate = 0u32;
    let mut bits_per_sample = 0u16;
    let mut have_fmt = false;

    while pos + 8 <= bytes.len() {
        let id = &bytes[pos..pos + 4];
        let size = u32::from_le_bytes(bytes[pos + 4..pos + 8].try_into().unwrap()) as usize;
        pos += 8;
        let avail = bytes.len().saturating_sub(pos);
        let chunk_len = size.min(avail);
        let chunk = &bytes[pos..pos + chunk_len];

        if id == b"fmt " {
            if chunk.len() < 16 {
                return Err("Truncated WAV fmt chunk".into());
            }
            format_tag = u16::from_le_bytes([chunk[0], chunk[1]]);
            channels = u16::from_le_bytes([chunk[2], chunk[3]]);
            sample_rate = u32::from_le_bytes(chunk[4..8].try_into().unwrap());
            bits_per_sample = u16::from_le_bytes([chunk[14], chunk[15]]);
            if format_tag == 0xFFFE && chunk.len() >= 26 {
                format_tag = u16::from_le_bytes([chunk[24], chunk[25]]);
            }
            have_fmt = true;
        } else if id == b"data" {
            if !have_fmt || channels == 0 || sample_rate == 0 {
                return Err("WAV data before valid fmt chunk".into());
            }
            let ch = channels as usize;
            let bps = (bits_per_sample / 8) as usize;
            if bps == 0 {
                return Err("Unsupported WAV bit depth".into());
            }
            let frame_bytes = ch * bps;
            let frames = chunk.len() / frame_bytes;
            let mut mono = Vec::with_capacity(frames);
            for frame in chunk[..frames * frame_bytes].chunks_exact(frame_bytes) {
                let mut sum = 0.0f32;
                for s in frame.chunks_exact(bps) {
                    let v = match (format_tag, bits_per_sample) {
                        (1, 8) => (s[0] as f32 - 128.0) / 128.0,
                        (1, 16) => i16::from_le_bytes([s[0], s[1]]) as f32 / 32768.0,
                        (1, 24) => {
                            let raw = ((s[0] as i32) | ((s[1] as i32) << 8) | ((s[2] as i32) << 16)) << 8 >> 8;
                            raw as f32 / 8388608.0
                        }
                        (1, 32) => i32::from_le_bytes([s[0], s[1], s[2], s[3]]) as f32 / 2147483648.0,
                        (3, 32) => f32::from_le_bytes([s[0], s[1], s[2], s[3]]),
                        _ => return Err(format!("Unsupported WAV format ({format_tag}, {bits_per_sample}-bit)")),
                    };
                    sum += v;
                }
                mono.push(sum / ch as f32);
            }
            return Ok((mono, sample_rate));
        }

        // Advance to next word-aligned chunk.
        let step = (size + 1) & !1;
        pos = match pos.checked_add(step) {
            Some(p) => p,
            None => break,
        };
    }
    Err("WAV missing data chunk".into())
}

/// Decode an MP3 to mono f32, resample to `out_rate` and locate the speech.
fn load_mp3(path: &Path, out_rate: u32) -> Result<Pcm, String> {
    use symphonia::core::codecs::audio::AudioDecoderOptions;
    use symphonia::core::formats::probe::Hint;
    use symphonia::core::formats::{FormatOptions, TrackType};
    use symphonia::core::io::MediaSourceStream;
    use symphonia::core::meta::MetadataOptions;

    let file = std::fs::File::open(path).map_err(|e| e.to_string())?;
    let mss = MediaSourceStream::new(Box::new(file), Default::default());
    let mut hint = Hint::new();
    hint.with_extension("mp3");
    let mut format = symphonia::default::get_probe()
        .probe(&hint, mss, FormatOptions::default(), MetadataOptions::default())
        .map_err(|e| format!("Cannot read audio: {e}"))?;
    let track = format.default_track(TrackType::Audio).ok_or("No audio track")?;
    let track_id = track.id;
    let params = track.codec_params.as_ref().and_then(|p| p.audio()).ok_or("No audio parameters")?;
    let mut decoder = symphonia::default::get_codecs()
        .make_audio_decoder(params, &AudioDecoderOptions::default())
        .map_err(|e| format!("No decoder: {e}"))?;

    let mut mono: Vec<f32> = Vec::new();
    let mut rate = 24_000;
    let mut tmp: Vec<f32> = Vec::new();
    while let Ok(Some(packet)) = format.next_packet() {
        if packet.track_id != track_id {
            continue;
        }
        let Ok(buf) = decoder.decode(&packet) else { continue };
        rate = buf.spec().rate();
        let ch = buf.spec().channels().count().max(1);
        tmp.resize(buf.samples_interleaved(), 0.0);
        buf.copy_to_slice_interleaved(&mut tmp);
        mono.extend(tmp.chunks(ch).map(|f| f.iter().sum::<f32>() / ch as f32));
    }
    if mono.is_empty() {
        return Err("Empty audio".into());
    }
    let samples = resample(&mono, rate, out_rate);
    let speech = speech_bounds(&samples, out_rate);
    Ok(Pcm { samples, speech })
}

/// Linear-interpolation resampler (plenty for speech).
fn resample(x: &[f32], from: u32, to: u32) -> Vec<f32> {
    if from == to || x.len() < 2 {
        return x.to_vec();
    }
    let ratio = from as f64 / to as f64;
    let n = ((x.len() as f64) / ratio) as usize;
    (0..n)
        .map(|i| {
            let p = i as f64 * ratio;
            let k = p as usize;
            let f = (p - k as f64) as f32;
            let a = x[k.min(x.len() - 1)];
            let b = x[(k + 1).min(x.len() - 1)];
            a + (b - a) * f
        })
        .collect()
}

/// First/last 10 ms window louder than −45 dBFS, with small safety margins.
fn speech_bounds(x: &[f32], rate: u32) -> (usize, usize) {
    let win = (rate as usize / 100).max(1);
    let thr = 0.0056f32; // −45 dBFS
    let loud = |w: &[f32]| (w.iter().map(|v| v * v).sum::<f32>() / w.len() as f32).sqrt() > thr;
    let wins: Vec<bool> = x.chunks(win).map(loud).collect();
    let (Some(first), Some(last)) = (wins.iter().position(|&l| l), wins.iter().rposition(|&l| l)) else {
        return (0, x.len());
    };
    let pre = rate as usize * 20 / 1000;
    let post = rate as usize * 40 / 1000;
    ((first * win).saturating_sub(pre), ((last + 1) * win + post).min(x.len()))
}

struct Seg {
    /// Chunk index this audio belongs to.
    id: usize,
    data: Arc<Pcm>,
    /// Play range inside `data`.
    pos: usize,
    end: usize,
    /// Trailing silence still to emit after the clip.
    gap: usize,
}

#[derive(Default)]
struct Shared {
    queue: VecDeque<Seg>,
    paused: bool,
}

/// What the output is doing right now.
pub struct PlayState {
    /// (chunk index, seconds from the start of that clip's file, in the gap?)
    pub current: Option<(usize, f64, bool)>,
}

pub struct Player {
    shared: Arc<Mutex<Shared>>,
    stream: cpal::Stream,
    pub rate: u32,
}

impl Player {
    pub fn new() -> Result<Self, String> {
        let host = cpal::default_host();
        let dev = host.default_output_device().ok_or("No audio output device")?;
        let cfg = dev.default_output_config().map_err(|e| format!("Audio device: {e}"))?;
        let shared = Arc::new(Mutex::new(Shared::default()));
        let config: cpal::StreamConfig = cfg.config();
        let rate = config.sample_rate;
        let stream = match cfg.sample_format() {
            cpal::SampleFormat::F32 => build::<f32>(&dev, config, shared.clone()),
            cpal::SampleFormat::I16 => build::<i16>(&dev, config, shared.clone()),
            cpal::SampleFormat::I32 => build::<i32>(&dev, config, shared.clone()),
            cpal::SampleFormat::U16 => build::<u16>(&dev, config, shared.clone()),
            _ => build::<f32>(&dev, config, shared.clone()),
        }?;
        stream.play().map_err(|e| format!("Audio: {e}"))?;
        Ok(Self { shared, stream, rate })
    }

    /// Queue a clip (only its speech part) followed by `gap_ms` of silence.
    pub fn push(&self, id: usize, pcm: Arc<Pcm>, gap_ms: u32) {
        let gap = self.rate as usize * gap_ms as usize / 1000;
        let (pos, end) = pcm.speech;
        self.shared.lock().unwrap().queue.push_back(Seg { id, data: pcm, pos, end, gap });
    }

    pub fn clear(&self) {
        self.shared.lock().unwrap().queue.clear();
    }

    pub fn set_paused(&self, p: bool) {
        self.shared.lock().unwrap().paused = p;
    }

    /// Keep the device open but idle (no CPU, lets Bluetooth sleep).
    pub fn suspend(&self) {
        self.clear();
        let _ = self.stream.pause();
    }

    pub fn resume_device(&self) {
        let _ = self.stream.play();
    }

    pub fn state(&self) -> PlayState {
        let sh = self.shared.lock().unwrap();
        let current = sh.queue.front().map(|s| {
            let in_gap = s.pos >= s.end;
            (s.id, s.pos.min(s.end) as f64 / self.rate as f64, in_gap)
        });
        PlayState { current }
    }
}

fn build<T>(dev: &cpal::Device, config: cpal::StreamConfig, shared: Arc<Mutex<Shared>>) -> Result<cpal::Stream, String>
where
    T: SizedSample + FromSample<f32>,
{
    let ch = config.channels.max(1) as usize;
    dev.build_output_stream::<T, _, _>(
        config,
        move |out: &mut [T], _| {
            let mut sh = shared.lock().unwrap();
            for frame in out.chunks_mut(ch) {
                let v = if sh.paused { 0.0 } else { next_sample(&mut sh.queue) };
                let s = T::from_sample(v);
                for x in frame {
                    *x = s;
                }
            }
        },
        |e| eprintln!("[pdfv] audio error: {e}"),
        None,
    )
    .map_err(|e| format!("Cannot open audio output: {e}"))
}

fn next_sample(q: &mut VecDeque<Seg>) -> f32 {
    while let Some(s) = q.front_mut() {
        if s.pos < s.end {
            let v = s.data.samples[s.pos];
            s.pos += 1;
            return v;
        }
        if s.gap > 0 {
            s.gap -= 1;
            return 0.0;
        }
        q.pop_front();
    }
    0.0 // underrun: next clip not ready yet
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_wav(fmt_tag: u16, channels: u16, rate: u32, bits: u16, extra: &[u8], data: &[u8], fake_data_size: Option<u32>) -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"RIFF");
        out.extend_from_slice(&0u32.to_le_bytes()); // patched below
        out.extend_from_slice(b"WAVE");
        out.extend_from_slice(extra);
        out.extend_from_slice(b"fmt ");
        out.extend_from_slice(&16u32.to_le_bytes());
        out.extend_from_slice(&fmt_tag.to_le_bytes());
        out.extend_from_slice(&channels.to_le_bytes());
        out.extend_from_slice(&rate.to_le_bytes());
        let byte_rate = rate * channels as u32 * (bits as u32 / 8);
        out.extend_from_slice(&byte_rate.to_le_bytes());
        let block_align = channels * (bits / 8);
        out.extend_from_slice(&block_align.to_le_bytes());
        out.extend_from_slice(&bits.to_le_bytes());
        out.extend_from_slice(b"data");
        out.extend_from_slice(&fake_data_size.unwrap_or(data.len() as u32).to_le_bytes());
        out.extend_from_slice(data);
        let riff_len = (out.len() - 8) as u32;
        out[4..8].copy_from_slice(&riff_len.to_le_bytes());
        out
    }

    #[test]
    fn decodes_wav_16bit_mono_and_stereo() {
        let samples_i16: [i16; 3] = [0, 16384, -16384];
        let raw: Vec<u8> = samples_i16.iter().flat_map(|s| s.to_le_bytes()).collect();
        let wav = make_wav(1, 1, 22050, 16, &[], &raw, None);
        let (pcm, rate) = decode_wav(&wav).unwrap();
        assert_eq!(rate, 22050);
        assert_eq!(pcm.len(), 3);
        assert!((pcm[0] - 0.0).abs() < 1e-4);
        assert!((pcm[1] - 0.5).abs() < 1e-4);
        assert!((pcm[2] + 0.5).abs() < 1e-4);

        // Stereo downmix: (0.5 + -0.5) / 2 = 0.0
        let stereo_raw: Vec<u8> = [16384i16, -16384i16].iter().flat_map(|s| s.to_le_bytes()).collect();
        let wav2 = make_wav(1, 2, 16000, 16, &[], &stereo_raw, None);
        let (pcm2, rate2) = decode_wav(&wav2).unwrap();
        assert_eq!(rate2, 16000);
        assert_eq!(pcm2.len(), 1);
        assert!(pcm2[0].abs() < 1e-4);
    }

    #[test]
    fn decodes_wav_8bit_and_float32_with_extra_chunks() {
        let mut junk = Vec::new();
        junk.extend_from_slice(b"JUNK");
        junk.extend_from_slice(&3u32.to_le_bytes());
        junk.extend_from_slice(&[1, 2, 3, 0]); // odd size padded to 4 bytes
        let wav8 = make_wav(1, 1, 8000, 8, &junk, &[128, 192, 64], None);
        let (pcm8, rate8) = decode_wav(&wav8).unwrap();
        assert_eq!(rate8, 8000);
        assert!((pcm8[0] - 0.0).abs() < 1e-2);
        assert!((pcm8[1] - 0.5).abs() < 1e-2);
        assert!((pcm8[2] + 0.5).abs() < 1e-2);

        let raw_f32: Vec<u8> = [0.25f32, -0.75f32].iter().flat_map(|f| f.to_le_bytes()).collect();
        let wavf = make_wav(3, 1, 48000, 32, &[], &raw_f32, None);
        let (pcmf, ratef) = decode_wav(&wavf).unwrap();
        assert_eq!(ratef, 48000);
        assert!((pcmf[0] - 0.25).abs() < 1e-6);
        assert!((pcmf[1] + 0.75).abs() < 1e-6);
    }

    #[test]
    fn decodes_streamed_wav_with_placeholder_size() {
        let raw: Vec<u8> = [8192i16, -8192i16].iter().flat_map(|s| s.to_le_bytes()).collect();
        let wav = make_wav(1, 1, 22050, 16, &[], &raw, Some(0x7fff_f000));
        let (pcm, rate) = decode_wav(&wav).unwrap();
        assert_eq!(rate, 22050);
        assert_eq!(pcm.len(), 2);
        assert!((pcm[0] - 0.25).abs() < 1e-4);
    }

    #[test]
    fn rejects_invalid_wav_header() {
        assert!(decode_wav(b"not a wav").is_err());
        assert!(decode_wav(b"RIFF\x00\x00\x00\x00WAVE").is_err());
    }
}
