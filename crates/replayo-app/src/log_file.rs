//! Writes everything Replayo does to `replayo.log`, so that a problem on somebody's computer can be
//! understood from the file alone.
//!
//! Each line goes to Windows before the call returns, so the last ones survive a crash of Replayo,
//! also one inside a graphics driver. A thread of its own then has Windows put them on the disk,
//! for crashes of the whole computer. What happens for every picture or sound is not logged one by
//! one: `replayo_capture::stats` counts it and logs a summary.
//!
//! A full file becomes `replayo.older.log` and a new one is started, so the newest lines are always
//! there. The logs of the last two runs are kept too.

use std::fs::{File, TryLockError};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use craft::platform::logs::{Filter, LogFile, LogNames, format_line, rotate};
use log::{Level, LevelFilter, Log, Metadata, Record};

/// What is logged unless `RUST_LOG` says otherwise. The app's own crate is `Replayo`.
const FILTER: &str = "warn,Replayo*=debug,replayo*=debug,filmcraft*=info,filmcraft_platform*=debug";
/// Size at which a file is full. At most five of them exist.
const MAX_BYTES: u64 = 8 << 20;
/// The beginning of a run tells what computer this is and is repeated in every new file.
const HEAD_BYTES: usize = 48 << 10;
/// Lines kept while there is no file yet.
const MAX_EARLY_BYTES: usize = 1 << 20;
/// Shortest time between two requests to put the file on the disk.
const DISK_INTERVAL: Duration = Duration::from_secs(1);

/// Longest wait for a copy of Replayo that is ending.
const OTHER_COPY_TIMEOUT: Duration = Duration::from_secs(5);

const OPENED: &str = "=== Replayo";
const CLOSED: &str = "=== Replayo closed normally";
/// Starts a line that a checking process has logged.
const FORWARDED: &str = "log ";

/// The open log file.
struct Output {
    /// Also holds the lock that tells other copies of Replayo that the file is in use.
    log: LogFile,
    written: u64,
}

struct State {
    output: Option<Output>,
    /// The first lines of this run.
    head: String,
    /// Lines from before the file was opened.
    early: String,
    /// Lines were written that may not be on the disk yet.
    dirty: bool,
}

struct FileLogger {
    filter: Filter,
    max_bytes: u64,
    state: Mutex<State>,
    written: Condvar,
}

impl FileLogger {
    fn new(filter: Filter, max_bytes: u64) -> Self {
        let state = State { output: None, head: String::new(), early: String::new(), dirty: false };
        Self { filter, max_bytes, state: Mutex::new(state), written: Condvar::new() }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn write(&self, line: &str) {
        let mut state = self.state();
        if state.head.len() + line.len() <= HEAD_BYTES {
            state.head.push_str(line);
        }
        let State { output, head, early, dirty } = &mut *state;
        let Some(open) = output else {
            if early.len() + line.len() <= MAX_EARLY_BYTES {
                early.push_str(line);
            }
            return;
        };
        if open.written + line.len() as u64 > self.max_bytes {
            open.start_over(head);
        }
        open.append(line);
        *dirty = true;
        drop(state);
        self.written.notify_one();
    }

    fn attach(&self, log: LogFile) {
        let mut state = self.state();
        let written = log.file.metadata().map_or(0, |m| m.len());
        let mut output = Output { log, written };
        output.append(&std::mem::take(&mut state.early));
        state.output = Some(output);
        state.dirty = true;
    }

    /// Has Windows put the lines on the disk whenever there are new ones. Never returns.
    fn keep_on_disk(&self) {
        loop {
            let mut state = self.state();
            while !state.dirty {
                state = self.written.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
            state.dirty = false;
            let file = state.output.as_ref().and_then(|o| o.log.file.try_clone().ok());
            // This can take long, and nobody may have to wait for it to log something.
            drop(state);
            if let Some(file) = file {
                let _ = file.sync_data();
            }
            std::thread::sleep(DISK_INTERVAL);
        }
    }
}

impl Output {
    fn append(&mut self, text: &str) {
        // Nothing can be done about a full disk, and nothing else should fail because of it.
        if self.log.file.write_all(text.as_bytes()).is_ok() {
            self.written += text.len() as u64;
        }
    }

    /// Moves the full file aside and begins a new one with the `head` of this run.
    fn start_over(&mut self, head: &str) {
        let path = self.log.path.clone();
        // Only the file with the usual name has a place for its older part.
        if path.file_name().is_some_and(|name| name == "replayo.log") {
            let _ = std::fs::rename(&path, path.with_file_name("replayo.older.log"));
        }
        let Ok(file) = File::create(&path) else {
            return;
        };
        self.log.file = file;
        self.written = 0;
        self.append(head);
        self.append("=== The log was full. Above is the start of this run again; replayo.older.log has what came between.\n");
    }
}

impl Log for FileLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.filter.level_for(metadata.target())
    }

    fn log(&self, record: &Record<'_>) {
        if !self.enabled(record.metadata()) {
            return;
        }
        let thread = std::thread::current();
        let line = format_line(
            &chrono::Local::now().format("%Y-%m-%d %H:%M:%S%.3f").to_string(),
            record.level(),
            thread.name().unwrap_or("?"),
            record.target(),
            &record.args().to_string(),
        );
        let _ = std::io::stderr().write_all(line.as_bytes());
        self.write(&line);
    }

    fn flush(&self) {}
}

fn filter() -> Filter {
    let spec = std::env::var("RUST_LOG").ok().filter(|s| !s.trim().is_empty());
    Filter::parse(spec.as_deref().unwrap_or(FILTER))
}

/// The log of this process, which keeps its lines in memory until [`ReplayoLog::open`].
pub struct ReplayoLog(Option<&'static FileLogger>);

/// Starts logging.
pub fn start() -> ReplayoLog {
    let filter = filter();
    let max = filter.max();
    let logger: &'static FileLogger = Box::leak(Box::new(FileLogger::new(filter, MAX_BYTES)));
    let installed = log::set_logger(logger).is_ok();
    if installed {
        log::set_max_level(max);
    }
    ReplayoLog(installed.then_some(logger))
}

impl ReplayoLog {
    /// Opens the log file in `dir` and says which program this is. `replaces_copy` means that
    /// another copy, which still writes to the file, is about to end.
    pub fn open(&self, dir: &Path, version: &str, replaces_copy: bool) {
        let Some(logger) = self.0 else {
            return;
        };
        if replaces_copy {
            wait_until_free(dir, OTHER_COPY_TIMEOUT);
        }
        let opened = rotate(dir, LogNames::new("replayo"));
        let usual = opened.as_ref().is_ok_and(|log| log.path == dir.join("replayo.log"));
        if usual {
            // It belongs to the run whose log has just become `replayo.1.log`.
            let moved = dir.join("replayo.1.older.log");
            let _ = std::fs::remove_file(&moved);
            let _ = std::fs::rename(dir.join("replayo.older.log"), moved);
        }
        let now = chrono::Local::now();
        log::info!(
            "{OPENED} {version} started, process {}, times are UTC{}",
            std::process::id(),
            now.format("%:z")
        );
        match opened {
            Ok(log) => {
                let path = log.path.clone();
                logger.attach(log);
                log::info!("Log file: {}", path.display());
            }
            Err(err) => log::warn!("No log file in {}: {err}", dir.display()),
        }
        if usual && ended_without_closing(&dir.join("replayo.1.log")) {
            log::warn!(
                "The last run did not close normally: it crashed, was ended, or Windows shut down. \
                 The end of replayo.1.log shows what it was doing"
            );
        }
        let on_disk = std::thread::Builder::new()
            .name("replayo-log".to_owned())
            .spawn(|| logger.keep_on_disk());
        if let Err(err) = on_disk {
            log::warn!("The log is not forced to the disk: {err}");
        }
    }
}

/// Waits until no other copy of Replayo writes to the log in `dir`.
fn wait_until_free(dir: &Path, timeout: Duration) {
    let Ok(lock) = File::open(dir.join("replayo.lock")) else {
        return;
    };
    let started = Instant::now();
    while let Err(TryLockError::WouldBlock) = lock.try_lock() {
        if started.elapsed() >= timeout {
            log::warn!("Another copy still writes to the log after {} ms", timeout.as_millis());
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let _ = lock.unlock();
    log::debug!("The log was free after {} ms", started.elapsed().as_millis());
}

/// The last line of a run that ends as it should.
pub fn closed() {
    log::info!("{CLOSED}");
}

/// Whether the run that wrote the log at `path` ended without saying so. Versions before 0.3.3
/// never said so.
fn ended_without_closing(path: &Path) -> bool {
    let read = || -> std::io::Result<(Vec<u8>, Vec<u8>)> {
        let mut file = File::open(path)?;
        let (mut start, mut end) = (Vec::new(), Vec::new());
        (&mut file).take(4_096).read_to_end(&mut start)?;
        let len = file.metadata()?.len();
        file.seek(SeekFrom::Start(len.saturating_sub(4_096)))?;
        file.read_to_end(&mut end)?;
        Ok((start, end))
    };
    read().is_ok_and(|(start, end)| {
        let has = |bytes: &[u8], text| String::from_utf8_lossy(bytes).contains(text);
        has(&start, OPENED) && !has(&end, CLOSED)
    })
}

/// The log of a checking process: its lines go to the Replayo that started it, which passes them to
/// [`forward`]. A driver that crashes there leaves the lines up to the crash.
struct ForwardingLogger(Filter);

impl Log for ForwardingLogger {
    fn enabled(&self, metadata: &Metadata<'_>) -> bool {
        metadata.level() <= self.0.level_for(metadata.target())
    }

    fn log(&self, record: &Record<'_>) {
        if self.enabled(record.metadata()) {
            let text = record.args().to_string().replace(['\r', '\n'], " ");
            let mut out = std::io::stdout().lock();
            let _ = writeln!(out, "{FORWARDED}{} {}: {text}", record.level(), record.target());
            let _ = out.flush();
        }
    }

    fn flush(&self) {}
}

/// Starts logging in a checking process.
pub fn start_forwarding(version: &'static str) {
    let filter = filter();
    let max: LevelFilter = filter.max();
    if log::set_boxed_logger(Box::new(ForwardingLogger(filter))).is_ok() {
        log::set_max_level(max);
    }
    craft::platform::logs::crash::install("Replayo's checking process", version, None);
}

/// Logs `line` of the checking process `pid` if it is a log line.
pub fn forward(pid: u32, line: &str) -> bool {
    let Some((level, text)) = line.strip_prefix(FORWARDED).and_then(|l| l.split_once(' ')) else {
        return false;
    };
    let level = level.parse().unwrap_or(Level::Info);
    log::log!(level, "[checking process {pid}] {text}");
    true
}

/// Where the logs are.
pub fn dir() -> PathBuf {
    replayo_core::settings::app_data_dir().join("logs")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("replayo-log-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    fn read(dir: &Path, name: &str) -> String {
        std::fs::read_to_string(dir.join(name)).unwrap_or_default()
    }

    #[test]
    fn a_full_file_keeps_the_newest_lines_and_the_start_of_the_run() {
        let dir = temp_dir("full");
        let logger = FileLogger::new(Filter::parse("info"), 60_000);
        logger.write("the graphics card\n");
        logger.attach(rotate(&dir, LogNames::new("replayo")).unwrap());
        for i in 0..10_000 {
            logger.write(&format!("line {i} {}\n", "x".repeat(80)));
        }
        let (now, older) = (read(&dir, "replayo.log"), read(&dir, "replayo.older.log"));
        assert!(now.starts_with("the graphics card\n") && older.starts_with("the graphics card\n"));
        assert!(now.contains("line 9999 "));
        assert!(now.len() <= 60_000 && older.len() <= 60_000);
        // Nothing is missing between the two.
        let first_new = now.split("=== The log was full").nth(1).unwrap().lines().nth(1).unwrap();
        let number = |l: &str| l.split(' ').nth(1).unwrap().parse::<u32>().unwrap();
        assert_eq!(number(older.lines().last().unwrap()) + 1, number(first_new));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_run_that_did_not_close_is_noticed() {
        let dir = temp_dir("closed");
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("replayo.1.log");
        let ended = |text: &str| {
            std::fs::write(&path, text).unwrap();
            ended_without_closing(&path)
        };
        let filling = "something happened\n".repeat(1_000);
        assert!(ended(&format!("{OPENED} 0.3.3 started\n{filling}")));
        assert!(!ended(&format!("{OPENED} 0.3.3 started\n{filling}{CLOSED}\n")));
        assert!(!ended(&format!("INFO Replayo 0.3.2\n{filling}")), "0.3.2 never says that it closes");
        std::fs::remove_file(&path).unwrap();
        assert!(!ended_without_closing(&path));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn the_usual_file_is_used_once_the_other_copy_has_ended() {
        let dir = temp_dir("waiting");
        let other = rotate(&dir, LogNames::new("replayo")).unwrap();
        wait_until_free(&dir, Duration::from_millis(100));
        assert_ne!(rotate(&dir, LogNames::new("replayo")).unwrap().path, dir.join("replayo.log"));
        let ending = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(300));
            drop(other);
        });
        wait_until_free(&dir, Duration::from_secs(20));
        assert_eq!(rotate(&dir, LogNames::new("replayo")).unwrap().path, dir.join("replayo.log"));
        ending.join().unwrap();
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn answers_of_a_checking_process_are_not_taken_for_log_lines() {
        assert!(forward(1, "log INFO filmcraft_platform::nvenc: opening a session"));
        for answer in ["works", "failed no NVIDIA adapter", "asking nvenc-h264", "done"] {
            assert!(!forward(1, answer));
        }
    }
}
