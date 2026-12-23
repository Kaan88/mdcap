//! When a close goes on, and when one is taken back: the updater's, which waits until the user
//! has nothing in hand and is given up when it would cost more pins than was said, and any
//! close that waits for a copy, a save or a pin on its way out.

use super::*;

/// What the window does for the updater now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum UpdateStep {
    /// Show the Updates page: it says why the installation was given up.
    Page,
    /// Close, so that Setup can run.
    Close,
}

impl Shell {
    /// Whether a button is held on something that a close or another page would cut short, or
    /// the user is being asked something.
    fn in_hand(&self) -> bool {
        // Under Settings no gesture can end any more.
        self.dialogs.is_open() || !self.settings.shown && (self.dragging() || self.drawing())
    }

    /// What is due for the updater. Asked after its reports and after every event, so a "Stop"
    /// pressed anywhere takes its close back, and one that is due waits for the end of a stroke.
    pub(super) fn update_due(&mut self) -> Option<UpdateStep> {
        if !self.settings.updates.closing() {
            self.update_withdrawn();
        }
        if self.in_hand() {
            None
        } else if self.settings.updates.take_withdrawn() {
            Some(UpdateStep::Page)
        } else if self.settings.updates.take_close() {
            Some(UpdateStep::Close)
        } else {
            None
        }
    }

    pub(super) fn update_step(&mut self, cx: &mut Cx<'_, Msg>) {
        match self.update_due() {
            Some(UpdateStep::Page) => self.show_updates(cx),
            Some(UpdateStep::Close) => self.close_for(cx, Closer::Update),
            None => {}
        }
    }

    /// The button of the window's bar for a newer release ([`updates::Updates::bar`]).
    pub(super) fn press_update(&mut self, cx: &mut Cx<'_, Msg>) {
        self.settings.press_update();
        self.update_step(cx);
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn show_updates(&mut self, cx: &mut Cx<'_, Msg>) {
        self.settings.show_updates();
        self.open_settings(cx);
    }

    /// The window is about to close, whoever asked, and a Setup may run after it. When there
    /// are more pins now than the user was told of, it does not, and the window stays open once
    /// to say so: closed, it could not.
    pub(super) fn update_costs_more(&mut self, cx: &mut Cx<'_, Msg>) -> bool {
        let more = self.give_up_for_pins();
        if more {
            self.show_updates(cx);
        }
        more
    }

    fn give_up_for_pins(&mut self) -> bool {
        let more = self.settings.withdraw_update_for_pins();
        if more {
            self.annotation_close = None;
            self.output_close = None;
            self.take_back_close();
        }
        more
    }

    /// The window can be used again. The preview's answers were dropped while it was closing,
    /// so its picture is asked for again: it would wait for them for good.
    pub(super) fn take_back_close(&mut self) {
        if !std::mem::take(&mut self.closing).requested {
            return;
        }
        let transport = &mut self.transport;
        if transport.worker.is_some() {
            let target = transport.pending_seek.unwrap_or(transport.position);
            transport.request_seek(target);
        }
    }

    /// A copy, a save or a pin is on its way out, from the editor or the Library: the close goes
    /// on when that is done. The user's close stays the user's. Whether it waits.
    pub(super) fn waits_for_output(&mut self, closer: Closer) -> bool {
        let waits = self.screenshot_output || self.library.taking;
        if waits && self.output_close != Some(Closer::User) {
            self.output_close = Some(closer);
        }
        waits
    }

    /// An output has ended; `pinned` is that it put a pin on the screen. The close that waited
    /// for it, unless there is something to read: what failed was meant to leave the window, and
    /// the user has to know that it did not.
    pub(super) fn close_after_output(
        &mut self,
        pinned: bool,
        result: &Result<String, String>,
    ) -> Option<Closer> {
        if pinned {
            self.settings.updates.pinned();
        }
        self.output_close.take().filter(|_| result.is_ok())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::annotation::{Command, TestDirectory, Tool};

    fn shell() -> Shell {
        Shell::new(None, Ok(PathBuf::new()), Look::new(false))
    }

    fn drawing(directory: &TestDirectory) -> Shell {
        let mut viewer = recognise::tests::viewer(directory, 40, 30);
        viewer.edit.command(Command::Tool(Tool::Line));
        viewer.edit.press([2., 2.], 5.);
        viewer.edit.moved([30., 20.], false);
        assert!(viewer.edit.active());
        let mut shell = shell();
        shell.state = State::Screenshot(Box::new(viewer));
        shell
    }

    fn viewer(shell: &mut Shell) -> &mut viewer::Viewer {
        let State::Screenshot(viewer) = &mut shell.state else {
            panic!("no screenshot");
        };
        viewer
    }

    #[test]
    fn the_updaters_close_waits_for_the_stroke_in_hand() {
        let directory = TestDirectory::new("update-stroke");
        let mut shell = drawing(&directory);
        shell.settings.updates.prepared_fixture(0, 0);
        assert_eq!(shell.update_due(), None);
        assert!(viewer(&mut shell).edit.active());
        viewer(&mut shell).edit.release();
        assert_eq!(shell.update_due(), Some(UpdateStep::Close));
        assert_eq!(shell.update_due(), None, "once");
        assert_eq!(viewer(&mut shell).edit.document.objects.len(), 1);

        // Nothing can be finished under Settings, so nothing is waited for there.
        let mut shell = drawing(&directory);
        shell.settings.shown = true;
        shell.settings.updates.prepared_fixture(0, 0);
        assert_eq!(shell.update_due(), Some(UpdateStep::Close));
        // A trim handle is in hand too.
        let mut shell = self::shell();
        shell.settings.updates.prepared_fixture(0, 0);
        shell.grab = Some(HandleGrab {
            handle: Handle::Start,
            pointer: 0.,
            edge: 0,
        });
        assert_eq!(shell.update_due(), None);
        // Stopped meanwhile, it closes nothing.
        shell.settings.updates.press();
        shell.grab = None;
        assert_eq!(shell.update_due(), None);
    }

    #[test]
    fn pins_made_during_the_download_give_the_installation_up() {
        let mut shell = shell();
        shell.settings.updates.prepared_fixture(1, 2);
        assert_eq!(shell.update_due(), Some(UpdateStep::Page));
        assert!(!shell.settings.updates.closing());
        assert_eq!(shell.update_due(), None);
    }

    #[test]
    fn pins_made_while_the_window_stayed_open_keep_it_open_once() {
        for closer in [Closer::User, Closer::Update] {
            let mut shell = shell();
            shell.settings.updates.prepared_fixture(1, 1);
            assert!(!shell.give_up_for_pins());
            shell.close_wanted(closer);
            shell.pause_for_close(Instant::now(), false);
            shell.annotation_close = Some(closer);
            shell.settings.updates.pin_fixture();
            assert!(shell.give_up_for_pins(), "{closer:?}");
            assert!(!shell.closing.requested && shell.annotation_close.is_none());
            assert!(!shell.settings.updates.closing());
            // The next close is only a close.
            assert!(!shell.give_up_for_pins());
        }
    }

    #[test]
    fn a_close_goes_on_after_the_output_it_waited_for() {
        let directory = TestDirectory::new("close-output");
        let mut shell = drawing(&directory);
        assert!(!shell.waits_for_output(Closer::User));
        shell.screenshot_output = true;
        assert!(shell.waits_for_output(Closer::User) && shell.waits_for_output(Closer::Update));
        let done = Ok("Copied".to_owned());
        shell.record_screenshot_output(&done);
        assert_eq!(shell.close_after_output(false, &done), Some(Closer::User));
        assert_eq!(shell.close_after_output(false, &done), None);

        // One that failed is read first.
        shell.screenshot_output = true;
        assert!(shell.waits_for_output(Closer::Update));
        assert_eq!(
            shell.close_after_output(false, &Err("Copy failed".into())),
            None
        );
        assert_eq!(shell.output_close, None);
        // The Library's own copies are waited for too.
        shell.screenshot_output = false;
        shell.library.taking = true;
        assert!(shell.waits_for_output(Closer::Update));
        shell.library.taking = false;
        assert_eq!(
            shell.close_after_output(false, &Ok(String::new())),
            Some(Closer::Update)
        );
        // "Stop" takes the updater's back, and not the user's.
        for closer in [Closer::User, Closer::Update] {
            shell.output_close = Some(closer);
            shell.update_withdrawn();
            assert_eq!(shell.output_close.is_some(), closer == Closer::User);
        }
    }

    #[test]
    fn the_preview_answers_again_after_a_close_was_taken_back() {
        let take_back: [fn(&mut Shell); 2] = [Shell::close_failed, Shell::update_withdrawn];
        for take_back in take_back {
            let (send, replies) = std::sync::mpsc::channel();
            let worker = Worker::start(
                PathBuf::new(),
                Arc::new(Movie { tracks: vec![] }),
                move |reply| {
                    let _ = send.send(reply);
                },
            )
            .unwrap();
            let mut shell = shell();
            shell.transport = Transport {
                worker: Some(worker),
                duration: 1_000_000,
                trim: Trim::new(1_000_000, None),
                bounds: (160, 90),
                position: 300_000,
                pending_seek: Some(400_000),
                seeking: true,
                outstanding: 3,
                ..Transport::default()
            };
            shell.close_wanted(Closer::Update);
            shell.pause_for_close(Instant::now(), false);
            take_back(&mut shell);
            assert!(!shell.closing.requested);
            let reply = replies.recv_timeout(Duration::from_secs(5)).unwrap();
            assert!(matches!(reply.action, Action::Seek(400_000)));
            assert!(shell.transport.worker.as_ref().unwrap().is_current(&reply));
            assert_eq!(shell.transport.outstanding, 0);
            // With nothing to take back, nothing is asked.
            take_back(&mut shell);
            assert!(replies.recv_timeout(Duration::from_millis(50)).is_err());
        }
    }
}
