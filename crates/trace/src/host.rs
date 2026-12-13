use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    thread::{self, ThreadId},
    time::Instant,
    vec::Vec,
};

use crate::{
    MAX_TRACKS, TraceCapture, TraceClock, flush, init,
    parse::{ParsedCapture, capture_to_parsed},
    perfetto::{PerfettoError, build_perfetto},
};

const TRACK_LABELS: [&str; MAX_TRACKS] = [
    "main", "thread 1", "thread 2", "thread 3", "thread 4", "thread 5", "thread 6", "thread 7",
];

/// Host clock backed by `std::time::Instant` (nanoseconds) with per-thread tracks.
pub struct StdClock {
    epoch: OnceLock<Instant>,
    threads: Mutex<Vec<ThreadId>>,
}

impl StdClock {
    pub const fn new() -> Self {
        Self {
            epoch: OnceLock::new(),
            threads: Mutex::new(Vec::new()),
        }
    }
}

impl Default for StdClock {
    fn default() -> Self {
        Self::new()
    }
}

impl TraceClock for StdClock {
    fn on_init(&self) {
        let _ = self.epoch.get_or_init(Instant::now);
        if let Ok(mut threads) = self.threads.lock() {
            threads.clear();
            threads.push(thread::current().id());
        }
    }

    fn cycle_hz(&self) -> u32 {
        1_000_000_000
    }

    fn now_cycles(&self) -> u64 {
        let epoch = self.epoch.get_or_init(Instant::now);
        u64::try_from(epoch.elapsed().as_nanos()).unwrap_or(u64::MAX)
    }

    fn track_id(&self) -> u8 {
        let current = thread::current().id();
        let Ok(mut threads) = self.threads.lock() else {
            return 0;
        };
        if let Some(pos) = threads.iter().position(|id| *id == current) {
            return pos as u8;
        }
        if threads.len() < MAX_TRACKS {
            let pos = threads.len();
            threads.push(current);
            pos as u8
        } else {
            (MAX_TRACKS - 1) as u8
        }
    }

    fn track_name(&self, track_id: u8) -> &'static str {
        TRACK_LABELS
            .get(usize::from(track_id))
            .copied()
            .unwrap_or("thread")
    }
}

static STD_CLOCK: StdClock = StdClock::new();
static COLLECTED_CAPTURES: Mutex<Vec<ParsedCapture>> = Mutex::new(Vec::new());

fn collect_capture_sink(capture: &TraceCapture) {
    let parsed = capture_to_parsed(capture);
    if let Ok(mut captures) = COLLECTED_CAPTURES.lock() {
        captures.push(parsed);
    }
}

#[derive(Debug)]
pub enum PerfettoFileError {
    Perfetto(PerfettoError),
    Io(io::Error),
}

impl core::fmt::Display for PerfettoFileError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Perfetto(err) => write!(f, "{err}"),
            Self::Io(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for PerfettoFileError {}

impl From<PerfettoError> for PerfettoFileError {
    fn from(value: PerfettoError) -> Self {
        Self::Perfetto(value)
    }
}

impl From<io::Error> for PerfettoFileError {
    fn from(value: io::Error) -> Self {
        Self::Io(value)
    }
}

/// RAII handle returned by [`init_perfetto_file`].
///
/// Flushes any remaining trace data and writes the `.pftrace` file on [`Self::finish`] or drop.
pub struct PerfettoFileGuard {
    output_path: PathBuf,
    finished: bool,
}

impl PerfettoFileGuard {
    pub fn output_path(&self) -> &Path {
        &self.output_path
    }

    /// Flushes remaining captures and writes the Perfetto trace file.
    pub fn finish(mut self) -> Result<PathBuf, PerfettoFileError> {
        self.finished = true;
        write_collected_to_file(&self.output_path)?;
        Ok(self.output_path.clone())
    }
}

impl Drop for PerfettoFileGuard {
    fn drop(&mut self) {
        if !self.finished {
            let _ = write_collected_to_file(&self.output_path);
        }
    }
}

fn write_collected_to_file(path: &Path) -> Result<(), PerfettoFileError> {
    let _ = flush();

    let captures = {
        let mut guard = COLLECTED_CAPTURES
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        core::mem::take(&mut *guard)
    };

    if captures.is_empty() {
        return Ok(());
    }

    let bytes = build_perfetto(&captures)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, bytes)?;
    Ok(())
}

/// Initializes host tracing with [`StdClock`] and collects flushed captures to
/// write a Perfetto `.pftrace` file when the returned guard finishes or drops.
pub fn init_perfetto_file(output_path: impl Into<PathBuf>) -> PerfettoFileGuard {
    if let Ok(mut guard) = COLLECTED_CAPTURES.lock() {
        guard.clear();
    }
    init(&STD_CLOCK, Some(collect_capture_sink));

    PerfettoFileGuard {
        output_path: output_path.into(),
        finished: false,
    }
}

#[cfg(test)]
mod tests {
    use std::{format, fs};

    use super::init_perfetto_file;

    #[test]
    fn perfetto_file_guard_writes_valid_trace() {
        let _lock = crate::recording::test_lock();
        let path = std::env::temp_dir().join(format!(
            "inkpaper-trace-test-{}.pftrace",
            std::process::id(),
        ));
        let _ = fs::remove_file(&path);

        let guard = init_perfetto_file(&path);
        {
            let _span = crate::span!(target: "host.test", "work", item = 1u32);
            crate::gauge!(target: "host.mem", "used", 1024usize, unit: "bytes");
        }
        let written = guard.finish().unwrap();
        assert_eq!(written, path);

        let bytes = fs::read(&path).unwrap();
        assert!(!bytes.is_empty());
        assert!(bytes.windows(9).any(|w| w == b"host.test"));
        assert!(bytes.windows(4).any(|w| w == b"work"));
        assert!(bytes.windows(4).any(|w| w == b"used"));

        let _ = fs::remove_file(&path);
    }
}
