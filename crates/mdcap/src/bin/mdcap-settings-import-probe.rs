//! Link-only probe for the future resident settings integration; not run by the import test.
#[cfg(windows)]
fn main() -> std::io::Result<()> {
    if std::env::args_os().any(|arg| arg == "--exercise-settings") {
        let store = mdcap_settings::Store::per_user()?;
        let (watcher, initial) = store.subscribe()?;
        let _ = watcher.raw_handle();
        let _ = initial.raw_handle();
        let _ = initial.finish()?;
        watcher.rearm()?;
        let reload = mdcap::sys::reload_settings_for_resident(&store)?;
        let _ = reload.finish()?;
        let _ = store.update(|_| {})?;
        let _ = store.import_recording_choices_once(&std::env::current_dir()?)?;
    }
    Ok(())
}
#[cfg(not(windows))]
fn main() {}
