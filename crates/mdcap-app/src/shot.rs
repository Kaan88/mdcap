//! The single-shot process. It keeps the interface and file work on separate threads.

mod aim;
mod hdr;
mod script;

use mdcap_capture::{
    Capture, ClipboardError, Clock, Event, GpuJob, Notice, Overlay, Snapshot, Tile, Wake,
    activation_count, display_bounds, foreground, next_event, publish_clipboard,
};
use mdcap_clip::{formats::Formats, pixels::Pixels};
use mdcap_draw::{Bar, Button, Draw, Look};
use mdcap_model::{
    geom::Rect,
    keytable::{After, Mode},
};
use mdcap_proto::{FromChild, Outcome, ToChild, exit};
use std::{
    ffi::OsString,
    io::{self, BufRead, Read, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        mpsc::{self, Receiver},
    },
    thread,
    time::{Instant, SystemTime, UNIX_EPOCH},
};

use aim::{Action, Aim};

#[derive(Default)]
struct Options {
    library: Option<PathBuf>,
    folder: Option<PathBuf>,
    mode: Option<Mode>,
    after: Option<After>,
    script: Option<PathBuf>,
    headless: bool,
    no_clipboard: bool,
    no_gpu: bool,
    hdr_copy_test: bool,
    light: bool,
    standby: bool,
    inject: Option<Injection>,
}

#[derive(Clone, Copy)]
enum Injection {
    Panic,
    Error,
}

fn test_args(text: &str) -> Result<Vec<OsString>, String> {
    let mut args = Vec::new();
    let mut current = String::new();
    let mut quoted = false;
    for ch in text.chars() {
        if ch == '"' {
            quoted = !quoted;
        } else if ch.is_whitespace() && !quoted {
            if !current.is_empty() {
                args.push(std::mem::take(&mut current).into());
            }
        } else {
            current.push(ch);
        }
    }
    if quoted {
        return Err("Unclosed quote in MDCAP_TEST_ARGS".into());
    }
    if !current.is_empty() {
        args.push(current.into());
    }
    Ok(args)
}

fn parse(args: Vec<OsString>) -> Result<Options, String> {
    let mut options = Options::default();
    let mut args = args.into_iter();
    while let Some(flag) = args.next() {
        let mut value = || {
            args.next()
                .ok_or_else(|| format!("Missing value for {}", flag.to_string_lossy()))
        };
        match flag.to_str() {
            Some("--library") => options.library = Some(value()?.into()),
            Some("--folder") => options.folder = Some(value()?.into()),
            Some("--mode") => options.mode = Some(Mode::parse(&value()?.to_string_lossy())?),
            Some("--after") => options.after = Some(After::parse(&value()?.to_string_lossy())?),
            Some("--script") => options.script = Some(value()?.into()),
            Some("--inject") => {
                options.inject = Some(match value()?.to_str() {
                    Some("panic-in-interact") => Injection::Panic,
                    Some("error-in-interact") => Injection::Error,
                    _ => return Err("Unrecognised injection".into()),
                })
            }
            Some("--headless") => options.headless = true,
            Some("--no-clipboard") => options.no_clipboard = true,
            Some("--no-gpu") => options.no_gpu = true,
            Some("--hdr-copy-test") => options.hdr_copy_test = true,
            Some("--light") => options.light = true,
            Some("--standby") => options.standby = true,
            _ => return Err(format!("Unknown argument {}", flag.to_string_lossy())),
        }
    }
    if (options.headless || options.script.is_some() || options.inject.is_some())
        && (!options.no_clipboard || options.library.is_none() || options.folder.is_none())
    {
        return Err("Test runs require --no-clipboard and explicit test directories".into());
    }
    if options.hdr_copy_test && (options.script.is_none() || !options.no_clipboard) {
        return Err("The HDR copy test requires --script and --no-clipboard".into());
    }
    Ok(options)
}

fn send(message: FromChild) -> io::Result<()> {
    send_line(&message.encode())
}

fn send_line(line: &str) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(line.as_bytes())?;
    stdout.flush()
}

pub(crate) fn run(args: Vec<OsString>) -> i32 {
    if args == [OsString::from("--selftest")] {
        return crate::selftest::run();
    }
    let options = match std::env::var("MDCAP_TEST_ARGS") {
        Ok(env) => test_args(&env).and_then(|prefix| {
            let opts = parse(prefix.into_iter().chain(args).collect())?;
            if !opts.no_clipboard || opts.library.is_none() || opts.folder.is_none() {
                return Err(
                    "MDCAP_TEST_ARGS requires --no-clipboard and explicit test directories".into(),
                );
            }
            Ok(opts)
        }),
        Err(std::env::VarError::NotPresent) => parse(args),
        Err(error) => Err(error.to_string()),
    };
    let mut options = match options {
        Ok(options) => options,
        Err(reason) => {
            let _ = send(FromChild::Failed { reason });
            return exit::BAD_ARGUMENTS;
        }
    };
    let mut received = None;
    let mut parsed = None;
    let stamp = if options.standby {
        let request = (|| -> ResultBox<Option<ToChild>> {
            send(FromChild::Ready)?;
            let mut line = String::new();
            if io::stdin().lock().take(64 * 1024).read_line(&mut line)? == 0 {
                return Ok(None);
            }
            received = Clock::new().ok().map(Clock::now);
            if !line.ends_with('\n') {
                return Err("Incomplete standby command".into());
            }
            let decoded = ToChild::decode(&line)?;
            parsed = Clock::new().ok().map(Clock::now);
            Ok(Some(decoded))
        })();
        match request {
            Ok(Some(ToChild::Shot {
                mode,
                after,
                hotkey_qpc,
            })) => {
                options.mode = Some(mode);
                options.after = Some(after);
                Some(hotkey_qpc)
            }
            Ok(None | Some(ToChild::Quit)) => return exit::OK,
            Err(error) => {
                let _ = send(FromChild::Failed {
                    reason: error.to_string(),
                });
                return exit::PROTOCOL;
            }
        }
    } else {
        None
    };
    let stored = Mutex::new(None);
    // The role owns this process. Report panics after windows and workers have unwound.
    std::panic::set_hook(Box::new(|_| {}));
    let result = std::panic::catch_unwind(|| take(options, stamp, received, parsed, &stored));
    let reason = match result {
        Ok(Ok(())) => return exit::OK,
        Ok(Err(error)) => error.to_string(),
        Err(panic) => format!(
            "Capture interrupted: {}",
            panic
                .downcast_ref::<&str>()
                .copied()
                .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                .unwrap_or("unexpected panic")
        ),
    };
    let _ = send_line(&failed_line(
        reason,
        stored.into_inner().unwrap_or_default().as_deref(),
    ));
    exit::FAILED
}

fn failed_line(reason: String, id: Option<&str>) -> String {
    let mut line = FromChild::Failed { reason }.encode();
    if let Some(id) = id {
        line.pop();
        line.push('\t');
        line.push_str(id);
        line.push('\n');
    }
    line
}

type ResultBox<T> = Result<T, Box<dyn std::error::Error>>;

struct Pick {
    action: Action,
    rect: Option<Rect>,
}

enum Request {
    Log(String),
    Pick(Pick, Instant),
}

struct Requests<'a> {
    sender: mpsc::Sender<Request>,
    trace: &'a Trace,
    submitted: bool,
}

impl Requests<'_> {
    fn log(&self, line: String) {
        let _ = self.sender.send(Request::Log(line));
    }
    fn submit(mut self, pick: Pick) {
        let confirmed = Instant::now();
        self.log(self.trace.line());
        self.submitted = true;
        let _ = self.sender.send(Request::Pick(pick, confirmed));
    }
}

impl Drop for Requests<'_> {
    fn drop(&mut self) {
        if !self.submitted {
            self.log(self.trace.line());
        }
    }
}

fn quiet_pick(rect: Option<Rect>) -> Pick {
    Pick {
        action: if rect.is_some() {
            Action::Quiet
        } else {
            Action::NoWindow
        },
        rect,
    }
}

struct Report {
    id: String,
    confirmed: Instant,
    outcome: Outcome,
    notice: String,
    failure: Option<String>,
}

struct Trace {
    before: usize,
    messages: u32,
    pixels_ms: u32,
}

impl Trace {
    fn line(&self) -> String {
        format!(
            "pixels_ms={} foreground_before={} foreground_after={} activation_messages={}",
            self.pixels_ms,
            self.before,
            foreground(),
            activation_count().saturating_sub(self.messages)
        )
    }
}

impl Drop for Trace {
    fn drop(&mut self) {
        eprintln!("{}", self.line());
    }
}

struct RunTime {
    clock: Clock,
    visible: u64,
    quiet: bool,
    scripted: bool,
}

struct Frozen<'a> {
    pixels: &'a [u32],
    source: mdcap_capture::Source,
    bounds: Rect,
    coverage: Vec<Rect>,
    pointer: mdcap_model::geom::Pt,
    time_ms: u64,
    displays: String,
    cursor: Option<mdshared_text::image::Image>,
}

fn take(
    options: Options,
    stamp: Option<u64>,
    received: Option<u64>,
    parsed: Option<u64>,
    stored_id: &Mutex<Option<String>>,
) -> ResultBox<()> {
    let mode = options.mode.as_ref().unwrap_or(&Mode::Select);
    if !matches!(
        mode,
        Mode::Select | Mode::Window | Mode::Display | Mode::AllDisplays
    ) {
        return Err(format!("Mode {} is not in M1", mode.to_text()).into());
    }
    let clock = Clock::new()?;
    let start = stamp.unwrap_or_else(|| clock.now());
    let capture_started = clock.now();
    let capture = Capture::take(clock)?;
    let captured = Snapshot::sample()?;
    let trace = Trace {
        before: captured.foreground,
        messages: activation_count(),
        pixels_ms: clock.ms(start, capture.held),
    };
    let quiet = options.after == Some(After::Quiet);
    let needs_overlay = !options.headless && (!quiet || *mode == Mode::Select);
    let profile = std::env::var_os("MDCAP_PROFILE").is_some() && options.script.is_some();
    let layouts_begin = clock.now();
    let layouts = if needs_overlay {
        display_bounds()?
    } else {
        Vec::new()
    };
    let preparing = clock.now();
    let mut prepared = if needs_overlay {
        Overlay::open(&capture, &layouts, clock).map(Some)
    } else {
        Ok(None)
    };
    let visible = clock.now();
    let mut timings = None;
    let mut key_gap_us = 0;
    if let Ok(Some(overlay)) = &mut prepared {
        let input = overlay.enable_input(
            options.script.is_none() && options.inject.is_none(),
            profile,
            clock,
        );
        timings = Some(overlay.presentation_us);
        key_gap_us = clock.us(visible, clock.now());
        if let Err(error) = input {
            prepared = Err(error);
        }
    }
    let flush_us = capture.flush(clock)?;
    let bounds = capture.rect;
    let metadata = thread::spawn(move || captured.read(clock, bounds))
        .join()
        .map_err(|_| "Desktop metadata worker stopped")??;
    let capture_log = format!(
        "profile pipe_us={} dispatch_us={} setup_us={} blit_us={} metadata_us={}",
        clock.us(start, received.unwrap_or(start)),
        clock.us(received.unwrap_or(start), capture_started),
        clock.us(capture_started, capture.blit_started),
        clock.us(capture.blit_started, capture.held),
        metadata.metadata_us.into_iter().sum::<u32>()
    );
    let first_frame = if profile {
        timings.map(|[class,image,upload,shade,dim,keys,wheel,show,dwm]| {
        let [pointer, displays, windows] = metadata.metadata_us;
        format!("first_frame parse={} setup={} bitblt={} flush={flush_us} pointer={pointer} displays={displays} windows={windows} prep={} class={class} image={image} upload={upload} shade={shade} dim={dim} keys={keys} key_gap={key_gap_us} wheel={wheel} show={show} dwm={dwm} line_total={}",
            clock.us(received.unwrap_or(start), parsed.unwrap_or(capture_started)), clock.us(capture_started,capture.blit_started),
            clock.us(capture.blit_started,capture.held), clock.us(layouts_begin,preparing), clock.us(received.unwrap_or(start),visible))
    })
    } else {
        None
    };
    let time = unix_ms()?;
    let mut aim = Aim::new(
        capture.rect,
        metadata.pointer,
        &metadata.windows,
        &metadata.displays,
        mode,
    );
    if quiet && *mode == Mode::Window {
        aim.pick_window();
    }
    let root = match &options.library {
        Some(path) => path.clone(),
        None => mdcap_library::default_root()?,
    };
    let (done, completed) = mpsc::channel();
    let wake = Wake::current();
    let pixels = capture.pixels();
    let source = metadata.source.clone();
    let mut displays: String = metadata
        .displays
        .iter()
        .map(|d| {
            format!(
                "display={},{},{},{},dpi={}\n",
                d.rect.x, d.rect.y, d.rect.w, d.rect.h, d.dpi
            )
        })
        .collect();
    let cursor = metadata.cursor.as_ref().and_then(|cursor| {
        use std::fmt::Write;
        let _ = writeln!(
            displays,
            "pointer_hotspot={},{}",
            cursor.hotspot.x, cursor.hotspot.y
        );
        mdshared_text::image::Image::new(cursor.width, cursor.height, cursor.rgba.clone())
    });
    let frozen = Frozen {
        pixels,
        source,
        bounds: capture.rect,
        coverage: metadata.displays.iter().map(|d| d.rect).collect(),
        pointer: metadata.pointer,
        time_ms: time,
        displays,
        cursor,
    };
    let run_gpu = !options.no_gpu
        && !options.headless
        && options.inject.is_none()
        && prepared.is_ok()
        && (!needs_overlay || !mdcap_capture::close_requested())
        && (needs_overlay || aim.selection.rect().is_some());
    let (gpu, cancel) = if run_gpu {
        let (job, cancel) = GpuJob::start(frozen.coverage.clone());
        (Some(job), Some(cancel))
    } else {
        (None, None)
    };
    thread::scope(|scope| -> ResultBox<()> {
        // Keep cancellation inside this scope so an error drops it before workers are joined.
        let mut cancel = cancel;
        let config = &options;
        let (sender, requests) = mpsc::channel();
        let request = Requests {
            sender,
            trace: &trace,
            submitted: false,
        };
        request.log(capture_log);
        if let Some(line) = first_frame {
            request.log(line);
        }
        scope.spawn(move || {
            let result = write_shot(&root, config, frozen, requests, stored_id, gpu)
                .map_err(|error| error.to_string());
            let _ = done.send(result);
            wake.post();
        });
        let mut draw = None;
        let mut visibility = None;
        let pick = if options.headless {
            Pick {
                action: Action::Save,
                rect: Some(capture.rect),
            }
        } else if quiet && (aim.selection.rect().is_some() || *mode == Mode::Window) {
            quiet_pick(aim.selection.rect())
        } else {
            let (loaded, scripts) = mpsc::channel();
            if let Some(path) = options.script.as_ref() {
                scope.spawn(move || {
                    let result = std::fs::read_to_string(path)
                        .map_err(|e| e.to_string())
                        .and_then(|text| script::parse(&text));
                    let _ = loaded.send(result);
                    wake.post();
                });
            }
            let outcome = (|| -> ResultBox<Pick> {
                let mut overlay = prepared?.ok_or("No prepared overlay")?;
                let message = FromChild::Visible {
                    pixels_ms: clock.ms(start, capture.held),
                    visible_ms: clock.ms(start, visible),
                };
                let (out, written) = mpsc::channel();
                visibility = Some(written);
                scope.spawn(move || {
                    let _ = out.send(send(message));
                    wake.post();
                });
                let draw = draw.insert(Draw::new(!options.light));
                for warning in overlay.take_key_warnings() {
                    request.log(warning);
                }
                match options.inject {
                    Some(Injection::Panic) => panic!("Injected panic in interaction"),
                    Some(Injection::Error) => return Err("Injected error in interaction".into()),
                    None => {}
                }
                let action = interact(
                    &mut overlay,
                    &mut aim,
                    draw,
                    RunTime {
                        clock,
                        visible,
                        quiet,
                        scripted: options.script.is_some(),
                    },
                    scripts,
                    &completed,
                )?;
                overlay.hide();
                request.log(format!("overlay_ms={}", clock.ms(visible, clock.now())));
                Ok(Pick {
                    action,
                    rect: if !action.uses_selection() {
                        None
                    } else {
                        aim.selection.rect()
                    },
                })
            })();
            outcome?
        };
        if pick.rect.is_none() {
            drop(cancel.take());
        }
        request.submit(pick);
        let report = loop {
            match completed.try_recv() {
                Ok(result) => break result?,
                Err(mpsc::TryRecvError::Empty) => {
                    next_event(None)?;
                }
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("The library worker stopped".into());
                }
            }
        };
        if let Some(visibility) = visibility {
            // The overlay is already gone. Preserve line order even if the pipe writer ran late.
            visibility.recv()??;
        }
        let mut announce = || {
            if !options.headless && !report.notice.is_empty() {
                let draw = draw.get_or_insert_with(|| Draw::new(!options.light));
                if let Err(error) = notice(
                    draw,
                    &aim,
                    clock,
                    &report.notice,
                    options.script.is_some(),
                    report.confirmed,
                ) {
                    eprintln!("Could not show notice: {error}");
                }
            }
        };
        if let Some(reason) = report.failure {
            announce();
            return Err(reason.into());
        }
        let done = FromChild::Done {
            id: report.id,
            outcome: report.outcome,
        };
        if options.after == Some(After::OpenEditor) {
            let encoded = done.encode();
            let mut stdout = io::stdout().lock();
            writeln!(
                stdout,
                "{}\tUsing the capture toolbar. Open editor is unavailable in M1.",
                encoded.trim_end_matches('\n')
            )?;
            stdout.flush()?;
        } else {
            send(done)?;
        }
        announce();
        Ok(())
    })
}

fn interact(
    overlay: &mut Overlay<'_>,
    aim: &mut Aim<'_>,
    draw: &mut Draw,
    RunTime {
        clock,
        visible,
        quiet,
        scripted,
    }: RunTime,
    scripts: Receiver<Result<script::Script, String>>,
    completed: &Receiver<Result<Report, String>>,
) -> ResultBox<Action> {
    let mut events = None;
    let mut pressed = None;
    let mut hint_until = None;
    paint(overlay, aim, draw, quiet, pressed)?;
    loop {
        if let Ok(result) = completed.try_recv() {
            return Err(result
                .err()
                .unwrap_or_else(|| "The library worker finished before the selection".into())
                .into());
        }
        if scripted && events.is_none() {
            match scripts.try_recv() {
                Ok(value) => events = Some(value?),
                Err(mpsc::TryRecvError::Disconnected) => {
                    return Err("The script worker stopped".into());
                }
                Err(mpsc::TryRecvError::Empty) => {}
            }
        }
        let elapsed = clock.ms(visible, clock.now());
        if hint_until.is_some_and(|until| elapsed >= until) {
            hint_until = None;
            aim.hint = None;
            paint(overlay, aim, draw, quiet, pressed)?;
        }
        let (event, from_script) = if let Some((_, event)) = events.as_mut().and_then(|events| {
            if events.front().is_some_and(|(ms, _)| *ms <= elapsed) {
                events.pop_front()
            } else {
                None
            }
        }) {
            (event, true)
        } else {
            if scripted
                && (elapsed >= 750 || events.as_ref().is_some_and(|events| events.is_empty()))
            {
                return Err("Script ended without completing the capture".into());
            }
            let deadline = scripted.then(|| {
                events
                    .as_ref()
                    .and_then(|e| e.front())
                    .map_or(750, |(ms, _)| *ms)
                    .saturating_sub(elapsed)
            });
            let deadline = deadline.or_else(|| hint_until.map(|until| until - elapsed));
            let event = next_event(deadline)?;
            if scripted && !matches!(event, Event::Close) {
                continue;
            }
            (event, false)
        };
        if matches!(event, Event::Wake) {
            continue;
        }
        let event = if from_script
            && matches!(event, Event::Down(at, _) | Event::Up(at, _) if at.x == i32::MIN)
        {
            let window = aim
                .windows
                .iter()
                .find(|window| window.rect.w >= 120 && window.rect.h >= 80)
                .ok_or("No test window on the desktop")?;
            let at = mdcap_model::geom::Pt::new(
                window.rect.x + window.rect.w / 2,
                window.rect.y + window.rect.h / 2,
            );
            match event {
                Event::Down(_, mods) => Event::Down(at, mods),
                Event::Up(_, mods) => Event::Up(at, mods),
                _ => event,
            }
        } else {
            event
        };
        let action = if from_script {
            aim.event(event)
        } else {
            toolbar_event(aim, event, quiet, &mut pressed)
        };
        if matches!(event, Event::Key(_)) && aim.hint.is_some() {
            hint_until = Some(elapsed.saturating_add(850));
        }
        if let Some(action) = action {
            return Ok(if quiet && action.uses_selection() {
                Action::Quiet
            } else {
                action
            });
        }
        if quiet
            && aim.selection.rect().is_some()
            && (matches!(
                event,
                Event::Up(..) | Event::Key(mdcap_capture::Key::Window | mdcap_capture::Key::Full)
            ) || scripted && events.as_ref().is_some_and(|e| e.is_empty()))
        {
            return Ok(Action::Quiet);
        }
        paint(overlay, aim, draw, quiet, pressed)?;
    }
}

fn toolbar(aim: &Aim<'_>, quiet: bool) -> Option<Bar> {
    if quiet || aim.dragging() {
        return None;
    }
    let rect = aim.selection.rect()?;
    let display = aim.control_display(rect)?;
    Bar::place(display.rect, rect, display.dpi)
}

fn toolbar_event(
    aim: &mut Aim<'_>,
    event: Event,
    quiet: bool,
    pressed: &mut Option<Button>,
) -> Option<Action> {
    let bar = toolbar(aim, quiet);
    match event {
        Event::Down(at, _) if bar.and_then(|bar| bar.hit(at)).is_some() => {
            aim.pointer = at;
            *pressed = bar.and_then(|bar| bar.hit(at));
        }
        Event::Move(at, _, _) if pressed.is_some() => aim.pointer = at,
        Event::Up(at, _) if pressed.is_some() => {
            aim.pointer = at;
            let button = pressed.take();
            if bar.and_then(|bar| bar.hit(at)) == button {
                return button.map(|button| match button {
                    Button::Copy => Action::Copy,
                    Button::Save => Action::Save,
                    Button::Close => Action::Cancel,
                });
            }
        }
        _ => return aim.event(event),
    }
    None
}

fn paint(
    overlay: &mut Overlay<'_>,
    aim: &Aim<'_>,
    draw: &mut Draw,
    quiet: bool,
    pressed: Option<Button>,
) -> ResultBox<()> {
    let selected = aim.selection.rect();
    let proposed = (selected.is_none() && !aim.dragging())
        .then(|| aim.hover().map(|window| window.rect))
        .flatten();
    overlay.selection(selected.or(proposed))?;
    let bar = toolbar(aim, quiet);
    let label_display = selected.or(proposed).and_then(|r| aim.control_display(r));
    let hint = aim.hint.map(|_| "Not built yet");
    let sprites: Vec<_> = aim
        .displays
        .iter()
        .flat_map(|d| {
            let owns_controls = label_display == Some(*d);
            draw.aim(&Look {
                bounds: d.rect,
                dpi: d.dpi,
                pointer: aim.pointer,
                selected,
                proposed,
                bar: if owns_controls { bar } else { None },
                size_label: owns_controls,
                hint,
                pressed,
                size: &aim.size,
            })
        })
        .collect();
    let tiles: Vec<_> = sprites
        .iter()
        .map(|sprite| Tile {
            rect: sprite.rect,
            bgra: &sprite.bgra,
        })
        .collect();
    overlay.controls(&tiles, 255)?;
    Ok(())
}

fn notice(
    draw: &mut Draw,
    aim: &Aim<'_>,
    clock: Clock,
    message: &str,
    scripted: bool,
    confirmed: Instant,
) -> ResultBox<()> {
    let Some(display) = aim.displays.iter().find(|d| d.rect.contains(aim.pointer)) else {
        return Ok(());
    };
    let Some(sprite) = draw.notice(display.rect, aim.pointer, display.dpi, message) else {
        return Ok(());
    };
    let tile = Tile {
        rect: sprite.rect,
        bgra: &sprite.bgra,
    };
    let notice = Notice::new(&tile)?;
    let notice_ready_ms = confirmed.elapsed().as_millis();
    let start = clock.now();
    let (hold, fade) = if scripted { (25, 55) } else { (650, 220) };
    loop {
        let elapsed = clock.ms(start, clock.now());
        if elapsed >= hold + fade {
            break;
        }
        if elapsed >= hold {
            notice.opacity(&tile, (255 * (hold + fade - elapsed) / fade) as u8)?;
        }
        next_event(Some(if elapsed < hold { hold - elapsed } else { 16 }))?;
    }
    drop(notice);
    if scripted {
        eprintln!("notice_ready_ms={notice_ready_ms}");
    }
    Ok(())
}

fn unix_ms() -> ResultBox<u64> {
    Ok(SystemTime::now()
        .duration_since(UNIX_EPOCH)?
        .as_millis()
        .try_into()?)
}

fn write_shot(
    root: &Path,
    options: &Options,
    Frozen {
        pixels,
        source,
        bounds,
        coverage,
        pointer,
        time_ms,
        displays,
        cursor,
    }: Frozen<'_>,
    requests: Receiver<Request>,
    stored_id: &Mutex<Option<String>>,
    gpu: Option<GpuJob>,
) -> ResultBox<Report> {
    let folder = options
        .folder
        .clone()
        .map_or_else(mdcap_library::default_folder, Ok);
    mdcap_library::recover(root, folder.as_deref().ok())?;
    let mut fields = mdcap_library::local_fields(time_ms)?;
    fields.app.clone_from(&source.app);
    fields.title.clone_from(&source.title);
    let shot = mdcap_library::Shot {
        time_ms,
        fields: fields.clone(),
        bounds,
        pointer: (pointer.x, pointer.y),
        displays: &displays,
        coverage: &coverage,
        cursor: cursor.as_ref(),
    };
    let stored = mdcap_library::store(root, &shot, pixels)?;
    *stored_id.lock().unwrap_or_else(|e| e.into_inner()) = Some(stored.id.to_text());
    if options.script.is_some() {
        mdcap_library::verify(
            &stored.directory.join("original.png"),
            pixels,
            bounds,
            bounds,
            &coverage,
        )?;
    }
    let mut logs = Vec::new();
    let (pick, confirmed) = loop {
        match requests.recv() {
            Ok(Request::Log(line)) => logs.push(line),
            Ok(Request::Pick(pick, confirmed)) => break (pick, confirmed),
            Err(_) => {
                break (
                    Pick {
                        action: Action::Cancel,
                        rect: None,
                    },
                    Instant::now(),
                );
            }
        }
    };
    let mut export = None;
    let mut outcome = Outcome::Cancelled;
    let mut notice = String::new();
    let mut failure = None;
    match pick.action {
        Action::DisplaysChanged => notice = "The displays changed".into(),
        Action::NoWindow => {
            notice = "No window under the pointer".into();
            failure = Some(notice.clone());
        }
        _ => {}
    }
    let mut picture_source = String::from("unused");
    if let Some(rect) = pick.rect {
        outcome = Outcome::Saved;
        notice = "Saved".into();
        let copy_test = options.hdr_copy_test && pick.action == Action::Copy;
        let saving = (matches!(pick.action, Action::Save | Action::Quiet | Action::CopyFile)
            || copy_test)
            && !options.headless;
        let (exact, information) =
            hdr::choose(&stored, gpu, confirmed, rect, pixels, bounds, &coverage);
        picture_source = information;
        if options.script.is_some()
            && let Some((image, _)) = &exact
        {
            mdcap_library::verify_image(&stored.directory.join("exact.png"), image)?;
        }
        let copying = matches!(pick.action, Action::Copy | Action::Quiet) && !options.no_clipboard;
        let copying_file = pick.action == Action::CopyFile && !options.no_clipboard;
        if saving || copying {
            fields.width = rect.w as u32;
            fields.height = rect.h as u32;
            let (picture, png) = match exact {
                Some(pair) => pair,
                None => {
                    let picture = mdcap_library::picture(pixels, bounds, rect, &coverage)?;
                    let png = mdcap_library::png(&picture)?;
                    (picture, png)
                }
            };
            if saving {
                let saved =
                    folder.and_then(|folder| mdcap_library::save(root, &folder, &fields, &png));
                match saved {
                    Ok(path) => {
                        if options.script.is_some() {
                            mdcap_library::verify_image(&path, &picture)?;
                        }
                        export = Some(path);
                        if copy_test {
                            notice = "Copy ready (test)".into();
                        }
                    }
                    Err(error) => {
                        notice = "Folder save failed".into();
                        failure =
                            Some(format!("Saved to the library. Folder copy failed: {error}"));
                    }
                }
            }
            if copying {
                let pixels = Pixels::new(picture.width, picture.height, &picture.rgba)
                    .ok_or("Invalid clipboard pixels")?;
                match publish_clipboard(&Formats::picture_with_png(&pixels, png)) {
                    Ok(()) => {
                        if failure.is_none() {
                            notice = format!("Copied {} × {}", rect.w, rect.h);
                        }
                        outcome = if export.is_some() {
                            Outcome::CopiedAndSaved
                        } else {
                            Outcome::Copied
                        };
                    }
                    Err(error) => {
                        notice = if matches!(error, ClipboardError::Busy(_)) {
                            "Clipboard busy"
                        } else {
                            "Clipboard failed"
                        }
                        .into();
                        failure = Some(match failure {
                            Some(prior) => format!("{prior}. {error}"),
                            None => format!("Saved to the library. {error}"),
                        });
                    }
                }
            }
            if copying_file && let Some(path) = export.as_ref() {
                let path = std::path::absolute(path)?;
                let names = [path
                    .to_str()
                    .ok_or("The export path cannot be represented as text")?];
                let formats = Formats::files(&names)
                    .map_err(|error| format!("Invalid clipboard file path: {error:?}"))?;
                match publish_clipboard(&formats) {
                    Ok(()) => {
                        notice = "Copied as file".into();
                        outcome = Outcome::CopiedAndSaved;
                    }
                    Err(error) => {
                        notice = "Clipboard busy".into();
                        failure = Some(error.to_string());
                    }
                }
            }
        }
    }
    mdcap_library::finish(
        root,
        &stored,
        pick.rect,
        outcome.to_text(),
        export.as_deref(),
        &picture_source,
    )?;
    logs.push(format!("picture={picture_source}"));
    if options.script.is_some() {
        for line in logs
            .iter()
            .filter(|line| line.starts_with("profile ") || line.starts_with("first_frame "))
        {
            eprintln!("{line}");
        }
    }
    if !logs.is_empty() {
        let log_dir = root.join("log");
        let written = std::fs::create_dir_all(&log_dir).and_then(|()| {
            std::fs::write(
                log_dir.join(format!("shot-{}.log", stored.id.to_text())),
                logs.join("\n"),
            )
        });
        if let Err(error) = written {
            eprintln!("Could not write capture log: {error}");
        }
    }

    if options.script.is_some() {
        eprintln!(
            "verified_png id={} original=true export={}",
            stored.id.to_text(),
            export.is_some()
        );
    }
    if options.script.is_some() {
        eprintln!("picture={picture_source}");
    }
    Ok(Report {
        confirmed,
        id: stored.id.to_text(),
        outcome,
        notice,
        failure,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_quiet_window_miss_uses_the_explicit_failure_action() {
        let missed = quiet_pick(None);
        assert_eq!(missed.action, Action::NoWindow);
        assert!(missed.rect.is_none());
        let picked = quiet_pick(Some(Rect::new(-4, 1, 10, 2)));
        assert_eq!(picked.action, Action::Quiet);
        assert!(picked.rect.is_some());
    }

    #[test]
    fn pressing_and_releasing_a_toolbar_button_requires_the_same_button() {
        use mdcap_capture::{Display, Modifiers};
        use mdcap_model::geom::Pt;
        let bounds = Rect::new(0, 0, 800, 600);
        let displays = [Display {
            rect: bounds,
            dpi: 96,
        }];
        let mut aim = Aim::new(bounds, Pt::new(100, 100), &[], &displays, &Mode::Select);
        aim.selection.set_rect(Some(Rect::new(100, 100, 240, 150)));
        let save = Pt::new(190, 264);
        let copy = Pt::new(120, 264);
        let mut pressed = None;
        let mods = Modifiers::default();
        assert_eq!(
            toolbar_event(&mut aim, Event::Down(save, mods), false, &mut pressed),
            None
        );
        assert_eq!(pressed, Some(Button::Save));
        assert_eq!(
            toolbar_event(&mut aim, Event::Up(copy, mods), false, &mut pressed),
            None
        );
        assert_eq!(pressed, None);
        toolbar_event(&mut aim, Event::Down(save, mods), false, &mut pressed);
        assert_eq!(
            toolbar_event(&mut aim, Event::Up(save, mods), false, &mut pressed),
            Some(Action::Save)
        );
        assert_eq!(pressed, None);
        assert!(toolbar(&aim, true).is_none());
    }

    #[test]
    fn failure_preserves_the_existing_wire_format_and_appends_the_stored_id() {
        let reason = "Could not save\tto folder\nAccess denied".to_owned();
        let failure = FromChild::Failed {
            reason: reason.clone(),
        };
        let plain = failed_line(reason.clone(), None);
        let saved = failed_line(reason, Some("an-id"));
        assert_eq!(plain, failure.encode());
        assert_eq!(FromChild::decode(&saved).unwrap(), failure);
        assert_eq!(saved.trim_end().split('\t').next_back(), Some("an-id"));
    }

    #[test]
    fn environment_arguments_preserve_spaced_paths_and_require_complete_quotes() {
        let args = test_args(
            " --no-clipboard --library \"test run\\library\" --folder \"test run\\out\" ",
        )
        .unwrap();
        let options = parse(args).ok().unwrap();
        assert_eq!(options.library, Some(PathBuf::from("test run\\library")));
        assert_eq!(options.folder, Some(PathBuf::from("test run\\out")));
        assert!(test_args("--library \"unclosed").is_err());
    }

    #[test]
    fn explicit_arguments_are_parsed_without_opening_any_files() {
        let args = [
            "--headless",
            "--library",
            "some path",
            "--folder",
            "exports",
            "--no-clipboard",
        ]
        .map(OsString::from);
        let options = parse(args.into()).ok().unwrap();
        assert!(options.headless && options.no_clipboard);
        assert_eq!(options.library, Some(PathBuf::from("some path")));
        assert!(parse(vec!["--after".into()]).is_err());
        assert!(parse(vec!["--script".into(), "x".into()]).is_err());
    }
}
