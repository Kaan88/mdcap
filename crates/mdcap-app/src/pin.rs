//! The pin role: `mdcap-app pin --add <capture id> | --restore [--library DIR] [--instance NAME]`.
//!
//! One process holds all pins of an instance. The first command claims a mutex and becomes it;
//! a later one hands its request over ([`mdcap_proto::pins`]) and exits. It ends with its last
//! pin, or when the tray program quits. Without a pin nothing of this exists.
//!
//! The interface thread owns the windows and never touches a file. One worker reads captures and
//! keeps the saved state, in order; Copy, Save as and Open run on threads of their own. The
//! process stays until they are done, also when the last pin is closed meanwhile.
//!
//! No clock runs: the thread sleeps until there is input, a request, a worker's result, a change
//! of the settings or of the displays. Problems are said on a small plate at the pointer.
//!
//! Where the pins are and what zoom and opacity may be is in [`mdcap_model::pins`]; the pixels
//! are drawn by [`mdcap_draw::pin_picture`].

#[path = "pin/spoken.rs"]
mod spoken;
#[path = "pin/work.rs"]
mod work;

use std::{
    cell::RefCell,
    collections::VecDeque,
    ffi::OsString,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use mdcap::{args::reply, sys::pins as edge};
use mdcap_capture::{
    Display, Notice, PinEvent, PinHost, PinMenuItem, PinWindow, Tile, displays, pin_events,
};
use mdcap_draw::{Draw, PinLook, pin_margin, pin_picture};
use mdcap_model::{
    geom::{Pt, Rect},
    ids::CaptureId,
    pins::{Notches, Pin, Tool, room, tool_at},
};
use mdcap_proto::{
    exit,
    pins::{CLASS, Incoming, Listed, MAGIC, MAX_REQUEST, Order, Request, names},
};
use mdshared_text::image::Image;
use mdshared_ui::platform::system_is_dark;
use work::{Done, Keep, Options, Workers};

/// How long a command tries to reach or become the process that holds the pins.
const WAIT: Duration = Duration::from_secs(5);
/// The holder refuses a request this long before its sender gives up.
const MARGIN_MS: u64 = 250;
/// How far the pointer goes with the button down before a pin moves, at 100 % scaling.
const DRAG: i32 = 4;

struct Args {
    request: Request,
    library: PathBuf,
    instance: Option<String>,
}

fn parse(args: Vec<OsString>) -> Option<Args> {
    let (mut add, mut restore, mut library, mut instance) = (None, false, None, None);
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        match flag.to_str()? {
            mdcap_proto::args::PIN_ADD if add.is_none() => {
                add = Some(CaptureId::parse(args.next()?.to_str()?)?);
            }
            mdcap_proto::args::PIN_RESTORE if !restore => restore = true,
            "--library" if library.is_none() => {
                library = Some(PathBuf::from(args.next().filter(|path| !path.is_empty())?));
            }
            "--instance" if instance.is_none() => {
                let name = args.next()?.into_string().ok()?;
                instance = Some(name).filter(|name| mdcap::args::valid_instance(name));
                instance.as_ref()?;
            }
            _ => return None,
        }
    }
    // A named run keeps its settings in its own library, so it needs one.
    if instance.is_some() && library.is_none() {
        return None;
    }
    let library = match library {
        Some(library) => library,
        None => mdcap_library::default_root().ok()?,
    };
    // One spelling, so that every command means the same library by it.
    let library = library
        .canonicalize()
        .or_else(|_| std::path::absolute(&library))
        .ok()?;
    let request = match (add, restore) {
        (Some(id), false) => Request::Add {
            id,
            library: library.to_str()?.to_owned(),
        },
        (None, true) => Request::Restore,
        _ => return None,
    };
    Some(Args {
        request,
        library,
        instance,
    })
}

/// The role. Returns when the last pin is gone, or at once after handing the request over.
pub(crate) fn run(args: Vec<OsString>) -> i32 {
    let Some(args) = parse(args) else {
        eprintln!("usage: mdcap-app pin --add ID | --restore [--library DIR] [--instance NAME]");
        return exit::BAD_ARGUMENTS;
    };
    match claim(&args) {
        Ok(Some(_claim)) => match hold(args) {
            Ok(()) => exit::OK,
            Err(error) => {
                eprintln!("Pins: {error}");
                say_alone(&format!("Not pinned: {error}"));
                exit::FAILED
            }
        },
        Ok(None) => exit::OK,
        Err(error) => {
            eprintln!("Pins: {error}");
            say_alone(&error);
            exit::FAILED
        }
    }
}

/// Becomes the process that holds the pins (`Some`), or hands the request to the one that is.
fn claim(args: &Args) -> Result<Option<mdcap::sys::Owned>, String> {
    let instance = args.instance.as_deref();
    let mutex = names(instance).mutex;
    let until = Instant::now() + WAIT;
    let deadline = mdcap::sys::now_ms() + WAIT.as_millis() as u64 - MARGIN_MS;
    loop {
        if let Some(claim) = mdcap::sys::single::claim(&mutex)? {
            return Ok(Some(claim));
        }
        // The whole rest of the time: a request that was only slow must not be sent twice.
        let left = until.saturating_duration_since(Instant::now()).as_millis() as u32;
        match edge::forward(instance, &args.request, deadline, left.max(1)) {
            Some(reply::YES) => return Ok(None),
            Some(reply::VERSION_MISMATCH) => return Err(mdcap_proto::RESTART_NOTICE.into()),
            // It is starting or ending. One that ends lets go of the mutex.
            _ => {}
        }
        if Instant::now() >= until {
            return Err("Not pinned: the pins do not answer".into());
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

/// What the user does with the button that is down.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Press {
    Tool(Tool),
    Drag { from: Pt, origin: Pt, moved: bool },
}

/// One pin on the screen.
struct Held {
    pin: Pin,
    window: PinWindow,
    image: Arc<Image>,
    title: String,
    library: PathBuf,
    /// Where the picture is shown now, which is not the pin's own place while its display is
    /// away.
    shown: Rect,
    dpi: u32,
    over: bool,
    tool: Option<Tool>,
    press: Option<Press>,
    zoom: Notches,
    fade: Notches,
    dirty: bool,
}

impl Held {
    fn look(&self) -> PinLook {
        if self.pin.through {
            PinLook::Through
        } else if self.over {
            PinLook::Over {
                tool: self.tool,
                zoom: self.pin.zoom(),
            }
        } else {
            PinLook::Rest
        }
    }

    fn place(&mut self, displays: &[Display]) {
        let rects: Vec<_> = displays.iter().map(|d| d.rect).collect();
        self.shown = self.pin.shown(&rects);
        self.dpi = dpi_at(displays, self.shown);
    }

    /// The user moves or zooms it from where it is seen, so that is its place from now on.
    fn settle(&mut self) {
        self.pin.move_to(self.shown.x, self.shown.y);
    }

    fn tool_at(&self, at: Pt) -> Option<Tool> {
        let r = self.shown;
        tool_at(r.w, r.h, self.dpi, Pt::new(at.x - r.x, at.y - r.y))
    }

    fn corner(&self) -> Pt {
        let m = pin_margin(self.dpi);
        Pt::new(self.shown.x - m, self.shown.y - m)
    }
}

/// The dpi of the display that shows most of a rectangle.
fn dpi_at(displays: &[Display], rect: Rect) -> u32 {
    displays
        .iter()
        .max_by_key(|d| {
            d.rect
                .intersect(rect)
                .map_or(0, |part| i64::from(part.w) * i64::from(part.h))
        })
        .map_or(96, |d| d.dpi)
}

/// The requests taken inside the senders' calls and not looked at yet.
type Inbox = Rc<RefCell<VecDeque<Request>>>;

/// The answer to one request. A request that got a yes is always served.
fn accept(inbox: &Inbox, kind: usize, bytes: &[u8], now: u64) -> usize {
    if kind != MAGIC {
        return 0;
    }
    match Request::decode(bytes) {
        Incoming::Request(request, deadline) if now < deadline => {
            inbox.borrow_mut().push_back(request);
            reply::YES
        }
        Incoming::VersionMismatch => reply::VERSION_MISMATCH,
        Incoming::Request(..) | Incoming::Invalid => 0,
    }
}

struct Board {
    pins: Vec<Held>,
    next: u32,
    displays: Vec<Display>,
    options: Options,
    library: PathBuf,
    instance: Option<String>,
    workers: Workers,
    published: edge::Published,
    draw: Option<Draw>,
    notice: Option<(u32, Notice)>,
    notices: u32,
    pointer: Pt,
    /// The list or the state on disk is behind.
    list_changed: bool,
    state_changed: bool,
    quit: bool,
}

fn hold(args: Args) -> Result<(), String> {
    let instance = args.instance.as_deref();
    let inbox = Inbox::default();
    let taken = Rc::clone(&inbox);
    let host = PinHost::open(
        CLASS,
        &names(instance).title,
        edge::WM_ORDER,
        MAX_REQUEST,
        move |kind, bytes| accept(&taken, kind, bytes, mdcap::sys::now_ms()),
    )
    .map_err(|error| error.message().to_string())?;
    let store = mdcap_settings::Store::for_run(Some(&args.library), instance)
        .map_err(|error| error.to_string())?;
    let options = Options::read(&store);
    let workers = Workers::start(&args.library, store, host.waker());
    let mut board = Board {
        pins: Vec::new(),
        next: 1,
        displays: displays().map_err(|error| error.message().to_string())?,
        options,
        library: args.library.clone(),
        published: edge::Published::new(instance)?,
        instance: args.instance.clone(),
        workers,
        draw: None,
        notice: None,
        notices: 0,
        pointer: Pt::default(),
        list_changed: false,
        state_changed: false,
        quit: false,
    };
    // What the last run left comes first: with the setting on it is shown, and with it off
    // it is forgotten.
    match options.restore {
        Some(true) => board.workers.restore(),
        Some(false) => board.workers.keep(Keep::Clear),
        None => {}
    }
    inbox.borrow_mut().push_back(args.request);
    loop {
        let requests: Vec<_> = inbox.borrow_mut().drain(..).collect();
        for request in requests {
            board.request(request);
        }
        while let Some(done) = board.workers.done() {
            board.done(done);
        }
        board.refresh();
        if board.quit || board.idle() && inbox.borrow().is_empty() {
            break;
        }
        for event in pin_events().map_err(|error| error.message().to_string())? {
            board.event(event);
        }
    }
    // From here on a sender finds no window, and becomes the holder when this process is gone.
    drop(host);
    board.pins.clear();
    board.workers.finish();
    Ok(())
}

impl Board {
    fn idle(&self) -> bool {
        self.pins.is_empty() && self.workers.quiet()
    }

    fn request(&mut self, request: Request) {
        match request {
            Request::Add { id, library } => self.workers.load(id, PathBuf::from(library)),
            // Done at the start, if it is to be done at all.
            Request::Restore => {}
        }
    }

    fn done(&mut self, done: Done) {
        match done {
            Done::Loaded(library, id, loaded) => match loaded {
                Ok(picture) => {
                    let pins: Vec<_> = self.pins.iter().map(|held| held.pin.clone()).collect();
                    let r = picture.rect;
                    if let Err(full) = room(&pins, r.w, r.h) {
                        self.say(full.text());
                        return;
                    }
                    let mut pin = Pin::new(self.next, id, r);
                    pin.fit(&self.displays.iter().map(|d| d.rect).collect::<Vec<_>>());
                    let image = Arc::new(picture.image);
                    if self.options.restore == Some(true) && library == self.library {
                        self.workers
                            .keep(Keep::Picture(pin.clone(), Arc::clone(&image)));
                    }
                    self.add(pin, image, picture.title, library);
                }
                Err(error) => self.say(&format!("Not pinned: {error}")),
            },
            Done::Restored(Ok(back)) => {
                if !back.failed.is_empty() {
                    eprintln!("Pins not restored: {}", back.failed.join("; "));
                    self.say("Some pins could not be brought back");
                }
                for restored in back.pins {
                    let library = self.library.clone();
                    self.add(
                        restored.pin,
                        Arc::new(restored.image),
                        restored.title,
                        library,
                    );
                }
                // They are on disk as they are shown.
                self.state_changed = false;
            }
            Done::Restored(Err(error)) => {
                eprintln!("Pins not restored: {error}");
                self.say("The pins could not be brought back");
            }
            Done::Said(text) => self.say(&text),
            Done::Settings(options) => self.settings(options),
            Done::NoticeOver(number) => {
                if self
                    .notice
                    .as_ref()
                    .is_some_and(|(shown, _)| *shown == number)
                {
                    self.notice = None;
                }
            }
        }
    }

    fn add(&mut self, pin: Pin, image: Arc<Image>, title: String, library: PathBuf) {
        let window = match PinWindow::open(pin.serial, &title) {
            Ok(window) => window,
            Err(error) => {
                self.say(&format!("Not pinned: {}", error.message()));
                return;
            }
        };
        window.through(pin.through);
        self.next = self.next.max(pin.serial.saturating_add(1));
        let mut held = Held {
            pin,
            window,
            image,
            title,
            library,
            shown: Rect::default(),
            dpi: 96,
            over: false,
            tool: None,
            press: None,
            zoom: Notches::default(),
            fade: Notches::default(),
            dirty: true,
        };
        held.place(&self.displays);
        self.exclude(&held);
        self.pins.push(held);
        self.list_changed = true;
        self.state_changed = true;
    }

    fn exclude(&mut self, held: &Held) {
        if let Err(error) = held.window.exclude(self.options.exclude)
            && self.options.exclude
        {
            eprintln!("Pin not left out of captures: {error}");
            self.say("Windows did not leave this pin out of captures");
        }
    }

    fn settings(&mut self, options: Options) {
        let before = std::mem::replace(&mut self.options, options);
        if before.exclude != options.exclude {
            let pins = std::mem::take(&mut self.pins);
            for held in &pins {
                self.exclude(held);
            }
            self.pins = pins;
        }
        if before.restore != options.restore {
            match options.restore {
                Some(true) => {
                    for held in self.pins.iter().filter(|held| held.library == self.library) {
                        self.workers
                            .keep(Keep::Picture(held.pin.clone(), Arc::clone(&held.image)));
                    }
                    self.state_changed = true;
                }
                Some(false) => self.workers.keep(Keep::Clear),
                // Not readable: nothing is written and nothing is forgotten.
                None => {}
            }
        }
    }

    /// Draws what changed and brings the tray's list and the saved state up to date.
    fn refresh(&mut self) {
        for held in self.pins.iter_mut().filter(|held| held.dirty) {
            held.dirty = false;
            let (r, look) = (held.shown, held.look());
            let mut sprite = if look == PinLook::Rest {
                pin_picture(&held.image, r.w, r.h, held.dpi, look)
            } else {
                // The first time the pointer is over a pin loads the font.
                self.draw
                    .get_or_insert_with(|| Draw::new(system_is_dark()))
                    .pin(&held.image, r.w, r.h, held.dpi, look)
            };
            let corner = held.corner();
            sprite.rect.x = corner.x;
            sprite.rect.y = corner.y;
            let tile = Tile {
                rect: sprite.rect,
                bgra: &sprite.bgra,
            };
            if let Err(error) = held.window.show(&tile, held.pin.alpha()) {
                eprintln!("Pin {}: {error}", held.pin.serial);
            }
            held.window.called(&spoken::words(&held.title, &held.pin));
        }
        if std::mem::take(&mut self.list_changed) {
            let list: Vec<_> = self
                .pins
                .iter()
                .map(|held| Listed {
                    serial: held.pin.serial,
                    through: held.pin.through,
                    title: held.title.clone(),
                })
                .collect();
            self.published.set(&list);
        }
        // Not in the middle of a drag or a turn of the wheel; leaving the pin writes it.
        let busy = self
            .pins
            .iter()
            .any(|held| held.press.is_some() || held.over);
        if self.state_changed && (!busy || self.quit) {
            self.state_changed = false;
            if self.options.restore == Some(true) {
                let pins = self
                    .pins
                    .iter()
                    .filter(|held| held.library == self.library)
                    .map(|held| held.pin.clone())
                    .collect();
                self.workers.keep(Keep::State(pins));
            }
        }
    }

    fn at(&mut self, serial: u32) -> Option<&mut Held> {
        self.pins.iter_mut().find(|held| held.pin.serial == serial)
    }

    fn event(&mut self, event: PinEvent) {
        match event {
            PinEvent::Move(serial, at) => self.moved(serial, at),
            PinEvent::Leave(serial) => {
                if let Some(held) = self.at(serial) {
                    held.over = false;
                    held.tool = None;
                    held.dirty = true;
                }
            }
            PinEvent::Down(serial, at) => self.down(serial, at),
            PinEvent::Double(serial, at) => {
                if self
                    .at(serial)
                    .is_some_and(|held| held.tool_at(at).is_some())
                {
                    // Two quick presses on a button are two presses.
                    self.down(serial, at);
                } else {
                    self.close(serial);
                }
            }
            PinEvent::Up(serial, at) => {
                let Some(held) = self.at(serial) else { return };
                match held.press.take() {
                    Some(Press::Tool(tool)) if held.tool_at(at) == Some(tool) => {
                        self.pointer = at;
                        self.act(serial, tool, at);
                    }
                    Some(Press::Drag { moved: true, .. }) => self.dropped(serial),
                    _ => {}
                }
            }
            PinEvent::Lost(serial) => {
                if let Some(held) = self.at(serial)
                    && let Some(Press::Drag { moved: true, .. }) = held.press.take()
                {
                    self.dropped(serial);
                }
            }
            PinEvent::Menu(serial, at) => {
                self.pointer = at;
                self.menu(serial, at);
            }
            PinEvent::Wheel(serial, delta, fade, at) => {
                let Some(held) = self.at(serial).filter(|held| held.press.is_none()) else {
                    return;
                };
                let changed = if fade {
                    let notches = held.fade.add(delta);
                    held.pin.fade_by(notches)
                } else {
                    let notches = held.zoom.add(delta);
                    if notches != 0 {
                        held.settle();
                    }
                    held.pin.zoom_by(notches, at)
                };
                if changed {
                    self.changed(serial);
                }
            }
            PinEvent::Escape(serial) => self.close(serial),
            PinEvent::Displays => {
                match displays() {
                    Ok(now) => self.displays = now,
                    Err(error) => eprintln!("Pins: the displays could not be read: {error}"),
                }
                for held in &mut self.pins {
                    held.place(&self.displays);
                    held.window.raise();
                    held.dirty = true;
                }
            }
            PinEvent::Order(kind, value) => match Order::decode(kind, value) {
                Some(Order::UnlockAll) => {
                    let all: Vec<_> = self.pins.iter().map(|held| held.pin.serial).collect();
                    for serial in all {
                        self.through(serial, false);
                    }
                }
                Some(Order::CloseAll) => self.close_all(),
                Some(Order::Show(serial)) => {
                    self.through(serial, false);
                    if let Some(held) = self.at(serial) {
                        held.window.raise();
                    }
                }
                None => {}
            },
            PinEvent::Quit => self.quit = true,
            PinEvent::Wake => {}
        }
    }

    /// The pin's place, zoom or opacity is another now.
    fn changed(&mut self, serial: u32) {
        let displays = std::mem::take(&mut self.displays);
        if let Some(held) = self.at(serial) {
            held.place(&displays);
            held.dirty = true;
        }
        self.displays = displays;
        self.state_changed = true;
    }

    fn moved(&mut self, serial: u32, at: Pt) {
        self.pointer = at;
        let Some(held) = self.at(serial).filter(|held| !held.pin.through) else {
            return;
        };
        match &mut held.press {
            Some(Press::Drag {
                from,
                origin,
                moved,
            }) => {
                let by = Pt::new(at.x - from.x, at.y - from.y);
                *moved |= by.x.abs().max(by.y.abs()) * 96 >= DRAG * held.dpi as i32;
                if *moved {
                    held.shown.x = origin.x + by.x;
                    held.shown.y = origin.y + by.y;
                    if let Err(error) = held.window.move_to(held.corner()) {
                        eprintln!("Pin {serial}: {error}");
                    }
                }
            }
            Some(Press::Tool(_)) => {}
            None => {
                let tool = held.tool_at(at);
                if !held.over || held.tool != tool {
                    held.over = true;
                    held.tool = tool;
                    held.dirty = true;
                }
            }
        }
    }

    fn down(&mut self, serial: u32, at: Pt) {
        self.pointer = at;
        if let Some(held) = self.at(serial) {
            held.window.raise();
            held.press = Some(match held.tool_at(at) {
                Some(tool) => Press::Tool(tool),
                None => Press::Drag {
                    from: at,
                    origin: Pt::new(held.shown.x, held.shown.y),
                    moved: false,
                },
            });
        }
    }

    fn dropped(&mut self, serial: u32) {
        if let Some(held) = self.at(serial) {
            held.settle();
        }
        self.changed(serial);
    }

    fn through(&mut self, serial: u32, on: bool) {
        let Some(held) = self.at(serial).filter(|held| held.pin.through != on) else {
            return;
        };
        held.pin.through = on;
        held.window.through(on);
        held.over = false;
        held.tool = None;
        held.press = None;
        held.dirty = true;
        self.list_changed = true;
        self.state_changed = true;
        if on {
            self.say("The mouse passes through. Unlock it from the tray: Pins");
        }
    }

    fn close(&mut self, serial: u32) {
        self.pins.retain(|held| held.pin.serial != serial);
        self.list_changed = true;
        self.state_changed = true;
    }

    fn close_all(&mut self) {
        self.pins.clear();
        self.list_changed = true;
        self.state_changed = true;
    }

    fn act(&mut self, serial: u32, tool: Tool, at: Pt) {
        match tool {
            Tool::Copy => {
                if let Some(image) = self.at(serial).map(|held| Arc::clone(&held.image)) {
                    self.workers.copy(image);
                }
            }
            Tool::Through => self.through(serial, true),
            Tool::More => self.menu(serial, at),
            Tool::Close => self.close(serial),
        }
    }

    fn menu(&mut self, serial: u32, at: Pt) {
        let Some(held) = self.at(serial) else { return };
        held.press = None;
        let chosen = held.window.menu(at, &menu_items(&held.pin));
        let (id, library, image) = (held.pin.id, held.library.clone(), Arc::clone(&held.image));
        match chosen {
            Ok(COPY) => self.act(serial, Tool::Copy, at),
            Ok(SAVE) => self.workers.save(id, library, image),
            Ok(OPEN) => self.workers.open(id, library, self.instance.clone()),
            Ok(THROUGH) => self.through(serial, true),
            Ok(ACTUAL) => {
                if let Some(held) = self.at(serial) {
                    held.settle();
                    if held.pin.actual_size(at) {
                        self.changed(serial);
                    }
                }
            }
            Ok(CLOSE) => self.close(serial),
            Ok(CLOSE_ALL) => self.close_all(),
            Ok(percent @ 25..=100) => {
                if self
                    .at(serial)
                    .is_some_and(|held| held.pin.set_opacity(percent as u8))
                {
                    self.changed(serial);
                }
            }
            Ok(_) => {}
            Err(error) => self.say(&format!("The menu did not open: {}", error.message())),
        }
    }

    /// Shows a line on a plate at the pointer for a moment. It takes no input.
    fn say(&mut self, text: &str) {
        let at = self.pointer_now();
        let Some(display) = self
            .displays
            .iter()
            .find(|d| d.rect.contains(at))
            .or(self.displays.first())
        else {
            return;
        };
        let draw = self.draw.get_or_insert_with(|| Draw::new(system_is_dark()));
        let shown = draw
            .tip(display.rect, at.x + 14, at.y + 18, text, display.dpi)
            .and_then(|sprite| {
                Notice::new(&Tile {
                    rect: sprite.rect,
                    bgra: &sprite.bgra,
                })
                .ok()
            });
        if let Some(window) = shown {
            window.says(text);
            self.notices += 1;
            self.notice = Some((self.notices, window));
            self.workers.notice(self.notices, text);
        }
    }

    fn pointer_now(&self) -> Pt {
        mdcap_capture::pointer_position().unwrap_or(self.pointer)
    }
}

// Ids of the menu. The opacities are their own ids, 25 to 100.
const COPY: u32 = 1;
const SAVE: u32 = 2;
const OPEN: u32 = 3;
const THROUGH: u32 = 4;
const ACTUAL: u32 = 5;
const CLOSE: u32 = 6;
const CLOSE_ALL: u32 = 7;

fn menu_items(pin: &Pin) -> Vec<PinMenuItem> {
    use PinMenuItem::{Entry, Separator, Sub};
    let percent = |id: u32, text| Entry(id, text, u32::from(pin.opacity()) == id);
    vec![
        Entry(COPY, "Copy", false),
        Entry(SAVE, "Save as\u{2026}", false),
        Entry(OPEN, "Open in mdcap", false),
        Separator,
        Entry(THROUGH, "Let the mouse through", false),
        Sub(
            "Opacity",
            vec![
                percent(100, "100 %"),
                percent(75, "75 %"),
                percent(50, "50 %"),
                percent(25, "25 %"),
            ],
        ),
        Entry(ACTUAL, "Actual size", pin.zoom() == 100),
        Separator,
        Entry(CLOSE, "Close", false),
        Entry(CLOSE_ALL, "Close all pins", false),
    ]
}

/// A line for the user from a process that holds no pins and is about to end.
fn say_alone(text: &str) {
    let Some(at) = mdcap_capture::pointer_position() else {
        return;
    };
    let Some(display) = displays()
        .ok()
        .and_then(|all| all.into_iter().find(|d| d.rect.contains(at)))
    else {
        return;
    };
    let sprite =
        Draw::new(system_is_dark()).tip(display.rect, at.x + 14, at.y + 18, text, display.dpi);
    if let Some(sprite) = sprite
        && let Ok(window) = Notice::new(&Tile {
            rect: sprite.rect,
            bgra: &sprite.bgra,
        })
    {
        window.says(text);
        // A screen reader asks the window for the words, so its messages are served meanwhile.
        let until = Instant::now() + work::notice_time(text);
        while let left = until.saturating_duration_since(Instant::now())
            && !left.is_zero()
            && mdcap_capture::next_event(Some(left.as_millis() as u32 + 1)).is_ok()
        {}
    }
}

/// Removes the saved pins when the settings say that none are to come back. The pin process
/// does the same when it runs; this is for when there is none.
pub(crate) fn forget_when_off(store: &mdcap_settings::Store, library: &Path) {
    if Options::read(store).restore == Some(false)
        && let Err(error) = mdcap_library::PinStore::new(library).clear()
    {
        eprintln!("The saved pins were not removed: {error}");
    }
}

/// Starts the pin process for a capture, from a process that has no tray program to ask.
pub(crate) fn start(root: &Path, instance: Option<&str>, id: CaptureId) -> Result<(), String> {
    let mut args = mdcap::standby::Role::Pin(id.to_text()).args();
    args.extend(["--library".into(), root.to_string_lossy().into_owned()]);
    if let Some(instance) = instance {
        args.extend(["--instance".into(), instance.into()]);
    }
    let app = std::env::current_exe().map_err(|error| error.to_string())?;
    mdcap::sys::child::start_role(&app, &args).map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;
    use mdcap_model::ids::Ids;

    fn id() -> CaptureId {
        Ids::default().next(1_700_000_000_000)
    }

    fn args(text: &[&str]) -> Option<Args> {
        parse(text.iter().map(OsString::from).collect())
    }

    #[test]
    fn the_command_line_names_one_thing_to_do() {
        let id = id().to_text();
        let read = args(&["--add", &id, "--library", "C:\\L", "--instance", "t"]).unwrap();
        assert_eq!(read.instance.as_deref(), Some("t"));
        assert_eq!(read.library, PathBuf::from("C:\\L"));
        assert!(matches!(read.request, Request::Add { library, .. } if library == "C:\\L"));
        let read = args(&["--restore", "--library", "C:\\L"]).unwrap();
        assert_eq!(read.request, Request::Restore);
        for bad in [
            &[][..],
            &["--add"],
            &["--add", "zz"],
            &["--add", &id, "--restore"],
            &["--restore", "--restore"],
            &["--restore", "--instance", "t"],
            &["--restore", "--library", ""],
            &["--restore", "--library", "C:\\L", "--instance", "a b"],
            &["--restore", "more"],
        ] {
            assert!(args(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn a_request_is_taken_while_its_sender_waits_and_only_from_this_build() {
        let inbox = Inbox::default();
        let text = Request::Restore.encode(100);
        assert_eq!(accept(&inbox, MAGIC, text.as_bytes(), 99), reply::YES);
        assert_eq!(accept(&inbox, MAGIC, text.as_bytes(), 100), 0);
        assert_eq!(accept(&inbox, 1, text.as_bytes(), 1), 0);
        assert_eq!(accept(&inbox, MAGIC, b"\xff", 1), 0);
        assert_eq!(
            accept(&inbox, MAGIC, b"v0\t100\trestore", 1),
            reply::VERSION_MISMATCH
        );
        assert_eq!(inbox.borrow().len(), 1);
    }

    #[test]
    fn the_menu_offers_what_a_pin_can_do_and_ticks_how_it_is() {
        let mut pin = Pin::new(1, id(), Rect::new(0, 0, 100, 100));
        pin.set_opacity(50);
        let items = menu_items(&pin);
        let mut ids = Vec::new();
        let mut ticked = Vec::new();
        for item in &items {
            let inner = match item {
                PinMenuItem::Sub(_, inner) => inner.as_slice(),
                item => std::slice::from_ref(item),
            };
            for item in inner {
                if let PinMenuItem::Entry(id, _, on) = item {
                    ids.push(*id);
                    if *on {
                        ticked.push(*id);
                    }
                }
            }
        }
        assert_eq!(ticked, [50, ACTUAL]);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 11);
        assert!(!ids.contains(&0));
    }

    #[test]
    fn the_display_with_most_of_the_pin_gives_its_scale() {
        let display = |x, dpi| Display {
            rect: Rect::new(x, 0, 1000, 1000),
            dpi,
            id: 0,
        };
        let both = [display(0, 96), display(1000, 144)];
        assert_eq!(dpi_at(&both, Rect::new(800, 0, 300, 100)), 96);
        assert_eq!(dpi_at(&both, Rect::new(900, 0, 300, 100)), 144);
        assert_eq!(dpi_at(&[], Rect::new(0, 0, 1, 1)), 96);
    }
}
