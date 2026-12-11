use std::cell::Cell;

use super::*;

fn command(script: &str) -> Command {
    let mut command = Command::new("powershell.exe");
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
    $reply = [byte[]](77, 67, 1, 0, 0, 3, 0, 0, 0, 1, 2, 3)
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
    let starts = Cell::new(0);
    let token = Cancellation::default();
    let result = exchange(
        request,
        &section,
        &Budget::new(&token, Duration::from_secs(10)),
        || {
            starts.set(starts.get() + 1);
            command(if starts.get() == 1 { CRASH } else { REPLY })
        },
    );
    assert_eq!(result.unwrap(), [1, 2, 3]);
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
