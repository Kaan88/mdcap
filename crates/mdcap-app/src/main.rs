//! Windows application roles. The tray executable is a separate process.

#![deny(unsafe_code)]

#[cfg(windows)]
mod cleanup;
#[cfg(windows)]
mod completion;
#[cfg(windows)]
mod experiments;
#[cfg(windows)]
mod mf;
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

fn main() {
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
    let status = match args
        .next()
        .and_then(|role| role.into_string().ok())
        .as_deref()
    {
        #[cfg(windows)]
        Some(mdcap_proto::args::SHOT) => {
            let args: Vec<_> = args.collect();
            if args.iter().any(|arg| arg == mdcap_proto::args::STANDBY) {
                shot::run(args)
            } else {
                cleanup::protected(args, shot::run)
            }
        }
        #[cfg(windows)]
        Some(mdcap_proto::args::RECORD) => cleanup::protected(args.collect(), record::run),
        #[cfg(windows)]
        Some(mdcap_proto::args::COMPLETE) => completion::run(args),
        #[cfg(windows)]
        Some(mdcap_proto::args::RECOVER_RECORDINGS) => {
            cleanup::protected(args.collect(), |args| recovery::run(args.into_iter()))
        }
        #[cfg(windows)]
        Some(mdcap_proto::args::CLEAN) => cleanup::run(args),
        #[cfg(windows)]
        Some("--selftest") => selftest::run(),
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
        Some(mdcap_proto::args::UI) => {
            cleanup::protected(args.collect(), |args| ui::exit(ui::run(args)))
        }
        Some(mdcap_proto::args::PIN) => {
            eprintln!("not built yet");
            match (args.next(), args.next(), args.next()) {
                (Some(flag), Some(id), None)
                    if flag == "--add"
                        && id
                            .to_str()
                            .and_then(mdcap_model::ids::CaptureId::parse)
                            .is_some() =>
                {
                    mdcap_proto::exit::OK
                }
                _ => mdcap_proto::exit::BAD_ARGUMENTS,
            }
        }
        #[cfg(not(windows))]
        Some(mdcap_proto::args::RECORD) => {
            eprintln!("not built yet");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
        Some(mdcap_proto::args::CODEC) => {
            eprintln!("not built yet");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
        _ => {
            eprintln!("usage: mdcap-app shot | record | ui --open ID | clean [--library DIR]");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
    };
    std::process::exit(status);
}
