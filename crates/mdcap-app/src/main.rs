//! Windows application roles. The tray executable is a separate process.

#![deny(unsafe_code)]

#[cfg(windows)]
#[allow(unsafe_code)]
mod annotation;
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
        Some(mdcap_proto::args::SHOT) => shot::run(args.collect()),
        #[cfg(windows)]
        Some(mdcap_proto::args::RECORD) => record::run(args.collect()),
        #[cfg(windows)]
        Some(mdcap_proto::args::COMPLETE) => completion::run(args),
        #[cfg(windows)]
        Some(mdcap_proto::args::RECOVER_RECORDINGS) => recovery::run(args),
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
        Some(mdcap_proto::args::UI) => ui::exit(ui::run(args.collect())),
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
        #[cfg(windows)]
        Some(mdcap_proto::args::CODEC)
            if args.next().as_deref() == Some(std::ffi::OsStr::new("--worker"))
                && args.next().is_none() =>
        {
            mdcap_codec::run_worker()
        }
        _ => {
            eprintln!("usage: mdcap-app shot | record | ui --open ID [--library DIR]");
            mdcap_proto::exit::BAD_ARGUMENTS
        }
    };
    std::process::exit(status);
}
