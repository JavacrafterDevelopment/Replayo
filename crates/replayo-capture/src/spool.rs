//! Keeps the replay buffer in temporary files instead of RAM, as Medal and ShadowPlay do by default.
//!
//! A [`Piece`] starts in memory. A thread of its own writes it to a file and lets go of the memory,
//! so a slow disk never delays capture; until the disk catches up, or if it fails, the piece just
//! stays in memory. A file lasts until the replay buffer and every clip being saved are done with
//! all of its pieces.

use std::fs::{self, File, OpenOptions};
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

/// A file is replaced by a new one at this size. Its space is only free again once its newest piece
/// is not needed any more.
const SEGMENT_BYTES: u64 = 16 << 20;
/// How long pieces stay in memory after a write failed, before the disk is tried again.
const RETRY_AFTER: Duration = Duration::from_secs(30);

/// Some bytes of the replay buffer, in memory or in a temporary file.
#[derive(Debug)]
pub struct Piece {
    len: usize,
    place: Mutex<Place>,
}

#[derive(Clone, Debug)]
enum Place {
    Memory(Arc<[u8]>),
    File { segment: Arc<File>, at: u64 },
}

impl Piece {
    /// A piece that stays in memory unless it is handed to a [`Spool`].
    pub fn new(data: Vec<u8>) -> Arc<Self> {
        Arc::new(Self {
            len: data.len(),
            place: Mutex::new(Place::Memory(data.into())),
        })
    }

    fn place(&self) -> MutexGuard<'_, Place> {
        self.place.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn in_memory(&self) -> bool {
        matches!(*self.place(), Place::Memory(_))
    }

    /// Replaces the contents of `out` with this piece.
    pub fn read_into(&self, out: &mut Vec<u8>) -> Result<(), String> {
        out.clear();
        // A copy, as reading a file must not hold up the thread that writes.
        let place = self.place().clone();
        match place {
            Place::Memory(data) => out.extend_from_slice(&data),
            Place::File { segment, at } => {
                out.resize(self.len, 0);
                read_at(&segment, out, at)
                    .map_err(|e| format!("the replay buffer could not be read from the disk: {e}"))?;
            }
        }
        Ok(())
    }
}

/// Moves pieces from memory to temporary files in the background.
#[derive(Debug)]
pub struct Spool {
    queue: Sender<Weak<Piece>>,
    on: AtomicBool,
}

impl Spool {
    /// Uses files in `folder`, which is for these files only: what an earlier run left is removed.
    pub fn start(folder: PathBuf, on: bool) -> Self {
        let (queue, pieces) = channel();
        let spawned = thread::Builder::new()
            .name("replayo-buffer-disk".to_owned())
            .spawn(move || run(&pieces, &folder));
        if let Err(err) = spawned {
            log::error!("The replay buffer stays in memory: {err}");
        }
        Self { queue, on: AtomicBool::new(on) }
    }

    /// Whether new pieces go to the disk. Those of before stay where they are.
    pub fn turn(&self, on: bool) {
        if self.on.swap(on, Ordering::Relaxed) != on {
            log::info!("The replay buffer is kept {}", if on { "on the disk" } else { "in memory" });
        }
    }

    pub fn store(&self, piece: &Arc<Piece>) {
        if self.on.load(Ordering::Relaxed) {
            let _ = self.queue.send(Arc::downgrade(piece));
        }
    }
}

fn run(pieces: &Receiver<Weak<Piece>>, folder: &Path) {
    remove_leftovers(folder);
    let mut open = Segment { file: None, end: 0, number: 0 };
    let mut failed: Option<Instant> = None;
    while let Ok(piece) = pieces.recv() {
        // Too old for the replay buffer by now.
        let Some(piece) = piece.upgrade() else {
            continue;
        };
        if failed.is_some_and(|at| at.elapsed() < RETRY_AFTER) {
            continue;
        }
        match open.write(folder, &piece) {
            Ok(()) => {
                if failed.take().is_some() {
                    log::info!("The replay buffer is written to the disk again");
                }
            }
            Err(err) => {
                if failed.replace(Instant::now()).is_none() {
                    log::warn!(
                        "The replay buffer stays in memory for now, as {} could not be written: {err}",
                        folder.display()
                    );
                }
                open.file = None;
            }
        }
    }
}

/// The file being written.
struct Segment {
    file: Option<Arc<File>>,
    end: u64,
    number: u32,
}

impl Segment {
    fn write(&mut self, folder: &Path, piece: &Piece) -> io::Result<()> {
        let Place::Memory(data) = piece.place().clone() else {
            return Ok(());
        };
        if self.end >= SEGMENT_BYTES {
            self.file = None;
        }
        let file = match &self.file {
            Some(file) => Arc::clone(file),
            None => {
                self.number = self.number.wrapping_add(1);
                self.end = 0;
                let name = format!("{}-{}.{EXTENSION}", std::process::id(), self.number);
                Arc::clone(self.file.insert(Arc::new(create(folder, &name)?)))
            }
        };
        write_at(&file, &data, self.end)?;
        *piece.place() = Place::File { segment: file, at: self.end };
        self.end += data.len() as u64;
        Ok(())
    }
}

const EXTENSION: &str = "replay";

/// Files of a run that was ended by force. Those of a running copy cannot be removed.
fn remove_leftovers(folder: &Path) {
    let Ok(entries) = fs::read_dir(folder) else {
        return;
    };
    for path in entries.flatten().map(|e| e.path()) {
        if path.extension().is_some_and(|e| e == EXTENSION) {
            let _ = fs::remove_file(path);
        }
    }
}

/// Creates a file that is gone as soon as it is closed, also when Replayo crashes. It is not marked
/// as temporary for Windows, which would keep all of it in memory for as long as there is some.
#[cfg(windows)]
fn create(folder: &Path, name: &str) -> io::Result<File> {
    use std::os::windows::fs::OpenOptionsExt;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

    fs::create_dir_all(folder)?;
    OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .open(folder.join(name))
}

#[cfg(not(windows))]
fn create(folder: &Path, name: &str) -> io::Result<File> {
    fs::create_dir_all(folder)?;
    let path = folder.join(name);
    let file = OpenOptions::new().read(true).write(true).create_new(true).open(&path)?;
    fs::remove_file(path)?;
    Ok(file)
}

#[cfg(windows)]
fn write_at(file: &File, mut data: &[u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let n = file.seek_write(data, at)?;
        if n == 0 {
            return Err(io::ErrorKind::WriteZero.into());
        }
        data = &data[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(windows)]
fn read_at(file: &File, mut out: &mut [u8], mut at: u64) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !out.is_empty() {
        let n = file.seek_read(out, at)?;
        if n == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
        out = &mut out[n..];
        at += n as u64;
    }
    Ok(())
}

#[cfg(not(windows))]
fn write_at(file: &File, data: &[u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::write_all_at(file, data, at)
}

#[cfg(not(windows))]
fn read_at(file: &File, out: &mut [u8], at: u64) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, out, at)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_folder(name: &str) -> PathBuf {
        std::env::temp_dir().join(format!("replayo_spool_{name}_{}", std::process::id()))
    }

    /// Waits for the thread that writes.
    fn wait_until(what: &str, done: impl Fn() -> bool) {
        let started = Instant::now();
        while !done() {
            assert!(started.elapsed() < Duration::from_secs(20), "{what}");
            thread::sleep(Duration::from_millis(5));
        }
    }

    fn bytes(piece: &Piece) -> Vec<u8> {
        let mut out = vec![9; 3];
        piece.read_into(&mut out).unwrap();
        out
    }

    #[test]
    fn pieces_move_to_the_disk_and_read_back_the_same() {
        let folder = test_folder("roundtrip");
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("1-1.replay"), "left by a crash").unwrap();
        let spool = Spool::start(folder.clone(), true);
        // Enough for more than one file.
        let pieces: Vec<_> = (0..40u8).map(|i| Piece::new(vec![i; (1 << 20) + usize::from(i)])).collect();
        pieces.iter().for_each(|p| spool.store(p));
        wait_until("all pieces are on the disk", || pieces.iter().all(|p| !p.in_memory()));
        for (i, piece) in pieces.iter().enumerate() {
            assert_eq!(bytes(piece), vec![i as u8; (1 << 20) + i]);
        }
        drop((pieces, spool));
        let empty = || fs::read_dir(&folder).unwrap().count() == 0;
        wait_until("no file is left", empty);
        fs::remove_dir(&folder).unwrap();
    }

    #[test]
    fn pieces_stay_in_memory_when_asked_or_when_the_disk_fails() {
        let folder = test_folder("off");
        let spool = Spool::start(folder.clone(), false);
        let kept = Piece::new(vec![1, 2, 3]);
        spool.store(&kept);
        spool.turn(true);
        let moved = Piece::new(vec![4, 5]);
        spool.store(&moved);
        wait_until("the second piece is on the disk", || !moved.in_memory());
        assert!(kept.in_memory());
        assert_eq!((bytes(&kept), bytes(&moved)), (vec![1, 2, 3], vec![4, 5]));
        drop((moved, spool));
        let _ = fs::remove_dir_all(&folder);

        // A file is in the way of the folder.
        fs::write(&folder, "").unwrap();
        let mut open = Segment { file: None, end: 0, number: 0 };
        assert!(open.write(&folder, &kept).is_err());
        assert_eq!(bytes(&kept), [1, 2, 3]);
        fs::remove_file(&folder).unwrap();
    }
}
