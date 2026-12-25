//! The library's side: the joined page becomes the capture's picture, on disk and in the
//! journal, and after that it is copied, saved or handed to the editor.

use std::{path::Path, sync::Arc};

use mdcap_capture::ClipboardError;
use mdcap_clip::FormatId;
use mdcap_library::{Stored, scroll};
use mdcap_model::{
    geom::Rect, join::Step, names::Fields, overlay::RegionDisplay, settings::FolderCopyMode,
};
use mdcap_proto::Outcome;
use mdshared_text::image::Image;

use super::{super::ResultBox, Action, watch::Page};
use crate::folder_copy::Plan;

/// A page whose joining is over.
pub(in crate::shot) struct Finished {
    pub region: Rect,
    pub page: Page,
    pub automatic: bool,
    /// The largest size in which it can be shown whole.
    pub room: (u32, u32),
}

/// Why the page may end before what the user scrolled to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(in crate::shot) enum Cut {
    /// The last rows could not be stored.
    NotStored(String),
    /// The page is as large as it may get.
    Full,
    /// The region showed something that is not in the page when it was ended.
    Lost,
    /// It could not be told whether what it showed is in the page.
    Unsure,
    MissedLast,
}

impl Cut {
    /// How the page was left: `last` is what its last picture came to.
    fn of(last: Step, not_stored: Option<String>) -> Option<Self> {
        match (not_stored, last) {
            (Some(error), _) => Some(Self::NotStored(error)),
            (None, Step::Full) => Some(Self::Full),
            (None, Step::Lost) => Some(Self::Lost),
            (None, Step::Unsure) => Some(Self::Unsure),
            (None, Step::Started | Step::Still | Step::Joined(_) | Step::Back) => None,
        }
    }

    /// What the plate of the finished page says of it.
    pub fn words(&self) -> &'static str {
        match self {
            Self::NotStored(_) => "The end is missing: disk full",
            Self::Full => "The end is missing: as long as it gets",
            Self::Lost => "The end is missing: lost the place",
            Self::Unsure => "The end may be missing: it looked alike",
            Self::MissedLast => "The end may be missing: could not copy the last view",
        }
    }
}

/// The stored page as it is shown: whole, and small enough for the display.
pub(in crate::shot) struct Ready {
    pub picture: Arc<Image>,
    pub small: Image,
    /// Why the end of it is missing, if it is.
    pub cut: Option<Cut>,
}

/// The page as the library has it.
pub(in crate::shot) struct Committed {
    /// The region's place with the page's size, as it was recorded.
    pub selection: Rect,
    picture: Arc<Image>,
}

/// Stores the page. When this fails the capture is what it was: its original.
pub(in crate::shot) fn commit(
    root: &Path,
    stored: &Stored,
    displays: &[RegionDisplay],
    finished: Finished,
) -> Result<(Committed, Ready), String> {
    let Finished {
        region,
        page,
        automatic,
        room,
    } = finished;
    let picture = page
        .rows
        .picture(page.joiner.rest())
        .map_err(|e| e.to_string())?;
    // The rows are in the picture now, and it needs their place on a disk that may be full.
    let cut = Cut::of(page.joiner.step(), page.not_stored)
        .or_else(|| page.missed_last.then_some(Cut::MissedLast));
    drop((page.rows, page.joiner));
    let selection = scroll::commit(root, stored, region, displays, &picture, automatic)
        .map_err(|e| e.to_string())?;
    let small = if picture.width <= room.0 && picture.height <= room.1 {
        picture.clone()
    } else {
        picture
            .scaled_to_fit(room.0, room.1)
            .ok_or("The page cannot be shown")?
    };
    let picture = Arc::new(picture);
    let ready = Ready {
        picture: Arc::clone(&picture),
        small,
        cut,
    };
    Ok((Committed { selection, picture }, ready))
}

/// What became of the page.
pub(in crate::shot) struct Delivered {
    pub outcome: Outcome,
    pub notice: String,
    pub failure: Option<String>,
    pub export: Option<std::path::PathBuf>,
    pub log: Vec<String>,
}

/// Does what the user chose with the stored page, and makes the folder's copy if the settings
/// ask for one. It is checked against the disk first, as every picture that leaves mdcap.
#[allow(clippy::too_many_arguments)]
pub(in crate::shot) fn deliver(
    root: &Path,
    stored: &Stored,
    page: &Committed,
    action: Action,
    plan: Option<&Result<Plan, String>>,
    clipboard: bool,
    fields: &Fields,
    send_clipboard: &impl Fn(&[(FormatId, Vec<u8>)]) -> Result<(), ClipboardError>,
) -> ResultBox<Delivered> {
    let mut done = Delivered {
        outcome: Outcome::Saved,
        notice: match action {
            // A pin is its own notice.
            Action::Keep | Action::Cancel | Action::Pin => String::new(),
            _ => "Saved".into(),
        },
        failure: None,
        export: None,
        log: Vec::new(),
    };
    let mut folder_failed = plan
        .and_then(|plan| plan.as_ref().err())
        .map(|error| format!("Folder copy: {error}"));
    let folder = plan
        .and_then(|plan| plan.as_ref().ok())
        .filter(|plan| {
            plan.mode == FolderCopyMode::All
                || plan.mode == FolderCopyMode::Explicit && action == Action::Save
        })
        .and_then(|plan| plan.target.as_ref());
    let copying = clipboard && action == Action::Copy;
    let copying_file = clipboard && action == Action::CopyFile;
    if folder.is_some() || copying || copying_file {
        let source = mdcap_library::stored_screenshot_source(root, stored)?;
        let prepared = mdcap_library::annotations::output_checked(
            root,
            &source,
            Some((&page.picture, &Default::default())),
            &|| Ok(()),
        )?;
        let picture = prepared.image();
        let png = mdcap_library::png(picture)?;
        if let Some(target) = folder {
            let fields = Fields {
                width: picture.width,
                height: picture.height,
                ..fields.clone()
            };
            match mdcap_library::save_with_template(
                root,
                &target.folder,
                &fields,
                &png,
                &target.template,
            ) {
                Ok(path) => done.export = Some(path),
                Err(error) => folder_failed = Some(format!("Folder copy: {error}")),
            }
        }
        let copied = if copying {
            let formats = crate::annotation::picture_formats(picture, png)?;
            Some((
                send_clipboard(&formats)
                    .map_err(|e| (matches!(e, ClipboardError::Busy(_)), e.to_string())),
                format!("Copied {} × {}", picture.width, picture.height),
            ))
        } else if copying_file {
            Some((
                super::super::copy_as_file(root, &prepared, send_clipboard),
                "Copied as file".into(),
            ))
        } else {
            None
        };
        match copied {
            None => {}
            Some((Ok(()), said)) => {
                done.notice = said;
                done.outcome = if done.export.is_some() {
                    Outcome::CopiedAndSaved
                } else {
                    Outcome::Copied
                };
            }
            Some((Err((busy, error)), _)) => {
                done.notice = if busy {
                    "Clipboard busy"
                } else {
                    "Clipboard failed"
                }
                .into();
                done.failure = Some(format!("Saved to the library. {error}"));
            }
        }
    }
    if let Some(detail) = folder_failed {
        done.log.push(detail);
        if done.failure.is_none() {
            done.notice = crate::folder_copy::UNCERTAIN.into();
        }
    }
    Ok(done)
}
