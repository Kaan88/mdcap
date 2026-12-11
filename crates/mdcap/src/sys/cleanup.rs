//! Launch the one-shot library cleanup role without loading the library in the resident.

use std::{
    io,
    os::windows::process::CommandExt,
    path::Path,
    process::{Child, Command, Stdio},
};
use windows::Win32::System::Threading::{BELOW_NORMAL_PRIORITY_CLASS, CREATE_NO_WINDOW};

/// Start a cleanup pass. Retain the child handle to cancel it before sending a
/// capture request to a sleeping standby child.
pub fn launch(app: &Path, library: Option<&Path>) -> io::Result<Child> {
    let mut command = Command::new(app);
    command.arg(mdcap_proto::args::CLEAN);
    if let Some(root) = library {
        command.arg("--library").arg(root);
    }
    command
        .creation_flags((BELOW_NORMAL_PRIORITY_CLASS | CREATE_NO_WINDOW).0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}
