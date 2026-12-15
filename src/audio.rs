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

/// Decode an MP3 to mono f32, resample to `out_rate` and locate the speech.
pub fn load_clip(path: &Path, out_rate: u32) -> Result<Pcm, String> {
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
