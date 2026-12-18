//! macOS platform integration. The native file-operation engine and shell are implemented here;
//! features not yet available on macOS continue to use the harmless unported stand-ins.

pub(crate) mod files;
pub(crate) mod shell;
pub(crate) mod sys;
pub(crate) use shell::SystemShell;

pub(crate) use super::unported::{SharedTexture, VirtualDrop, http, takeover, tray};
