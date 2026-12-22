//! Edge TTS backend: the `edge-tts` CLI, the CRC32-keyed audio cache, and
//! subtitle (SRT) parsing used to time the on-page sentence highlight.

use super::text::Chunk;
use gtk::glib;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

/// A spoken span of a chunk: seconds into the clip → chunk char range.
pub struct Cue {
    pub start: f64,
    pub end: f64,
    pub range: (usize, usize),
}

pub fn edge_tts_bin() -> Option<&'static PathBuf> {
    static BIN: OnceLock<Option<PathBuf>> = OnceLock::new();
    BIN.get_or_init(|| {
        if let Some(p) = std::env::var_os("PDFV_EDGE_TTS") {
            return Some(PathBuf::from(p));
        }
        if let Some(path) = std::env::var_os("PATH") {
            for d in std::env::split_paths(&path) {
                let p = d.join("edge-tts");
                if p.is_file() {
                    return Some(p);
                }
            }
        }
        let home = glib::home_dir();
        ["anaconda3/bin", "miniconda3/bin", "miniforge3/bin", ".local/bin", ".venv/bin"]
            .iter()
            .map(|d| home.join(d).join("edge-tts"))
            .find(|p| p.is_file())
    })
    .as_ref()
}

/// Audio cache budget.
const CACHE_LIMIT: u64 = 300 << 20;

pub fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("pdfv").join("tts")
}

pub fn cache_paths(voice: &str, rate: i32, text: &str) -> (PathBuf, PathBuf) {
    let key = format!("{voice}|{rate}|{text}");
    let name = format!("{:08x}{:04x}", crc32fast::hash(key.as_bytes()), text.len() & 0xffff);
    let d = cache_dir();
    (d.join(format!("{name}.mp3")), d.join(format!("{name}.srt")))
}

/// Error returned when Edge has nothing to say for a chunk (e.g. "…" or "•").
/// Not a connection problem: the chunk is skipped silently.
pub const NO_AUDIO: &str = "Edge TTS returned no audio for this text";

/// Attempts per chunk and the wait before each retry. Edge requests fail now
/// and then (dropped WebSocket, brief Wi-Fi hiccup, server throttling); a
/// quick retry almost always succeeds.
const ATTEMPTS: u32 = 3;
const RETRY_DELAYS_MS: [u64; 2] = [400, 1200];
/// Per-attempt limit; a healthy request takes ~1.5 s.
const ATTEMPT_TIMEOUT: Duration = Duration::from_secs(15);

pub fn synth(voice: &str, rate: i32, text: &str, mp3: &Path, srt: &Path) -> Result<(), String> {
    if mp3.exists() {
        return Ok(()); // CRC cache hit
    }
    let mut last = String::new();
    for attempt in 0..ATTEMPTS {
        if attempt > 0 {
            std::thread::sleep(Duration::from_millis(RETRY_DELAYS_MS[(attempt - 1) as usize]));
        }
        match synth_edge(voice, rate, text, mp3, srt) {
            Ok(()) => return Ok(()),
            Err(e) if e == NO_AUDIO => return Err(e),
            Err(e) => {
                super::dbg(|| format!("edge-tts attempt {} failed: {e}", attempt + 1));
                last = e;
            }
        }
    }
    Err(last)
}

fn synth_edge(voice: &str, rate: i32, text: &str, mp3: &Path, srt: &Path) -> Result<(), String> {
    let bin = edge_tts_bin().ok_or("edge-tts not found")?;
    std::fs::create_dir_all(cache_dir()).map_err(|e| e.to_string())?;
    let tmp_mp3 = mp3.with_extension("mp3.part");
    let tmp_srt = srt.with_extension("srt.part");
    let mut child = Command::new(bin)
        .arg(format!("--voice={voice}"))
        .arg(format!("--rate={rate:+}%"))
        .arg(format!("--text={text}"))
        .arg("--write-media")
        .arg(&tmp_mp3)
        .arg("--write-subtitles")
        .arg(&tmp_srt)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Cannot run edge-tts: {e}"))?;
    let t0 = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait().map_err(|e| e.to_string())? {
            break s;
        }
        if t0.elapsed() > ATTEMPT_TIMEOUT {
            let _ = child.kill();
            let _ = child.wait();
            return Err("Edge TTS timed out".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    };
    let ok = status.success() && tmp_mp3.metadata().map(|m| m.len() > 0).unwrap_or(false);
    if !ok {
        let mut err = String::new();
        if let Some(mut e) = child.stderr.take() {
            use std::io::Read;
            let _ = e.read_to_string(&mut err);
        }
        let _ = std::fs::remove_file(&tmp_mp3);
        let _ = std::fs::remove_file(&tmp_srt);
        if err.contains("NoAudioReceived") {
            return Err(NO_AUDIO.into());
        }
        let line = err.lines().rev().find(|l| !l.trim().is_empty()).unwrap_or("unknown error").to_string();
        return Err(format!("Edge TTS failed: {line}"));
    }
    let _ = std::fs::rename(&tmp_srt, srt);
    std::fs::rename(&tmp_mp3, mp3).map_err(|e| e.to_string())
}

fn parse_time(s: &str) -> Option<i64> {
    // 00:00:01,200
    let s = s.trim().replace(',', ".");
    let mut parts = s.split(':');
    let h: f64 = parts.next()?.parse().ok()?;
    let m: f64 = parts.next()?.parse().ok()?;
    let sec: f64 = parts.next()?.parse().ok()?;
    Some(((h * 3600.0 + m * 60.0 + sec) * 1e6) as i64)
}

pub fn parse_srt(s: &str) -> Vec<(i64, i64, String)> {
    let mut out = vec![];
    for block in s.replace("\r\n", "\n").split("\n\n") {
        let mut lines = block.lines().filter(|l| !l.trim().is_empty());
        let Some(mut l) = lines.next() else { continue };
        if !l.contains("-->") {
            match lines.next() {
                Some(n) => l = n,
                None => continue,
            }
        }
        let Some((a, b)) = l.split_once("-->") else { continue };
        let (Some(a), Some(b)) = (parse_time(a), parse_time(b)) else { continue };
        out.push((a, b, lines.collect::<Vec<_>>().join(" ")));
    }
    out
}

/// Map spoken subtitle cues back to chunk character ranges (alnum matching).
pub fn map_cues(ch: &Chunk, cues: &[(i64, i64, String)]) -> Vec<Cue> {
    let tchars: Vec<char> = ch.text.chars().collect();
    let alnum: Vec<(char, usize)> = tchars
        .iter()
        .enumerate()
        .filter(|(_, c)| c.is_alphanumeric())
        .flat_map(|(i, c)| c.to_lowercase().map(move |l| (l, i)))
        .collect();
    let mut out = vec![];
    let mut cursor = 0;
    for (a, b, text) in cues {
        let q: Vec<char> = text.chars().filter(|c| c.is_alphanumeric()).flat_map(|c| c.to_lowercase()).collect();
        if q.is_empty() || q.len() > alnum.len() {
            continue;
        }
        let found = (cursor..=alnum.len() - q.len()).find(|&s| q.iter().enumerate().all(|(k, c)| alnum[s + k].0 == *c));
        if let Some(s) = found {
            let e = s + q.len() - 1;
            out.push(Cue { start: *a as f64 / 1e6, end: *b as f64 / 1e6, range: (alnum[s].1, alnum[e].1 + 1) });
            cursor = e + 1;
        }
    }
    out
}

/// Keep the TTS cache bounded (called at startup, off the UI thread).
pub fn prune_cache() {
    std::thread::spawn(|| {
        let dir = cache_dir();
        if let Ok(rd) = std::fs::read_dir(&dir) {
            // Leftovers from older versions / interrupted downloads.
            for e in rd.flatten() {
                if e.path().extension().is_some_and(|x| x == "trim" || x == "part") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        crate::cache::prune_lru(&dir, CACHE_LIMIT, None);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn chunk(text: &str) -> Chunk {
        Chunk { page: 0, text: text.into(), map: (0..text.chars().count()).collect(), para_end: false }
    }

    #[test]
    fn parses_srt_times() {
        assert_eq!(parse_time("00:00:01,200"), Some(1_200_000));
        assert_eq!(parse_time("01:02:03.500"), Some(3_723_500_000));
        assert_eq!(parse_time("nonsense"), None);
    }

    #[test]
    fn parses_srt_blocks() {
        let srt = "1\n00:00:00,100 --> 00:00:01,000\nHello there.\n\n2\r\n00:00:01,200 --> 00:00:02,000\nSecond\nline.\n";
        let cues = parse_srt(srt);
        assert_eq!(cues.len(), 2);
        assert_eq!(cues[0], (100_000, 1_000_000, "Hello there.".to_string()));
        assert_eq!(cues[1].2, "Second line.");
    }

    #[test]
    fn maps_cues_to_text_ranges() {
        let ch = chunk("Hello there. How are you?");
        let cues = map_cues(&ch, &parse_srt("1\n00:00:00,000 --> 00:00:01,000\nHello there.\n\n2\n00:00:01,000 --> 00:00:02,000\nHow are you?\n"));
        assert_eq!(cues.len(), 2);
        // Ranges end at the last spoken letter (punctuation excluded).
        assert_eq!(cues[0].range, (0, 11));
        assert_eq!(cues[1].range, (13, 24));
        assert!((cues[1].start - 1.0).abs() < 1e-9);
    }

    #[test]
    fn cache_key_depends_on_voice_rate_and_text() {
        let base = cache_paths("v", 0, "text").0;
        assert_eq!(base, cache_paths("v", 0, "text").0);
        assert_ne!(base, cache_paths("w", 0, "text").0);
        assert_ne!(base, cache_paths("v", 10, "text").0);
        assert_ne!(base, cache_paths("v", 0, "other").0);
    }
}
