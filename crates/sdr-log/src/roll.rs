//! The log file and the older ones next to it, which together have a fixed
//! most size.
//!
//! `sdr-rs.log` is the one that is written. When it is full it becomes
//! `sdr-rs.1.log`, the one that was `sdr-rs.1.log` becomes `sdr-rs.2.log`,
//! and so on. The oldest is deleted. A start of the app goes on in the file
//! that is there, so it deletes nothing, and many short runs take no more
//! room than one long one.
//!
//! An own lock file, which is never renamed, keeps a second process out.

use std::fs::{self, DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use crate::LogError;

/// The most bytes of one file.
pub const FILE_BYTES: u64 = 32 * 1024 * 1024;

/// The most files, with the one that is written. Once the oldest is deleted,
/// the last 224 MiB are still there. In an hour the fastest scan writes
/// 14.5 MB with the switch on (`scan_log/limits.rs` in `sdr-core`), the
/// health summaries 0.4 MB, and the lines at `info` while playing 1.2 MB, so
/// that is a night of 14 hours. The switch off keeps more than a week of
/// playing.
pub const FILES: u32 = 8;

const LOCK_NAME: &str = "sdr-rs.lock";

/// For the user alone.
const DIR_MODE: u32 = 0o700;
const FILE_MODE: u32 = 0o600;

/// How large the log can become.
#[derive(Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) file_bytes: u64,
    pub(crate) files: u32,
}

impl Limits {
    pub(crate) const APP: Self = Self {
        file_bytes: FILE_BYTES,
        files: FILES,
    };
}

pub(crate) struct RollingFile {
    dir: PathBuf,
    limits: Limits,
    /// Held as long as this is open. The system releases it with the process.
    lock: File,
    file: File,
    bytes: u64,
    /// The length of the file at the last sync.
    #[cfg(test)]
    pub(crate) synced: std::cell::Cell<u64>,
}

impl RollingFile {
    /// Go on with the log in `dir`, or start one.
    pub(crate) fn open(dir: &Path, limits: Limits) -> Result<Self, LogError> {
        let mut builder = DirBuilder::new();
        builder.recursive(true).mode(DIR_MODE);
        builder.create(dir).map_err(failed("create", dir))?;
        protect_dir(dir);
        let lock = locked(&dir.join(LOCK_NAME))?;
        let (file, bytes) = open_file(dir)?;
        Ok(Self {
            dir: dir.to_owned(),
            limits,
            lock,
            file,
            bytes,
            #[cfg(test)]
            synced: std::cell::Cell::default(),
        })
    }

    /// Write one line. After an error this is of no use any more.
    pub(crate) fn append(&mut self, line: &str) -> Result<(), LogError> {
        let length = line.len() as u64;
        if self.bytes > 0 && self.bytes + length > self.limits.file_bytes {
            self.roll()?;
        }
        let written = write_whole(&self.file, &self.file, self.bytes, line);
        written.map_err(failed("write", &path(&self.dir, 0)))?;
        self.bytes += length;
        Ok(())
    }

    /// Wait until the disk has all lines.
    pub(crate) fn sync(&self) -> Result<(), LogError> {
        let synced = self.file.sync_data();
        #[cfg(test)]
        self.synced.set(self.bytes);
        synced.map_err(failed("write", &path(&self.dir, 0)))
    }

    /// Whether the files are still the ones in the directory. The user can
    /// empty the cache while the app runs.
    pub(crate) fn is_in_place(&self) -> bool {
        is_at(&self.file, &path(&self.dir, 0)) && is_at(&self.lock, &self.dir.join(LOCK_NAME))
    }

    /// Let the writes fail as on a full disk.
    #[cfg(test)]
    pub(crate) fn replace_file(&mut self, file: File) {
        self.file = file;
    }

    /// Start a new file. A kill between two steps loses no line: the next
    /// roll passes over the gap in the numbers.
    fn roll(&mut self) -> Result<(), LogError> {
        self.sync()?;
        // A folder in the place of an older file cannot be one of them.
        let older = (1..self.limits.files).map(|number| path(&self.dir, number));
        let mut names = vec![path(&self.dir, 0)];
        names.extend(older.filter(|path| !is_dir(path)));
        // With a gap nothing has to go: only the files before it move up.
        let free = names.iter().position(|path| is_missing(path));
        let end = free.unwrap_or(names.len() - 1);
        if free.is_none() {
            remove(&names[end])?;
        }
        for pair in names[..=end].windows(2).rev() {
            fs::rename(&pair[0], &pair[1]).map_err(failed("rename", &pair[0]))?;
        }
        (self.file, self.bytes) = open_file(&self.dir)?;
        Ok(())
    }
}

/// The file that is written has the number 0.
fn path(dir: &Path, number: u32) -> PathBuf {
    if number == 0 {
        dir.join("sdr-rs.log")
    } else {
        dir.join(format!("sdr-rs.{number}.log"))
    }
}

fn failed(action: &'static str, path: &Path) -> impl FnOnce(io::Error) -> LogError + use<> {
    let path = path.to_owned();
    move |source| LogError::Io {
        action,
        path,
        source,
    }
}

/// Not every file system has modes, and a folder can belong to somebody else.
/// The log does without then. The place a link leads to is not the app's own.
fn protect_dir(dir: &Path) {
    if is_dir(dir) {
        let _ = fs::set_permissions(dir, Permissions::from_mode(DIR_MODE));
    }
}

/// Open a file that is at `path` itself. Behind a link it would be somewhere
/// else, and [`RollingFile::is_in_place`] would never hold.
fn open_in_place(options: &mut OpenOptions, path: &Path) -> Result<File, LogError> {
    options.mode(FILE_MODE).custom_flags(libc::O_NOFOLLOW);
    let in_the_way = || LogError::InTheWay {
        path: path.to_owned(),
    };
    let file = match options.open(path) {
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => return Err(in_the_way()),
        opened => opened.map_err(failed("open", path))?,
    };
    if !file.metadata().is_ok_and(|metadata| metadata.is_file()) {
        return Err(in_the_way());
    }
    let _ = file.set_permissions(Permissions::from_mode(FILE_MODE));
    Ok(file)
}

fn is_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_dir())
}

fn is_missing(path: &Path) -> bool {
    fs::symlink_metadata(path).is_err_and(|error| error.kind() == io::ErrorKind::NotFound)
}

fn locked(path: &Path) -> Result<File, LogError> {
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    let file = open_in_place(&mut options, path)?;
    match file.try_lock() {
        Ok(()) => Ok(file),
        Err(TryLockError::WouldBlock) => Err(LogError::Busy),
        Err(TryLockError::Error(error)) => Err(failed("lock", path)(error)),
    }
}

/// Opens the file for more lines. Returns its length too.
fn open_file(dir: &Path) -> Result<(File, u64), LogError> {
    let path = &path(dir, 0);
    let mut options = OpenOptions::new();
    options.create(true).read(true).append(true);
    let mut file = open_in_place(&mut options, path)?;
    let bytes = end_last_line(&mut file).map_err(failed("write", path))?;
    // So that a new name outlives the machine. Not every file system can.
    let _ = File::open(dir).and_then(|dir| dir.sync_all());
    Ok((file, bytes))
}

/// A machine that went down can leave a part of a line. Returns the length.
fn end_last_line(file: &mut File) -> io::Result<u64> {
    let bytes = file.metadata()?.len();
    if bytes == 0 {
        return Ok(0);
    }
    let mut last = [0];
    file.seek(SeekFrom::End(-1))?;
    file.read_exact(&mut last)?;
    if last == *b"\n" {
        return Ok(bytes);
    }
    file.write_all(b"\n")?;
    Ok(bytes + 1)
}

/// Write `line` to the end of `file`, which has `bytes`, or nothing of it: a
/// full disk can take the start of a line. `to` is that file, but in a test.
fn write_whole(mut to: impl Write, file: &File, bytes: u64, line: &str) -> io::Result<()> {
    to.write_all(line.as_bytes()).inspect_err(|_| {
        let _ = file.set_len(bytes);
    })
}

fn remove(path: &Path) -> Result<(), LogError> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => Err(failed("delete", path)(error)),
        _ => Ok(()),
    }
}

fn is_at(file: &File, path: &Path) -> bool {
    let id = |metadata: fs::Metadata| (metadata.dev(), metadata.ino());
    match (file.metadata(), fs::symlink_metadata(path)) {
        (Ok(open), Ok(named)) => id(open) == id(named),
        _ => false,
    }
}

#[cfg(test)]
mod tests;
