use std::{cell::Cell, io::Write, sync::mpsc};

use super::*;

fn command(script: &str) -> Command {
    let mut command = Command::new(
        PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe"),
    );
    command.args([
        "-NoLogo",
        "-NoProfile",
        "-NonInteractive",
        "-Command",
        script,
    ]);
    command
}

const HANG: &str = "[Threading.Thread]::Sleep(60000)";
const CRASH: &str = "exit 73";
const REPLY: &str = "
    $in = [Console]::OpenStandardInput()
    $header = New-Object byte[] 32
    $offset = 0
    while ($offset -lt $header.Length) {
        $read = $in.Read($header, $offset, $header.Length - $offset)
        if ($read -eq 0) { exit 74 }
        $offset += $read
    }
    $out = [Console]::OpenStandardOutput()
    $reply = [byte[]]({REPLY})
    $out.Write($reply, 0, $reply.Length)
    $out.Flush()
";

fn request() -> (Request, Section) {
    let request = Request {
        codec: Codec::WebP,
        quality: 85,
        lossless: false,
        width: 1,
        height: 1,
        frames: 1,
        max_output: 100,
        section: 1,
    };
    (request, Section::new(request.input_len().unwrap()).unwrap())
}

#[test]
fn crash_restarts_the_worker_and_the_retry_returns_its_bytes() {
    let (request, section) = request();
    let mut webp = Vec::new();
    image_webp::WebPEncoder::new(&mut webp)
        .encode(&[20, 30, 40, 128], 1, 1, image_webp::ColorType::Rgba8)
        .unwrap();
    let script = reply_script(&webp);
    let starts = Cell::new(0);
    let token = Cancellation::default();
    let result = exchange(
        request,
        &section,
        &Budget::new(&token, Duration::from_secs(10)),
        || {
            starts.set(starts.get() + 1);
            command(if starts.get() == 1 { CRASH } else { &script })
        },
    );
    assert_eq!(result.unwrap(), webp);
    assert_eq!(starts.get(), 2);
}

#[test]
fn blocked_reply_hits_deadline_and_does_not_retry() {
    let (request, section) = request();
    let starts = Cell::new(0);
    let token = Cancellation::default();
    let budget = Budget::new(&token, Duration::from_secs(1));
    let result = exchange(request, &section, &budget, || {
        starts.set(starts.get() + 1);
        command(HANG)
    });
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
    assert_eq!(starts.get(), 1);
}

#[test]
fn cancellation_stops_a_blocked_worker_and_does_not_retry() {
    let (request, section) = request();
    let starts = Cell::new(0);
    let token = Cancellation::default();
    thread::scope(|scope| {
        let (started, launched) = mpsc::sync_channel(1);
        let token_ref = &token;
        scope.spawn(move || {
            launched.recv().unwrap();
            thread::sleep(Duration::from_millis(200));
            token_ref.cancel();
        });
        let result = exchange(
            request,
            &section,
            &Budget::new(&token, Duration::from_secs(5)),
            || {
                starts.set(starts.get() + 1);
                let _ = started.try_send(());
                command(HANG)
            },
        );
        assert!(matches!(result, Err(Error::Cancelled)), "{result:?}");
    });
    assert_eq!(starts.get(), 1);
}

/// What another worker mode gets: its own words both ways, one restart after a crash, and none
/// after its deadline.
#[test]
fn an_errand_restarts_a_crashed_worker_once_and_checks_its_reply() {
    let system = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
    let shell = system.join("System32/WindowsPowerShell/v1.0/powershell.exe");
    let run = |script: &str, wall: u64, want: &[u8]| {
        let asked = Cell::new(0);
        let result = Errand {
            helper: &shell,
            args: &[
                "-NoLogo",
                "-NoProfile",
                "-NonInteractive",
                "-Command",
                script,
            ],
            input: &[7; 100],
            wall: Duration::from_secs(wall),
            cpu: Duration::from_secs(30),
        }
        .run(
            &Cancellation::default(),
            |mut stdin, section| {
                assert_ne!(section, 0);
                asked.set(asked.get() + 1);
                stdin.write_all(&[1; 32])
            },
            |reader| {
                let mut bytes = vec![0; want.len()];
                reader.read_exact(&mut bytes)?;
                (bytes == want)
                    .then_some(bytes)
                    .ok_or_else(|| io::ErrorKind::InvalidData.into())
            },
        );
        (result, asked.get())
    };
    let script = REPLY.replace("{REPLY}", "10, 20, 30");
    let (result, asked) = run(&script, 20, &[10, 20, 30]);
    assert_eq!((result.unwrap(), asked), (vec![10, 20, 30], 1));
    // Extra bytes and refused bytes count as a broken worker: a second one, then an error.
    for want in [&[10, 20][..], &[10, 20, 31]] {
        let (result, asked) = run(&script, 20, want);
        assert!(matches!(result, Err(Error::Helper(_))), "{result:?}");
        assert_eq!(asked, 2);
    }
    let (result, asked) = run(HANG, 1, &[1]);
    assert!(matches!(result, Err(Error::TimedOut)), "{result:?}");
    assert_eq!(asked, 1);
}

fn reply_script(payload: &[u8]) -> String {
    let mut frame = Vec::new();
    codec::write_reply(&mut frame, Ok(payload)).unwrap();
    let numbers = frame
        .iter()
        .map(u8::to_string)
        .collect::<Vec<_>>()
        .join(", ");
    REPLY.replace("{REPLY}", &numbers)
}

#[test]
fn a_framed_three_byte_webp_never_reaches_the_caller() {
    let (request, section) = request();
    let cancellation = Cancellation::default();
    let budget = Budget::new(&cancellation, Duration::from_secs(15));
    let error = attempt(request, &section, &budget, command(&reply_script(b"WEB"))).unwrap_err();
    assert!(
        matches!(error, Error::Helper(ref cause) if cause.kind() == io::ErrorKind::InvalidData),
        "{error:?}"
    );
}

#[test]
fn framed_wrong_geometry_and_truncated_output_are_rejected() {
    let (request, section) = request();
    let mut webp = Vec::new();
    image_webp::WebPEncoder::new(&mut webp)
        .encode(&[20; 8], 2, 1, image_webp::ColorType::Rgba8)
        .unwrap();
    let cancellation = Cancellation::default();
    for output in [&webp[..], &webp[..webp.len() - 1]] {
        let budget = Budget::new(&cancellation, Duration::from_secs(15));
        let error =
            attempt(request, &section, &budget, command(&reply_script(output))).unwrap_err();
        assert!(
            matches!(error, Error::Helper(ref cause) if cause.kind() == io::ErrorKind::InvalidData),
            "{error:?}"
        );
    }
}

#[test]
fn partial_reply_cannot_wait_on_a_surviving_writer() {
    let (pipe, writer) = reply_pipe(&SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        ..Default::default()
    })
    .unwrap();
    let writer = std::mem::ManuallyDrop::new(writer);
    // SAFETY: ownership of the handle transfers from ManuallyDrop to File.
    let mut writer = unsafe { File::from_raw_handle(writer.0.0) };
    writer.write_all(b"MC").unwrap();

    let cancellation = Cancellation::default();
    let budget = Budget::new(&cancellation, Duration::from_millis(75));
    let mut reader = ReplyPipe {
        pipe: &pipe,
        producer: unsafe { GetCurrentProcess() },
        budget: &budget,
    };
    assert!(codec::read_reply(&mut reader, 100).is_err());
    assert!(matches!(budget.check(), Err(Error::TimedOut)));

    let budget = Budget::new(&cancellation, Duration::from_secs(5));
    let mut reader = ReplyPipe {
        pipe: &pipe,
        producer: unsafe { GetCurrentProcess() },
        budget: &budget,
    };
    thread::scope(|scope| {
        scope.spawn(|| {
            thread::sleep(Duration::from_millis(75));
            cancellation.cancel();
        });
        assert!(codec::read_reply(&mut reader, 100).is_err());
        assert!(matches!(budget.check(), Err(Error::Cancelled)));
    });
    drop(writer);
}

#[test]
fn avif_job_has_parallel_cpu_allowance_and_the_shared_wall_limit() {
    use windows::Win32::System::JobObjects::QueryInformationJobObject;

    assert_eq!(WALL_LIMIT, Duration::from_secs(45));
    for (codec, cpu_seconds) in [(Codec::Avif, 120), (Codec::WebP, 30)] {
        let job = job(codec).unwrap();
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        // SAFETY: the job and the writable limits structure stay live during the query.
        unsafe {
            QueryInformationJobObject(
                Some(job.0),
                JobObjectExtendedLimitInformation,
                (&mut limits as *mut JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
                size_of_val(&limits) as u32,
                None,
            )
        }
        .unwrap();
        assert_eq!(
            limits.BasicLimitInformation.PerProcessUserTimeLimit,
            cpu_seconds * 10_000_000
        );
        assert!(
            limits
                .BasicLimitInformation
                .LimitFlags
                .contains(JOB_OBJECT_LIMIT_PROCESS_TIME)
        );
        assert_eq!(limits.ProcessMemoryLimit, 1024 * 1024 * 1024);
    }
}

#[test]
fn an_exited_producer_does_not_need_the_last_writer_to_close() {
    let job = job(Codec::WebP).unwrap();
    let (producer, _, _) = launch(&command("exit 0"), &job).unwrap();
    // SAFETY: producer is owned until all reply checks finish.
    assert_eq!(
        unsafe { WaitForSingleObject(producer.0, 10_000) },
        WAIT_OBJECT_0
    );

    let (pipe, writer) = reply_pipe(&SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        ..Default::default()
    })
    .unwrap();
    let writer = std::mem::ManuallyDrop::new(writer);
    // SAFETY: ownership of the write handle transfers to File.
    let mut writer = unsafe { File::from_raw_handle(writer.0.0) };
    let cancellation = Cancellation::default();
    let budget = Budget::new(&cancellation, Duration::from_secs(2));
    let mut reader = ReplyPipe {
        pipe: &pipe,
        producer: producer.0,
        budget: &budget,
    };
    codec::write_reply(&mut writer, Ok(b"complete frame")).unwrap();
    assert_eq!(reader.receive(100).unwrap().unwrap(), b"complete frame");

    codec::write_reply(&mut writer, Ok(b"complete frame")).unwrap();
    writer.write_all(b"x").unwrap();
    assert_eq!(
        reader.receive(100).unwrap_err().kind(),
        io::ErrorKind::InvalidData
    );
    writer.write_all(b"MC").unwrap();
    assert_eq!(
        reader.receive(100).unwrap_err().kind(),
        io::ErrorKind::UnexpectedEof
    );
    // The duplicate writer stays open throughout, including for the incomplete frame.
}

#[test]
fn launch_assigns_job_at_creation_and_excludes_an_unrelated_inheritable_handle() {
    use windows::Win32::{Foundation::GetHandleInformation, System::JobObjects::IsProcessInJob};
    let inherit = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        bInheritHandle: true.into(),
        ..Default::default()
    };
    let excluded = open_output(windows::core::w!("NUL"), &inherit).unwrap();
    let job = job(Codec::WebP).unwrap();
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args(["--exact", "process::tests::handle_probe_fixture", "--skip"]);
    command.arg(format!(
        "mdcap-codec-handle-probe-{}",
        excluded.0.0 as usize
    ));
    let (process, mut stdin, _stdout) = launch(&command, &job).unwrap();
    let mut in_job = windows::core::BOOL::default();
    // SAFETY: handles and output pointer live through the query.
    unsafe { IsProcessInJob(process.0, Some(job.0), &mut in_job) }.unwrap();
    assert!(in_job.as_bool());
    stdin.write_all(&[1]).unwrap();
    drop(stdin);
    // The fixture queries its own handle table before exiting.
    // SAFETY: process remains owned.
    assert_eq!(
        unsafe { WaitForSingleObject(process.0, 15_000) },
        WAIT_OBJECT_0
    );
    let mut status = 0;
    // SAFETY: the process exited and the output pointer is live.
    unsafe { GetExitCodeProcess(process.0, &mut status) }.unwrap();
    assert_eq!(status, 0);

    let mut flags = 0;
    // SAFETY: the sentinel remains owned by the parent.
    unsafe { GetHandleInformation(excluded.0, &mut flags) }.unwrap();
    assert!(flags & HANDLE_FLAG_INHERIT.0 != 0);
}

#[test]
fn handle_probe_fixture() {
    use windows::Win32::Foundation::GetHandleInformation;
    let Some(value) = std::env::args().find_map(|arg| {
        arg.strip_prefix("mdcap-codec-handle-probe-")?
            .parse::<usize>()
            .ok()
    }) else {
        return;
    };
    std::io::stdin().read_exact(&mut [0]).unwrap();
    let mut flags = 0;
    // Handles created by the child may reuse an unoccupied slot. The sentinel
    // is inheritable; a locally reused slot is harmless.
    // SAFETY: Windows validates the numeric handle in this process's table.
    if unsafe { GetHandleInformation(HANDLE(value as *mut _), &mut flags) }.is_ok() {
        assert_eq!(flags & HANDLE_FLAG_INHERIT.0, 0);
    }
}
