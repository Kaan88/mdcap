//! Reading in the helper process. `mdcap-app codec --recognise` is a sibling of the encoder
//! worker, under the same boundary: a hidden process in a job, bounded pipes, the pixels in a
//! section it can only read. It reads one picture and exits, so a native call that never
//! returns costs a process, not the program, and nothing it read stays in memory.

use std::{
    io,
    path::{Path, PathBuf},
    sync::{
        Arc,
        mpsc::{self, Receiver, TryRecvError},
    },
    time::Duration,
};

use mdcap_codec::{Cancellation, Errand, SectionView};
use mdcap_recognize::{
    Error, FitOcr, GrayImage, PadOcr, Recognition, Recognizer, Request, SensitiveDetector,
    WindowsOcr, gray, told, wire,
};
use mdshared_text::image::Image;

/// The mode's argument after the codec role.
pub(crate) const MODE: &str = "--recognise";
/// The helper's own time for reading, decoding and checking.
const READING: Duration = Duration::from_secs(20);
/// Everything, with starting a process twice.
const WALL: Duration = Duration::from_secs(25);
/// Processor time for one process. Windows reads on several threads.
const PROCESSOR: Duration = Duration::from_secs(60);

const STOPPED: &str = "Text recognition stopped unexpectedly. Try again.";

/// A picture being read. Dropping it ends the helper.
pub(super) struct Pending {
    reply: Receiver<Result<Recognition, String>>,
    cancel: Cancellation,
}

impl Pending {
    pub(super) fn start(
        image: Arc<Image>,
        language: Option<String>,
        wake: impl Fn() + Send + 'static,
    ) -> Self {
        let helper = executable();
        Self::with(wake, move |cancel| match helper {
            Ok(helper) => read(&helper, &image, language, cancel),
            Err(_) => Err(STOPPED.into()),
        })
    }

    pub(super) fn with(
        wake: impl Fn() + Send + 'static,
        work: impl FnOnce(&Cancellation) -> Result<Recognition, String> + Send + 'static,
    ) -> Self {
        /// Wakes the host also when the work panicked and its sender just went away.
        struct Wake<F: Fn()>(F);
        impl<F: Fn()> Drop for Wake<F> {
            fn drop(&mut self) {
                (self.0)();
            }
        }
        let (send, reply) = mpsc::channel();
        let cancel = Cancellation::default();
        let token = cancel.clone();
        // Detached: a drop of `Pending` cancels, and the helper dies with its job.
        let started = std::thread::Builder::new()
            .name("text recognition".into())
            .spawn(move || {
                let _wake = Wake(wake);
                let send = send;
                let result = work(&token);
                let _ = send.send(result);
            });
        // A thread that did not start dropped the sender, which `poll` reports.
        drop(started);
        Self { reply, cancel }
    }

    pub(super) fn poll(&self) -> Option<Result<Recognition, String>> {
        match self.reply.try_recv() {
            Ok(result) => Some(result),
            Err(TryRecvError::Empty) => None,
            Err(TryRecvError::Disconnected) => Some(Err(STOPPED.into())),
        }
    }
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[cfg(not(test))]
fn executable() -> io::Result<PathBuf> {
    std::env::current_exe().map(|exe| exe.with_file_name("mdcap-app.exe"))
}

/// The program that `cargo` built above the test program.
#[cfg(test)]
fn executable() -> io::Result<PathBuf> {
    std::env::current_exe()?
        .ancestors()
        .skip(1)
        .map(|directory| directory.join("mdcap-app.exe"))
        .find(|path| path.is_file())
        .ok_or_else(|| io::ErrorKind::NotFound.into())
}

/// Reads a picture with a helper executable. The failures are in the user's words.
fn read(
    helper: &Path,
    image: &Image,
    language: Option<String>,
    cancel: &Cancellation,
) -> Result<Recognition, String> {
    let (small, _) = gray(image.width, image.height, &image.rgba).map_err(|e| told(&e))?;
    let size = small.dimensions();
    let ask = wire::Ask {
        width: size.0,
        height: size.1,
        timeout: READING,
        language,
        section: 0,
    };
    let reply = Errand {
        helper,
        args: &[mdcap_proto::args::CODEC, MODE],
        input: small.pixels(),
        wall: WALL,
        cpu: PROCESSOR,
    }
    .run(
        cancel,
        |stdin, section| {
            wire::Ask {
                section,
                ..ask.clone()
            }
            .write(stdin)
        },
        |reader| wire::read_reply(reader, size),
    );
    match reply {
        Ok(Ok(found)) => Ok(found.enlarged(size, (image.width, image.height))),
        Ok(Err(error)) => Err(told(&error)),
        Err(mdcap_codec::Error::TimedOut) => Err(told(&Error::TimedOut)),
        Err(mdcap_codec::Error::Cancelled) => Err(told(&Error::Cancelled)),
        // Two processes in a row crashed, could not start, or answered nonsense.
        Err(_) => Err(STOPPED.into()),
    }
}

/// The helper's side: one request on the inherited pipes.
pub(crate) fn run_worker() -> i32 {
    let ask = match wire::Ask::read(io::stdin().lock()) {
        Ok(ask) => ask,
        Err(_) => return mdcap_proto::exit::BAD_ARGUMENTS,
    };
    let result = recognise(&ask);
    match wire::write_reply(io::stdout().lock(), &result) {
        Ok(()) => mdcap_proto::exit::OK,
        Err(_) => mdcap_proto::exit::BAD_ARGUMENTS,
    }
}

fn recognise(ask: &wire::Ask) -> Result<Recognition, Error> {
    let len = ask.input_len().map_err(|_| Error::InvalidImage)?;
    let pixels = SectionView::open(ask.section, len).map_err(|_| Error::InvalidImage)?;
    Recognizer::new(FitOcr(PadOcr(WindowsOcr)), SensitiveDetector::default())
        .start(Request {
            image: GrayImage::new(ask.width, ask.height, pixels.bytes().to_vec())?,
            language: ask.language.clone(),
            timeout: ask.timeout,
        })?
        .wait()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn dropping_a_reading_cancels_it_and_a_panic_is_an_answer() {
        let (woke, wakes) = mpsc::channel();
        let wake = woke.clone();
        let (seen, was_cancelled) = mpsc::channel();
        let pending = Pending::with(
            move || wake.send(()).unwrap(),
            move |cancel| {
                let errand = Errand {
                    helper: Path::new("unused"),
                    args: &[],
                    input: &[0],
                    wall: Duration::ZERO,
                    cpu: PROCESSOR,
                };
                // Checked before anything starts: the deadline until the token is cancelled.
                let stopped = loop {
                    match errand.run(cancel, |_, _| Ok(()), |_| Ok(())) {
                        Err(mdcap_codec::Error::Cancelled) => break true,
                        Err(mdcap_codec::Error::TimedOut) => {
                            std::thread::sleep(Duration::from_millis(1))
                        }
                        _ => break false,
                    }
                };
                seen.send(stopped).unwrap();
                Err(String::new())
            },
        );
        assert!(pending.poll().is_none());
        drop(pending);
        assert!(was_cancelled.recv_timeout(Duration::from_secs(10)).unwrap());
        wakes.recv_timeout(Duration::from_secs(10)).unwrap();

        let pending = Pending::with(move || woke.send(()).unwrap(), |_| panic!("injected"));
        wakes.recv_timeout(Duration::from_secs(10)).unwrap();
        assert_eq!(pending.poll().unwrap().err().unwrap(), STOPPED);
    }

    #[test]
    fn a_helper_that_is_not_there_is_reported_in_plain_words() {
        let image = Image::new(2, 2, vec![255; 16]).unwrap();
        let missing = std::env::temp_dir().join("mdcap-no-such-helper.exe");
        let error = read(&missing, &image, None, &Cancellation::default());
        assert_eq!(error.err().unwrap(), STOPPED);
    }
}
