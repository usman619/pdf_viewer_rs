//! Diagnostics printed to stderr when `PDFV_DEBUG` is set.

use std::sync::OnceLock;
use std::time::Instant;

pub fn enabled() -> bool {
    static ON: OnceLock<bool> = OnceLock::new();
    *ON.get_or_init(|| std::env::var_os("PDFV_DEBUG").is_some())
}

/// Print a timestamped line; the message is only built when debugging is on.
pub fn log(tag: &str, msg: impl FnOnce() -> String) {
    static T0: OnceLock<Instant> = OnceLock::new();
    if enabled() {
        eprintln!("[{tag} {:7.3}] {}", T0.get_or_init(Instant::now).elapsed().as_secs_f64(), msg());
    }
}

/// Logs a section of UI-thread work that took longer than 4 ms.
pub struct Timer(&'static str, Instant);

impl Timer {
    pub fn new(name: &'static str) -> Self {
        Timer(name, Instant::now())
    }
}

impl Drop for Timer {
    fn drop(&mut self) {
        let ms = self.1.elapsed().as_secs_f64() * 1000.0;
        if ms > 4.0 {
            log("pdfv", || format!("{} took {ms:.1} ms", self.0));
        }
    }
}
