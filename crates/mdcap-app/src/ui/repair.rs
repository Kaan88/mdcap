//! Repairing a damaged journal: the action, the question it asks first and what it says after.

use super::*;

/// One line naming a capture for the repair's question.
pub(super) fn capture_line(capture: &mdcap_model::journal::Capture) -> String {
    let kind = match capture.kind {
        CaptureKind::Recording => "Recording",
        _ => "Screenshot",
    };
    let name = [capture.title.trim(), capture.app.trim()]
        .into_iter()
        .find(|text| !text.is_empty())
        .map_or_else(|| capture.id.to_text(), String::from);
    format!("{kind}, {} x {}: {name}", capture.width, capture.height)
}

/// The question a repair asks before it keeps captures deleted.
pub(super) fn keep_deleted_question(deleted: &[mdcap_model::journal::Capture]) -> dialog::Question {
    const SHOWN: usize = 8;
    let mut text = String::from(
        "The damaged part of the library's journal includes the deletion of these captures, \
         which the library still lists:\n\n",
    );
    for capture in deleted.iter().take(SHOWN) {
        text.push_str("    ");
        text.push_str(&capture_line(capture));
        text.push('\n');
    }
    if deleted.len() > SHOWN {
        text.push_str(&format!("    and {} more\n", deleted.len() - SHOWN));
    }
    text.push_str(
        "\nRepairing completes their deletion: they leave the library. Without the repair \
         nothing changes and they stay listed.",
    );
    dialog::Question {
        title: "Repair the library and delete these captures?".into(),
        text,
        yes: "Repair and delete",
        no: "Cancel",
        deletes: true,
    }
}

/// Ask the user whether the repair may keep these captures deleted. Declined without asking
/// when the window runs in the background (tests, scripted runs): nobody is there to agree.
fn ask_keep_deleted(
    send: impl FnOnce(Msg) -> bool,
    deleted: &[mdcap_model::journal::Capture],
) -> bool {
    let background = std::env::var(mdshared_ui::host::BACKGROUND_ENV).is_ok_and(|value| {
        matches!(
            value.trim().to_ascii_lowercase().as_str(),
            "1" | "true" | "yes" | "on"
        )
    });
    if background {
        return false;
    }
    dialog::ask(send, keep_deleted_question(deleted))
}

/// The Repair library action. One click repairs when nothing the user can see would change.
/// If the repair would keep captures deleted that the library still lists, `ask` is shown
/// them first, and only a yes lets the repair write anything.
pub(super) fn repair_with_consent(
    root: &Path,
    ask: impl FnOnce(&[mdcap_model::journal::Capture]) -> bool,
) -> io::Result<mdcap_library::Repair> {
    match mdcap_library::repair_journal(root, &[])? {
        mdcap_library::Repair::Confirm { deleted } => {
            if !ask(&deleted) {
                return Ok(mdcap_library::Repair::Confirm { deleted });
            }
            let ids: Vec<_> = deleted.iter().map(|capture| capture.id).collect();
            // If the journal changed while the question was open, this asks again by
            // returning `Confirm`, and nothing is written.
            mdcap_library::repair_journal(root, &ids)
        }
        done => Ok(done),
    }
}

impl Shell {
    /// Start the Repair library action: remove the journal's unreadable lines, keeping a
    /// copy of the journal as it was. It is an explicit action because it rewrites the
    /// user's journal; nothing does that unasked.
    pub(super) fn repair_library(&mut self, cx: &Cx<'_, Msg>) {
        if self.repairing || self.history.damaged == 0 {
            return;
        }
        let Ok(root) = self.root.as_ref().cloned() else {
            return;
        };
        self.repairing = true;
        self.history.error = Some("Repairing the library\u{2026}".into());
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            let ask = |deleted: &[_]| ask_keep_deleted(|msg| proxy.send(msg), deleted);
            let ask = std::panic::AssertUnwindSafe(ask);
            let result = std::panic::catch_unwind(|| repair_with_consent(&root, ask.0))
                .unwrap_or_else(|_| Err(io::Error::other("the repair failed unexpectedly")))
                .map_err(|error| error.to_string());
            proxy.send(Msg::Repaired(result));
        }));
    }

    /// What the info bar says after a repair.
    pub(super) fn repair_note(result: &Result<mdcap_library::Repair, String>) -> Option<String> {
        match result {
            Ok(mdcap_library::Repair::Clean) => None,
            Ok(mdcap_library::Repair::Confirm { deleted }) => Some(format!(
                "The library was not repaired: the repair would delete {} and was not \
                 confirmed. Nothing was changed.",
                match deleted.len() {
                    1 => String::from("1 capture"),
                    n => format!("{n} captures"),
                }
            )),
            Ok(mdcap_library::Repair::Repaired {
                backup,
                dropped,
                kept_deleted,
                kept_starred,
            }) => {
                // A damaged star is never read as "not starred": say that it was kept.
                let starred = match kept_starred.len() {
                    0 => String::new(),
                    1 => String::from(" 1 capture whose star was damaged is kept starred."),
                    n => format!(" {n} captures whose star was damaged are kept starred."),
                };
                // A damaged deletion is never undone by a repair: say that it was kept.
                let deleted = match kept_deleted.len() {
                    0 => String::new(),
                    1 => String::from(" 1 capture whose deletion was damaged stays deleted."),
                    n => format!(" {n} captures whose deletion was damaged stay deleted."),
                };
                Some(format!(
                    "Library repaired: {dropped} damaged journal records removed.{deleted}{starred} \
                     The journal as it was is kept as {}.",
                    backup.file_name().unwrap_or_default().to_string_lossy()
                ))
            }
            Err(error) => Some(format!("The library was not changed: {error}")),
        }
    }
}
