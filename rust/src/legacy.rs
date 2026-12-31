//! File-level checks for an explicitly selected local backup.
//! The browser projects game and achievement rows from a local working copy.
//! It never writes to the selected source or launches embedded commands.
mod browser;
mod gpd;
mod review;
/// Format an external report timestamp without consulting the local time zone.
pub(crate) fn utc_stamp(seconds: u64) -> Option<String> {
    review::stamp(seconds)
}
pub(crate) fn report_date(value:&str)->Option<String>{
    review::utc_date(value)
}
#[cfg(test)]
mod review_tests;
mod saved_page;
use super::R;
use sha2::{Digest, Sha256};
use std::fs::{self, File, OpenOptions};
use std::io::{Read, Seek, Write};
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, Receiver, TryRecvError};

#[derive(Clone)]
struct Backup {
    path: PathBuf,
    size: u64,
    checksum: [u8; 32],
}
impl Backup {
    fn describe(&self) -> String {
        let name = self.path.file_name().unwrap_or_default().to_string_lossy();
        let digest = self
            .checksum
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>();
        format!("{name}  ·  {} bytes\nSHA-256  {digest}", self.size)
    }
    fn matches(&self, other: &Self) -> bool {
        self.size == other.size && self.checksum == other.checksum
    }
}

type Completion = R<(Backup, String)>;
#[derive(Default)]
pub struct Backups {
    review: browser::Review,
    current: Option<Backup>,
    worker: Option<Receiver<Completion>>,
    message: String,
}
impl Backups {
    pub fn selected(&self) -> bool {
        self.worker.is_none() && self.current.is_some()
    }
    pub fn summary(&self) -> String {
        let prompt=self.current.as_ref().map(Backup::describe).unwrap_or_else(||
            "Choose a profile backup already saved on this PC. Verification compares file contents only.".to_owned());
        if self.message.is_empty() {
            prompt
        } else {
            format!("{prompt}\n{}", self.message)
        }
    }
    pub fn action(&mut self, op: &str) -> R<String> {
        if self.worker.is_some() {
            return Err("A file check is already running.".into());
        }
        let source = self.current.clone();
        let (target, task, message) = match op {
            "select" => (
                rfd::FileDialog::new()
                    .set_title("Select a local Xbox 360 backup file")
                    .pick_file(),
                Task::Select,
                "Reading the backup checksum…",
            ),
            "verify" | "copy" if source.is_none() => return Err("Select a backup first.".into()),
            "verify" => (
                rfd::FileDialog::new()
                    .set_title("Select a different file to compare with the backup")
                    .pick_file(),
                Task::Verify,
                "Comparing the files…",
            ),
            "copy" => (
                rfd::FileDialog::new()
                    .set_title("Choose a local folder for the verified copy")
                    .pick_folder(),
                Task::Copy,
                "Creating and checking the local copy…",
            ),
            _ => return Err("Unknown backup action.".into()),
        };
        let Some(target) = target else {
            return Ok(String::new());
        };
        let (send, recv) = mpsc::channel();
        std::thread::Builder::new()
            .name("backup-check".into())
            .spawn(move || {
                let _ = send.send(run(task, source, target));
            })
            .map_err(|_| "Could not start the file check.")?;
        if matches!(task, Task::Select) {
            self.current = None;
        }
        self.worker = Some(recv);
        self.message = message.to_owned();
        Ok(self.message.clone())
    }
    pub fn poll(&mut self) -> Option<R<String>> {
        let result = match self.worker.as_ref()?.try_recv() {
            Ok(v) => v,
            Err(TryRecvError::Empty) => return None,
            Err(TryRecvError::Disconnected) => {
                Err("The backup check stopped before completion.".into())
            }
        };
        self.worker = None;
        Some(match result {
            Ok((backup, msg)) => {
                self.current = Some(backup);
                self.message = msg.clone();
                Ok(msg)
            }
            Err(msg) => {
                self.message = msg.clone();
                Err(msg)
            }
        })
    }
}
#[derive(Clone, Copy)]
enum Task {
    Select,
    Verify,
    Copy,
}

#[cfg(windows)]
fn fixed_local(p: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::Storage::FileSystem::GetDriveTypeW;
    let mut parts = p.components();
    if !matches!(parts.next(),Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_)))
        || !matches!(parts.next(), Some(Component::RootDir))
        || !parts.all(
            |part| matches!(part,Component::Normal(name) if !name.to_string_lossy().contains(':')),
        )
    {
        return false;
    }
    let Some(root) = p.ancestors().last() else {
        return false;
    };
    let w: Vec<u16> = root.to_string_lossy().encode_utf16().chain([0]).collect();
    // Require a fixed drive and inspect parents first to reject reparse points.
    if unsafe { GetDriveTypeW(w.as_ptr()) } != 3 {
        return false;
    }
    p.ancestors()
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .all(|a| fs::symlink_metadata(a).is_ok_and(|m| m.file_attributes() & 0x400 == 0))
}
#[cfg(not(windows))]
fn fixed_local(p: &Path) -> bool {
    p.is_absolute()
        && p.ancestors()
            .all(|a| fs::symlink_metadata(a).is_ok_and(|m| !m.is_symlink()))
}
fn open(path: &Path) -> R<File> {
    if !fixed_local(path) || !path.is_file() {
        return Err(
            "Choose a regular file on a fixed local drive without shortcuts or junctions.".into(),
        );
    }
    let mut options = OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        // Allow other readers. Block concurrent changes while checking the file.
        options.share_mode(1);
    }
    options
        .read(true)
        .open(path)
        .map_err(|_| "The selected file is unavailable or in use.".into())
}
fn inspect(path: &Path, file: &mut File) -> R<Backup> {
    file.rewind().map_err(|_| "Could not rewind the backup.")?;
    let mut checksum = Sha256::new();
    let mut buf = vec![0u8; 256 * 1024];
    let mut size = 0u64;
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|_| "Could not read the entire backup.")?;
        if n == 0 {
            break;
        }
        size += n as u64;
        checksum.update(&buf[..n]);
    }
    if size == 0 {
        return Err("The selected file is empty.".into());
    }
    Ok(Backup {
        path: path.to_owned(),
        size,
        checksum: checksum.finalize().into(),
    })
}
// Publish only after a read-back check. MoveFileW never replaces an existing
// destination. An interruption can only leave an explicitly partial file.
#[cfg(windows)]
fn publish(stage: &Path, dest: &Path) -> R<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::MoveFileW;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let (a, b) = (wide(stage), wide(dest));
    // Both paths are NUL-terminated buffers that remain live for this call.
    if unsafe { MoveFileW(a.as_ptr(), b.as_ptr()) } == 0 {
        return Err("Cannot save the verified copy. Choose another folder.".into());
    }
    Ok(())
}
#[cfg(not(windows))]
fn publish(stage: &Path, dest: &Path) -> R<()> {
    fs::hard_link(stage, dest).map_err(|_| "Cannot create the verified copy.")?;
    fs::remove_file(stage).map_err(|_| "Verified copy saved. A staging file also remains.".into())
}
fn run(task: Task, source: Option<Backup>, target: PathBuf) -> Completion {
    if matches!(task, Task::Select) {
        let snapshot = inspect(&target, &mut open(&target)?)?;
        return Ok((
            snapshot,
            "Ready to compare or copy. No file was modified.".into(),
        ));
    }
    let source = source.ok_or("Select a backup first.")?;
    let mut input = open(&source.path)?;
    if !source.matches(&inspect(&source.path, &mut input)?) {
        return Err("The source changed. Select it again before continuing.".into());
    }
    if matches!(task, Task::Verify) {
        let mut candidate = open(&target)?;
        if fs::canonicalize(&target).ok() == fs::canonicalize(&source.path).ok() {
            return Err("Select a different file for comparison.".into());
        }
        let other = inspect(&target, &mut candidate)?;
        if !source.matches(&other) {
            return Err("The two files differ. No files were modified.".into());
        }
        return Ok((source, "Match confirmed by file size and SHA-256.".into()));
    }
    if !fixed_local(&target) || !target.is_dir() {
        return Err("Choose a folder on a fixed local drive without junctions.".into());
    }
    let dest = target.join(source.path.file_name().ok_or("Missing source file name.")?);
    if dest
        .try_exists()
        .map_err(|_| "Cannot check this destination.")?
    {
        return Err("That file name already exists. Choose another folder.".into());
    }
    let stage = target.join(format!(
        ".achievement-labs-{:032x}.partial",
        rand::random::<u128>()
    ));
    let mut create = OpenOptions::new();
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        create.share_mode(0);
    }
    let mut output = create
        .create_new(true)
        .read(true)
        .write(true)
        .open(&stage)
        .map_err(|_| "Cannot create a copy in this folder.")?;
    let copied = (|| -> R<()> {
        input
            .rewind()
            .map_err(|_| "Could not rewind the original.")?;
        let n = std::io::copy(&mut input, &mut output).map_err(|_| "Backup copy interrupted.")?;
        output
            .flush()
            .and_then(|_| output.sync_all())
            .map_err(|_| "Could not flush the new backup to disk.")?;
        if n != source.size || !source.matches(&inspect(&stage, &mut output)?) {
            return Err("The new copy failed verification.".into());
        }
        Ok(())
    })();
    drop(output);
    if let Err(msg) = copied.and_then(|_| publish(&stage, &dest)) {
        // Only a file just created with create_new can reach this branch.
        if fs::remove_file(&stage).is_err() {
            return Err(format!(
                "{msg} An incomplete copy remains in the selected folder."
            ));
        }
        return Err(format!("{msg} The incomplete copy was removed."));
    }
    Ok((
        source,
        "Copy saved and verified. The original is unchanged.".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn backup_roundtrip_no_overwrites_changes_or_invalid_files() {
        let folder = std::env::temp_dir().join(format!(
            "labs-file-check-{}-{}",
            std::process::id(),
            rand::random::<u64>()
        ));
        fs::create_dir(&folder).unwrap();
        let copy_dir = folder.join("copy");
        fs::create_dir(&copy_dir).unwrap();
        let original = folder.join("source");
        let copy = copy_dir.join("source");
        fs::write(&original, b"abc").unwrap();
        let (snapshot, _) = run(Task::Select, None, original.clone()).unwrap();
        assert!(snapshot
            .describe()
            .contains("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"));
        assert!(run(Task::Verify, Some(snapshot.clone()), original.clone()).is_err());
        assert!(run(Task::Copy, Some(snapshot.clone()), folder.clone()).is_err());
        run(Task::Copy, Some(snapshot.clone()), copy_dir.clone()).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), b"abc");
        run(Task::Verify, Some(snapshot.clone()), copy.clone()).unwrap();
        fs::write(&copy, b"abd").unwrap();
        assert!(run(Task::Verify, Some(snapshot.clone()), copy.clone()).is_err());
        assert!(run(Task::Copy, Some(snapshot.clone()), copy_dir.clone()).is_err());
        assert_eq!(fs::read(&copy).unwrap(), b"abd");
        assert_eq!(fs::read(&original).unwrap(), b"abc");
        fs::remove_file(&copy).unwrap();
        fs::write(&original, b"abd").unwrap();
        assert!(run(Task::Copy, Some(snapshot), copy_dir.clone()).is_err());
        assert!(!copy.exists());
        fs::write(&original, b"").unwrap();
        assert!(run(Task::Select, None, original.clone()).is_err());
        fs::remove_file(original).unwrap();
        fs::remove_dir(copy_dir).unwrap();
        fs::remove_dir(folder).unwrap();
    }
}
