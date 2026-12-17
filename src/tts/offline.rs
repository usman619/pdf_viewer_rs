//! Offline TTS fallback: prefers `piper` (binary + `.onnx` voice model under
//! `~/.local/share/piper` or `PDFV_PIPER_MODEL`), else `espeak-ng` / `espeak`.
//! Synthesizes WAV audio into the same CRC-keyed cache (without colliding with
//! Edge entries) and generates approximate sentence timing cues from text length.

use super::edge::{cache_dir, Cue};
use super::text::Chunk;
use gtk::glib;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

#[derive(Clone, Debug)]
pub enum OfflineBackend {
    Piper { bin: PathBuf, model: PathBuf },
    Espeak { bin: PathBuf },
}

impl OfflineBackend {
    pub fn tag(&self) -> &'static str {
        match self {
            Self::Piper { .. } => "piper",
            Self::Espeak { .. } => "espeak",
        }
    }

    pub fn display_label(&self) -> &'static str {
        match self {
            Self::Piper { .. } => "offline voice (piper)",
            Self::Espeak { .. } => "offline voice",
        }
    }

    pub fn voice_id(&self) -> String {
        match self {
            Self::Piper { model, .. } => model.file_stem().and_then(|s| s.to_str()).unwrap_or("piper").to_string(),
            Self::Espeak { .. } => "default".into(),
        }
    }
}

fn find_in_path(name: &str) -> Option<PathBuf> {
    if let Some(path) = std::env::var_os("PATH") {
        for d in std::env::split_paths(&path) {
            let p = d.join(name);
            if p.is_file() {
                return Some(p);
            }
        }
    }
    None
}

/// Find the first `.onnx` voice model under `dir` (checking `dir` and immediate subdirectories).
pub fn find_onnx_model(dir: &Path) -> Option<PathBuf> {
    let mut files = Vec::new();
    let mut subdirs = Vec::new();
    let rd = std::fs::read_dir(dir).ok()?;
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_file() && p.extension().is_some_and(|e| e == "onnx") {
            files.push(p);
        } else if p.is_dir() {
            subdirs.push(p);
        }
    }
    files.sort();
    if let Some(f) = files.into_iter().next() {
        return Some(f);
    }
    subdirs.sort();
    for sd in subdirs {
        if let Ok(rd2) = std::fs::read_dir(&sd) {
            let mut nested: Vec<PathBuf> = rd2
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.extension().is_some_and(|e| e == "onnx"))
                .collect();
            nested.sort();
            if let Some(f) = nested.into_iter().next() {
                return Some(f);
            }
        }
    }
    None
}

fn detect_piper() -> Option<OfflineBackend> {
    let bin = std::env::var_os("PDFV_PIPER")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| find_in_path("piper"))
        .or_else(|| {
            let p = glib::home_dir().join(".local/bin/piper");
            p.is_file().then_some(p)
        })?;
    let model = std::env::var_os("PDFV_PIPER_MODEL")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| find_onnx_model(&glib::user_data_dir().join("piper")))?;
    Some(OfflineBackend::Piper { bin, model })
}

fn detect_espeak() -> Option<OfflineBackend> {
    let bin = std::env::var_os("PDFV_ESPEAK")
        .map(PathBuf::from)
        .filter(|p| p.is_file())
        .or_else(|| find_in_path("espeak-ng"))
        .or_else(|| find_in_path("espeak"))?;
    Some(OfflineBackend::Espeak { bin })
}

/// Detect the best available local offline synthesizer (prefers Piper, else espeak-ng/espeak).
pub fn available_offline() -> Option<OfflineBackend> {
    static BACKEND: OnceLock<Option<OfflineBackend>> = OnceLock::new();
    BACKEND.get_or_init(|| detect_piper().or_else(detect_espeak)).clone()
}

/// CRC32-keyed WAV cache path; includes engine tag so entries never collide with Edge or other engines.
pub fn cache_path(engine_tag: &str, voice_id: &str, rate: i32, text: &str) -> PathBuf {
    let key = format!("{engine_tag}|{voice_id}|{rate}|{text}");
    let name = format!("{:08x}{:04x}", crc32fast::hash(key.as_bytes()), text.len() & 0xffff);
    cache_dir().join(format!("{name}.wav"))
}

pub fn rate_to_espeak_wpm(rate: i32) -> u32 {
    (175.0 * (1.0 + rate as f64 / 100.0)).round().clamp(80.0, 450.0) as u32
}

pub fn rate_to_piper_length_scale(rate: i32) -> f64 {
    (1.0 / (1.0 + rate as f64 / 100.0)).clamp(0.4, 2.5)
}

pub fn synth(backend: &OfflineBackend, rate: i32, text: &str, wav: &Path) -> Result<(), String> {
    if wav.exists() {
        return Ok(());
    }
    std::fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
    let tmp = wav.with_extension("wav.part");
    let res = match backend {
        OfflineBackend::Piper { bin, model } => synth_piper(bin, model, rate, text, &tmp),
        OfflineBackend::Espeak { bin } => synth_espeak(bin, rate, text, &tmp),
    };
    if let Err(e) = res {
        let _ = std::fs::remove_file(&tmp);
        return Err(e);
    }
    std::fs::rename(&tmp, wav).map_err(|e| e.to_string())
}

fn wait_with_timeout(child: &mut std::process::Child, timeout: Duration, name: &str) -> Result<std::process::ExitStatus, String> {
    let t0 = Instant::now();
    loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            return Ok(s);
        }
        if t0.elapsed() > timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(format!("{name} timed out"));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

fn synth_piper(bin: &Path, model: &Path, rate: i32, text: &str, out_wav: &Path) -> Result<(), String> {
    let scale = format!("{:.3}", rate_to_piper_length_scale(rate));
    let mut child = Command::new(bin)
        .arg("--model")
        .arg(model)
        .arg("--length_scale")
        .arg(&scale)
        .arg("--output_file")
        .arg(out_wav)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot run piper: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(text.as_bytes());
        let _ = stdin.write_all(b"\n");
    }
    let status = wait_with_timeout(&mut child, Duration::from_secs(30), "piper")?;
    if !status.success() || out_wav.metadata().map(|m| m.len() == 0).unwrap_or(true) {
        return Err("Offline TTS (piper) failed".into());
    }
    Ok(())
}

fn synth_espeak(bin: &Path, rate: i32, text: &str, out_wav: &Path) -> Result<(), String> {
    let wpm = rate_to_espeak_wpm(rate).to_string();
    let mut child = Command::new(bin)
        .arg("-s")
        .arg(&wpm)
        .arg("-w")
        .arg(out_wav)
        .arg("--")
        .arg(text)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot run espeak: {e}"))?;
    let status = wait_with_timeout(&mut child, Duration::from_secs(20), "espeak")?;
    if !status.success() || out_wav.metadata().map(|m| m.len() == 0).unwrap_or(true) {
        return Err("Offline TTS (espeak) failed".into());
    }
    Ok(())
}

/// Synthesize approximate sentence timing cues proportionally from text length
/// when an offline backend does not emit subtitles.
pub fn synthesize_cues(ch: &Chunk, duration_secs: f64) -> Vec<Cue> {
    let chars: Vec<char> = ch.text.chars().collect();
    let n = chars.len();
    if n == 0 || duration_secs <= 0.0 {
        return vec![];
    }
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut start = 0usize;
    for k in 0..n {
        if matches!(chars[k], '.' | '!' | '?' | '。' | '؟') && (k + 1 == n || chars[k + 1].is_whitespace()) {
            let next = chars.get(k + 2).copied().unwrap_or('A');
            let prev_short = (k >= 2 && chars[k - 2] == ' ') || k == 1;
            if !next.is_lowercase() && !(chars[k] == '.' && prev_short) {
                let mut a = start;
                while a < k + 1 && chars[a].is_whitespace() {
                    a += 1;
                }
                if a < k + 1 {
                    spans.push((a, k + 1));
                }
                start = k + 1;
            }
        }
    }
    while start < n && chars[start].is_whitespace() {
        start += 1;
    }
    if start < n {
        spans.push((start, n));
    }
    if spans.is_empty() {
        return vec![];
    }
    let weights: Vec<usize> = spans
        .iter()
        .map(|&(a, b)| chars[a..b].iter().filter(|c| c.is_alphanumeric()).count().max(1))
        .collect();
    let total: usize = weights.iter().sum();
    let mut t = 0.0;
    let mut out = Vec::with_capacity(spans.len());
    for ((a, b), w) in spans.into_iter().zip(weights) {
        let dt = duration_secs * (w as f64 / total as f64);
        out.push(Cue { start: t, end: t + dt, range: (a, b) });
        t += dt;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(text: &str) -> Chunk {
        Chunk { page: 0, text: text.into(), map: (0..text.chars().count()).collect(), para_end: false }
    }

    #[test]
    fn synthesize_cues_splits_and_scales_proportionally() {
        let ch = chunk("Hello. Second longer sentence!");
        let cues = synthesize_cues(&ch, 4.0);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0].range, (0, 6));
        assert_eq!(cues[1].range, (7, 30));
        assert!((cues[0].start - 0.0).abs() < 1e-6);
        assert!(cues[0].end < cues[1].end - cues[1].start);
        assert!((cues[1].end - 4.0).abs() < 1e-6);
    }

    #[test]
    fn synthesize_cues_handles_single_sentence_and_empty() {
        assert!(synthesize_cues(&chunk(""), 2.0).is_empty());
        let cues = synthesize_cues(&chunk("Just one phrase"), 3.0);
        assert_eq!(cues.len(), 1);
        assert_eq!(cues[0].range, (0, 15));
        assert!((cues[0].end - 3.0).abs() < 1e-6);
    }

    #[test]
    fn offline_cache_keys_do_not_collide_with_edge_or_each_other() {
        let edge = super::super::edge::cache_paths("default", 0, "hello").0;
        let piper = cache_path("piper", "default", 0, "hello");
        let espeak = cache_path("espeak", "default", 0, "hello");
        assert_ne!(edge, piper);
        assert_ne!(edge, espeak);
        assert_ne!(piper, espeak);
        assert_eq!(piper.extension().and_then(|e| e.to_str()), Some("wav"));
    }

    #[test]
    fn rate_conversions_clamp_sensibly() {
        assert_eq!(rate_to_espeak_wpm(0), 175);
        assert!(rate_to_espeak_wpm(-50) >= 80);
        assert!(rate_to_espeak_wpm(150) <= 450);
        assert!((rate_to_piper_length_scale(0) - 1.0).abs() < 1e-6);
        assert!(rate_to_piper_length_scale(100) < 1.0);
        assert!(rate_to_piper_length_scale(-50) > 1.0);
    }

    #[test]
    fn find_onnx_model_locates_nested_model() {
        let dir = std::env::temp_dir().join(format!("pdfv-piper-test-{}", std::process::id()));
        let sub = dir.join("en_US");
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&sub).unwrap();
        let model = sub.join("voice.onnx");
        std::fs::write(&model, b"fake").unwrap();
        assert_eq!(find_onnx_model(&dir), Some(model));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn espeak_synthesizes_decodable_wav_if_installed() {
        let Some(backend) = detect_espeak() else { return };
        let wav = std::env::temp_dir().join(format!("pdfv-espeak-test-{}.wav", std::process::id()));
        let _ = std::fs::remove_file(&wav);
        synth(&backend, 0, "Testing offline speech.", &wav).unwrap();
        let bytes = std::fs::read(&wav).unwrap();
        let (pcm, rate) = crate::audio::decode_wav(&bytes).unwrap();
        assert!(rate >= 8000);
        assert!(!pcm.is_empty());
        let _ = std::fs::remove_file(&wav);
    }
}
