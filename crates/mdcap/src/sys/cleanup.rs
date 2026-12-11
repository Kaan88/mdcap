//! Launch the one-shot library cleanup role without loading the library in the resident.

use std::path::Path;

use super::child::{Child, Job};

/// Start a cleanup pass only when the resident's slot has been reaped.
///
/// Not called by the resident yet; see "Resident cleanup hook" in DESIGN.md. The cleaner
/// yields to foreground roles by itself, so the resident never has to cancel it for safety.
pub fn launch(
    slot: &mut Option<Child>,
    app: &Path,
    job: &Job,
    library: Option<&Path>,
) -> Result<bool, String> {
    if slot.is_some() {
        return Ok(false);
    }
    let mut args = vec![mdcap_proto::args::CLEAN];
    if let Some(root) = library {
        args.extend([
            "--library",
            root.to_str()
                .ok_or("The cleanup library path is not Unicode")?,
        ]);
    }
    let mut child = Child::start_recovery(app, job, &args)?;
    child.close_input();
    child.read();
    *slot = Some(child);
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn occupied_slot_prevents_another_launch_until_reaped() {
        let cmd = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/cmd.exe");
        let job = Job::new().unwrap();
        let mut slot = Some(Child::start_recovery(&cmd, &job, &["/D", "/Q"]).unwrap());
        let program = Path::new("mdcap-nonexistent-cleanup-fixture.exe");
        assert!(!launch(&mut slot, program, &job, None).unwrap());
        assert!(slot.take().unwrap().close_and_wait(2_000));
        assert!(launch(&mut slot, program, &job, None).is_err());
    }
}
