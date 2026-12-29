//! A page of the browser, driven from the app's thread: what it is told, and
//! what its answers mean. It neither waits nor draws: it sends messages down
//! its [`Line`], takes what the browser says with [`Page::heard`], and says
//! what came of it as [`Notice`]s.

use std::{
    collections::HashMap,
    time::{Duration, Instant},
};

use nsh_core::{keymap::Modifiers, prelude::*};
use serde_json::{Value, json};

use crate::{
    PageState,
    browser::{Frame, Incoming, Line},
    input::{self, Pointer},
};

/// How long the page has to say what is selected in it, for `Ctrl+C`: one
/// whose scripts keep it busy says nothing, and must not keep the app from
/// quitting. Pages that load are busy for some tenths of a second.
pub(crate) const SELECTED_WITHIN: Duration = Duration::from_secs(1);

/// A page that moves with pictures heavier than this, in bytes a pixel, for
/// [`HEAVY_PICTURES`] in a row is a video or like one: the browser needs
/// longer to make a PNG of each than the time between two, and is asked for
/// JPEGs.
const HEAVY: f64 = 0.5;
const HEAVY_PICTURES: u32 = 5;
/// Pictures further apart than this are no motion. After as long without one,
/// a page shown as JPEGs is shown as a PNG again, sharp to the pixel.
pub(crate) const STILL: Duration = Duration::from_millis(250);
const JPEG_QUALITY: u32 = 90;

/// The page's side of `window.nsh.postMessage`, as in a `WebView`: the
/// browser calls back with what it is given ([`BINDING`]).
const BRIDGE: &str = "(function () { 'use strict'; if (window !== window.top) return; \
    const post = window.__nshPostMessage, string = String; if (!post) return; \
    delete window.__nshPostMessage; \
    window.nsh = { postMessage: function (data) { post(string(data)); } }; })();";
const BINDING: &str = "__nshPostMessage";

/// What is selected in the page, in a field as in its text, and in the frame
/// that has the focus unless it is of another origin: that one is closed to
/// the page's scripts.
const SELECTION: &str = "(() => { let at = document, field; \
    while ((field = at.activeElement) && field.contentDocument) at = field.contentDocument; \
    try { if (field && typeof field.selectionStart === 'number') \
    return field.value.slice(field.selectionStart, field.selectionEnd); } catch (_) {} \
    return String(at.getSelection()); })()";

/// What the app is to do or hear.
#[derive(Debug, PartialEq)]
pub(crate) enum Notice {
    /// Where the page is changed.
    State(PageState),
    /// The page called `window.nsh.postMessage`.
    Message(String),
    Error(String),
    /// Text for the clipboard.
    Copy(String),
    /// A `Ctrl+C` that is the app's: the page has no selection.
    Interrupt,
}

enum Waiting {
    /// The page was made.
    Made,
    /// The page can be talked to.
    Attached,
    /// Where the page is in its history.
    History,
    /// The selection: copied, then deleted with the key `cut`; without one
    /// the key is the page's.
    Copied { keys: [Value; 2], cut: bool },
    /// The selection `Ctrl+C` copies.
    Interrupted,
}

/// The page's size: CSS pixels, which are the points of its view, and the
/// terminal's pixels per CSS pixel.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct PageSize {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) scale: f64,
}

pub(crate) struct Page {
    line: Line,
    /// The page in the browser, which is its main frame too.
    target: Option<String>,
    /// How it is talked to; `None` until it can be.
    session: Option<String>,
    /// The page or its browser ended.
    gone: bool,
    waiting: HashMap<u64, Waiting>,
    url: String,
    size: Option<PageSize>,
    dark: bool,
    focused: bool,
    state: PageState,
    /// The browser's numbers of the pages behind and ahead.
    history: Vec<i64>,
    at: usize,
    /// A button that went down in the page and did not come up yet.
    held: Option<(MouseButton, u32)>,
    pointer: Point<Points>,
    /// The browser sends JPEGs ([`HEAVY`]).
    jpeg: bool,
    /// The heavy pictures in a row.
    heavy: u32,
    last_picture: Option<Instant>,
    /// Pictures shown that the browser has yet to hear were drawn.
    acks: Vec<i64>,
    notices: Vec<Notice>,
}

impl Page {
    /// A page that shows `url` once the browser made it.
    pub(crate) fn new(line: Line, url: &str, dark: bool) -> Self {
        let sent = line.send(
            None,
            "Target.createTarget",
            json!({ "url": "about:blank", "newWindow": true }),
        );
        Self {
            line,
            target: None,
            session: None,
            gone: false,
            waiting: HashMap::from([(sent, Waiting::Made)]),
            url: url.to_owned(),
            size: None,
            dark,
            focused: false,
            state: PageState::default(),
            history: Vec::new(),
            at: 0,
            held: None,
            pointer: Point::default(),
            jpeg: false,
            heavy: 0,
            last_picture: None,
            acks: Vec::new(),
            notices: Vec::new(),
        }
    }

    pub(crate) fn is_gone(&self) -> bool {
        self.gone
    }

    pub(crate) fn notices(&mut self) -> Vec<Notice> {
        std::mem::take(&mut self.notices)
    }

    /// Sends `method` to the page; `None` while there is none.
    fn send(&self, method: &str, params: Value) -> Option<u64> {
        let session = self.session.as_deref()?;
        Some(self.line.send(Some(session), method, params))
    }

    fn ask(&mut self, method: &str, params: Value, waiting: Waiting) -> Option<u64> {
        let sent = self.send(method, params)?;
        self.waiting.insert(sent, waiting);
        Some(sent)
    }

    fn end(&mut self, message: &str) {
        if !self.gone {
            self.gone = true;
            self.session = None;
            self.notices.push(Notice::Error(message.to_owned()));
        }
    }

    // --- What the app asks for ----------------------------------------------

    pub(crate) fn load(&mut self, url: &str) {
        self.url = url.to_owned();
        self.send("Page.navigate", json!({ "url": url }));
    }

    pub(crate) fn reload(&self) {
        self.send("Page.reload", json!({}));
    }

    pub(crate) fn go_back(&self) {
        self.go(self.at.checked_sub(1));
    }

    pub(crate) fn go_forward(&self) {
        self.go(Some(self.at + 1));
    }

    fn go(&self, entry: Option<usize>) {
        if let Some(entry) = entry.and_then(|entry| self.history.get(entry)) {
            self.send("Page.navigateToHistoryEntry", json!({ "entryId": entry }));
        }
    }

    pub(crate) fn run(&self, script: &str) {
        self.send("Runtime.evaluate", json!({ "expression": script }));
    }

    pub(crate) fn post(&self, data: &str) {
        let data = Value::from(data);
        self.run(&format!(
            "window.dispatchEvent(new MessageEvent('message', {{ data: {data} }}))"
        ));
    }

    pub(crate) fn set_size(&mut self, size: PageSize) {
        if self.size != Some(size) && size.width > 0 && size.height > 0 {
            self.size = Some(size);
            self.lay_out();
        }
    }

    fn lay_out(&mut self) {
        let Some(size) = self.size else { return };
        self.send(
            "Emulation.setDeviceMetricsOverride",
            json!({ "width": size.width, "height": size.height,
                "deviceScaleFactor": size.scale, "mobile": false }),
        );
        self.cast(self.jpeg);
    }

    /// Has the browser send the page's pictures, as JPEGs or as PNGs, the one
    /// it shows now first.
    fn cast(&mut self, jpeg: bool) {
        let Some(size) = self.size else { return };
        (self.jpeg, self.heavy) = (jpeg, 0);
        let pixels = |side: u32| (f64::from(side) * size.scale).round();
        self.send("Page.stopScreencast", json!({}));
        self.send(
            "Page.startScreencast",
            json!({
                "format": if jpeg { "jpeg" } else { "png" },
                "quality": JPEG_QUALITY,
                "maxWidth": pixels(size.width),
                "maxHeight": pixels(size.height),
            }),
        );
    }

    pub(crate) fn set_dark(&mut self, dark: bool) {
        self.dark = dark;
        let scheme = if dark { "dark" } else { "light" };
        self.send(
            "Emulation.setEmulatedMedia",
            json!({ "features": [{ "name": "prefers-color-scheme", "value": scheme }] }),
        );
    }

    /// Whether the page has the keyboard. A page of a browser without windows
    /// always passes for the active one, so the element that has the focus
    /// lets go of it when the keyboard leaves: its caret stops and it hears
    /// `blur`, the page's `window` does not.
    pub(crate) fn set_focused(&mut self, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            self.tell_focus();
            if !focused {
                self.run("document.activeElement?.blur()");
            }
        }
    }

    fn tell_focus(&self) {
        self.send(
            "Emulation.setFocusEmulationEnabled",
            json!({ "enabled": self.focused }),
        );
    }

    // --- Input ---------------------------------------------------------------

    pub(crate) fn pointer(&mut self, at: Point<Points>, modifiers: Modifiers, action: Pointer) {
        self.pointer = at;
        match action {
            Pointer::Down(button, clicks) => self.held = Some((button, clicks)),
            Pointer::Up(..) => self.held = None,
            Pointer::Move(_) | Pointer::Wheel(_) => {}
        }
        let params = input::pointer(at, modifiers, action);
        self.send("Input.dispatchMouseEvent", params);
    }

    /// The clicks of the press that is released now, which the release
    /// repeats.
    pub(crate) fn clicks(&self) -> u32 {
        self.held.map_or(1, |(_, clicks)| clicks)
    }

    /// The button came up, over the page or outside: outside the page has not
    /// heard it.
    pub(crate) fn let_go(&mut self) {
        if let Some((button, clicks)) = self.held {
            let up = Pointer::Up(button, clicks);
            self.pointer(self.pointer, Modifiers::default(), up);
        }
    }

    fn press(&self, keys: [Value; 2]) {
        for key in keys {
            self.send("Input.dispatchKeyEvent", key);
        }
    }

    pub(crate) fn key(&self, key: &str, modifiers: Modifiers, repeat: bool) {
        if let Some(keys) = input::key(key, modifiers, repeat) {
            self.press(keys);
        }
    }

    pub(crate) fn type_text(&self, text: &str) {
        self.send("Input.insertText", json!({ "text": text }));
    }

    fn ask_selection(&mut self, waiting: Waiting) -> Option<u64> {
        self.ask(
            "Runtime.evaluate",
            json!({ "expression": SELECTION, "returnByValue": true }),
            waiting,
        )
    }

    /// `Ctrl+C`: copies what is selected in the page, else it is the app's
    /// ([`Notice::Interrupt`]). The question asked, which [`Self::expire`]
    /// ends after [`SELECTED_WITHIN`]; `None` when there is no page to ask.
    pub(crate) fn interrupt(&mut self) -> Option<u64> {
        let sent = self.ask_selection(Waiting::Interrupted);
        if sent.is_none() {
            self.notices.push(Notice::Interrupt);
        }
        sent
    }

    /// The page did not say in time what is selected.
    pub(crate) fn expire(&mut self, sent: u64) {
        if let Some(Waiting::Interrupted) = self.waiting.get(&sent) {
            self.waiting.remove(&sent);
            self.notices.push(Notice::Interrupt);
        }
    }

    /// Another key that copies, or cuts: the browser's clipboard is its own,
    /// so the text goes through the app's.
    pub(crate) fn copy(&mut self, key: &str, modifiers: Modifiers, cut: bool) {
        if let Some(keys) = input::key(key, modifiers, false) {
            self.ask_selection(Waiting::Copied { keys, cut });
        }
    }

    // --- Pictures ------------------------------------------------------------

    /// Whether `frame` is to be shown: it is of the page's size now. The
    /// browser hears of it once it was ([`Self::drawn`]).
    pub(crate) fn takes(&mut self, frame: &Frame) -> bool {
        self.acks.extend(&frame.acks);
        let Some(size) = self.size else {
            self.drawn();
            return false;
        };
        let same = |a: f64, b: u32| (a - f64::from(b)).abs() < 1.5;
        let fits = frame.width > 0
            && same(frame.viewport.0, size.width)
            && same(frame.viewport.1, size.height);
        if !fits {
            // Of the size before: the next one is under way.
            self.drawn();
            return false;
        }
        if !self.jpeg {
            let moves = self
                .last_picture
                .is_some_and(|last| frame.arrived.duration_since(last) < STILL);
            let pixels = f64::from(frame.width) * f64::from(frame.height);
            let heavy = moves && frame.bytes as f64 > pixels * HEAVY;
            self.heavy = if heavy { self.heavy + 1 } else { 0 };
            if self.heavy >= HEAVY_PICTURES {
                self.cast(true);
            }
        }
        self.last_picture = Some(frame.arrived);
        true
    }

    /// The pictures given to the view were drawn, or never will be: the
    /// browser makes no more of them than are shown.
    pub(crate) fn drawn(&mut self) {
        for ack in std::mem::take(&mut self.acks) {
            self.send("Page.screencastFrameAck", json!({ "sessionId": ack }));
        }
    }

    /// Whether the page is shown as JPEGs still, to look at again after
    /// [`STILL`]. One that stopped moving goes back to PNGs.
    pub(crate) fn settle(&mut self) -> bool {
        if self.jpeg && self.last_picture.is_some_and(|at| at.elapsed() >= STILL) {
            self.cast(false);
        }
        self.jpeg
    }

    pub(crate) fn is_moving(&self) -> bool {
        self.jpeg
    }

    // --- What the browser says -----------------------------------------------

    /// Takes a message; pictures go to [`Self::takes`].
    pub(crate) fn heard(&mut self, incoming: Incoming) {
        match incoming {
            Incoming::Reply { id, result } => {
                if let Some(waiting) = self.waiting.remove(&id) {
                    self.answered(waiting, result);
                }
            }
            Incoming::Event { method, params } => self.event(&method, &params),
            Incoming::Gone => self.end("the browser ended"),
            Incoming::Frame(_) => {}
        }
    }

    fn answered(&mut self, waiting: Waiting, result: Result<Value, String>) {
        match (waiting, result) {
            (Waiting::Made, Ok(result)) => {
                let target = result["targetId"].as_str().unwrap_or_default().to_owned();
                let sent = self.line.send(
                    None,
                    "Target.attachToTarget",
                    json!({ "targetId": target, "flatten": true }),
                );
                self.target = Some(target);
                self.waiting.insert(sent, Waiting::Attached);
            }
            (Waiting::Attached, Ok(result)) => {
                self.session = result["sessionId"].as_str().map(str::to_owned);
                self.attached();
            }
            (Waiting::Made | Waiting::Attached, Err(e)) => {
                self.end(&format!("the browser made no page: {e}"));
            }
            (Waiting::History, Ok(result)) => self.located(&result),
            (Waiting::History, Err(_)) => {}
            (Waiting::Copied { keys, cut }, result) => {
                let text = selected(result);
                if cut || text.is_none() {
                    self.press(keys);
                }
                self.notices.extend(text.map(Notice::Copy));
            }
            (Waiting::Interrupted, result) => {
                let text = selected(result);
                self.notices
                    .push(text.map_or(Notice::Interrupt, Notice::Copy));
            }
        }
    }

    /// The page can be talked to: it gets its settings and its address.
    fn attached(&mut self) {
        self.send("Page.enable", json!({}));
        self.send("Runtime.enable", json!({}));
        self.send("Runtime.addBinding", json!({ "name": BINDING }));
        self.send(
            "Page.addScriptToEvaluateOnNewDocument",
            json!({ "source": BRIDGE }),
        );
        self.set_dark(self.dark);
        self.tell_focus();
        self.lay_out();
        if !self.url.is_empty() {
            self.send("Page.navigate", json!({ "url": self.url }));
        }
    }

    fn located(&mut self, result: &Value) {
        let mut entries = result["entries"].as_array().cloned().unwrap_or_default();
        self.at = result["currentIndex"].as_u64().unwrap_or(0) as usize;
        // The blank page it was made with is nowhere to go back to.
        if self.at > 0 && entries[0]["url"] == "about:blank" {
            entries.remove(0);
            self.at -= 1;
        }
        self.history = entries.iter().filter_map(|e| e["id"].as_i64()).collect();
        if let Some(entry) = entries.get(self.at) {
            let url = entry["url"].as_str().unwrap_or_default();
            let title = entry["title"].as_str().unwrap_or_default();
            self.state.url = url.to_owned();
            // A page without a title is in the history by its URL.
            self.state.title = if title == url { "" } else { title }.to_owned();
        }
        self.state.can_go_back = self.at > 0;
        self.state.can_go_forward = self.at + 1 < self.history.len();
        self.notices.push(Notice::State(self.state.clone()));
    }

    fn event(&mut self, method: &str, params: &Value) {
        // A page's own frame has the number of its target.
        let main = |frame: &Value| frame.as_str() == self.target.as_deref();
        match method {
            "Page.frameStartedLoading" if main(&params["frameId"]) && !self.state.loading => {
                self.state.loading = true;
                self.notices.push(Notice::State(self.state.clone()));
            }
            "Page.frameNavigated" if main(&params["frame"]["id"]) => {
                let frame = &params["frame"];
                if let Some(url) = frame["unreachableUrl"].as_str() {
                    self.notices
                        .push(Notice::Error(format!("{url} could not be loaded")));
                } else if let Some(url) = frame["url"].as_str() {
                    self.state.url = url.to_owned();
                    self.state.title.clear();
                    self.notices.push(Notice::State(self.state.clone()));
                }
            }
            "Page.frameStoppedLoading" if main(&params["frameId"]) => {
                self.state.loading = false;
                self.ask("Page.getNavigationHistory", json!({}), Waiting::History);
            }
            "Page.navigatedWithinDocument" if main(&params["frameId"]) => {
                self.ask("Page.getNavigationHistory", json!({}), Waiting::History);
            }
            // No one could answer it, and the page waits: a message is read,
            // a question answered no, and leaving the page allowed.
            "Page.javascriptDialogOpening" => {
                let accept = matches!(params["type"].as_str(), Some("alert" | "beforeunload"));
                self.send("Page.handleJavaScriptDialog", json!({ "accept": accept }));
            }
            "Runtime.bindingCalled" if params["name"] == BINDING => {
                let data = params["payload"].as_str().unwrap_or_default();
                self.notices.push(Notice::Message(data.to_owned()));
            }
            "Inspector.targetCrashed" => self.end("the page's process ended"),
            _ => {}
        }
    }
}

/// The selection in the answer to [`SELECTION`], if there is one.
fn selected(result: Result<Value, String>) -> Option<String> {
    let result = result.ok()?;
    let text = result["result"]["value"].as_str()?;
    (!text.is_empty()).then(|| text.to_owned())
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use super::*;

    /// A page that can be talked to, and what it was told since.
    fn page() -> (Page, Receiver<Vec<u8>>) {
        let (line, told) = Line::new();
        let mut page = Page::new(line, "https://example.com", false);
        let made = told_of(&told).remove(0);
        assert_eq!(made["method"], "Target.createTarget");
        reply(&mut page, &made, json!({ "targetId": "main" }));
        let attach = told_of(&told).remove(0);
        reply(&mut page, &attach, json!({ "sessionId": "session" }));
        (page, told)
    }

    fn told_of(told: &Receiver<Vec<u8>>) -> Vec<Value> {
        told.try_iter()
            .map(|bytes| serde_json::from_slice(&bytes[..bytes.len() - 1]).unwrap())
            .collect()
    }

    fn reply(page: &mut Page, asked: &Value, result: Value) {
        page.heard(Incoming::Reply {
            id: asked["id"].as_u64().unwrap(),
            result: Ok(result),
        });
    }

    fn event(page: &mut Page, method: &str, params: Value) {
        page.heard(Incoming::Event {
            method: method.to_owned(),
            params,
        });
    }

    fn text(value: &str) -> Value {
        json!({ "result": { "type": "string", "value": value } })
    }

    fn ctrl() -> Modifiers {
        Modifiers {
            ctrl: true,
            ..Default::default()
        }
    }

    #[test]
    fn a_page_gets_its_address_once_it_can_be_talked_to() {
        let (_page, told) = page();
        let told = told_of(&told);
        let go = told
            .iter()
            .find(|m| m["method"] == "Page.navigate")
            .unwrap();
        assert_eq!(go["params"]["url"], "https://example.com");
        assert_eq!(go["sessionId"], "session");
    }

    #[test]
    fn ctrl_c_copies_the_selection() {
        let (mut page, told) = page();
        told_of(&told);
        let sent = page.interrupt().unwrap();
        let asked = told_of(&told).remove(0);
        assert_eq!(asked["method"], "Runtime.evaluate");
        reply(&mut page, &asked, text("two words"));
        assert_eq!(page.notices(), [Notice::Copy("two words".into())]);
        // The time is up for nothing.
        page.expire(sent);
        assert_eq!(page.notices(), []);
        assert!(told_of(&told).is_empty(), "the page hears no key");
    }

    #[test]
    fn ctrl_c_without_a_selection_is_the_apps() {
        let (mut page, told) = page();
        told_of(&told);
        let sent = page.interrupt().unwrap();
        let asked = told_of(&told).remove(0);
        reply(&mut page, &asked, text(""));
        assert_eq!(page.notices(), [Notice::Interrupt]);
        page.expire(sent);
        assert_eq!(page.notices(), [], "once");
    }

    #[test]
    fn ctrl_c_in_a_page_that_does_not_answer_is_the_apps() {
        let (mut page, told) = page();
        told_of(&told);
        let sent = page.interrupt().unwrap();
        let asked = told_of(&told).remove(0);
        page.expire(sent);
        assert_eq!(page.notices(), [Notice::Interrupt]);
        // Its answer comes too late to copy anything.
        reply(&mut page, &asked, text("late"));
        assert_eq!(page.notices(), []);
        // Nor is there anyone to ask before there is a page.
        let (line, _told) = Line::new();
        let mut early = Page::new(line, "", false);
        assert_eq!(early.interrupt(), None);
        assert_eq!(early.notices(), [Notice::Interrupt]);
    }

    #[test]
    fn cutting_copies_then_deletes_and_nothing_selected_is_the_pages_key() {
        let (mut page, told) = page();
        told_of(&told);
        page.copy("x", ctrl(), true);
        let asked = told_of(&told).remove(0);
        reply(&mut page, &asked, text("cut"));
        assert_eq!(page.notices(), [Notice::Copy("cut".into())]);
        assert_eq!(told_of(&told)[0]["params"]["code"], "KeyX");
        page.copy("c", ctrl(), false);
        let asked = told_of(&told).remove(0);
        reply(&mut page, &asked, text(""));
        assert_eq!(page.notices(), []);
        assert_eq!(told_of(&told)[0]["params"]["code"], "KeyC");
    }

    #[test]
    fn the_blank_page_is_nowhere_to_go_back_to() {
        let (mut page, told) = page();
        event(
            &mut page,
            "Page.frameStartedLoading",
            json!({ "frameId": "main" }),
        );
        event(
            &mut page,
            "Page.frameStoppedLoading",
            json!({ "frameId": "main" }),
        );
        page.notices();
        let asked = told_of(&told).pop().unwrap();
        assert_eq!(asked["method"], "Page.getNavigationHistory");
        let entries = json!([
            { "id": 1, "url": "about:blank", "title": "" },
            { "id": 2, "url": "https://example.com/", "title": "Example" },
            { "id": 3, "url": "https://example.com/two", "title": "https://example.com/two" },
        ]);
        reply(
            &mut page,
            &asked,
            json!({ "currentIndex": 1, "entries": entries }),
        );
        let [Notice::State(state)] = &page.notices()[..] else {
            panic!("no state");
        };
        assert_eq!((&*state.title, state.loading), ("Example", false));
        assert!(!state.can_go_back && state.can_go_forward);
        page.go_back();
        assert!(told_of(&told).is_empty());
        page.go_forward();
        assert_eq!(told_of(&told)[0]["params"]["entryId"], 3);
    }

    fn picture(ack: i64, viewport: (f64, f64), bytes: usize) -> Frame {
        Frame {
            width: 10,
            height: 10,
            rgba: vec![0; 400],
            bytes,
            viewport,
            arrived: Instant::now(),
            acks: vec![ack],
        }
    }

    #[test]
    fn a_picture_is_acknowledged_once_drawn_and_one_of_another_size_at_once() {
        let (mut page, told) = page();
        page.set_size(PageSize {
            width: 10,
            height: 10,
            scale: 1.0,
        });
        told_of(&told);
        assert!(page.takes(&picture(1, (10.0, 10.0), 10)));
        assert!(told_of(&told).is_empty(), "not drawn yet");
        page.drawn();
        assert_eq!(told_of(&told)[0]["params"]["sessionId"], 1);
        assert!(!page.takes(&picture(2, (20.0, 10.0), 10)));
        assert_eq!(told_of(&told)[0]["params"]["sessionId"], 2);
    }

    #[test]
    fn a_page_like_a_video_comes_as_jpegs_until_it_is_still() {
        let (mut page, told) = page();
        page.set_size(PageSize {
            width: 10,
            height: 10,
            scale: 1.0,
        });
        for ack in 0..=i64::from(HEAVY_PICTURES) {
            assert!(!page.is_moving());
            assert!(page.takes(&picture(ack, (10.0, 10.0), 90)));
        }
        assert!(page.settle(), "it moved just now");
        assert_eq!(told_of(&told).pop().unwrap()["params"]["format"], "jpeg");
        page.last_picture = Instant::now().checked_sub(STILL);
        assert!(!page.settle());
        assert_eq!(told_of(&told).pop().unwrap()["params"]["format"], "png");
    }

    #[test]
    fn a_button_let_go_outside_comes_up_in_the_page_once() {
        let (mut page, told) = page();
        told_of(&told);
        let at = Point::new(Points(3.0), Points(4.0));
        page.pointer(
            at,
            Modifiers::default(),
            Pointer::Down(MouseButton::Left, 2),
        );
        page.let_go();
        page.let_go();
        let told = told_of(&told);
        assert_eq!(told.len(), 2);
        assert_eq!(told[1]["params"]["type"], "mouseReleased");
        assert_eq!(told[1]["params"]["clickCount"], 2);
    }
}
