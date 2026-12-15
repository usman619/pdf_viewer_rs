//! Opening documents without freezing the UI.
//!
//! Files on slow mounts (Google Drive via GNOME Online Accounts / gvfs,
//! rclone or other FUSE mounts, NFS/SMB) are streamed sequentially in large
//! chunks into a local cache on a background thread, with progress and
//! cancellation. Poppler then works on the local copy, so random access
//! never hits the network. Re-opening an unchanged file is instant.

use gio::prelude::*;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::time::Instant;

pub enum LoadMsg {
    Status(String),
    Progress { done: u64, total: u64 },
    Ready { local: PathBuf, name: String },
    Failed(String),
}

pub struct LoadHandle {
    pub cancellable: gio::Cancellable,
    pub rx: async_channel::Receiver<LoadMsg>,
}

const CHUNK: usize = 4 << 20; // 4 MiB sequential reads
const CACHE_LIMIT: u64 = 2 << 30; // 2 GiB of cached remote documents

pub fn cache_dir() -> PathBuf {
    glib::user_cache_dir().join("pdfv").join("docs")
}

/// True for paths where random access is expensive (network / FUSE / gvfs).
pub fn is_slow_path(p: &Path) -> bool {
    let s = p.to_string_lossy();
    if s.contains("/gvfs/") || s.contains("google-drive") {
        return true;
    }
    use std::os::unix::ffi::OsStrExt;
    let Ok(c) = std::ffi::CString::new(p.as_os_str().as_bytes()) else { return false };
    unsafe {
        let mut st: libc::statfs = std::mem::zeroed();
        if libc::statfs(c.as_ptr(), &mut st) != 0 {
            return false;
        }
        matches!(
            st.f_type as i64,
            0x6573_5546 /* FUSE */ | 0x6969 /* NFS */ | 0xFF53_4D42 /* CIFS */ | 0xFE53_4D42 /* SMB2 */ | 0x517B /* SMB */
        )
    }
}

pub fn start(uri: String) -> LoadHandle {
    let (tx, rx) = async_channel::unbounded();
    let cancellable = gio::Cancellable::new();
    let c2 = cancellable.clone();
    std::thread::Builder::new()
        .name("loader".into())
        .spawn(move || {
            if let Err(e) = run(&uri, &tx, &c2) {
                let _ = tx.send_blocking(LoadMsg::Failed(e));
            }
        })
        .ok();
    LoadHandle { cancellable, rx }
}

fn run(uri: &str, tx: &async_channel::Sender<LoadMsg>, cancel: &gio::Cancellable) -> Result<(), String> {
    let file = gio::File::for_uri(uri);

    // Fast path: ordinary local file.
    if let Some(p) = file.path() {
        if !is_slow_path(&p) {
            if !p.is_file() {
                return Err(format!("File not found: {}", p.display()));
            }
            let name = p.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
            let _ = tx.send_blocking(LoadMsg::Ready { local: p, name });
            return Ok(());
        }
    }

    let _ = tx.send_blocking(LoadMsg::Status("Connecting…".into()));
    let info = file
        .query_info(
            "standard::size,standard::display-name,time::modified",
            gio::FileQueryInfoFlags::NONE,
            Some(cancel),
        )
        .map_err(|e| format!("Cannot access file: {e}"))?;
    let total = info.size().max(0) as u64;
    let mtime = info.attribute_uint64("time::modified");
    let name = info.display_name().to_string();

    let dir = cache_dir();
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    let dest = dir.join(format!("{:08x}-{:x}-{:x}.pdf", crc32fast::hash(uri.as_bytes()), total, mtime));

    // Cached and unchanged → open immediately.
    if total > 0 && dest.metadata().map(|m| m.len() == total).unwrap_or(false) {
        touch(&dest);
        let _ = tx.send_blocking(LoadMsg::Ready { local: dest, name });
        return Ok(());
    }

    let _ = tx.send_blocking(LoadMsg::Status(format!("Downloading “{name}”…")));
    let part = dest.with_extension("part");
    let res = (|| -> Result<(), String> {
        let stream = file.read(Some(cancel)).map_err(|e| format!("Cannot read file: {e}"))?;
        let mut out = std::fs::File::create(&part).map_err(|e| e.to_string())?;
        let mut buf = vec![0u8; CHUNK];
        let mut done = 0u64;
        let mut last = Instant::now();
        loop {
            // read_all fills the whole buffer unless EOF → fewer round-trips.
            let (n, _) = stream
                .read_all(&mut buf[..], Some(cancel))
                .map_err(|e| if cancel.is_cancelled() { "Cancelled".to_string() } else { format!("Read error: {e}") })?;
            if n == 0 {
                break;
            }
            out.write_all(&buf[..n]).map_err(|e| e.to_string())?;
            done += n as u64;
            if last.elapsed().as_millis() > 80 {
                last = Instant::now();
                let _ = tx.send_blocking(LoadMsg::Progress { done, total });
            }
            if n < CHUNK {
                break;
            }
        }
        out.flush().map_err(|e| e.to_string())?;
        Ok(())
    })();
    if let Err(e) = res {
        let _ = std::fs::remove_file(&part);
        return Err(e);
    }
    std::fs::rename(&part, &dest).map_err(|e| e.to_string())?;
    prune(&dir, &dest);
    let _ = tx.send_blocking(LoadMsg::Ready { local: dest, name });
    Ok(())
}

fn touch(p: &Path) {
    if let Ok(f) = std::fs::File::options().append(true).open(p) {
        let _ = f.set_modified(std::time::SystemTime::now());
    }
}

/// Keep the document cache under CACHE_LIMIT, removing least recently used files.
fn prune(dir: &Path, keep: &Path) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(std::time::SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok()?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, p) in files {
        if total <= CACHE_LIMIT {
            break;
        }
        if p != keep {
            let _ = std::fs::remove_file(&p);
            total -= len;
        }
    }
}
