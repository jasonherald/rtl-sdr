use super::*;
use crate::Trouble;
use tempfile::TempDir;

/// Three files of two lines.
const SMALL: Limits = Limits {
    file_bytes: 6,
    files: 3,
};

fn temp() -> TempDir {
    tempfile::tempdir().expect("a directory")
}

fn open(dir: &TempDir) -> RollingFile {
    RollingFile::open(dir.path(), SMALL).expect("open the log")
}

fn append(log: &mut RollingFile, lines: std::ops::Range<u32>) {
    for n in lines {
        log.append(&format!("{n:02}\n")).expect("write a line");
    }
}

/// The text of each log file, the newest first.
fn texts(dir: &TempDir) -> Vec<String> {
    let read = |number| fs::read_to_string(path(dir.path(), number)).ok();
    (0..10).map_while(read).collect()
}

fn mode(path: &Path) -> u32 {
    fs::metadata(path).expect("a file").permissions().mode() & 0o777
}

#[test]
fn full_files_are_kept_up_to_their_number_and_the_oldest_goes() {
    let dir = temp();
    let mut log = open(&dir);
    append(&mut log, 0..2);
    assert_eq!(texts(&dir), ["00\n01\n"]);
    append(&mut log, 2..5);
    assert_eq!(texts(&dir), ["04\n", "02\n03\n", "00\n01\n"]);
    for n in 5..100 {
        append(&mut log, n..n + 1);
        let bytes: usize = texts(&dir).iter().map(String::len).sum();
        assert!(bytes <= 18, "{bytes}");
        assert!(bytes > 12, "{bytes}");
    }
    assert_eq!(texts(&dir), ["98\n99\n", "96\n97\n", "94\n95\n"]);
    // Besides these there is the lock.
    assert_eq!(
        fs::read_dir(dir.path()).expect("change the files").count(),
        4
    );
}

#[test]
fn a_restart_goes_on_in_the_file_of_the_run_before() {
    let dir = temp();
    append(&mut open(&dir), 0..3);
    append(&mut open(&dir), 3..4);
    assert_eq!(texts(&dir), ["02\n03\n", "00\n01\n"]);
    // The length counts from the start of the file, not of the run.
    append(&mut open(&dir), 4..5);
    assert_eq!(texts(&dir), ["04\n", "02\n03\n", "00\n01\n"]);
    for _ in 0..10 {
        open(&dir);
    }
    assert_eq!(texts(&dir).len(), 3);
}

#[test]
fn a_kill_in_the_middle_of_a_roll_loses_no_line() {
    let dir = temp();
    append(&mut open(&dir), 0..5);
    // The renames are done, and the new file is not there yet.
    fs::rename(path(dir.path(), 1), path(dir.path(), 2)).expect("change the files");
    fs::rename(path(dir.path(), 0), path(dir.path(), 1)).expect("change the files");
    let mut log = open(&dir);
    append(&mut log, 5..6);
    assert_eq!(texts(&dir), ["05\n", "04\n", "02\n03\n"]);
    // The same between two renames.
    fs::rename(path(dir.path(), 1), path(dir.path(), 2)).expect("change the files");
    append(&mut log, 6..8);
    assert_eq!(texts(&dir), ["07\n", "05\n06\n", "04\n"]);
}

#[test]
fn a_roll_deletes_nothing_while_a_number_is_free() {
    let dir = temp();
    append(&mut open(&dir), 0..5);
    fs::remove_file(path(dir.path(), 1)).expect("change the files");
    append(&mut open(&dir), 5..7);
    assert_eq!(texts(&dir), ["06\n", "04\n05\n", "00\n01\n"]);
}

#[test]
fn a_folder_in_the_place_of_an_older_file_is_passed_over() {
    for (number, kept) in [(1, ["06\n", "04\n05\n"]), (2, ["06\n", "04\n05\n"])] {
        let dir = temp();
        let folder = path(dir.path(), number);
        fs::create_dir(&folder).expect("change the files");
        append(&mut open(&dir), 0..7);
        let files = (0..3).map(|n| path(dir.path(), n)).filter(|p| p.is_file());
        let texts: Vec<_> = files
            .map(|p| fs::read_to_string(p).expect("text"))
            .collect();
        assert_eq!(texts, kept, "{number}");
        assert!(folder.is_dir());
    }
}

/// Else a machine that goes down could lose more than the interval.
#[test]
fn a_full_file_is_on_the_disk_before_the_next_one_begins() {
    let dir = temp();
    let mut log = open(&dir);
    append(&mut log, 0..2);
    assert_eq!(log.synced.get(), 0);
    append(&mut log, 2..3);
    assert_eq!(log.synced.get(), 6);
}

#[test]
fn a_link_or_a_folder_is_not_written_to() {
    for name in ["sdr-rs.log", LOCK_NAME] {
        let dir = temp();
        let place = dir.path().join(name);
        let other = dir.path().join("other");
        fs::write(&other, "mine").expect("change the files");
        std::os::unix::fs::symlink(&other, &place).expect("change the files");
        let error = RollingFile::open(dir.path(), SMALL).err();
        assert!(
            matches!(error, Some(LogError::InTheWay { .. })),
            "{error:?}"
        );
        assert_eq!(fs::read_to_string(&other).expect("text"), "mine");
        fs::remove_file(&place).expect("change the files");
        fs::create_dir(&place).expect("change the files");
        let error = RollingFile::open(dir.path(), SMALL)
            .err()
            .expect("a folder");
        assert_eq!(Trouble::from(&error), Trouble::InTheWay, "{error}");
    }
}

/// A user can keep the logs somewhere else. That place has a mode of its own.
#[test]
fn the_folder_behind_a_link_keeps_its_mode() {
    let dir = temp();
    let (link, place) = (dir.path().join("logs"), dir.path().join("place"));
    fs::create_dir(&place).expect("change the files");
    fs::set_permissions(&place, Permissions::from_mode(0o755)).expect("change the files");
    std::os::unix::fs::symlink(&place, &link).expect("change the files");
    let mut log = RollingFile::open(&link, SMALL).expect("open the log");
    append(&mut log, 1..2);
    assert!(log.is_in_place());
    assert_eq!(mode(&place), 0o755);
    assert_eq!(mode(&path(&place, 0)), 0o600);
}

#[test]
fn a_part_of_a_line_from_before_gets_its_end() {
    let dir = temp();
    fs::write(path(dir.path(), 0), "0").expect("change the files");
    append(&mut open(&dir), 1..2);
    assert_eq!(texts(&dir), ["0\n01\n"]);
}

/// A line longer than a file is not possible in the app.
#[test]
fn a_line_that_fits_no_file_does_not_roll_an_empty_one() {
    let dir = temp();
    let mut log = open(&dir);
    log.append("longer than that\n").expect("write a line");
    assert_eq!(texts(&dir), ["longer than that\n"]);
}

#[test]
fn the_files_are_for_the_user_alone_also_if_they_were_not() {
    let dir = temp();
    let logs = dir.path().join("cache/logs");
    let current = path(&logs, 0);
    drop(RollingFile::open(&logs, SMALL).expect("open the log"));
    let files = [current.clone(), logs.join(LOCK_NAME)];
    assert_eq!(mode(&logs), 0o700);
    assert_eq!(files.map(|file| mode(&file)), [0o600; 2]);
    fs::set_permissions(&logs, Permissions::from_mode(0o755)).expect("change the files");
    fs::set_permissions(&current, Permissions::from_mode(0o644)).expect("change the files");
    let mut log = RollingFile::open(&logs, SMALL).expect("open the log");
    assert_eq!((mode(&logs), mode(&current)), (0o700, 0o600));
    append(&mut log, 0..3);
    assert_eq!(mode(&current), 0o600);
    assert_eq!(mode(&path(&logs, 1)), 0o600);
}

#[test]
fn a_second_process_is_kept_out_until_the_first_ends() {
    let dir = temp();
    let mut first = open(&dir);
    append(&mut first, 0..3);
    let second = RollingFile::open(dir.path(), SMALL);
    assert!(matches!(second, Err(LogError::Busy)));
    append(&mut first, 3..4);
    drop(first);
    append(&mut open(&dir), 4..5);
    assert_eq!(texts(&dir), ["04\n", "02\n03\n", "00\n01\n"]);
}

#[test]
fn a_log_that_was_deleted_or_replaced_is_noticed() {
    let dir = temp();
    let logs = dir.path().join("logs");
    for lost in [path(&logs, 0), logs.join(LOCK_NAME)] {
        let log = RollingFile::open(&logs, SMALL).expect("open the log");
        assert!(log.is_in_place());
        fs::remove_file(&lost).expect("change the files");
        assert!(!log.is_in_place());
        fs::write(&lost, "").expect("change the files");
        assert!(!log.is_in_place());
    }
    let log = RollingFile::open(&logs, SMALL).expect("open the log");
    fs::remove_dir_all(&logs).expect("change the files");
    assert!(!log.is_in_place());
}

#[test]
fn an_error_names_what_was_tried_and_where() {
    let dir = temp();
    let blocked = dir.path().join("a file");
    fs::write(&blocked, "").expect("change the files");
    let error = RollingFile::open(&blocked, SMALL)
        .err()
        .expect("open the log");
    let text = error.to_string();
    let start = format!("cannot create {}: ", blocked.display());
    assert!(text.starts_with(&start), "{text}");
}

/// The sum in the comment of [`FILES`].
#[test]
fn a_night_with_the_switch_on_is_kept() {
    const HOURS: u64 = 14;
    const SCAN_BYTES_PER_HOUR: u64 = 14_500_000;
    const HEALTH_BYTES_PER_HOUR: u64 = 400_000;
    const INFO_BYTES_PER_HOUR: u64 = 1_200_000;
    const PER_HOUR: u64 = SCAN_BYTES_PER_HOUR + HEALTH_BYTES_PER_HOUR + INFO_BYTES_PER_HOUR;
    const { assert!(FILES as u64 * FILE_BYTES == 256 * 1024 * 1024) };
    let kept = u64::from(FILES - 1) * FILE_BYTES;
    assert!(kept > HOURS * PER_HOUR);
    // The sum says something.
    assert!(kept < (HOURS + 1) * PER_HOUR);
    assert!(kept > 7 * 24 * INFO_BYTES_PER_HOUR);
}

/// A disk with room for a few more bytes.
struct AlmostFull<'a> {
    file: &'a File,
    room: usize,
}

impl Write for AlmostFull<'_> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if self.room == 0 {
            return Err(io::ErrorKind::StorageFull.into());
        }
        let taken = self.file.write(&bytes[..bytes.len().min(self.room)])?;
        self.room -= taken;
        Ok(taken)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn a_disk_that_is_full_in_the_middle_of_a_line_keeps_no_part_of_it() {
    let dir = temp();
    let mut log = open(&dir);
    append(&mut log, 1..2);
    let to = AlmostFull {
        file: &log.file,
        room: 3,
    };
    let written = write_whole(to, &log.file, log.bytes, "02 and more\n");
    assert_eq!(
        written.map_err(|e| e.kind()),
        Err(io::ErrorKind::StorageFull)
    );
    append(&mut log, 3..4);
    let text = fs::read_to_string(path(dir.path(), 0)).expect("a log file");
    assert_eq!(text, "01\n03\n");
}
