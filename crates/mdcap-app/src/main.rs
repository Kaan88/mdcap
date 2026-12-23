//! Windows application roles. The tray executable is a separate process.

#![deny(unsafe_code)]

#[cfg(windows)]
#[allow(unsafe_code)]
mod annotation;
#[cfg(windows)]
mod cleanup;
#[cfg(windows)]
mod completion;
#[cfg(windows)]
mod experiments;
#[cfg(windows)]
mod folder_copy;
#[cfg(windows)]
mod mf;
#[cfg(windows)]
#[allow(unsafe_code)] // The shell call that opens a link.
mod recognise;
#[cfg(windows)]
mod record;
#[cfg(windows)]
mod recovery;
#[cfg(windows)]
mod selftest;
#[cfg(windows)]
mod shot;
#[cfg(windows)]
mod ui;
#[cfg(windows)]
mod update;

fn main() {
    // The updater's runner is a copy of this program elsewhere: it must not hold the gate that
    // Setup takes for itself.
    #[cfg(windows)]
    {
        let args = std::env::args_os().skip(1).collect::<Vec<_>>();
        if update::is_runner(&args) {
            std::process::exit(update::runner(&args));
        }
    }
    #[cfg(windows)]
    let _launch = match mdcap::sys::maintenance::launch() {
        Ok(lock) => lock,
        Err(error) => {
            eprintln!(
                "mdcap-app cannot start during setup or while its launch gate is unavailable: {error}"
            );
            std::process::exit(1);
        }
    };
    let mut args = std::env::args_os().skip(1);
    let role = args.next().and_then(|role| role.into_string().ok());
    // Every role but the cleaner and the update check is foreground work the cleaner yields to.
    // Held until exit.
    #[cfg(windows)]
    if announces_at_start(role.as_deref()) {
        mdcap_library::presence::announce_process();
    }
    let status = match role.as_deref() {
        #[cfg(windows)]
        Some(mdcap_proto::args::SHOT) => shot::run(args.collect()),
        #[cfg(windows)]
        Some(mdcap_proto::args::RECORD) => record::run(args.collect()),
        #[cfg(windows)]
        Some(mdcap_proto::args::COMPLETE) => completion::run(args),
        #[cfg(windows)]
        Some(mdcap_proto::args::RECOVER_RECORDINGS) => recovery::run(args),
        #[cfg(windows)]
        Some(mdcap_proto::args::CLEAN) => cleanup::run(args),
        #[cfg(windows)]
        Some("--selftest") => selftest::run(args.next().as_deref()),
        #[cfg(windows)]
        Some("--gdi-bench") => selftest::gdi_bench(),
        #[cfg(windows)]
        Some("--hdr-selftest") => selftest::hdr_selftest(),
        #[cfg(windows)]
        Some("--hover-probe") => experiments::hover(),
        #[cfg(windows)]
        Some("--fp16-fixture") => experiments::fixture(),
        #[cfg(windows)]
        Some("--warm-spike") => {
            experiments::warm(args.next().and_then(|a| a.into_string().ok()).as_deref())
        }
        #[cfg(windows)]
        Some(mdcap_proto::args::UI) => ui::exit(update::after_window(ui::run(args.collect()))),
        #[cfg(windows)]
        Some(mdcap_proto::args::UPDATE) => update::run(args),
        Some(mdcap_proto::args::PIN) => pin_role(),
        #[cfg(not(windows))]
        Some(mdcap_proto::args::RECORD) => {
            eprintln!("record is not available on this platform");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
        #[cfg(windows)]
        Some(mdcap_proto::args::CODEC) => codec_role(args),
        _ => {
            eprintln!("usage: mdcap-app shot | record | ui --open ID");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
    };
    std::process::exit(status);
}

/// The helper's worker modes: one encode or one reading, asked for on the inherited pipes.
#[cfg(windows)]
fn codec_role(mut args: impl Iterator<Item = std::ffi::OsString>) -> i32 {
    let mode = args.next();
    match mode.as_deref().and_then(|mode| mode.to_str()) {
        Some("--worker") if args.next().is_none() => mdcap_codec::run_worker(),
        Some(recognise::MODE) if args.next().is_none() => recognise::run_worker(),
        _ => {
            eprintln!("usage: mdcap-app shot | record | ui --open ID");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
    }
}

/// The `pin` role is not part of this version: nothing starts it (no capture ends as pinned), and
/// started by hand it says so and fails whatever its arguments.
fn pin_role() -> i32 {
    eprintln!("pin is not available in this version");
    mdcap_proto::exit::FAILED
}

/// Whether a role announces itself as foreground work the moment its process starts.
///
/// The cleaner never does. The screenshot role announces in `shot::run` instead, because a
/// standby child sits idle for hours and is foreground work only from its capture line on. The
/// update check waits on the network and touches no library.
#[cfg(windows)]
fn announces_at_start(role: Option<&str>) -> bool {
    !matches!(
        role,
        Some(mdcap_proto::args::CLEAN | mdcap_proto::args::SHOT | mdcap_proto::args::UPDATE)
    )
}

#[cfg(test)]
mod pin_tests {
    #[test]
    fn the_pin_role_fails_as_not_available() {
        assert_eq!(super::pin_role(), mdcap_proto::exit::FAILED);
    }
}

#[cfg(all(test, windows))]
mod tests {
    use super::announces_at_start;
    use mdcap_proto::args;

    #[test]
    fn every_role_of_foreground_work_announces_at_start() {
        for role in [
            args::UI,
            args::RECORD,
            args::COMPLETE,
            args::RECOVER_RECORDINGS,
            args::CODEC,
            args::PIN,
            "--selftest",
            "anything-new",
        ] {
            assert!(announces_at_start(Some(role)), "{role}");
        }
        assert!(announces_at_start(None));
        assert!(!announces_at_start(Some(args::CLEAN)));
        assert!(!announces_at_start(Some(args::SHOT)));
        assert!(!announces_at_start(Some(args::UPDATE)));
    }
}
