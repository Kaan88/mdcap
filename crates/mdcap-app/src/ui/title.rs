//! What the title row does: its controls, the search field, the Capture menu, the info bars and
//! the keys that work in every view. The rectangles and the drawing are `shell.rs`'s.

use super::*;
use mdshared_ui::{
    a11y::{
        self,
        accesskit::{Action, ActionRequest, NodeId},
    },
    controls::field,
    cursor::Cursor,
    submenu::Outcome,
    textfield::FieldOutcome,
};
use notices::Press;
use shell::ShellState;

/// The accessibility name of a control of the shell.
fn author(part: Part) -> &'static str {
    match part {
        Part::Search => "search",
        Part::Capture => "capture",
        Part::Gear => "open-settings",
        Part::Caption(WinButton::Min) => "minimize",
        Part::Caption(WinButton::Max) => "maximize",
        Part::Caption(WinButton::Close) => "close",
        Part::Back => "back",
    }
}

pub(super) fn node(part: Part) -> NodeId {
    a11y::id(author(part))
}

const LIBRARY_ROW: &str = "library";

/// The name of an info bar's button. Two bars can have the same one.
fn act_name(topic: Topic, act: Act) -> String {
    format!("act-{topic:?}-{act:?}")
}

impl Shell {
    /// Gives an event to the open Capture menu.
    pub(super) fn menu_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let Some(menu) = &mut self.capture_menu else {
            return false;
        };
        if commands::ends_menu(event) {
            self.close_menu(cx);
            return false;
        }
        let Some(outcome) = commands::menu_outcome(menu, self.pointer, event) else {
            return false;
        };
        match outcome {
            Outcome::Chosen(ask) => {
                self.close_menu(cx);
                self.ask_capture(cx, ask);
            }
            Outcome::Close | Outcome::Outside => self.close_menu(cx),
            Outcome::Changed => cx.request_redraw_all(),
            _ => {}
        }
        true
    }

    fn close_menu(&mut self, cx: &mut Cx<'_, Msg>) {
        self.capture_menu = None;
        cx.accessibility_changed();
        cx.request_redraw_all();
    }

    fn open_menu(&mut self, cx: &mut Cx<'_, Msg>) {
        let button = self.rects(cx).capture;
        let keys = self.settings.settings.keys.rows();
        self.capture_menu = Some(capture_menu::open(button, keys, &self.look));
        self.focus_search(cx, false);
        // Nothing under the menu stays lit.
        self.view_changed(cx);
    }

    /// Asks the resident for a capture, off the window thread. The window steps aside first, so
    /// that it is not in the picture, and comes back when the capture is over
    /// ([`Shell::look_for_the_end`]) or the resident says no.
    pub(super) fn ask_capture(&mut self, cx: &mut Cx<'_, Msg>, ask: Ask) {
        self.capture_error = None;
        let instance = self.instance.clone();
        if let Err(why) = capture_menu::resident(instance.as_deref()) {
            self.capture_error = Some(why);
            cx.accessibility_changed();
            cx.request_redraw_all();
            return;
        }
        let aside = reuse::step_aside(cx.window(), cx.background());
        // Whatever becomes of the worker, the window does not wait for ever.
        cx.timer_at(ASIDE, cx.now() + capture_menu::NO_ANSWER);
        let proxy = cx.proxy();
        track_worker(std::thread::spawn(move || {
            if aside {
                reuse::wait_off_screen();
            }
            let result = capture_menu::request(instance.as_deref(), ask.mode());
            proxy.send(Msg::CaptureAsked(result));
        }));
    }

    /// The resident's answer to the capture that was asked for.
    pub(super) fn capture_asked(&mut self, cx: &mut Cx<'_, Msg>, result: Result<(), String>) {
        match result {
            Ok(()) => cx.timer_at(ASIDE, cx.now() + capture_menu::FIRST_LOOK),
            Err(why) => {
                self.capture_error = Some(why);
                cx.cancel_timer(ASIDE);
                reuse::step_back(cx.window());
            }
        }
    }

    /// Brings the window back once the resident says that no capture or recording is in the way,
    /// nor one that still counts down. It asks as a window that waits to open does, so one that ended, was cancelled or failed is
    /// over alike, and a resident that is gone or silent does not keep the window away. One the
    /// user brought back meanwhile stays as it is.
    pub(super) fn look_for_the_end(&mut self, cx: &mut Cx<'_, Msg>) {
        if reuse::minimized(cx.window()) {
            let admission = reuse::aside(reuse::admission(self.instance.as_deref()));
            let show = self.admission_gate(admission, cx.now(), true, cx.background());
            if show == reuse::Show::Defer {
                let next = self.next_admission_check(admission, cx.now());
                return cx.timer_at(ASIDE, next);
            }
        }
        reuse::step_back(cx.window());
        cx.request_redraw_all();
    }

    /// Gives an event to the search field.
    pub(super) fn search_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let r = self.rects(cx).search;
        let input = &mut self.search_input;
        let outcome = self
            .search
            .on_event(cx, input, r, self.search_focused, event);
        match outcome {
            FieldOutcome::Focus => self.focus_search(cx, true),
            FieldOutcome::Edited => self.search_changed(cx),
            _ => {}
        }
        if outcome.taken() {
            return true;
        }
        match event {
            // A press anywhere else takes the keyboard from the field, and goes on.
            Event::Press { .. } => self.focus_search(cx, false),
            Event::Key(k) if self.search_focused => {
                if k.name == Some(KeyName::Escape) {
                    if !self.end_search(cx) {
                        self.focus_search(cx, false);
                    }
                    return true;
                }
                if self.leave_search(cx, k) {
                    return true;
                }
                // A plain key the field has no use for is not a tool's or the strip's either.
                return !k.mods.ctrl && !k.mods.alt;
            }
            _ => {}
        }
        false
    }

    /// Gives the keyboard to the search field, or takes it away.
    pub(super) fn focus_search(&mut self, cx: &mut Cx<'_, Msg>, on: bool) {
        if self.search_focused != on {
            self.search_focused = on;
            if on {
                self.library.page.blur();
            }
            cx.accessibility_changed();
            cx.request_redraw_all();
        }
    }

    pub(super) fn search_timer(&mut self, cx: &mut Cx<'_, Msg>, name: &str) {
        let r = self.rects(cx).search;
        self.search.on_timer(cx, &mut self.search_input, r, name);
    }

    /// The keys that work in every view.
    pub(super) fn shell_key(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let Event::Key(k) = event else {
            return false;
        };
        // The settings page may be waiting for the next key, whatever it is.
        if self.settings.shown && self.settings.capturing() {
            return false;
        }
        let ctrl = k.mods.ctrl && !k.mods.alt;
        let view = self.view();
        match k.name {
            Some(KeyName::Char(',')) if k.mods.ctrl => self.open_settings(cx),
            Some(KeyName::Char('f')) if ctrl && !k.mods.shift => self.focus_search(cx, true),
            Some(KeyName::Char('l')) if ctrl && !k.mods.shift && !k.repeat => {
                if view == View::Library {
                    self.leave_library(cx);
                } else {
                    self.open_library(cx);
                }
            }
            Some(KeyName::Left) if k.mods.alt && !k.mods.ctrl && view == View::Settings => {
                self.settings.close();
                self.view_changed(cx);
            }
            // The page keeps `Tab`; the search field leads back to it.
            Some(KeyName::F(6)) if view == View::Settings && !k.mods.ctrl && !k.mods.alt => {
                self.focus_search(cx, true);
            }
            _ if view == View::Settings => return false,
            Some(KeyName::Char('w'))
                if ctrl
                    && k.mods.shift
                    && self.save.status != SaveStatus::Saved
                    && self.save_error.is_some() =>
            {
                self.begin_close(cx, Closer::User, true);
            }
            Some(KeyName::Char('w')) if ctrl && !k.mods.shift => self.request_close(cx),
            Some(KeyName::Escape) if self.cancel_drawing(cx) => {}
            // Esc in a drag is that one's; at rest it leads back to the library.
            Some(KeyName::Escape)
                if view.of_capture()
                    && !k.repeat
                    && !self.closing.requested
                    && self.grab.is_none()
                    && !self.drawing() =>
            {
                if !self.editor_steps_back(cx) && !self.recording_steps_back(cx) {
                    self.open_library(cx);
                }
            }
            _ => return false,
        }
        true
    }

    /// An annotation is being drawn or moved.
    pub(super) fn drawing(&self) -> bool {
        matches!(&self.state, State::Screenshot(viewer) if viewer.edit.active())
    }

    /// Gives a pointer event to the title row and Back.
    pub(super) fn title_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        let s = self.rects(cx);
        match event {
            Event::PointerMove { x, y } => {
                let over = s.hit(*x, *y);
                if self.hover != over {
                    self.hover = over;
                    cx.request_redraw_all();
                }
                let text = over == Some(Part::Search) || self.search_input.is_dragging();
                cx.set_cursor(if text { Cursor::Text } else { Cursor::Default });
                false
            }
            Event::PointerLeave => {
                self.hover = None;
                cx.request_redraw_all();
                false
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                clicks,
            } => {
                match s.hit(*x, *y) {
                    Some(Part::Capture) => self.open_menu(cx),
                    Some(Part::Gear) => self.open_settings(cx),
                    // The field answered its own presses.
                    Some(Part::Search) => {}
                    Some(part) => {
                        self.pressed = Some(part);
                        cx.request_redraw_all();
                    }
                    None if *y >= shell::TITLE_H => return false,
                    None if *clicks == 2 => cx.title_double_click(),
                    None => cx.drag_window(),
                }
                true
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } => {
                let Some(part) = self.pressed.take() else {
                    return false;
                };
                if s.hit(*x, *y) == Some(part) {
                    self.act(cx, part);
                }
                cx.request_redraw_all();
                true
            }
            Event::PressLost {
                button: Button::Left,
            } => {
                self.pressed = None;
                false
            }
            _ => false,
        }
    }

    /// Does what a control of the shell is for.
    fn act(&mut self, cx: &mut Cx<'_, Msg>, part: Part) {
        match part {
            Part::Search => self.focus_search(cx, true),
            Part::Capture => self.open_menu(cx),
            Part::Gear => self.open_settings(cx),
            Part::Caption(WinButton::Close) => self.request_close(cx),
            Part::Caption(WinButton::Max) => cx.toggle_maximize(),
            Part::Caption(WinButton::Min) => cx.minimize(),
            Part::Back => self.open_library(cx),
        }
    }

    /// Gives an event to the info bars. What lies under a bar gets no pointer there.
    pub(super) fn notice_event(&mut self, cx: &mut Cx<'_, Msg>, event: &Event) -> bool {
        match event {
            Event::PointerMove { x, y } => {
                if self.notices.pointer(Some((*x, *y))) {
                    cx.request_redraw_all();
                }
                // A drag that began under the bars goes on over them.
                let over = self.notices.over(*x, *y) && !self.dragging();
                if over {
                    self.leave_view(cx);
                }
                over || self.notices.held()
            }
            Event::PointerLeave => {
                self.notices.pointer(None);
                false
            }
            Event::Press {
                x,
                y,
                button: Button::Left,
                ..
            } => {
                let taken = self.notices.press(*x, *y);
                if taken {
                    cx.request_redraw_all();
                }
                taken
            }
            Event::Release {
                x,
                y,
                button: Button::Left,
            } if self.notices.held() => {
                match self.notices.release(*x, *y) {
                    Some(Press::Act(act)) => self.act_on_notice(cx, act),
                    Some(Press::Close(topic)) => self.notices.close(topic),
                    None => {}
                }
                cx.request_redraw_all();
                true
            }
            Event::PressLost { .. } => {
                if self.notices.cancel() {
                    cx.request_redraw_all();
                }
                false
            }
            Event::Wheel { .. } => {
                let (x, y) = self.pointer;
                self.notices.over(x, y)
            }
            _ => false,
        }
    }

    fn act_on_notice(&mut self, cx: &mut Cx<'_, Msg>, act: Act) {
        match act {
            Act::Repair => self.repair_library(cx),
            Act::Settings => self.open_settings(cx),
            Act::Retry => self.run(cx, commands::Command::Retry),
            Act::Discard => self.run(cx, commands::Command::Discard),
            Act::ShowCopy => self.run(cx, commands::Command::ShowInFolder),
            Act::SettingsFile => self.settings.open_file(),
            Act::ShowExport => self.show_export(cx),
            Act::SaveTrim => self.save_trim(cx),
            Act::ReadAgain => self.start_text(cx),
            Act::Update | Act::UpdatePage | Act::StopUpdate => self.press_update(cx),
        }
    }

    /// Whether the pointer holds something of the open view.
    pub(super) fn dragging(&self) -> bool {
        self.grab.is_some()
            || self.library.page.held()
            || self.transport.scrubbing
            || self.screenshot_strip_drag.is_some()
            || self.held.is_some()
            || matches!(&self.state, State::Screenshot(viewer) if viewer.held())
    }

    /// The pointer went from the view onto something over it.
    pub(super) fn leave_view(&mut self, cx: &mut Cx<'_, Msg>) {
        if self.lit.is_some() || self.tip.shown().is_some() {
            self.unlight(cx);
        }
        if self.strip_hot.take().is_some() {
            cx.request_redraw_all();
        }
        self.leave_page(cx);
    }

    /// Draws the title row over the chrome, and Back over the card.
    pub(super) fn draw_title(&mut self, cx: &mut Cx<'_, Msg>, p: &mut Painter, s: &ShellRects) {
        let state = ShellState {
            maximized: cx.maximized(),
            hover: self.hover,
            pressed: self.pressed,
            capture_open: self.capture_menu.is_some(),
            gear_on: self.settings.shown,
        };
        shell::draw_controls(p, &self.look, s, &state);
        let look = shell::search_look(
            &self.look,
            &self.search,
            self.search_focused && cx.focused(),
        );
        field::draw_blinking(
            p,
            &self.look.pal,
            cx.anim(),
            "search",
            platform::caret_blink_time(),
            s.search,
            &mut self.search,
            look,
        );
        shell::draw_search_key(p, &self.look, s.search, &self.search);
        let [_, mut max, _] = s.captions;
        if !cx.maximized() {
            max.y += window::EDGE;
            max.h -= window::EDGE;
        }
        cx.set_maximize_button(Some(max));
    }

    /// The shell's part of the accessibility tree: its controls, the Library row, the info bars
    /// and the open menu, from the rectangles they are drawn in.
    pub(super) fn shell_nodes(&self, cx: &Cx<'_, Msg>, tree: &mut a11y::Tree) -> Vec<NodeId> {
        let s = self.rects(cx);
        let mut children = Vec::new();
        let mut add = |tree: &mut a11y::Tree, author: &str, node| {
            let id = a11y::id(author);
            tree.add(id, node);
            children.push(id);
        };
        for (part, r, name) in s.controls() {
            let author = author(part);
            let node = match part {
                Part::Search => a11y::text_input(name, author, r, self.search.text(), false),
                Part::Capture => {
                    let open = self.capture_menu.is_some();
                    a11y::menu_button(name, author, r, open, false)
                }
                _ => a11y::button(name, author, r, false),
            };
            add(tree, author, node);
        }
        if let Some(left) = s.left.filter(|_| self.view().of_capture()) {
            let r = shell::library_row(left);
            add(
                tree,
                LIBRARY_ROW,
                a11y::button("Library", LIBRARY_ROW, r, false),
            );
        }
        for bar in self.notices.placed() {
            let words = format!("notice-{:?}", bar.notice.topic);
            add(
                tree,
                &words,
                a11y::live_text(&bar.notice.words(), &words, bar.rect),
            );
            for (act, r) in bar.buttons() {
                let author = act_name(bar.notice.topic, act);
                add(tree, &author, a11y::button(act.label(), &author, r, false));
            }
            if let Some(r) = bar.close() {
                let author = format!("dismiss-{:?}", bar.notice.topic);
                add(tree, &author, a11y::button("Dismiss", &author, r, false));
            }
        }
        if let Some(menu) = &self.capture_menu {
            for (i, item) in menu.items.iter().enumerate() {
                let author = format!("capture-{:?}", item.id);
                let r = menu.row_rect(i);
                add(tree, &author, a11y::button(&item.label, &author, r, false));
            }
        }
        children
    }

    /// A screen reader acted on a node of the shell. Returns whether it was one.
    /// Only a click acts; moving a reader's focus onto a button is not a press on it.
    pub(super) fn shell_action(&mut self, cx: &mut Cx<'_, Msg>, request: &ActionRequest) -> bool {
        let target = request.target_node;
        if request.action != Action::Click {
            let search = target == node(Part::Search) && request.action == Action::Focus;
            if search {
                self.focus_search(cx, true);
            }
            return search;
        }
        let part = self
            .rects(cx)
            .controls()
            .into_iter()
            .map(|(part, ..)| part)
            .find(|part| node(*part) == target);
        if let Some(part) = part {
            self.act(cx, part);
            return true;
        }
        if target == a11y::id(LIBRARY_ROW) {
            self.open_library(cx);
            return true;
        }
        let bar = self.notices.placed().iter().find_map(|bar| {
            let topic = bar.notice.topic;
            if target == a11y::id(&format!("dismiss-{topic:?}")) {
                return Some(Press::Close(topic));
            }
            let named = |(act, _): &(Act, Rect)| target == a11y::id(&act_name(topic, *act));
            bar.buttons().find(named).map(|(act, _)| Press::Act(act))
        });
        match bar {
            Some(Press::Act(act)) => self.act_on_notice(cx, act),
            Some(Press::Close(topic)) => self.notices.close(topic),
            None => {
                let ask = self.capture_menu.as_ref().and_then(|menu| {
                    let named = |item: &&mdshared_ui::menu::Item<Ask>| {
                        target == a11y::id(&format!("capture-{:?}", item.id))
                    };
                    menu.items.iter().find(named).map(|item| item.id)
                });
                let Some(ask) = ask else {
                    return false;
                };
                self.close_menu(cx);
                self.ask_capture(cx, ask);
            }
        }
        cx.request_redraw_all();
        true
    }
}
