//! Native file operations for Arke on macOS.
//!
//! Arke's explorer asks the platform for every copy, move, delete, rename and undo.
//! This module implements those operations using portable file-system APIs, including
//! recursive copies, same-volume moves, a recoverable trash under ~/.Trash, conflict
//! bookkeeping and progress/cancellation. It intentionally does not shell out to cp/mv/rm.

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use arke_core::failure::{FailReason, from_io as fail_reason};
use serde::{Deserialize, Serialize};

use crate::shell::{
    FileOp, ItemFailure, Landing, OpOutcome, OpProgress, PutBack, RecycledItem, SettledOp,
    ShellError, Undo,
};

const COPY_BUFFER: usize = 1024 * 1024;
static TRASH_LOCK: Mutex<()> = Mutex::new(());
static UNIQUE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

fn cancelled(progress: &OpProgress) -> bool {
    progress.cancel.load(Ordering::Relaxed)
}

fn failure(path: &Path, error: &io::Error) -> ItemFailure {
    let mut f = ItemFailure::new(path.to_path_buf(), fail_reason(error), error.to_string());
    if let Some(code) = error.raw_os_error() {
        f = f.with_code(code as u32);
    }
    f
}

fn finish<T>(
    result: T,
    failed: Vec<ItemFailure>,
    cancel_requested: bool,
) -> Result<(T, OpOutcome), ShellError> {
    if !failed.is_empty() {
        return Err(ShellError::Items { failed });
    }
    Ok((
        result,
        if cancel_requested {
            OpOutcome::Cancelled
        } else {
            OpOutcome::Done
        },
    ))
}

fn valid_name(name: &str) -> bool {
    !name.is_empty() && name != "." && name != ".." && !name.contains('/') && !name.contains('\0')
}

fn exists(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok()
}

fn is_real_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir())
}

fn remove_any(path: &Path) -> io::Result<()> {
    let meta = match fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() && !meta.file_type().is_symlink() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

fn unique_sibling(path: &Path, label: &str) -> PathBuf {
    if !exists(path) {
        return path.to_path_buf();
    }
    let dir = path.parent().unwrap_or_else(|| Path::new("."));
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_ref(), ""),
    };
    for n in 2..100_000u32 {
        let candidate = dir.join(format!("{stem} {label}{n}{ext}"));
        if !exists(&candidate) {
            return candidate;
        }
    }
    dir.join(format!("{stem} {label}{}{ext}", unique_token()))
}

fn duplicate_path(folder: &Path, name: &std::ffi::OsStr) -> PathBuf {
    let name = name.to_string_lossy();
    let (stem, ext) = match name.rfind('.') {
        Some(i) if i > 0 => (&name[..i], &name[i..]),
        _ => (name.as_ref(), ""),
    };
    let first = folder.join(format!("{stem} copy{ext}"));
    if !exists(&first) {
        return first;
    }
    for n in 2..100_000u32 {
        let candidate = folder.join(format!("{stem} copy {n}{ext}"));
        if !exists(&candidate) {
            return candidate;
        }
    }
    folder.join(format!("{stem} copy {}{ext}", unique_token()))
}

fn unique_token() -> u128 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos())
        ^ u128::from(UNIQUE.fetch_add(1, Ordering::Relaxed))
}

enum WorkError {
    Io(io::Error),
    Cancelled,
}

impl From<io::Error> for WorkError {
    fn from(e: io::Error) -> Self {
        Self::Io(e)
    }
}

fn tree_size(path: &Path) -> u64 {
    let Ok(meta) = fs::symlink_metadata(path) else {
        return 0;
    };
    if meta.file_type().is_symlink() {
        return 0;
    }
    if !meta.is_dir() {
        return meta.len();
    }
    let mut total = 0u64;
    if let Ok(entries) = fs::read_dir(path) {
        for entry in entries.flatten() {
            total = total.saturating_add(tree_size(&entry.path()));
        }
    }
    total
}

fn update_size(progress: &OpProgress, bytes: u64) {
    progress.work_in_bytes.store(true, Ordering::Relaxed);
    progress.work_total.fetch_add(bytes, Ordering::Relaxed);
}

fn copy_regular(
    src: &Path,
    target: &Path,
    progress: &OpProgress,
    known_size: u64,
) -> Result<(), WorkError> {
    let mut input = File::open(src)?;
    let parent = target.parent().unwrap_or_else(|| Path::new("."));
    let tmp = parent.join(format!(
        ".arke-copy-{}-{}.tmp",
        std::process::id(),
        UNIQUE.fetch_add(1, Ordering::Relaxed)
    ));
    let mut output = match OpenOptions::new().write(true).create_new(true).open(&tmp) {
        Ok(f) => f,
        Err(e) => return Err(e.into()),
    };
    let result = (|| -> Result<(), WorkError> {
        let mut buffer = vec![0u8; COPY_BUFFER];
        let mut copied = 0u64;
        loop {
            if cancelled(progress) {
                return Err(WorkError::Cancelled);
            }
            let n = input.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            output.write_all(&buffer[..n])?;
            copied += n as u64;
            progress.bytes.fetch_add(n as u64, Ordering::Relaxed);
            progress.work_done.fetch_add(n as u64, Ordering::Relaxed);
            let _ = copied;
        }
        output.flush()?;
        drop(output);
        if let Ok(meta) = fs::metadata(src) {
            let _ = fs::set_permissions(&tmp, meta.permissions());
            let times = fs::FileTimes::new();
            let times = if let Ok(accessed) = meta.accessed() {
                times.set_accessed(accessed)
            } else {
                times
            };
            let times = if let Ok(modified) = meta.modified() {
                times.set_modified(modified)
            } else {
                times
            };
            let _ = File::options()
                .write(true)
                .open(&tmp)
                .and_then(|f| f.set_times(times));
        }
        let _ = known_size;
        if cancelled(progress) {
            return Err(WorkError::Cancelled);
        }
        fs::rename(&tmp, target)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

fn copy_symlink(src: &Path, target: &Path) -> Result<(), WorkError> {
    let link = fs::read_link(src)?;
    use std::os::unix::fs::symlink;
    symlink(link, target)?;
    Ok(())
}

fn copy_entry(
    src: &Path,
    target: &Path,
    progress: &OpProgress,
    allow_replace: bool,
) -> Result<(), WorkError> {
    if cancelled(progress) {
        return Err(WorkError::Cancelled);
    }
    if allow_replace {
        if let Ok(meta) = fs::symlink_metadata(target) {
            if meta.is_dir() && !meta.file_type().is_symlink() {
                // A folder is never merged or overwritten here: conflict settlement sends
                // its contents as separate items.
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination folder already exists",
                )
                .into());
            }
        }
    } else if exists(target) {
        return Err(
            io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists").into(),
        );
    }
    let meta = fs::symlink_metadata(src)?;
    if meta.file_type().is_symlink() {
        copy_symlink(src, target)?;
        progress.done.fetch_add(1, Ordering::Relaxed);
        return Ok(());
    }
    if meta.is_dir() {
        if target.starts_with(src) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot copy a folder into itself",
            )
            .into());
        }
        fs::create_dir(target)?;
        let result = (|| -> Result<(), WorkError> {
            let mut children: Vec<_> = fs::read_dir(src)?.collect::<Result<Vec<_>, _>>()?;
            children.sort_by_key(|e| e.file_name());
            for child in children {
                if cancelled(progress) {
                    return Err(WorkError::Cancelled);
                }
                copy_entry(
                    &child.path(),
                    &target.join(child.file_name()),
                    progress,
                    false,
                )?;
            }
            // Apply permissions after filling the folder, in case the source is read-only.
            let _ = fs::set_permissions(target, meta.permissions());
            progress.done.fetch_add(1, Ordering::Relaxed);
            Ok(())
        })();
        if result.is_err() {
            let _ = fs::remove_dir_all(target);
        }
        return result;
    }
    let size = meta.len();
    copy_regular(src, target, progress, size)?;
    progress.done.fetch_add(1, Ordering::Relaxed);
    Ok(())
}

/// Copy a single regular file only, used for cross-volume moves and trash fallback.
fn copy_tree_for_move(src: &Path, target: &Path, allow_replace: bool) -> io::Result<()> {
    fn inner(src: &Path, target: &Path, allow_replace: bool) -> io::Result<()> {
        let meta = fs::symlink_metadata(src)?;
        if meta.file_type().is_symlink() {
            if exists(target) {
                if !allow_replace {
                    return Err(io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "destination exists",
                    ));
                }
                remove_any(target)?;
            }
            let link = fs::read_link(src)?;
            std::os::unix::fs::symlink(link, target)
        } else if meta.is_dir() {
            if exists(target) {
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination folder exists",
                ));
            }
            fs::create_dir(target)?;
            let result = (|| -> io::Result<()> {
                for entry in fs::read_dir(src)? {
                    let entry = entry?;
                    inner(&entry.path(), &target.join(entry.file_name()), false)?;
                }
                Ok(())
            })();
            if let Err(e) = result {
                let _ = fs::remove_dir_all(target);
                return Err(e);
            }
            let _ = fs::set_permissions(target, meta.permissions());
            Ok(())
        } else {
            let parent = target.parent().unwrap_or_else(|| Path::new("."));
            let tmp = parent.join(format!(
                ".arke-move-{}-{}.tmp",
                std::process::id(),
                UNIQUE.fetch_add(1, Ordering::Relaxed)
            ));
            let mut input = File::open(src)?;
            let mut output = OpenOptions::new().write(true).create_new(true).open(&tmp)?;
            if let Err(e) = io::copy(&mut input, &mut output) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            drop(output);
            if exists(target) && !allow_replace {
                let _ = fs::remove_file(&tmp);
                return Err(io::Error::new(
                    io::ErrorKind::AlreadyExists,
                    "destination exists",
                ));
            }
            if allow_replace {
                let _ = remove_any(target);
            }
            if let Err(e) = fs::rename(&tmp, target) {
                let _ = fs::remove_file(&tmp);
                return Err(e);
            }
            let _ = fs::set_permissions(target, meta.permissions());
            Ok(())
        }
    }
    inner(src, target, allow_replace)
}

fn rename_same(
    src: &Path,
    target: &Path,
    progress: Option<&OpProgress>,
    allow_replace: bool,
) -> io::Result<()> {
    if src == target {
        return Ok(());
    }
    if allow_replace {
        if let Ok(meta) = fs::symlink_metadata(target) {
            // A non-empty folder is never discarded on the chance that the move succeeds.
            if meta.is_dir() && !meta.file_type().is_symlink() {
                return Err(io::Error::new(
                    io::ErrorKind::IsADirectory,
                    "destination is a folder",
                ));
            }
        }
    }
    // A case-only rename on a case-insensitive volume needs an intermediate name.
    if src.parent() == target.parent()
        && src.file_name().is_some()
        && target.file_name().is_some()
        && src.to_string_lossy().to_lowercase() == target.to_string_lossy().to_lowercase()
        && !exists(target)
    {
        let temp = src
            .parent()
            .unwrap()
            .join(format!(".arke-rename-{}", unique_token()));
        fs::rename(src, &temp)?;
        if let Err(e) = fs::rename(&temp, target) {
            let _ = fs::rename(&temp, src);
            return Err(e);
        }
        return Ok(());
    }
    let _ = progress;
    match fs::rename(src, target) {
        Ok(()) => Ok(()),
        Err(e) if e.raw_os_error() == Some(libc::EXDEV) => {
            copy_tree_for_move(src, target, allow_replace)?;
            remove_any(src)
        }
        Err(e) => Err(e),
    }
}

fn file_op_copy_move(
    settled: &SettledOp,
    progress: &OpProgress,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let is_move = settled.is_move();
    let mut failed = Vec::new();
    let mut put_back: Vec<PutBack> = Vec::new();
    let mut remove_created: Vec<PathBuf> = Vec::new();
    let mut cancel_requested = false;

    if !is_move {
        let total = settled
            .items
            .iter()
            .map(|p| tree_size(&p.source))
            .sum::<u64>();
        progress.bytes_total.store(total, Ordering::Relaxed);
        update_size(progress, total);
    }

    for placed in &settled.items {
        if cancelled(progress) {
            cancel_requested = true;
            break;
        }
        let src = &placed.source;
        let src_name = match src.file_name() {
            Some(n) => n.to_os_string(),
            None => {
                failed.push(ItemFailure::new(
                    src.clone(),
                    FailReason::Other,
                    "source has no file name".into(),
                ));
                continue;
            }
        };
        let target = match placed.landing {
            Landing::Duplicate => duplicate_path(&placed.folder, &src_name),
            _ => placed.folder.join(
                placed
                    .new_name()
                    .map(std::ffi::OsStr::new)
                    .unwrap_or(src_name.as_os_str()),
            ),
        };
        let src_meta = match fs::symlink_metadata(src) {
            Ok(m) => m,
            Err(e) => {
                failed.push(failure(src, &e));
                continue;
            }
        };
        let allow_replace = placed.landing == Landing::Replaces;
        if is_real_dir(src) && target.starts_with(src) && target != *src {
            let err = io::Error::new(
                io::ErrorKind::InvalidInput,
                "cannot move a folder into itself",
            );
            failed.push(failure(src, &err));
            continue;
        }
        if exists(&target) {
            let found = fs::symlink_metadata(&target)
                .ok()
                .map(|m| crate::shell::Found {
                    is_dir: m.is_dir(),
                    size: m.len(),
                    modified: m.modified().ok(),
                });
            if !allow_replace
                && !SettledOp::may_write(&settled.replaced, Some(src), &target, found.as_ref())
            {
                let err =
                    io::Error::new(io::ErrorKind::AlreadyExists, "destination already exists");
                failed.push(failure(&target, &err));
                continue;
            }
        }
        if is_move {
            if src == &target {
                continue;
            }
            match rename_same(src, &target, Some(progress), allow_replace) {
                Ok(()) => {
                    let parent = src.parent().unwrap_or_else(|| Path::new("/")).to_path_buf();
                    put_back.push(PutBack {
                        now: target.to_string_lossy().into_owned(),
                        parent,
                        name: src_name.to_string_lossy().into_owned(),
                    });
                    progress.done.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => failed.push(failure(src, &e)),
            }
        } else {
            match copy_entry(src, &target, progress, allow_replace) {
                Ok(()) => {
                    if !allow_replace {
                        remove_created.push(target);
                    }
                }
                Err(WorkError::Cancelled) => {
                    cancel_requested = true;
                    break;
                }
                Err(WorkError::Io(e)) => failed.push(failure(src, &e)),
            }
        }
        let _ = src_meta;
    }

    // Remove folders emptied by a merged move, deepest first. Non-empty ones stay.
    if is_move && !cancel_requested {
        let mut dirs = settled.emptied.clone();
        dirs.sort_by_key(|p| std::cmp::Reverse(p.components().count()));
        for dir in dirs {
            let _ = fs::remove_dir(&dir);
        }
    }

    let undo = if !remove_created.is_empty() {
        Some(Undo::Remove(remove_created))
    } else if !put_back.is_empty() {
        Some(Undo::PutBack(put_back))
    } else {
        None
    };
    (
        finish((), failed, cancel_requested).map(|((), outcome)| outcome),
        undo,
    )
}

fn file_op_create(op: &FileOp, progress: &OpProgress) -> Result<OpOutcome, ShellError> {
    match op {
        FileOp::NewFolder { parent, name } => {
            if !valid_name(name) {
                return Err(ShellError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid folder name",
                )));
            }
            let target = parent.join(name);
            fs::create_dir(&target).map_err(ShellError::Io)?;
            progress.done.fetch_add(1, Ordering::Relaxed);
            Ok(OpOutcome::Done)
        }
        FileOp::NewFile { parent, name } => {
            if !valid_name(name) {
                return Err(ShellError::Io(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    "invalid file name",
                )));
            }
            let target = parent.join(name);
            OpenOptions::new()
                .write(true)
                .create_new(true)
                .open(&target)
                .map_err(ShellError::Io)?;
            progress.done.fetch_add(1, Ordering::Relaxed);
            Ok(OpOutcome::Done)
        }
        _ => unreachable!(),
    }
}

fn file_op_rename(
    op: &FileOp,
    progress: &OpProgress,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    match op {
        FileOp::Rename { path, new_name } => {
            if !valid_name(new_name) {
                return (
                    Err(ShellError::Io(io::Error::new(
                        io::ErrorKind::InvalidInput,
                        "invalid name",
                    ))),
                    None,
                );
            }
            let parent = match path.parent() {
                Some(p) => p.to_path_buf(),
                None => {
                    return (
                        Err(ShellError::Io(io::Error::new(
                            io::ErrorKind::InvalidInput,
                            "invalid source",
                        ))),
                        None,
                    );
                }
            };
            let target = parent.join(new_name);
            let old_name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            if target == *path {
                return (Ok(OpOutcome::Done), None);
            }
            match rename_same(path, &target, Some(progress), false) {
                Ok(()) => {
                    progress.done.fetch_add(1, Ordering::Relaxed);
                    (
                        Ok(OpOutcome::Done),
                        Some(Undo::PutBack(vec![PutBack {
                            now: target.to_string_lossy().into_owned(),
                            parent,
                            name: old_name,
                        }])),
                    )
                }
                Err(e) => (
                    Err(ShellError::Items {
                        failed: vec![failure(path, &e)],
                    }),
                    None,
                ),
            }
        }
        FileOp::RenameMany { items } => {
            let mut failed = Vec::new();
            let mut undo = Vec::new();
            for (path, new_name) in items {
                if !valid_name(new_name) {
                    failed.push(ItemFailure::new(
                        path.clone(),
                        FailReason::Other,
                        "invalid name".into(),
                    ));
                    continue;
                }
                let Some(parent) = path.parent() else {
                    failed.push(ItemFailure::new(
                        path.clone(),
                        FailReason::Other,
                        "invalid source".into(),
                    ));
                    continue;
                };
                let target = parent.join(new_name);
                if target == *path {
                    continue;
                }
                let old_name = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                match rename_same(path, &target, Some(progress), false) {
                    Ok(()) => {
                        progress.done.fetch_add(1, Ordering::Relaxed);
                        undo.push(PutBack {
                            now: target.to_string_lossy().into_owned(),
                            parent: parent.to_path_buf(),
                            name: old_name,
                        });
                    }
                    Err(e) => failed.push(failure(path, &e)),
                }
            }
            let result = if failed.is_empty() {
                Ok(OpOutcome::Done)
            } else {
                Err(ShellError::Items { failed })
            };
            (result, (!undo.is_empty()).then_some(Undo::PutBack(undo)))
        }
        _ => unreachable!(),
    }
}

#[derive(Clone, Serialize, Deserialize)]
struct TrashRecord {
    /// Where the item lives now inside ~/.Trash.
    now: PathBuf,
    /// Where it was before it went to the trash.
    from: PathBuf,
    /// Unix seconds at which it was trashed.
    deleted: u64,
}

fn index_path() -> PathBuf {
    arke_platform::paths::local_dir()
        .unwrap_or_else(|| arke_platform::paths::home().join(".local/state/arke"))
        .join("trash-index.json")
}

fn load_index() -> Vec<TrashRecord> {
    let bytes = match fs::read(index_path()) {
        Ok(b) => b,
        Err(_) => return Vec::new(),
    };
    serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        log::warn!("trash index ignored: {e}");
        Vec::new()
    })
}

fn save_index(records: &[TrashRecord]) -> io::Result<()> {
    let path = index_path();
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let data = serde_json::to_vec(records).map_err(io::Error::other)?;
    let tmp = path.with_extension(format!("json.{}.tmp", std::process::id()));
    fs::write(&tmp, data)?;
    fs::rename(&tmp, &path)?;
    Ok(())
}

fn trash_dir() -> PathBuf {
    arke_platform::paths::home().join(".Trash")
}

fn put_in_trash(path: &Path) -> io::Result<PathBuf> {
    for _ in 0..10 {
        if exists(path) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    let meta = fs::symlink_metadata(path)?;
    let trash = trash_dir();
    fs::create_dir_all(&trash)?;
    let name = path
        .file_name()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "cannot trash a root folder"))?;
    let mut dest = trash.join(name);
    if exists(&dest) {
        dest = unique_sibling(&dest, "");
    }
    if let Err(e) = rename_same(path, &dest, None, false) {
        if e.raw_os_error() == Some(libc::EXDEV) {
            // rename_same already copied across volumes and removed the original.
        } else {
            return Err(e);
        }
    } else if meta.is_dir() {
        // same-volume rename succeeded
    }
    let record = TrashRecord {
        now: dest.clone(),
        from: path.to_path_buf(),
        deleted: SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs()),
    };
    let guard = TRASH_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut records = load_index();
    records.push(record);
    if let Err(e) = save_index(&records) {
        // Best effort: put the item back if its index cannot be written, so it is not lost from Arke's bin.
        let _ = rename_same(&dest, path, None, false);
        return Err(e);
    }
    drop(guard);
    Ok(dest)
}

fn forget_now(now: &Path) {
    let _guard = TRASH_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut records = load_index();
    let before = records.len();
    records.retain(|r| r.now != now);
    if records.len() != before {
        let _ = save_index(&records);
    }
}

fn delete_paths(
    paths: &[PathBuf],
    recycle: bool,
    progress: &OpProgress,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    let mut failed = Vec::new();
    let mut put_back = Vec::new();
    let mut cancel_requested = false;
    for path in paths {
        if cancelled(progress) {
            cancel_requested = true;
            break;
        }
        if fs::symlink_metadata(path).is_err() {
            let err = io::Error::new(io::ErrorKind::NotFound, "item no longer exists");
            failed.push(failure(path, &err));
            continue;
        }
        if recycle {
            let original_parent = path
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf();
            let name = path
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default();
            match put_in_trash(path) {
                Ok(dest) => {
                    progress.done.fetch_add(1, Ordering::Relaxed);
                    put_back.push(PutBack {
                        now: dest.to_string_lossy().into_owned(),
                        parent: original_parent,
                        name,
                    });
                }
                Err(e) => failed.push(failure(path, &e)),
            }
        } else {
            match remove_any(path) {
                Ok(()) => {
                    // If it happened to be an item in our trash, forget its index entry too.
                    forget_now(path);
                    progress.done.fetch_add(1, Ordering::Relaxed);
                }
                Err(e) => failed.push(failure(path, &e)),
            }
        }
    }
    let undo = (!put_back.is_empty()).then_some(Undo::PutBack(put_back));
    (finish((), failed, cancel_requested).map(|((), o)| o), undo)
}

/// Runs a file operation, returning how to undo the items that completed.
pub(crate) fn run_settled(
    settled: &SettledOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    match &settled.op {
        FileOp::Copy { .. } | FileOp::Move { .. } => file_op_copy_move(settled, progress),
        FileOp::Delete { paths, recycle } => delete_paths(paths, *recycle, progress),
        FileOp::Rename { .. } | FileOp::RenameMany { .. } => file_op_rename(&settled.op, progress),
        FileOp::NewFolder { .. } | FileOp::NewFile { .. } => {
            let result = file_op_create(&settled.op, progress);
            let undo = result.as_ref().ok().map(|_| match &settled.op {
                FileOp::NewFolder { parent, name } | FileOp::NewFile { parent, name } => {
                    Undo::Remove(vec![parent.join(name)])
                }
                _ => unreachable!(),
            });
            (result, undo)
        }
    }
}

pub(crate) fn run(
    op: &FileOp,
    progress: &Arc<OpProgress>,
) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
    match op {
        FileOp::Copy { .. } | FileOp::Move { .. } => {
            run_settled(&SettledOp::unchecked(op.clone()), progress)
        }
        FileOp::Delete { .. } | FileOp::Rename { .. } | FileOp::RenameMany { .. } => {
            run_settled(&SettledOp::plain(op.clone()), progress)
        }
        FileOp::NewFolder { .. } | FileOp::NewFile { .. } => {
            run_settled(&SettledOp::plain(op.clone()), progress)
        }
    }
}

pub(crate) fn undo(undo: &Undo, progress: &Arc<OpProgress>) -> Result<OpOutcome, ShellError> {
    let mut failed = Vec::new();
    let mut cancel_requested = false;
    match undo {
        Undo::PutBack(items) => {
            for item in items {
                if cancelled(progress) {
                    cancel_requested = true;
                    break;
                }
                let now = PathBuf::from(&item.now);
                if fs::symlink_metadata(&now).is_err() {
                    let err = io::Error::new(io::ErrorKind::NotFound, "item no longer exists");
                    failed.push(failure(&now, &err));
                    continue;
                }
                if let Err(e) = fs::create_dir_all(&item.parent) {
                    failed.push(failure(&item.parent, &e));
                    continue;
                }
                let target = item.parent.join(&item.name);
                if exists(&target) {
                    let err = io::Error::new(
                        io::ErrorKind::AlreadyExists,
                        "an item with that name already exists",
                    );
                    failed.push(failure(&target, &err));
                    continue;
                }
                match rename_same(&now, &target, Some(progress), false) {
                    Ok(()) => {
                        progress.done.fetch_add(1, Ordering::Relaxed);
                        if now.starts_with(trash_dir()) {
                            forget_now(&now);
                        }
                    }
                    Err(e) => failed.push(failure(&now, &e)),
                }
            }
        }
        Undo::Remove(paths) => {
            for path in paths {
                if cancelled(progress) {
                    cancel_requested = true;
                    break;
                }
                if fs::symlink_metadata(path).is_err() {
                    continue;
                }
                if let Err(e) = put_in_trash(path) {
                    failed.push(failure(path, &e));
                } else {
                    progress.done.fetch_add(1, Ordering::Relaxed);
                }
            }
        }
    }
    finish((), failed, cancel_requested).map(|((), outcome)| outcome)
}

pub(crate) fn recycled_items() -> Vec<RecycledItem> {
    let _guard = TRASH_LOCK.lock().unwrap_or_else(|p| p.into_inner());
    let mut out = Vec::new();
    for r in load_index() {
        let Ok(meta) = fs::symlink_metadata(&r.now) else {
            continue;
        };
        let is_dir = meta.is_dir();
        let size = if is_dir {
            tree_size(&r.now)
        } else {
            meta.len()
        };
        out.push(RecycledItem {
            now: r.now.to_string_lossy().into_owned(),
            name: r
                .from
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_default(),
            from: r
                .from
                .parent()
                .unwrap_or_else(|| Path::new("/"))
                .to_path_buf(),
            deleted: Some(UNIX_EPOCH + std::time::Duration::from_secs(r.deleted)),
            size,
            is_dir,
        });
    }
    out
}

pub(crate) fn purge(
    items: &[RecycledItem],
    progress: &OpProgress,
) -> Result<OpOutcome, ShellError> {
    let mut failed = Vec::new();
    let mut cancel_requested = false;
    for item in items {
        if cancelled(progress) {
            cancel_requested = true;
            break;
        }
        let path = PathBuf::from(&item.now);
        if !path.starts_with(trash_dir()) {
            failed.push(ItemFailure::new(
                path,
                FailReason::Other,
                "not in trash".into(),
            ));
            continue;
        }
        match remove_any(&path) {
            Ok(()) => {
                forget_now(&path);
                progress.done.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => failed.push(failure(&path, &e)),
        }
    }
    finish((), failed, cancel_requested).map(|((), outcome)| outcome)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::{Found, Seen};

    struct TempDir(PathBuf);
    impl TempDir {
        fn new(name: &str) -> Self {
            let path = std::env::temp_dir().join(format!(
                "arke-macos-test-{}-{}-{name}",
                std::process::id(),
                UNIQUE.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir_all(&path).unwrap();
            Self(path)
        }
        fn join(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn progress() -> Arc<OpProgress> {
        Arc::new(OpProgress::default())
    }
    fn ok((result, undo): (Result<OpOutcome, ShellError>, Option<Undo>)) -> Option<Undo> {
        result.unwrap();
        undo
    }

    #[test]
    fn copies_nested_tree_with_symlinks_and_undo_restores_by_trashing_copy() {
        let t = TempDir::new("copy-tree");
        let src = t.join("source");
        let dst = t.join("dest");
        fs::create_dir_all(src.join("sub/empty")).unwrap();
        fs::create_dir(&dst).unwrap();
        fs::write(src.join("a.txt"), b"hello world").unwrap();
        fs::write(src.join("sub/b.bin"), (0u8..=255).collect::<Vec<_>>()).unwrap();
        std::os::unix::fs::symlink("a.txt", src.join("link")).unwrap();
        let p = progress();
        let (result, undo_record) = run(
            &FileOp::Copy {
                sources: vec![src.clone()],
                dest: dst.clone(),
            },
            &p,
        );
        assert!(result.is_ok());
        assert_eq!(p.done.load(Ordering::Relaxed), 6);
        let copied = dst.join("source");
        assert_eq!(fs::read(copied.join("a.txt")).unwrap(), b"hello world");
        assert_eq!(
            fs::read(copied.join("sub/b.bin")).unwrap(),
            (0u8..=255).collect::<Vec<_>>()
        );
        assert!(copied.join("sub/empty").is_dir());
        assert_eq!(
            fs::read_link(copied.join("link")).unwrap(),
            PathBuf::from("a.txt")
        );
        let undo_copy = undo_record.expect("copy can be undone");
        assert!(matches!(undo_copy, Undo::Remove(_)));
        undo(&undo_copy, &progress()).unwrap();
        assert!(!copied.exists());
        assert!(src.join("a.txt").exists());
        // The undo moved the copy to the isolated test user's Trash.
        let items = recycled_items();
        assert!(
            items
                .iter()
                .any(|item| item.from == dst && item.name == "source")
        );
    }

    #[test]
    fn copy_into_same_folder_duplicates_and_never_overwrites() {
        let t = TempDir::new("duplicate");
        let src = t.join("note.txt");
        fs::write(&src, b"first").unwrap();
        let p = progress();
        ok(run(
            &FileOp::Copy {
                sources: vec![src.clone()],
                dest: t.0.clone(),
            },
            &p,
        ));
        assert_eq!(fs::read(t.join("note copy.txt")).unwrap(), b"first");
        fs::write(&src, b"changed").unwrap();
        ok(run(
            &FileOp::Copy {
                sources: vec![src.clone()],
                dest: t.0.clone(),
            },
            &p,
        ));
        assert_eq!(fs::read(t.join("note copy 2.txt")).unwrap(), b"changed");
        assert_eq!(fs::read(&src).unwrap(), b"changed");
    }

    #[test]
    fn refuses_copy_of_folder_into_itself() {
        let t = TempDir::new("copy-into-self");
        fs::create_dir(t.join("a")).unwrap();
        fs::write(t.join("a/file"), b"x").unwrap();
        fs::create_dir(t.join("a/sub")).unwrap();
        let (result, _) = run(
            &FileOp::Copy {
                sources: vec![t.join("a")],
                dest: t.join("a/sub"),
            },
            &progress(),
        );
        assert!(result.is_err());
        assert!(!t.join("a/sub/a").exists());
    }

    #[test]
    fn replaces_regular_file_atomically_and_can_be_undone() {
        let t = TempDir::new("replace");
        let src_dir = t.join("incoming");
        fs::create_dir(&src_dir).unwrap();
        let src = src_dir.join("old.txt");
        let dst = t.join("old.txt");
        fs::write(&src, b"new contents").unwrap();
        fs::write(&dst, b"old").unwrap();
        let meta = fs::metadata(&dst).unwrap();
        let settled = SettledOp {
            op: FileOp::Copy {
                sources: vec![src.clone()],
                dest: t.0.clone(),
            },
            items: vec![crate::shell::Placed {
                source: src,
                folder: t.0.clone(),
                landing: Landing::Replaces,
            }],
            replaced: vec![Seen {
                path: dst.clone(),
                size: meta.len(),
                modified: meta.modified().ok(),
            }],
            emptied: vec![],
            drop_properties: false,
        };
        let (result, undo) = run_settled(&settled, &progress());
        assert!(result.is_ok());
        assert_eq!(fs::read(&dst).unwrap(), b"new contents");
        assert!(
            undo.is_none(),
            "a replaced target must not be removed by undo"
        );
        assert!(!fs::read_dir(&t.0).unwrap().any(|e| {
            e.unwrap()
                .file_name()
                .to_string_lossy()
                .contains(".arke-copy-")
        }));
    }

    #[test]
    fn move_and_rename_can_be_undone_and_conflicts_leave_sources_intact() {
        let t = TempDir::new("move");
        let a = t.join("a.txt");
        let d = t.join("d");
        fs::create_dir(&d).unwrap();
        fs::write(&a, b"a").unwrap();
        let undo_move = ok(run(
            &FileOp::Move {
                sources: vec![a.clone()],
                dest: d.clone(),
            },
            &progress(),
        ))
        .unwrap();
        assert!(!a.exists() && fs::read(d.join("a.txt")).unwrap() == b"a");
        undo(&undo_move, &progress()).unwrap();
        assert!(a.exists() && !d.join("a.txt").exists());
        let undo_rename = ok(run(
            &FileOp::Rename {
                path: a.clone(),
                new_name: "b.txt".into(),
            },
            &progress(),
        ))
        .unwrap();
        assert!(!a.exists() && t.join("b.txt").exists());
        undo(&undo_rename, &progress()).unwrap();
        assert!(a.exists() && !t.join("b.txt").exists());
        fs::write(d.join("a.txt"), b"existing").unwrap();
        let (result, undo_move) = run(
            &FileOp::Move {
                sources: vec![a.clone()],
                dest: d.clone(),
            },
            &progress(),
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&a).unwrap(), b"a");
        assert_eq!(fs::read(d.join("a.txt")).unwrap(), b"existing");
        assert!(undo_move.is_none());
        assert!(
            run(
                &FileOp::Rename {
                    path: a.clone(),
                    new_name: ".".into()
                },
                &progress()
            )
            .0
            .is_err()
        );
    }

    #[test]
    fn trash_listings_survive_restore_and_purge_is_restricted_to_trash() {
        let t = TempDir::new("trash");
        // Earlier tests undo copies by putting them in this isolated test user's Trash.
        // Start with an empty index so item counts below refer only to this test's actions.
        for old in recycled_items() {
            purge(&[old], &progress()).unwrap();
        }
        let file = t.join("to-trash.txt");
        fs::write(&file, b"recover me").unwrap();
        let (result, undo_delete) = run(
            &FileOp::Delete {
                paths: vec![file.clone()],
                recycle: true,
            },
            &progress(),
        );
        assert!(result.is_ok());
        assert!(!file.exists());
        let items = recycled_items();
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].name, "to-trash.txt");
        assert_eq!(items[0].from, t.0);
        assert!(!items[0].is_dir);
        undo(&undo_delete.unwrap(), &progress()).unwrap();
        assert_eq!(fs::read(&file).unwrap(), b"recover me");
        assert!(recycled_items().is_empty());
        let (_, undo_delete) = run(
            &FileOp::Delete {
                paths: vec![file.clone()],
                recycle: true,
            },
            &progress(),
        );
        let items = recycled_items();
        assert_eq!(items.len(), 1);
        // Permanent purge refuses arbitrary paths outside ~/.Trash.
        let must_stay = t.join("must-stay.txt");
        fs::write(&must_stay, b"do not delete").unwrap();
        let outside = RecycledItem {
            now: must_stay.to_string_lossy().into_owned(),
            ..items[0].clone()
        };
        assert!(purge(&[outside], &progress()).is_err());
        assert_eq!(fs::read(&must_stay).unwrap(), b"do not delete");
        purge(&items, &progress()).unwrap();
        assert!(!PathBuf::from(&items[0].now).exists());
        assert!(recycled_items().is_empty());
        let _ = undo_delete;
    }

    #[test]
    fn new_folder_and_file_and_undo() {
        let t = TempDir::new("create");
        let u = ok(run(
            &FileOp::NewFolder {
                parent: t.0.clone(),
                name: "folder".into(),
            },
            &progress(),
        ))
        .unwrap();
        assert!(t.join("folder").is_dir());
        undo(&u, &progress()).unwrap();
        assert!(!t.join("folder").exists());
        let u = ok(run(
            &FileOp::NewFile {
                parent: t.0.clone(),
                name: "file".into(),
            },
            &progress(),
        ))
        .unwrap();
        assert!(t.join("file").is_file());
        undo(&u, &progress()).unwrap();
        assert!(!t.join("file").exists());
        assert!(
            run(
                &FileOp::NewFile {
                    parent: t.0.clone(),
                    name: "../escape".into()
                },
                &progress()
            )
            .0
            .is_err()
        );
        let _ = Found::UNKNOWN;
    }
}
