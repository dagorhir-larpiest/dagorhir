//! One tracing setup for every binary.
//!
//! Filter with `LARP_LOG` (falls back to `RUST_LOG`), e.g.
//! `LARP_LOG=larp_loader=trace,info`. A plain release build logs info
//! and above whatever the filter asks for; a build with the `diagnostics`
//! feature can log every level and by default logs the layer's own debug
//! lines too.
//!
//! # Levels
//!
//! - `error`: something failed and has consequences the layer cannot
//!   cover (the device is removed, a call with no fallback fails).
//! - `warn`: something went wrong or is not supported and the layer fell
//!   back in a way that may show (a feature refused, a file missing, a view
//!   left null). Once per kind, with a count if it repeats; never for an
//!   expected event.
//! - `info`, what a release build shows: what is running (build, console,
//!   title, device, the settings and switches in effect, the upscaler),
//!   milestones (the world is running, the title exited), and the periodic
//!   frame line with the presents' timing. A few dozen lines at the start,
//!   then a few lines each report.
//! - `debug`, what a diagnostics build shows: the periodic reports of
//!   counters, once-per-kind notes, the debugging switches' states, and
//!   events that come at most a few hundred times a run.
//! - `trace`: one line per object, call or frame beyond that; shown only
//!   when `LARP_LOG` asks for it.
//!
//! # Form
//!
//! - A message starts with its subject and a colon (`copy queue: ...`,
//!   `pipelines: ...`): the thing it is about, in plain words, not the
//!   module, which the target already names.
//! - Then what happened, in plain words. A report says what it counts and
//!   over what (`per frame`, `since the last line`).
//! - Every number has a label and a unit (`sent 12.3 MB/frame`,
//!   `waited 0.4 ms`); identifiers are fields (`hash=...`).
//! - No history and no commentary: no "as before", run names, or why the
//!   code is as it is. That is for comments.
//! - A count that shows a wrong premise when it is not 0 says `expected 0`.
//! - A long report continues on lines indented two spaces; no line much
//!   past 200 characters.

use std::io::{self, Seek, Write};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};
use std::sync::mpsc::{self, SyncSender};
use std::thread::JoinHandle;
use tracing_subscriber::EnvFilter;
use tracing_subscriber::filter::LevelFilter;
use tracing_subscriber::fmt::MakeWriter;
use tracing_subscriber::layer::SubscriberExt;
use tracing_subscriber::util::SubscriberInitExt;

/// The most verbose level this build can log.
const CAP: LevelFilter = if cfg!(feature = "diagnostics") {
    LevelFilter::TRACE
} else {
    LevelFilter::INFO
};

/// The filter without `LARP_LOG`: info, and in a diagnostics build the
/// debug lines of the layer's own crates (every target starting `larp`).
const DEFAULT: &str = if cfg!(feature = "diagnostics") {
    "info,larp=debug"
} else {
    "info"
};

type Message = (Vec<u8>, Option<SyncSender<()>>);
static BASIC: std::sync::OnceLock<SyncSender<Message>> = std::sync::OnceLock::new();

/// TerminateProcess skips the log guard. Only on a fatal exit, give the
/// writer up to 250 ms to finish messages already queued, including the cause.
pub fn finish_on_failure() {
    let Some(queue) = BASIC.get() else { return };
    let (done, wait) = mpsc::sync_channel(1);
    if queue.try_send((Vec::new(), Some(done))).is_ok() {
        let _ = wait.recv_timeout(std::time::Duration::from_millis(250));
    }
}

/// Keeps the optional background log writer alive and drains it on exit.
pub struct LogGuard {
    queue: Option<SyncSender<Message>>,
    worker: Option<JoinHandle<()>>,
    pub basic: bool,
}

impl Drop for LogGuard {
    fn drop(&mut self) {
        if let Some(queue) = self.queue.take() {
            let _ = queue.send((Vec::new(), None));
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

static DROPPED: AtomicU64 = AtomicU64::new(0);

struct LogWriter { queue: Option<SyncSender<Message>>, basic: bool }

enum EventWriter<'a> {
    Queued(&'a SyncSender<Message>),
    Stderr(io::Stderr),
}

impl Write for EventWriter<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        match self {
            Self::Queued(queue) => {
                if !bytes.is_empty() && queue.try_send((bytes.to_vec(), None)).is_err() {
                    DROPPED.fetch_add(1, Relaxed);
                }
                Ok(bytes.len())
            }
            Self::Stderr(stderr) => stderr.write(bytes),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Self::Queued(_) => Ok(()),
            Self::Stderr(stderr) => stderr.flush(),
        }
    }
}

impl<'a> MakeWriter<'a> for LogWriter {
    type Writer = EventWriter<'a>;

    fn make_writer(&'a self) -> Self::Writer {
        EventWriter::Stderr(io::stderr())
    }

    fn make_writer_for(&'a self, metadata: &tracing::Metadata<'_>) -> Self::Writer {
        // With a file enabled even warnings and errors go through the worker.
        if (self.basic || *metadata.level() >= tracing::Level::INFO) && let Some(queue) = &self.queue {
            EventWriter::Queued(queue)
        } else {
            self.make_writer()
        }
    }
}

// Keep only startup and graphics milestones, periodic frame reports and
// problems. Omit paths, including user profile and game directories.
fn write_basic(file: &mut impl Write, bytes: &[u8]) {
    let line = String::from_utf8_lossy(bytes);
    if line.contains("landing at the removal, submission ") {
        return;
    }
    let problem = line.contains(" WARN ") || line.contains(" ERROR ");
    if !problem && !["host device:", "graphics pipeline residency", "resident pipeline inventory",
        "DLSS: feature made", "host ray tracing:", " fps, "].iter().any(|key| line.contains(key)) {
        return;
    }
    if let Some((fps, _)) = line.split_once(" fps, ") && !fps.contains(['\\', '/']) {
        let _ = writeln!(file, "{fps} fps");
    } else if let Some((prefix, _)) = line.split_once(['\\', '/']) {
        // A path may be part of an error. Keep its source and the description.
        let _ = writeln!(file, "{} [path omitted]", prefix.rsplit_once(' ').map_or("", |(s, _)| s));
    } else {
        let _ = file.write_all(bytes);
    }
}

const BASIC_LIMIT: usize = 30 * 1024 * 1024;

// Keep a single current log. Restart it at a record boundary so a full
// file never prevents the last error from being written.
fn append_basic(file: &mut std::fs::File, used: &mut usize, record: &[u8]) -> io::Result<()> {
    let record = &record[..record.len().min(BASIC_LIMIT)];
    if *used + record.len() > BASIC_LIMIT {
        file.rewind()?;
        file.set_len(0)?;
        *used = 0;
    }
    file.write_all(record)?;
    *used += record.len();
    Ok(())
}

fn background_writer(basic: bool) -> LogGuard {
    let mut file = if basic {
        std::env::current_exe().ok().and_then(|exe| std::fs::File::create(exe.with_file_name("dagorhir.log")).ok())
    } else {
        None
    };
    let basic = file.is_some();
    let mut guard = LogGuard { queue: None, worker: None, basic: false };
    if basic || std::env::var_os("LARP_ASYNC_LOG").is_some_and(|v| v == "1") {
        let (queue, receive) = mpsc::sync_channel::<Message>(512);
        if let Ok(worker) = std::thread::Builder::new().name("larp-log".into()).spawn(move || {
            let mut stderr = io::stderr();
            let mut used = 0;
            let mut record = Vec::new();
            while let Ok((bytes, done)) = receive.recv() {
                if bytes.is_empty() {
                    if let Some(done) = done {
                        let _ = done.send(());
                    }
                    break;
                }
                if let Some(log) = &mut file {
                    record.clear();
                    write_basic(&mut record, &bytes);
                    if !record.is_empty() && append_basic(log, &mut used, &record).is_err() {
                        file = None;
                    }
                }
                let _ = stderr.write_all(&bytes);
                let dropped = DROPPED.swap(0, Relaxed);
                if dropped != 0 {
                    let _ = writeln!(stderr, "logging: discarded {dropped} messages while the log writer was busy");
                }
            }
        }) {
            if basic {
                let _ = BASIC.set(queue.clone());
            }
            guard.basic = basic;
            guard.queue = Some(queue);
            guard.worker = Some(worker);
        }
    }
    guard
}

pub fn init(basic: bool) -> LogGuard {
    let filter = std::env::var("LARP_LOG")
        .or_else(|_| std::env::var("RUST_LOG"))
        .ok()
        .and_then(|v| EnvFilter::try_new(v).ok())
        .unwrap_or_else(|| EnvFilter::new(DEFAULT));
    let guard = background_writer(basic);
    let _ = tracing_subscriber::registry()
        .with(CAP)
        .with(filter)
        .with(
            tracing_subscriber::fmt::layer()
                .with_target(true)
                .with_ansi(!guard.basic)
                .with_writer(LogWriter { queue: guard.queue.clone(), basic: guard.basic }),
        )
        .try_init();
    guard
}
