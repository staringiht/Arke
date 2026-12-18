//! [`Shell`] on macOS: native file operations, Finder/Quick Look opening, local folders and
//! time formatting. The implementation stays dependency-light and uses standard Unix/macOS
//! facilities so it works in an unsigned application bundle as well as from the terminal.

use std::ffi::CString;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use rust_i18n::t;

use crate::shell::{
    ClipboardFiles, FileDetails, FileOp, KnownFolder, OpOutcome, OpProgress, Place, PlaceKind,
    RecycledItem, SettledOp, Shell, ShellError, ShellMenu, Undo, VolumeInfo, WallClock, WindowRef,
    short_time_text,
};

use super::files;

#[derive(Default)]
pub(crate) struct SystemShell;

#[derive(Clone)]
struct ClipState {
    seq: u32,
    files: Option<ClipboardFiles>,
    marker: String,
}

fn clip() -> &'static Mutex<ClipState> {
    static CLIP: std::sync::OnceLock<Mutex<ClipState>> = std::sync::OnceLock::new();
    CLIP.get_or_init(|| {
        Mutex::new(ClipState {
            seq: 0,
            files: None,
            marker: String::new(),
        })
    })
}

fn pbcopy(text: &str) -> Result<(), ShellError> {
    let mut child = Command::new("/usr/bin/pbcopy")
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(ShellError::Io)?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(text.as_bytes()).map_err(ShellError::Io)?;
    }
    let status = child.wait().map_err(ShellError::Io)?;
    if status.success() {
        Ok(())
    } else {
        Err(ShellError::Io(std::io::Error::other("pbcopy failed")))
    }
}

fn pbpaste() -> Option<String> {
    let output = Command::new("/usr/bin/pbpaste").output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
}

fn local_clock(time: SystemTime) -> Option<[u16; 6]> {
    let secs = time.duration_since(UNIX_EPOCH).ok()?.as_secs();
    let stamp = libc::time_t::try_from(secs).ok()?;
    let mut tm: libc::tm = unsafe { std::mem::zeroed() };
    // SAFETY: stamp and tm are valid locals and localtime_r is thread-safe.
    let ok = unsafe { !libc::localtime_r(&stamp, &mut tm).is_null() };
    if !ok {
        return None;
    }
    Some([
        u16::try_from(tm.tm_year.saturating_add(1900)).ok()?,
        u16::try_from(tm.tm_mon + 1).ok()?,
        u16::try_from(tm.tm_mday).ok()?,
        u16::try_from(tm.tm_hour).ok()?,
        u16::try_from(tm.tm_min).ok()?,
        u16::try_from(tm.tm_sec).ok()?,
    ])
}

fn statfs_for(path: &Path) -> Option<libc::statfs> {
    let c = CString::new(path.as_os_str().as_encoded_bytes()).ok()?;
    let mut fs: libc::statfs = unsafe { std::mem::zeroed() };
    // SAFETY: c is NUL-terminated and fs is writable.
    if unsafe { libc::statfs(c.as_ptr(), &mut fs) } == 0 {
        Some(fs)
    } else {
        None
    }
}

fn space_of(path: &Path) -> Option<(u64, u64)> {
    let fs = statfs_for(path)?;
    let block = fs.f_bsize as u64;
    Some((
        fs.f_bavail.saturating_mul(block),
        fs.f_blocks.saturating_mul(block),
    ))
}

impl SystemShell {
    fn run_open(args: &[&std::ffi::OsStr]) -> Result<(), ShellError> {
        let status = Command::new("/usr/bin/open")
            .args(args)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status()
            .map_err(ShellError::Io)?;
        if status.success() {
            Ok(())
        } else {
            Err(ShellError::Io(std::io::Error::other(format!(
                "open exited with {status}"
            ))))
        }
    }
}

impl Shell for SystemShell {
    fn file_details(&self, path: &Path) -> FileDetails {
        use std::os::unix::fs::MetadataExt;
        let Ok(meta) = std::fs::symlink_metadata(path) else {
            return FileDetails::default();
        };
        FileDetails {
            accessed: meta.accessed().ok(),
            size_on_disk: Some(meta.blocks().saturating_mul(512)),
        }
    }

    fn volume_info(&self, root: &Path) -> Option<VolumeInfo> {
        let fs = statfs_for(root)?;
        let raw: Vec<u8> = fs
            .f_fstypename
            .iter()
            .take_while(|&&c| c != 0)
            .map(|&c| c as u8)
            .collect();
        Some(VolumeInfo {
            label: String::new(),
            file_system: String::from_utf8_lossy(&raw).into_owned(),
            cluster: fs.f_bsize as u64,
        })
    }

    fn load_places(&self) -> Vec<Place> {
        let home = arke_platform::paths::home();
        let label = home.file_name().map_or_else(
            || t!("place.profile").into_owned(),
            |n| n.to_string_lossy().into_owned(),
        );
        let mut places = vec![Place {
            label,
            path: home.clone(),
            kind: PlaceKind::Folder(KnownFolder::Profile),
        }];
        let folders = [
            ("Desktop", "place.desktop", KnownFolder::Desktop),
            ("Downloads", "place.downloads", KnownFolder::Downloads),
            ("Documents", "place.documents", KnownFolder::Documents),
            ("Pictures", "place.pictures", KnownFolder::Pictures),
            ("Music", "place.music", KnownFolder::Music),
            ("Videos", "place.videos", KnownFolder::Videos),
        ];
        for (dir, label, known) in folders {
            let path = home.join(dir);
            if path.is_dir() {
                places.push(Place {
                    label: t!(label).into_owned(),
                    path,
                    kind: PlaceKind::Folder(known),
                });
            }
        }
        // The boot volume is always available. The Finder also shows mounted external volumes;
        // they are left out until macOS volume enumeration is added, but can still be typed in.
        let root = PathBuf::from("/");
        places.push(Place {
            label: "Macintosh HD".to_owned(),
            path: root.clone(),
            kind: PlaceKind::Drive {
                remote: false,
                space: space_of(&root),
            },
        });
        places
    }

    fn disk_spaces(&self, roots: &[PathBuf]) -> Vec<(PathBuf, (u64, u64))> {
        roots
            .iter()
            .filter_map(|root| Some((root.clone(), space_of(root)?)))
            .collect()
    }

    fn is_local_disk(&self, path: &Path) -> bool {
        path.is_absolute()
    }

    fn is_fixed_disk(&self, path: &Path) -> bool {
        path.is_absolute()
    }

    fn open(&self, path: &Path, _sort: Option<arke_core::SortSpec>) -> Result<(), ShellError> {
        if !path.exists() {
            return Err(ShellError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                format!("{}: no such file or directory", path.display()),
            )));
        }
        Self::run_open(&[std::ffi::OsStr::new("--"), path.as_os_str()])
    }

    fn open_many(
        &self,
        paths: &[PathBuf],
        _sort: Option<arke_core::SortSpec>,
    ) -> Vec<(PathBuf, ShellError)> {
        let existing: Vec<_> = paths.iter().filter(|p| p.exists()).collect();
        if existing.is_empty() {
            return paths
                .iter()
                .map(|p| {
                    (
                        p.clone(),
                        ShellError::Io(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "no such file",
                        )),
                    )
                })
                .collect();
        }
        let mut args: Vec<&std::ffi::OsStr> = vec![std::ffi::OsStr::new("--")];
        args.extend(existing.iter().map(|p| p.as_os_str()));
        match Self::run_open(&args) {
            Ok(()) => paths
                .iter()
                .filter(|p| !p.exists())
                .map(|p| {
                    (
                        p.clone(),
                        ShellError::Io(std::io::Error::new(
                            std::io::ErrorKind::NotFound,
                            "no such file",
                        )),
                    )
                })
                .collect(),
            Err(_) => {
                // If grouped opening failed, fall back to opening each file separately.
                let mut failed = Vec::new();
                for path in paths {
                    if let Err(e) = self.open(path, None) {
                        failed.push((path.clone(), e));
                    }
                }
                failed
            }
        }
    }

    fn open_terminal(&self, dir: &Path) -> Result<(), ShellError> {
        Self::run_open(&[
            std::ffi::OsStr::new("-a"),
            std::ffi::OsStr::new("Terminal"),
            std::ffi::OsStr::new("--"),
            dir.as_os_str(),
        ])
    }

    fn expand_env(&self, input: &str) -> String {
        let mut out = input.to_owned();
        if let Some(rest) = out.strip_prefix("~/") {
            out = format!("{}/{rest}", arke_platform::paths::home().display());
        } else if out == "~" {
            out = arke_platform::paths::home().display().to_string();
        }
        for (name, value) in std::env::vars() {
            if name.is_empty() {
                continue;
            }
            for form in [format!("${name}"), format!("${{{name}}}")] {
                if out.contains(&form) {
                    out = out.replace(&form, &value);
                }
            }
        }
        out
    }

    fn format_time(&self, time: SystemTime) -> String {
        let Some(p) = local_clock(time) else {
            return String::new();
        };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}",
            p[0], p[1], p[2], p[3], p[4]
        )
    }

    fn format_time_long(&self, time: SystemTime) -> String {
        let Some(p) = local_clock(time) else {
            return String::new();
        };
        format!(
            "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            p[0], p[1], p[2], p[3], p[4], p[5]
        )
    }

    fn format_time_short(&self, time: SystemTime) -> String {
        let (Some(then), Some(now)) = (local_clock(time), local_clock(SystemTime::now())) else {
            return String::new();
        };
        let wall = |p: [u16; 6]| WallClock {
            year: i64::from(p[0]),
            month: u32::from(p[1]),
            day: u32::from(p[2]),
            hour: u32::from(p[3]),
            minute: u32::from(p[4]),
        };
        short_time_text(wall(then), wall(now), |_| None)
    }

    fn local_parts(&self, time: SystemTime) -> Option<[u16; 6]> {
        local_clock(time)
    }

    fn has_recycle_bin(&self, path: &Path) -> bool {
        path.is_absolute()
    }

    fn recycle_bin(
        &self,
        found: &mut dyn FnMut(Vec<RecycledItem>) -> bool,
    ) -> Result<(), ShellError> {
        let items = files::recycled_items();
        if !items.is_empty() {
            found(items);
        }
        Ok(())
    }

    fn recycle_purge(
        &self,
        items: &[RecycledItem],
        progress: &OpProgress,
    ) -> Result<OpOutcome, ShellError> {
        files::purge(items, progress)
    }

    fn file_op(&self, op: &FileOp, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        files::run(op, &Arc::default()).0
    }

    fn file_op_undoable(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        files::run(op, &Arc::default())
    }

    fn file_op_tracked(
        &self,
        op: &FileOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        files::run(op, progress)
    }

    fn file_op_settled(
        &self,
        op: &SettledOp,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> (Result<OpOutcome, ShellError>, Option<Undo>) {
        files::run_settled(op, progress)
    }

    fn undo(&self, undo: &Undo, _owner: Option<WindowRef>) -> Result<OpOutcome, ShellError> {
        files::undo(undo, &Arc::default())
    }

    fn undo_tracked(
        &self,
        undo: &Undo,
        _owner: Option<WindowRef>,
        progress: &Arc<OpProgress>,
    ) -> Result<OpOutcome, ShellError> {
        files::undo(undo, progress)
    }

    fn set_clipboard_files(&self, files: &ClipboardFiles) -> Result<u32, ShellError> {
        let marker = files
            .paths
            .iter()
            .map(|p| p.to_string_lossy().into_owned())
            .collect::<Vec<_>>()
            .join("\n");
        let mut state = clip().lock().unwrap_or_else(|p| p.into_inner());
        let seq = state.seq.wrapping_add(1).max(1);
        state.seq = seq;
        state.files = Some(files.clone());
        state.marker = marker.clone();
        drop(state);
        // Put a plain-text representation on the system pasteboard too. It is useful when pasting
        // paths into a terminal/editor; Arke recognizes the marker to round-trip its own file list.
        let _ = pbcopy(&marker);
        Ok(seq)
    }

    fn clipboard_files(&self) -> Result<Option<(ClipboardFiles, u32)>, ShellError> {
        let mut state = clip().lock().unwrap_or_else(|p| p.into_inner());
        if state.files.is_some() {
            let current = pbpaste();
            if current.as_deref() != Some(state.marker.as_str()) {
                state.files = None;
            }
        }
        Ok(state.files.clone().map(|f| (f, state.seq)))
    }

    fn clear_clipboard_if(&self, seq: u32) {
        let mut state = clip().lock().unwrap_or_else(|p| p.into_inner());
        if state.seq == seq && state.files.is_some() {
            state.files = None;
            state.seq = state.seq.wrapping_add(1).max(1);
        }
    }

    fn clipboard_seq(&self) -> u32 {
        clip().lock().unwrap_or_else(|p| p.into_inner()).seq
    }

    fn clipboard_has_files(&self) -> bool {
        self.clipboard_files().ok().flatten().is_some()
    }

    fn clipboard_has_data(&self) -> bool {
        self.clipboard_has_files() || pbpaste().is_some_and(|s| !s.is_empty())
    }

    fn set_clipboard_text(&self, text: &str) -> Result<(), ShellError> {
        {
            let mut state = clip().lock().unwrap_or_else(|p| p.into_inner());
            state.files = None;
            state.marker.clear();
            state.seq = state.seq.wrapping_add(1).max(1);
        }
        pbcopy(text)
    }

    fn file_icon(&self, _path: &Path, _size: u32) -> Option<arke_core::thumbs::Thumbnail> {
        None
    }

    fn shell_menu(
        &self,
        _paths: &[PathBuf],
        _background: bool,
        _extended: bool,
    ) -> Result<ShellMenu, ShellError> {
        Err(ShellError::Unsupported)
    }

    fn invoke_shell_menu(
        &self,
        _session: u64,
        _id: u32,
        _client_point: (i32, i32),
        _owner: Option<WindowRef>,
    ) -> Result<(), ShellError> {
        Err(ShellError::Unsupported)
    }

    fn release_shell_menu(&self, _session: u64) {}

    fn reveal_in_explorer(&self, path: &Path, select: bool) -> Result<(), ShellError> {
        if !path.exists() {
            return Err(ShellError::Io(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "no such file or directory",
            )));
        }
        if path.is_dir() && !select {
            Self::run_open(&[std::ffi::OsStr::new("--"), path.as_os_str()])
        } else {
            Self::run_open(&[std::ffi::OsStr::new("-R"), path.as_os_str()])
        }
    }

    fn decode_ansi(&self, bytes: &[u8]) -> String {
        String::from_utf8_lossy(bytes).into_owned()
    }
}
