//! What the user sees of the updater: one line for Settings, one bar for the main window, and
//! the button each has. No drawing, no clock and no input or output: the window feeds it what
//! its workers report and asks it for words.

use mdshared_app::update::Version;

use crate::{
    RELEASES_PAGE,
    check::{Answer, Failure},
    manifest::Offer,
    setup::Outcome,
};

/// Which copy of mdcap this is, which decides what can be done with a newer version.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    /// In the folder Setup installed it to: Setup can update it.
    Installed,
    /// Anywhere else, unpacked by hand: the release page is offered instead.
    Portable,
}

/// What a press does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Act {
    /// Download, check, close the window and run Setup.
    Install,
    /// Open [`Model::page`].
    OpenPage,
    /// Stop the download, or keep the window open after it.
    Stop,
}

impl Act {
    /// The button's words.
    pub fn label(self) -> &'static str {
        match self {
            Self::Install => "Restart to update",
            Self::OpenPage => "Open the release page",
            Self::Stop => "Stop",
        }
    }
}

/// An info bar for the top of the main window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Bar {
    pub title: String,
    pub text: String,
    /// Whether it tells of something that went wrong.
    pub warning: bool,
    pub act: Act,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
    Idle,
    Checking,
    /// Bytes that have come, of how many.
    Downloading(u64, u64),
    /// The Setup is checked; it runs once the window has closed.
    Closing,
}

/// The updater as the window knows it.
#[derive(Clone, Debug)]
pub struct Model {
    current: Version,
    place: Place,
    hub: bool,
    offer: Option<Offer>,
    step: Step,
    /// What the last check, download or installation came to.
    said: Option<String>,
    /// `said` is why an installation the user asked for did not happen.
    failed: bool,
    /// Pins on the screen that an installation closes for good.
    pins: usize,
    /// How many of them the user was told of when the button was pressed.
    agreed: usize,
}

impl Model {
    pub fn new(current: Version, place: Place) -> Self {
        Self {
            current,
            place,
            hub: false,
            offer: None,
            step: Step::Idle,
            said: None,
            failed: false,
            pins: 0,
            agreed: 0,
        }
    }

    /// How many pins an installation closes for good: Setup ends every mdcap process, the one
    /// that holds the pins too, and only "Bring pins back at start" brings them back. Whether
    /// what is shown changed.
    pub fn set_pins(&mut self, pins: usize) -> bool {
        let changed = self.installs() && self.pins != pins;
        self.pins = pins;
        changed
    }

    pub fn pins(&self) -> usize {
        self.pins
    }

    /// Whether an installation is what the button starts, or is under way.
    fn installs(&self) -> bool {
        matches!(self.act(), Some(Act::Install | Act::Stop))
    }

    /// Counts a pin that was made since the press and may not be in the list yet.
    pub fn one_more_pin(&mut self) {
        if self.under_way() {
            self.pins = self.pins.max(self.agreed + 1);
        }
    }

    fn under_way(&self) -> bool {
        matches!(self.step, Step::Downloading(..) | Step::Closing)
    }

    /// Takes the installation back when it would close more pins than the user was told of at
    /// the press, and says so. Whether it did.
    pub fn withdrawn_for_pins(&mut self) -> bool {
        let more = self.under_way() && self.pins > self.agreed;
        if more {
            self.failed(
                "There are more pins on the screen than when \"Restart to update\" was pressed. \
                 Press it again to go on.",
            );
        }
        more
    }

    /// What an installation costs beyond the restart, said beside its button.
    fn cost(&self) -> Option<String> {
        let what = match self.pins {
            0 => return None,
            1 => "The pin on the screen closes".to_owned(),
            n => format!("The {n} pins on the screen close"),
        };
        self.installs()
            .then(|| format!("{what} and stay closed unless \"Bring pins back at start\" is on"))
    }

    /// Whether Hub manages the updates. While it does there is nothing to press here.
    pub fn set_hub(&mut self, hub: bool) {
        self.hub = hub;
    }

    pub fn hub(&self) -> bool {
        self.hub
    }

    /// Which copy this turned out to be.
    pub fn set_place(&mut self, place: Place) {
        self.place = place;
    }

    /// The newest release that a check elsewhere (the one at start) found. It replaces an older
    /// one on offer, but not one that is being downloaded.
    pub fn found(&mut self, offer: Option<Offer>) {
        let known = self
            .offer
            .as_ref()
            .map_or(&self.current, |offer| &offer.version);
        if self.step == Step::Idle
            && let Some(offer) = offer.filter(|offer| offer.version > *known)
        {
            self.offer = Some(offer);
        }
    }

    /// What became of an installation that ran since the last window.
    pub fn ended(&mut self, outcome: &Outcome) {
        self.said = Some(match outcome.why() {
            None => format!("mdcap {} was installed.", outcome.version),
            Some(why) => {
                self.failed = true;
                format!("mdcap {} was not installed. {why}", outcome.version)
            }
        });
    }

    /// Whether "Check now" can be pressed.
    pub fn can_check(&self) -> bool {
        !self.hub && self.step == Step::Idle
    }

    pub fn checking(&self) -> bool {
        self.step == Step::Checking
    }

    /// The user pressed "Check now". Whether a check is to start.
    pub fn check(&mut self) -> bool {
        let start = self.can_check();
        if start {
            self.step = Step::Checking;
            self.said = None;
            self.failed = false;
        }
        start
    }

    /// What the check came to.
    pub fn checked(&mut self, result: &Result<Answer, Failure>) {
        if self.step != Step::Checking {
            return;
        }
        self.step = Step::Idle;
        match result {
            Ok(Answer::Newer(offer)) => self.offer = Some((**offer).clone()),
            Ok(Answer::Newest) => {
                self.offer = None;
                self.said = Some("This is the newest version.".into());
            }
            Ok(Answer::Preview(version)) => {
                self.offer = None;
                self.said = Some(format!(
                    "The newest release is a preview ({version}), which is not offered here."
                ));
            }
            // What is known to be newer stays on offer.
            Err(failure) => self.said = Some(failure.text()),
        }
    }

    /// The newer release on offer.
    pub fn offer(&self) -> Option<&Offer> {
        self.offer.as_ref().filter(|_| !self.hub)
    }

    /// What can be done about the newer release now.
    pub fn act(&self) -> Option<Act> {
        let offer = self.offer()?;
        Some(match self.step {
            Step::Downloading(..) | Step::Closing => Act::Stop,
            _ if self.place == Place::Portable || offer.setup.is_none() => Act::OpenPage,
            _ => Act::Install,
        })
    }

    /// The page to open: the newer release's, or all of them.
    pub fn page(&self) -> String {
        self.offer
            .as_ref()
            .map_or_else(|| RELEASES_PAGE.into(), Offer::page)
    }

    /// The user pressed "Restart to update". The release to download, if it can start.
    pub fn install(&mut self) -> Option<Offer> {
        if self.step != Step::Idle || self.act() != Some(Act::Install) {
            return None;
        }
        let offer = self.offer.clone()?;
        self.step = Step::Downloading(0, offer.setup.as_ref()?.size);
        self.agreed = self.pins;
        self.said = None;
        self.failed = false;
        Some(offer)
    }

    /// Bytes that have come. Whether what is shown changed.
    pub fn progress(&mut self, done: u64) -> bool {
        let Step::Downloading(before, size) = self.step else {
            return false;
        };
        self.step = Step::Downloading(done.min(size), size);
        percent(before, size) != percent(done, size)
    }

    /// The Setup is there and checked: the window is to close. Whether that is still wanted.
    pub fn prepared(&mut self) -> bool {
        let wanted = matches!(self.step, Step::Downloading(..));
        if wanted {
            self.step = Step::Closing;
        }
        wanted
    }

    /// Whether the window is closing for the update, or waits to be closed.
    pub fn closing(&self) -> bool {
        self.step == Step::Closing
    }

    /// The user pressed "Stop".
    pub fn stop(&mut self) {
        if matches!(self.step, Step::Downloading(..) | Step::Closing) {
            self.step = Step::Idle;
        }
    }

    /// The installation did not get as far as Setup.
    pub fn failed(&mut self, why: &str) {
        if matches!(self.step, Step::Downloading(..) | Step::Closing) {
            self.step = Step::Idle;
            self.said = Some(why.into());
            self.failed = true;
        }
    }

    /// The line beside "Check now".
    pub fn line(&self) -> String {
        let mut line = format!("mdcap {}", self.current);
        if self.hub {
            line.push_str(". Updates come through Hub");
            return line;
        }
        if self.checking() {
            line.push_str(". Checking\u{2026}");
        } else if let Some(said) = &self.said {
            line.push_str(&format!(". {said}"));
        }
        line
    }

    /// The line beside the newer release's button.
    pub fn offer_line(&self) -> Option<String> {
        let offer = self.offer()?;
        let version = &offer.version;
        Some(match self.step {
            Step::Downloading(done, size) => self.with_cost(format!(
                "Downloading mdcap {version}: {} %",
                percent(done, size)
            )),
            Step::Closing => {
                self.with_cost(format!("mdcap {version} installs when this window closes"))
            }
            _ => {
                let mut line = format!("mdcap {version} is ready");
                if let Some(date) = &offer.date {
                    line.push_str(&format!(" ({date})"));
                }
                if let Some(notes) = &offer.notes {
                    line.push_str(&format!(". {notes}"));
                }
                self.with_cost(line)
            }
        })
    }

    /// A line, and after it what the installation costs.
    fn with_cost(&self, line: String) -> String {
        match self.cost() {
            Some(cost) => format!("{line}. {cost}"),
            None => line,
        }
    }

    /// The bar for the main window, while there is a newer release.
    pub fn bar(&self) -> Option<Bar> {
        let offer = self.offer()?;
        let act = self.act()?;
        let title = match self.step {
            Step::Idle | Step::Checking if self.failed => "mdcap was not updated".into(),
            Step::Idle | Step::Checking => format!("mdcap {} is ready", offer.version),
            Step::Downloading(..) => format!("Downloading mdcap {}", offer.version),
            Step::Closing => format!("mdcap {} installs when this window closes", offer.version),
        };
        let text = match self.step {
            Step::Downloading(done, size) => self.with_cost(format!("{} %", percent(done, size))),
            Step::Idle if self.failed => {
                let said = [self.said.clone(), self.cost()];
                said.into_iter().flatten().collect::<Vec<_>>().join(" ")
            }
            _ => self.cost().unwrap_or_default(),
        };
        Some(Bar {
            title,
            text,
            warning: self.failed,
            act,
        })
    }
}

fn percent(done: u64, size: u64) -> u64 {
    (done.saturating_mul(100) / size.max(1)).min(100)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{manifest, manifest::tests::release, setup::Ended};

    fn version(text: &str) -> Version {
        Version::parse(text).unwrap()
    }

    fn newer(text: &str) -> Result<Answer, Failure> {
        let bytes = release(text).into_bytes();
        Ok(Answer::Newer(Box::new(manifest::parse(&bytes).unwrap())))
    }

    fn model(place: Place) -> Model {
        Model::new(version("0.5.0"), place)
    }

    #[test]
    fn a_check_ends_in_one_line_whatever_it_finds() {
        let mut m = model(Place::Installed);
        assert_eq!(m.line(), "mdcap 0.5.0");
        assert!(m.bar().is_none() && m.act().is_none());
        assert!(m.check());
        assert!(!m.check() && !m.can_check());
        assert_eq!(m.line(), "mdcap 0.5.0. Checking\u{2026}");
        m.checked(&Ok(Answer::Newest));
        assert_eq!(m.line(), "mdcap 0.5.0. This is the newest version.");
        assert!(m.check());
        m.checked(&Err(Failure::Offline));
        assert_eq!(
            m.line(),
            "mdcap 0.5.0. GitHub could not be reached. Check the connection."
        );
        assert!(m.check());
        m.checked(&Ok(Answer::Preview(version("0.6.0-rc.1"))));
        assert!(m.line().contains("a preview (0.6.0-rc.1)"));
        assert!(m.bar().is_none());
    }

    #[test]
    fn pins_that_would_be_lost_are_said_beside_the_button() {
        let mut m = model(Place::Installed);
        // Nothing is on offer, so nothing changes on the page.
        assert!(!m.set_pins(2));
        m.check();
        m.checked(&newer("0.5.1"));
        let line = m.offer_line().unwrap();
        assert!(line.ends_with(
            "The 2 pins on the screen close and stay closed unless \"Bring pins back at start\" is on"
        ));
        assert!(m.bar().unwrap().text.starts_with("The 2 pins"));
        assert!(!m.set_pins(2) && m.set_pins(1));
        assert!(
            m.bar()
                .unwrap()
                .text
                .starts_with("The pin on the screen closes")
        );
        assert!(m.set_pins(0));
        assert_eq!(m.bar().unwrap().text, "");
        m.one_more_pin();
        assert_eq!(m.pins(), 0, "nothing is under way");
        // A copy that only opens the release page closes nothing.
        m.set_place(Place::Portable);
        assert!(!m.set_pins(3));
        assert!(!m.offer_line().unwrap().contains("pins"));
        // It is still said while it downloads and until the window has closed.
        m.set_place(Place::Installed);
        m.install().unwrap();
        for text in [m.offer_line().unwrap(), m.bar().unwrap().text] {
            assert!(
                text.contains("0 %. The 3 pins on the screen close"),
                "{text}"
            );
        }
        assert!(m.prepared());
        assert!(
            m.offer_line()
                .unwrap()
                .contains("window closes. The 3 pins")
        );
        assert!(m.bar().unwrap().text.starts_with("The 3 pins"));
    }

    #[test]
    fn an_installation_that_would_close_more_pins_than_was_said_is_withdrawn() {
        for closing in [false, true] {
            let mut m = model(Place::Installed);
            m.check();
            m.checked(&newer("0.5.1"));
            m.set_pins(2);
            m.install().unwrap();
            assert!(m.prepared());
            if !closing {
                m.stop();
                m.install().unwrap();
            }
            // As many or fewer are what the user agreed to.
            for same in [2, 1] {
                m.set_pins(same);
                assert!(!m.withdrawn_for_pins());
            }
            m.set_pins(1);
            m.one_more_pin();
            assert_eq!(m.pins(), 3);
            assert!(m.withdrawn_for_pins() && !m.withdrawn_for_pins());
            assert_eq!((m.closing(), m.act()), (false, Some(Act::Install)));
            assert!(m.line().contains("There are more pins on the screen"));
            let bar = m.bar().unwrap();
            assert!(
                bar.warning
                    && bar
                        .text
                        .contains("to go on. The 3 pins on the screen close")
            );
            // The next press is about all of them.
            m.install().unwrap();
            assert!(!m.withdrawn_for_pins());
        }
    }

    #[test]
    fn a_newer_release_is_offered_installed_and_followed() {
        let mut m = model(Place::Installed);
        m.check();
        m.checked(&newer("0.5.1"));
        let bar = m.bar().unwrap();
        assert_eq!(bar.title, "mdcap 0.5.1 is ready");
        assert_eq!(bar.act.label(), "Restart to update");
        assert!(!bar.warning);
        assert!(
            m.offer_line()
                .unwrap()
                .starts_with("mdcap 0.5.1 is ready (")
        );
        // A later check that fails keeps it on offer.
        m.check();
        m.checked(&Err(Failure::Slow));
        assert_eq!(m.act(), Some(Act::Install));

        assert_eq!(m.install().unwrap().version, version("0.5.1"));
        assert!(m.install().is_none(), "one press, one download");
        assert!(!m.can_check());
        assert_eq!(m.act(), Some(Act::Stop));
        assert!(!m.progress(1));
        assert!(m.progress(4_867_517 / 2 + 1));
        assert_eq!(m.offer_line().unwrap(), "Downloading mdcap 0.5.1: 50 %");
        assert_eq!(m.bar().unwrap().text, "50 %");
        assert!(m.prepared() && m.closing());
        assert!(m.bar().unwrap().title.contains("when this window closes"));
        // The user changes their mind while the window still waits to close.
        m.stop();
        assert!(!m.closing());
        assert_eq!(m.act(), Some(Act::Install));
    }

    #[test]
    fn a_stopped_download_does_not_close_the_window() {
        let mut m = model(Place::Installed);
        m.found(newer("0.5.1").ok().and_then(|answer| match answer {
            Answer::Newer(offer) => Some(*offer),
            _ => None,
        }));
        m.install().unwrap();
        m.stop();
        assert!(!m.prepared() && !m.closing());
        // What its worker still reports is about nothing.
        m.failed("Stopped.");
        assert!(!m.progress(5));
        assert_eq!(m.bar().unwrap().title, "mdcap 0.5.1 is ready");
    }

    #[test]
    fn a_failure_is_told_and_can_be_tried_again() {
        let mut m = model(Place::Installed);
        m.check();
        m.checked(&newer("0.5.1"));
        m.install().unwrap();
        m.failed("The download was incomplete. Try again.");
        let bar = m.bar().unwrap();
        assert!(bar.warning);
        assert_eq!(bar.title, "mdcap was not updated");
        assert_eq!(bar.text, "The download was incomplete. Try again.");
        assert!(m.install().is_some());
        assert!(!m.bar().unwrap().warning);
    }

    #[test]
    fn a_portable_copy_and_a_release_without_setup_open_the_page() {
        let mut m = model(Place::Portable);
        assert_eq!(m.page(), RELEASES_PAGE);
        m.check();
        m.checked(&newer("0.5.1"));
        assert_eq!(m.act(), Some(Act::OpenPage));
        assert!(m.install().is_none());
        assert!(m.page().ends_with("/tag/v0.5.1"));
        let mut m = model(Place::Installed);
        m.check();
        let bare = manifest::parse(b"hub: 1\napp: mdcap\nversion: 0.6.0\n").unwrap();
        m.checked(&Ok(Answer::Newer(Box::new(bare))));
        assert_eq!(m.act(), Some(Act::OpenPage));
        assert!(m.install().is_none());
    }

    #[test]
    fn under_hub_there_is_one_line_and_nothing_to_press() {
        let mut m = model(Place::Installed);
        m.check();
        m.checked(&newer("0.5.1"));
        m.set_hub(true);
        assert!(m.hub());
        assert_eq!(m.line(), "mdcap 0.5.0. Updates come through Hub");
        assert!(m.bar().is_none() && m.act().is_none() && m.offer_line().is_none());
        assert!(!m.check() && m.install().is_none());
    }

    #[test]
    fn the_last_installation_is_told() {
        let mut m = model(Place::Installed);
        m.ended(&Outcome {
            version: version("0.5.0"),
            ended: Ended::Code(0),
        });
        assert_eq!(m.line(), "mdcap 0.5.0. mdcap 0.5.0 was installed.");
        let mut m = model(Place::Installed);
        m.ended(&Outcome {
            version: version("0.5.1"),
            ended: Ended::Code(7),
        });
        assert!(
            m.line()
                .contains("0.5.1 was not installed. mdcap was busy.")
        );
        // An offer of an older or the same version is not one.
        m.found(Some(manifest::parse(release("0.5.0").as_bytes()).unwrap()));
        assert!(m.bar().is_none());
        m.found(Some(manifest::parse(release("0.5.1").as_bytes()).unwrap()));
        assert!(m.bar().unwrap().warning);
        // A newer one still replaces it, an older one does not, and none changes nothing.
        for (found, offered) in [
            (Some("0.5.2"), "0.5.2"),
            (Some("0.5.1"), "0.5.2"),
            (None, "0.5.2"),
        ] {
            m.found(found.map(|text| manifest::parse(release(text).as_bytes()).unwrap()));
            assert_eq!(m.offer().unwrap().version, version(offered));
        }
        // Set after the model was made, since finding out reads the registry.
        m.set_place(Place::Portable);
        assert_eq!(m.act(), Some(Act::OpenPage));
    }
}
