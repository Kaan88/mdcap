use super::*;
use mdcap_model::ids::CaptureId;
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            FindWindowExW, GetWindowTextW, GetWindowThreadProcessId, IsWindow, IsWindowVisible,
            PostMessageW, WM_CLOSE,
        },
    },
    core::PCWSTR,
};

struct OwnedChild(Child);

impl Drop for OwnedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn wait_for<T>(what: &str, mut ready: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + TIMEOUT;
    loop {
        if let Some(value) = ready() {
            return value;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(30));
    }
}

fn editor_worker(root: &Path, id: CaptureId, instance: &str, marker: &Path) -> OwnedChild {
    let mut cargo = Process::new(env!("CARGO"));
    cargo.args([
        "test",
        "--release",
        "--locked",
        "-p",
        "mdcap-app",
        "--bin",
        "mdcap-app",
    ]);
    cargo.args([
        "--",
        "--ignored",
        "--exact",
        "completion::tests::live_batch_editor_child",
    ]);
    cargo
        .env("MDCAP_EDITOR_LIBRARY", root)
        .env("MDCAP_EDITOR_APP", env!("CARGO_BIN_EXE_mdcap-app"))
        .env("MDCAP_EDITOR_INSTANCE", instance)
        .env("MDCAP_EDITOR_ID", id.to_text())
        .env("MDCAP_EDITOR_MARKER", marker);
    OwnedChild(cargo.spawn().unwrap())
}

fn result(worker: &mut OwnedChild, marker: &Path) -> String {
    wait_for("editor worker exit", || worker.0.try_wait().unwrap())
        .success()
        .then_some(())
        .expect("live editor worker failed");
    fs::read_to_string(marker.with_extension("result")).unwrap()
}

fn verify_editor(result: &str, capture: CaptureId) {
    let pid = result
        .parse::<u32>()
        .expect("expected a launched editor PID");
    let hwnd = wait_for("loaded editor window", || unsafe {
        let mut after = HWND::default();
        while let Ok(hwnd) = FindWindowExW(None, Some(after), PCWSTR::null(), PCWSTR::null()) {
            after = hwnd;
            let mut owner = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut owner));
            if owner != pid || !IsWindowVisible(hwnd).as_bool() {
                continue;
            }
            let mut chars = [0u16; 256];
            let length = GetWindowTextW(hwnd, &mut chars) as usize;
            let title = String::from_utf16_lossy(&chars[..length]);
            if title.ends_with(" - mdcap") {
                println!("editor loaded {capture}: PID {pid}, {title}");
                return Some(hwnd);
            }
        }
        None
    });
    unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)).unwrap() };
    wait_for("editor window close", || {
        (!unsafe { IsWindow(Some(hwnd)) }.as_bool()).then_some(())
    });
}

fn exercise(output: &Path, finish_newer: bool) {
    let case = if finish_newer {
        "newest-only"
    } else {
        "wait-then-open"
    };
    let root = output.join(case);
    fs::create_dir(&root).unwrap();
    let watch = format!("r19c-{}-{case}", std::process::id());
    let keys = root.join("keys.txt");
    fs::write(&keys, "").unwrap();
    let resident_exe = Path::new(env!("CARGO_BIN_EXE_mdcap-app")).with_file_name("mdcap.exe");
    let mut resident = OwnedChild(
        Process::new(&resident_exe)
            .args(["--instance", &watch, "--library"])
            .arg(&root)
            .arg("--keys")
            .arg(keys)
            .arg("--log")
            .arg(root.join("resident.log"))
            .spawn()
            .unwrap(),
    );
    let (_, title) = mdcap::args::names(Some(&watch));
    let hwnd = wait_for("isolated resident", || mdcap::sys::single::find(&title, 0));

    let mut first = Recorder::spawn_instance(Some(root.clone()), &format!("{watch}-first"), false);
    let older = r26::start(
        &mut first,
        display_id(),
        Some(Rect::new(17, 19, 640, 480)),
        FrameRate::Fps30,
    );
    first.until(|s| s.durable.fragments >= 2);
    let mut second = Recorder::spawn_instance(Some(root.clone()), &watch, false);
    let newer = r26::start(&mut second, display_id(), None, FrameRate::Fps30);
    let active = second.until(|s| s.durable.fragments >= 2);
    let newer_id = active.capture_id.unwrap();
    let older_id = r26::stop(&mut first, older).capture_id.unwrap();
    assert!(
        newer_id > older_id,
        "{newer_id} should be newer than {older_id}"
    );

    // The first recorder is isolated, so call the actual completion editor gate explicitly
    // against the resident watching the second recorder. Named completions suppress auto-open.
    let old_marker = root.join("older");
    let wait_signal =
        mdcap_capture::Signal::named(&format!("Local\\mdcap-editor-ready-{}", std::process::id()))
            .unwrap();
    wait_for("resident to mark the second recorder busy", || {
        let request = mdcap::args::Request::EditorReady(std::process::id());
        (mdcap::sys::single::send_result(hwnd, &request) == Some(2)).then_some(())
    });
    let mut old_worker = editor_worker(&root, older_id, &watch, &old_marker);
    wait_for("older completion to register its automatic editor", || {
        old_marker.with_extension("waiting").is_file().then_some(())
    });
    assert_eq!(second.request(Command::Snapshot).phase, Phase::Running);
    assert!(
        !old_marker.with_extension("result").exists(),
        "editor escaped while the second take was active"
    );
    assert!(old_worker.0.try_wait().unwrap().is_none());

    if finish_newer {
        assert_eq!(r26::stop(&mut second, newer).capture_id, Some(newer_id));
        let new_marker = root.join("newer");
        let mut new_worker = editor_worker(&root, newer_id, &watch, &new_marker);
        assert_eq!(result(&mut old_worker, &old_marker), "suppressed");
        assert!(
            fs::read_to_string(root.join("completion.log"))
                .unwrap()
                .contains("skipped older deferred editor")
        );
        verify_editor(&result(&mut new_worker, &new_marker), newer_id);
    } else {
        let confirm = second
            .request(Command::RequestDiscard { selection: newer })
            .discard_confirmation
            .unwrap();
        let reply = second.request(Command::AnswerDiscard {
            selection: newer,
            confirmation: confirm,
            confirm: true,
        });
        if reply.phase != Phase::Discarded {
            second.until(|s| s.phase == Phase::Discarded);
        }
        verify_editor(&result(&mut old_worker, &old_marker), older_id);
    }
    drop(wait_signal);
    first.disconnect_and_wait();
    second.disconnect_and_wait();
    assert!(
        Process::new(&resident_exe)
            .args(["--instance", &watch, "--quit", "--library"])
            .arg(&root)
            .status()
            .unwrap()
            .success()
    );
    assert!(wait_for("isolated resident exit", || resident.0.try_wait().unwrap()).success());
}

pub(super) fn deferred(output: &Path) {
    exercise(output, false);
    exercise(output, true);
}
