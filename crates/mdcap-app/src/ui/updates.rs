//! The updater in the main window: the Updates page's rows and the workers behind them.
//!
//! What is shown and what each press may do is [`Model`]'s, which draws nothing: the window's
//! bar for a newer release is [`Updates::bar`], and a press on its button is [`Updates::press`].
//! The page is made of the settings form's own rows, so a new look for the form changes nothing
//! here. Everything that waits (the network, the disk, the registry) runs on workers and comes
//! back as [`Note`]s.
//!
//! A download that is done asks the window to close ([`Updates::take_close`]) in the ordinary
//! way, unsaved work and all. The Setup runs once the window's process has ended
//! (`crate::update`), so a window that stays open for a while installs when it does close, and
//! says so; "Stop" takes that back. So do pins made since the press, which Setup would close
//! without the user having been told ([`Updates::withdraw_for_pins`]).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use mdcap_settings::Loaded;
use mdcap_update::{
    Answer, Failure, Model, Offer, Place, Stage, managed_by_hub,
    setup::Outcome,
    stage::{Lock, Prepared},
    state::{Act, Bar},
};
use mdshared_ui::{
    host::Proxy,
    settings::{
        Row,
        pages::{Item, Page},
    },
};

use super::{Msg, settings};
use crate::update;

/// The page's name in the list.
pub(super) const TITLE: &str = "Updates";
/// "Check when mdcap starts": the settings page saves it like its other rows.
pub(super) const AT_START: u32 = 114;
pub(super) const KEEP_OFF: u32 = 115;
const CHECK: u32 = 302;
const ACT: u32 = 310;

/// What the workers report.
pub(super) enum Note {
    /// What this PC says: who updates mdcap, which copy this is, what was found earlier, and
    /// what became of the last installation.
    Found {
        hub: bool,
        place: Place,
        offer: Option<Box<Offer>>,
        outcome: Option<Outcome>,
    },
    Checked(Result<Answer, Failure>),
    /// Bytes of the download with this number.
    Progress(u64, u64),
    Prepared(u64, Result<Box<(Prepared, Lock)>, Failure>),
    /// The release page could not be opened.
    Page(String),
}

pub(super) struct Updates {
    model: Model,
    proxy: Option<Proxy<Msg>>,
    /// A named run keeps to its own library and updates nothing.
    offered: bool,
    at_start: bool,
    /// Why the settings file does not decide about the check at start; `None` when it does.
    undecided: Option<String>,
    /// Pins come back by themselves at the next start, so an installation costs none.
    restores: bool,
    /// Counts the pins on the screen.
    count: fn() -> usize,
    /// The number of the last download, and what stops it.
    job: (u64, Arc<AtomicBool>),
    close: bool,
    /// The installation was given up for the pins' sake, and the page is to say so.
    withdrawn: bool,
    /// This window has made a pin since the press. It may not be in the list yet.
    pinned: bool,
}

impl Updates {
    pub fn new() -> Self {
        Self {
            model: Model::new(update::current(), Place::Portable),
            proxy: None,
            offered: true,
            at_start: false,
            undecided: None,
            restores: false,
            count: pins_on_screen,
            job: (0, Arc::default()),
            close: false,
            withdrawn: false,
            pinned: false,
        }
    }

    pub fn start(&mut self, proxy: Proxy<Msg>, offered: bool) {
        self.proxy = Some(proxy);
        self.offered = offered;
        self.look();
    }

    /// Read what this PC says. The page asks again each time it is opened: Hub may have been
    /// installed since, and the check at start may have found something.
    pub fn look(&self) {
        let Some(local) = update::local_app_data().filter(|_| self.offered) else {
            return;
        };
        self.work(move || {
            let stage = Stage::new(&local);
            sweep(stage.clone());
            Note::Found {
                hub: managed_by_hub(&local),
                place: update::place(),
                offer: stage.known(&update::current()).map(Box::new),
                outcome: stage.take_outcome(),
            }
        });
    }

    fn work(&self, work: impl FnOnce() -> Note + Send + 'static) {
        if let Some(proxy) = self.proxy.clone() {
            std::thread::spawn(move || proxy.send(Msg::Settings(settings::Note::Updates(work()))));
        }
    }

    /// A reading of the settings file. Whether the page changes.
    pub fn loaded(&mut self, loaded: &Loaded) -> bool {
        let now = (
            loaded.check_updates_at_start() == Some(true),
            loaded.undecided_reason("check_updates_at_start"),
        );
        let changed = (self.at_start, &self.undecided) != (now.0, &now.1);
        (self.at_start, self.undecided) = now;
        self.restores = loaded.trusted("restore_pins") && loaded.settings.restore_pins;
        self.count_pins() || changed
    }

    /// Looks how many pins an installation would close for good. Whether the page changes.
    fn count_pins(&mut self) -> bool {
        let lost = if self.restores { 0 } else { (self.count)() };
        self.model.set_pins(lost)
    }

    /// This window has started a pin.
    pub fn pinned(&mut self) {
        self.pinned = true;
    }

    /// Gives the installation up when it would close more pins than were said at the press.
    /// Asked when the Setup is ready and whenever the window is about to close. Whether it did.
    pub fn withdraw_for_pins(&mut self) -> bool {
        self.count_pins();
        if self.pinned && !self.restores {
            self.model.one_more_pin();
        }
        let more = self.model.withdrawn_for_pins();
        if more {
            self.stop();
            self.pinned = false;
        }
        more
    }

    /// Nothing is downloaded any more, and nothing runs when the window has closed.
    fn stop(&mut self) {
        self.job.1.store(true, Ordering::Relaxed);
        self.close = false;
        update::when_closed(None);
    }

    /// What a worker reports.
    pub fn note(&mut self, note: Note) {
        match note {
            Note::Found {
                hub,
                place,
                offer,
                outcome,
            } => {
                self.model.set_hub(hub);
                self.model.set_place(place);
                self.model.found(offer.map(|offer| *offer));
                if let Some(outcome) = &outcome {
                    self.model.ended(outcome);
                }
                self.count_pins();
            }
            Note::Checked(result) => {
                self.model.checked(&result);
                self.count_pins();
            }
            Note::Progress(job, done) if job == self.job.0 => {
                self.model.progress(done);
            }
            Note::Prepared(job, result) if job == self.job.0 => match result {
                Ok(prepared) => {
                    if self.model.prepared() {
                        if self.withdraw_for_pins() {
                            self.withdrawn = true;
                        } else {
                            update::when_closed(Some(*prepared));
                            self.close = true;
                        }
                    }
                }
                Err(failure) => self.model.failed(&failure.text()),
            },
            // A download that was stopped: its files go with the next one.
            Note::Progress(..) | Note::Prepared(..) => {}
            // The settings page says it in its status line.
            Note::Page(_) => {}
        }
    }

    /// Whether the window is to close for the update now. Once for each download.
    pub fn take_close(&mut self) -> bool {
        std::mem::take(&mut self.close)
    }

    /// Whether the page is to say now that the installation was given up. Once.
    pub fn take_withdrawn(&mut self) -> bool {
        std::mem::take(&mut self.withdrawn)
    }

    /// Whether the window is still to close for the update.
    pub fn closing(&self) -> bool {
        self.model.closing()
    }

    /// The bar for the top of the window while there is a newer release.
    #[allow(dead_code)] // The main window's bars are drawn by the window's own design work.
    pub fn bar(&self) -> Option<Bar> {
        self.model.bar()
    }

    /// The button of the bar and of the page's row was pressed.
    pub fn press(&mut self) {
        match self.model.act() {
            Some(Act::Install) => {
                // A pin made since the page was drawn is said first; the next press goes on.
                let said = self.model.pins();
                self.count_pins();
                if self.model.pins() <= said {
                    self.install();
                }
            }
            Some(Act::Stop) => {
                self.model.stop();
                self.stop();
            }
            Some(Act::OpenPage) => {
                let proxy = self.proxy.clone();
                crate::recognise::launch(self.model.page(), move |result| {
                    if let (Err(why), Some(proxy)) = (result, proxy) {
                        proxy.send(Msg::Settings(settings::Note::Updates(Note::Page(why))));
                    }
                });
            }
            None => {}
        }
    }

    fn check(&mut self) {
        let Some(local) = update::local_app_data().filter(|_| self.offered) else {
            return;
        };
        if self.model.check() {
            self.work(move || {
                let result = if managed_by_hub(&local) {
                    Err(Failure::Local("Updates come through Hub now".into()))
                } else {
                    update::ask()
                };
                update::keep(&Stage::new(&local), &result);
                Note::Checked(result)
            });
        }
    }

    fn install(&mut self) {
        let Some(offer) = self.model.install() else {
            return;
        };
        self.pinned = false;
        let stop = Arc::new(AtomicBool::new(false));
        self.job = (self.job.0 + 1, stop.clone());
        let job = self.job.0;
        let Some(proxy) = self.proxy.clone() else {
            return;
        };
        self.work(move || {
            let size = offer.setup.as_ref().map_or(1, |setup| setup.size.max(1));
            let mut shown = 0;
            let result = update::prepare(&offer, &mut |done| {
                let percent = done.saturating_mul(100) / size;
                if percent != shown {
                    shown = percent;
                    proxy.send(Msg::Settings(settings::Note::Updates(Note::Progress(
                        job, done,
                    ))));
                }
                !stop.load(Ordering::Relaxed)
            });
            Note::Prepared(job, result.map(Box::new))
        });
    }

    /// An action of this page's rows. Whether it was one.
    pub fn action(&mut self, id: u32) -> bool {
        match id {
            CHECK => self.check(),
            ACT => self.press(),
            _ => return false,
        }
        true
    }

    /// The page.
    pub fn page(&self) -> Page {
        let item = Item::new;
        if !self.offered {
            return Page::new(
                TITLE,
                vec![
                    item(Row::action(
                        CHECK,
                        format!("{}. A named instance updates nothing", self.model.line()),
                        "Check now",
                    ))
                    .stacked()
                    .disabled("Only the ordinary mdcap updates itself"),
                ],
            );
        }
        let check = item(Row::action(CHECK, self.model.line(), "Check now")).stacked();
        if self.model.hub() {
            return Page::new(TITLE, vec![check.disabled("Updates come through Hub")]);
        }
        let mut rows = vec![if self.model.can_check() {
            check
        } else if self.model.checking() {
            check.disabled("Checking")
        } else {
            check.disabled("Updating")
        }];
        if let (Some(line), Some(act)) = (self.model.offer_line(), self.model.act()) {
            rows.push(item(Row::action(ACT, line, act.label())).stacked());
        }
        rows.push(item(
            Row::toggle(AT_START, "Check when mdcap starts", self.at_start).help(
                "Asks GitHub for the newest release once, when mdcap starts. Nothing about you \
                 or this PC is sent, and nothing is installed until you press the button.",
            ),
        ));
        if let Some(why) = &self.undecided {
            rows.push(settings::keep_off(
                KEEP_OFF,
                "checking for updates when mdcap starts",
                why,
            ));
        }
        Page::new(TITLE, rows).help_under()
    }
}

/// The pins of the ordinary mdcap, which is the only one that updates itself. The list is read
/// from memory and waits for nothing.
fn pins_on_screen() -> usize {
    match mdcap::sys::pins::listed(None) {
        mdcap::sys::pins::Shown::Pins(pins) => pins.len(),
        // Another build's list cannot be read, and there is one only while there is a pin.
        mdcap::sys::pins::Shown::OtherBuild => 1,
        mdcap::sys::pins::Shown::None => 0,
    }
}

/// Remove what an installation left. The runner that opened this window may still be ending, and
/// Windows keeps its file until then, so this tries for a few seconds.
fn sweep(stage: Stage) {
    std::thread::spawn(move || {
        for _ in 0..5 {
            match stage.lock() {
                Ok(Some(lock)) if stage.sweep(&lock) => return,
                // Another window downloads: what is there is its own.
                Ok(None) | Err(_) => return,
                Ok(Some(_)) => {}
            }
            std::thread::sleep(std::time::Duration::from_secs(1));
        }
    });
}

#[cfg(test)]
impl Updates {
    /// A press with `said` pins on the screen, and a Setup that is ready when there are `now`.
    /// Nothing is left to run at the end.
    pub(super) fn prepared_fixture(&mut self, said: usize, now: usize) {
        tests::found(self, false, Place::Installed, tests::offer());
        let counted: fn(usize) -> fn() -> usize = |pins| match pins {
            0 => || 0,
            1 => || 1,
            _ => || 2,
        };
        self.count = counted(said);
        self.count_pins();
        self.press();
        self.count = counted(now);
        assert!(self.model.prepared());
        self.withdrawn = self.withdraw_for_pins();
        self.close = !self.withdrawn;
    }

    pub(super) fn pin_fixture(&mut self) {
        self.count = || 2;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_update::Version;

    const SAMPLE: &str = include_str!("../../../mdcap-update/tests/samples/hub-0.5.0.txt");

    fn newer() -> Result<Answer, Failure> {
        mdcap_update::check::judge(
            SAMPLE.replace("0.5.0", "99.0.0").as_bytes(),
            &update::current(),
        )
    }

    pub(super) fn offer() -> Option<Offer> {
        match newer() {
            Ok(Answer::Newer(offer)) => Some(*offer),
            _ => None,
        }
    }

    pub(super) fn found(updates: &mut Updates, hub: bool, place: Place, offer: Option<Offer>) {
        updates.note(Note::Found {
            hub,
            place,
            offer: offer.map(Box::new),
            outcome: None,
        });
    }

    /// Each row's id, its text, its button and whether it can be pressed.
    fn rows(updates: &Updates) -> Vec<(u32, String, String, bool)> {
        updates
            .page()
            .items
            .iter()
            .map(|item| {
                let (label, button) = match item.row() {
                    Row::Action { label, button, .. } => (label.clone(), button.clone()),
                    Row::Toggle { label, .. } => (label.clone(), String::new()),
                    _ => panic!("an unexpected row"),
                };
                (item.row().id().unwrap(), label, button, !item.is_disabled())
            })
            .collect()
    }

    fn ids(updates: &Updates) -> Vec<u32> {
        rows(updates).iter().map(|row| row.0).collect()
    }

    #[test]
    fn an_undecided_check_at_start_says_so_and_offers_to_keep_it_off() {
        let dir = std::env::temp_dir().join(format!("mdcap-ui-updates-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = mdcap_settings::Store::new(&dir);
        let mut updates = Updates::new();
        found(&mut updates, false, Place::Installed, None);
        std::fs::write(store.path(), "version=1\nfolder_copy=all\n").unwrap();
        assert!(updates.loaded(&store.load().unwrap()));
        assert!(!updates.at_start);
        assert_eq!(ids(&updates), [CHECK, AT_START, KEEP_OFF]);
        assert!(rows(&updates)[2].1.starts_with("Not decided yet"));
        // "Check now" works all the same.
        assert!(rows(&updates)[0].3);
        std::fs::write(store.path(), "version=1\ncheck_updates_at_start=true\n").unwrap();
        assert!(updates.loaded(&store.load().unwrap()));
        assert!(!updates.loaded(&store.load().unwrap()));
        assert!(updates.at_start);
        assert_eq!(ids(&updates), [CHECK, AT_START]);
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_newer_release_has_one_row_with_the_button_for_this_copy() {
        let mut updates = Updates::new();
        found(&mut updates, false, Place::Installed, offer());
        let row = rows(&updates)[1].clone();
        assert!(row.1.starts_with("mdcap 99.0.0 is ready"));
        assert_eq!((row.0, row.2.as_str()), (ACT, "Restart to update"));
        assert_eq!(updates.bar().unwrap().title, "mdcap 99.0.0 is ready");
        let mut portable = Updates::new();
        found(&mut portable, false, Place::Portable, offer());
        assert_eq!(rows(&portable)[1].2, "Open the release page");
    }

    #[test]
    fn pins_that_do_not_come_back_are_said_before_the_press_counts() {
        use std::sync::atomic::AtomicUsize;
        static PINS: AtomicUsize = AtomicUsize::new(0);
        let mut updates = Updates::new();
        updates.count = || PINS.load(Ordering::Relaxed);
        found(&mut updates, false, Place::Installed, offer());
        let line = |updates: &Updates| rows(updates)[1].1.clone();
        assert!(!line(&updates).contains("on the screen"));
        // Pinned since: the press says so and starts nothing, and the next one goes on.
        PINS.store(2, Ordering::Relaxed);
        updates.press();
        assert!(line(&updates).contains("The 2 pins on the screen close"));
        assert_eq!(updates.job.0, 0);
        updates.press();
        assert_eq!(updates.job.0, 1);
        updates.press();

        // With the pins' own setting on nothing is lost.
        let dir = std::env::temp_dir().join(format!("mdcap-ui-pins-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let store = mdcap_settings::Store::new(&dir);
        let decided = "version=1\ncheck_updates_at_start=true\n";
        std::fs::write(store.path(), format!("{decided}restore_pins=true\n")).unwrap();
        updates.loaded(&store.load().unwrap());
        assert!(!line(&updates).contains("on the screen"));
        // Turned off, or in doubt: said again.
        for off in ["", "restore_pins=false\n", "restore_pins=perhaps\n"] {
            std::fs::write(store.path(), format!("{decided}{off}")).unwrap();
            updates.loaded(&store.load().unwrap());
            assert!(line(&updates).contains("The 2 pins"), "{off:?}");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn under_hub_and_in_a_named_run_nothing_can_be_pressed() {
        let mut updates = Updates::new();
        found(&mut updates, true, Place::Installed, offer());
        let row = rows(&updates);
        assert_eq!(row.len(), 1);
        assert!(row[0].1.ends_with("Updates come through Hub") && !row[0].3);
        assert!(updates.bar().is_none());
        updates.press();
        assert!(!updates.take_close());
        let mut named = Updates::new();
        named.offered = false;
        assert_eq!(ids(&named), [CHECK]);
        assert!(!rows(&named)[0].3);
    }

    #[test]
    fn a_download_closes_the_window_once_and_a_stopped_one_never() {
        let mut updates = Updates::new();
        found(&mut updates, false, Place::Installed, offer());
        // Without a window there is no worker: its reports are given here.
        assert!(updates.action(ACT));
        let job = updates.job.0;
        updates.note(Note::Progress(job, 9_913_923 / 2));
        assert_eq!(rows(&updates)[1].1, "Downloading mdcap 99.0.0: 49 %");
        assert_eq!(rows(&updates)[1].2, "Stop");
        assert!(!rows(&updates)[0].3);
        updates.press();
        assert!(updates.job.1.load(Ordering::Relaxed));
        assert_eq!(rows(&updates)[1].2, "Restart to update");
        // The stopped one's reports come too late, also while the next one runs.
        updates.note(Note::Prepared(job, Err(Failure::Cancelled)));
        updates.press();
        updates.note(Note::Progress(job, 9_913_923));
        updates.note(Note::Prepared(job, Err(Failure::Offline)));
        assert_eq!(rows(&updates)[1].1, "Downloading mdcap 99.0.0: 0 %");
        assert!(!updates.take_close());
        let job = updates.job.0;
        updates.note(Note::Prepared(job, Err(Failure::Length)));
        assert!(updates.bar().unwrap().warning);
        assert!(rows(&updates)[0].1.contains("The download was incomplete"));
    }

    #[test]
    fn a_prepared_setup_waits_for_the_window_and_can_be_taken_back() {
        let dir = std::env::temp_dir().join(format!("mdcap-ui-ready-{}", std::process::id()));
        let stage = Stage::new(&dir);
        let mut updates = Updates::new();
        found(&mut updates, false, Place::Installed, offer());
        updates.press();
        let prepared = Prepared {
            version: Version::parse("99.0.0").unwrap(),
            runner: dir.join("mdcap-update.exe"),
            approved: String::new(),
        };
        let lock = stage.lock().unwrap().unwrap();
        updates.note(Note::Prepared(
            updates.job.0,
            Ok(Box::new((prepared, lock))),
        ));
        assert!(updates.take_close() && !updates.take_close());
        assert!(updates.closing());
        assert!(rows(&updates)[1].1.contains("when this window closes"));
        assert!(stage.lock().unwrap().is_none());
        // Taken back, the next one can start: nothing is left to run at the end.
        updates.press();
        assert!(!updates.closing());
        assert!(stage.lock().unwrap().is_some());
        assert_eq!(update::after_window(3), 3);
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// Pinned while the Setup was on its way, or while an export kept the window open: Setup
    /// would close the pin without a word.
    #[test]
    fn a_setup_that_would_close_a_pin_nobody_spoke_of_is_not_run() {
        let dir = std::env::temp_dir().join(format!("mdcap-ui-pinned-{}", std::process::id()));
        let stage = Stage::new(&dir);
        for before in [true, false] {
            let mut updates = Updates::new();
            updates.count = || 0;
            found(&mut updates, false, Place::Installed, offer());
            updates.press();
            if before {
                updates.count = || 1;
            }
            let prepared = Prepared {
                version: Version::parse("99.0.0").unwrap(),
                runner: dir.join("mdcap-update.exe"),
                approved: String::new(),
            };
            let lock = stage.lock().unwrap().unwrap();
            let ready = Note::Prepared(updates.job.0, Ok(Box::new((prepared, lock))));
            updates.note(ready);
            if !before {
                assert!(updates.take_close() && !updates.withdraw_for_pins());
                assert!(stage.lock().unwrap().is_none());
                // This window's own pin counts before its process has listed it.
                updates.pinned();
                assert!(updates.withdraw_for_pins());
            }
            assert_eq!(updates.take_withdrawn(), before);
            assert!(!updates.take_close() && !updates.closing());
            assert!(stage.lock().unwrap().is_some(), "nothing is left to run");
            let rows = rows(&updates);
            assert!(rows[0].1.contains("There are more pins on the screen"));
            assert!(rows[1].1.contains("The pin on the screen closes"));
            assert_eq!(rows[1].2, "Restart to update");
        }
        std::fs::remove_dir_all(dir).unwrap();
    }

    /// The link opener takes canonical addresses only.
    #[test]
    fn the_release_pages_can_be_opened() {
        let page = offer().unwrap().page();
        for link in [page.as_str(), mdcap_update::RELEASES_PAGE] {
            assert_eq!(mdcap_recognize::inspect_link(link).unwrap().target, link);
        }
    }

    #[test]
    fn other_rows_actions_are_not_taken() {
        let mut updates = Updates::new();
        updates.offered = false;
        assert!(!updates.action(1));
        assert!(updates.action(CHECK));
    }
}
