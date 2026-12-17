//! Shared size-bounded, least-recently-used cleanup for on-disk caches.

use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Delete the oldest files (by modification time) in `dir` until the total
/// size is at most `limit` bytes. `keep` is never deleted.
pub fn prune_lru(dir: &Path, limit: u64, keep: Option<&Path>) {
    let Ok(rd) = std::fs::read_dir(dir) else { return };
    let mut files: Vec<(SystemTime, u64, PathBuf)> = rd
        .flatten()
        .filter_map(|e| {
            let m = e.metadata().ok().filter(|m| m.is_file())?;
            Some((m.modified().ok()?, m.len(), e.path()))
        })
        .collect();
    let mut total: u64 = files.iter().map(|f| f.1).sum();
    files.sort();
    for (_, len, p) in files {
        if total <= limit {
            break;
        }
        if keep != Some(p.as_path()) {
            let _ = std::fs::remove_file(&p);
            total -= len;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn tmp(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("pdfv-test-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        std::fs::create_dir_all(&d).unwrap();
        d
    }

    fn file(dir: &Path, name: &str, len: usize, age_secs: u64) -> PathBuf {
        let p = dir.join(name);
        std::fs::write(&p, vec![0u8; len]).unwrap();
        let t = SystemTime::now() - Duration::from_secs(age_secs);
        std::fs::File::options().append(true).open(&p).unwrap().set_modified(t).unwrap();
        p
    }

    #[test]
    fn removes_oldest_first_until_under_limit() {
        let d = tmp("lru");
        let (old, mid, new) = (file(&d, "old", 100, 300), file(&d, "mid", 100, 200), file(&d, "new", 100, 100));
        prune_lru(&d, 200, None);
        assert!(!old.exists() && mid.exists() && new.exists());
        prune_lru(&d, 0, None);
        assert!(!mid.exists() && !new.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn never_removes_the_kept_file() {
        let d = tmp("keep");
        let (old, new) = (file(&d, "old", 100, 300), file(&d, "new", 100, 100));
        prune_lru(&d, 0, Some(&old));
        assert!(old.exists() && !new.exists());
        let _ = std::fs::remove_dir_all(&d);
    }

    #[test]
    fn missing_directory_is_fine() {
        prune_lru(Path::new("/nonexistent/pdfv-test"), 0, None);
    }
}
