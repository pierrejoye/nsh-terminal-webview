//! The component in a terminal of the test's own, with a real browser: each
//! page is served by the test. They need Chrome, Chromium, Edge or Brave, and
//! say so where there is none.

use std::{
    io::{Read, Write},
    net::TcpListener,
    sync::{Arc, mpsc},
    time::{Duration, Instant},
};

use base64::Engine as _;
use nsh_core::{
    clipboard::{ClipboardBackend, MemoryClipboard},
    prelude::*,
};
use nsh_platform_tui::{
    App, AppOptions, AppView, Graphics, Input, MeasuredBackend, Modifiers, MouseButton, MouseInput,
    MouseKind, Root,
};
use nsh_terminal_webview::{
    PageState, TerminalWebView, TerminalWebViewApi, browser_available, terminal_web_view,
};
use ratatui_core::{
    backend::{Backend, TestBackend},
    terminal::Terminal,
};

/// Red, then the color its script says, telling the app what it hears.
const PAGE: &str = "<!doctype html><title>First</title>
<style>html { background: #f00; height: 3000px } body { margin: 0 }</style>
<a id=next href='/second' style='position: fixed; top: 0; left: 0; width: 80px; height: 32px'></a>
<input id=field style='position: fixed; top: 48px; left: 0; width: 120px; height: 16px'>
<script>
const tell = (what) => window.nsh.postMessage(what);
const color = (value) => document.documentElement.style.background = value;
addEventListener('mousedown', (e) => tell(`down ${e.isTrusted}`));
addEventListener('keydown', (e) => { if (e.key === 'b') color('#00f'); tell(`key ${e.key} ${e.code}`); });
addEventListener('wheel', () => color('#0f0'));
addEventListener('message', (e) => tell(`heard ${e.data}`));
document.querySelector('#field').addEventListener('input', (e) => tell(`field ${e.target.value}`));
document.querySelector('#field').addEventListener('blur', () => tell('left the field'));
</script>";

const SECOND: &str = "<!doctype html><title>Second</title><style>html { background: #ff0 }</style>";

const SELECTS: &str = "<!doctype html><title>Selects</title>
<style>body { margin: 0 } input { position: fixed; left: 0; top: 100px; width: 120px; height: 20px; border: 0 }</style>
<input value='in a field' onfocus='this.select()'>";

/// Hears nothing for five seconds after a click.
const BUSY: &str = "<!doctype html><title>Busy</title><script>
addEventListener('mousedown', () => {
  window.nsh.postMessage('busy');
  for (const end = Date.now() + 5000; Date.now() < end;);
});
</script>";

fn serve() -> String {
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let address = format!("http://{}", server.local_addr().unwrap());
    std::thread::spawn(move || {
        for mut stream in server.incoming().flatten() {
            std::thread::spawn(move || {
                let mut request = Vec::new();
                let mut chunk = [0; 4096];
                while !request.windows(4).any(|end| end == b"\r\n\r\n") {
                    match stream.read(&mut chunk) {
                        Ok(n) if n > 0 => request.extend_from_slice(&chunk[..n]),
                        _ => return,
                    }
                }
                let request = String::from_utf8_lossy(&request);
                let body = match request.split(' ').nth(1).unwrap_or_default() {
                    "/second" => SECOND,
                    "/selects" => SELECTS,
                    "/busy" => BUSY,
                    _ => PAGE,
                };
                let _ = write!(
                    stream,
                    "HTTP/1.1 200 OK\r\nContent-Type: text/html\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
            });
        }
    });
    address
}

/// A terminal that decodes the pictures it is sent, as kitty does.
struct Screen {
    view: AppView,
    clipboard: Arc<MemoryClipboard>,
    wake: mpsc::Receiver<()>,
    terminal: Terminal<MeasuredBackend<TestBackend>>,
    /// The middle pixel of the picture last given.
    color: Option<[u8; 3]>,
    pictures: usize,
}

impl Screen {
    fn new(address: String) -> Self {
        let (tx, wake) = mpsc::channel();
        let clipboard = Arc::new(MemoryClipboard::default());
        let mut options = AppOptions::default();
        options.clipboard = Some(clipboard.clone());
        options.wake = Some(Arc::new(move || {
            let _ = tx.send(());
        }));
        options.cache = nsh_engine::CacheOptions::off();
        options.capabilities.graphics = Graphics::KittyPlaceholders;
        let mut view = AppView::new(options);
        // Pictures go out with the Cells through this one.
        let backend = view.measure_backend(TestBackend::new(60, 16));
        let root = Root::new::<Shows>(move || ShowsProps {
            address: address.clone(),
        });
        view.load(App::Rust(root)).unwrap();
        Self {
            view,
            clipboard,
            wake,
            terminal: Terminal::new(backend).unwrap(),
            color: None,
            pictures: 0,
        }
    }

    /// Draws until `done`; fails with the text on screen when it never is.
    fn until(&mut self, what: &str, done: impl Fn(&Self, &str) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        loop {
            self.view.draw_terminal(&mut self.terminal).unwrap();
            let text = self.read();
            if done(self, &text) {
                return;
            }
            assert!(
                Instant::now() < deadline,
                "{what}: {:?}, {} pictures\n{text}",
                self.color,
                self.pictures
            );
            let _ = self.wake.recv_timeout(Duration::from_millis(10));
        }
    }

    fn until_text(&mut self, expected: &str) {
        self.until(expected, |_, text| text.contains(expected));
    }

    fn until_color(&mut self, expected: [u8; 3]) {
        self.until(&format!("{expected:?}"), |screen, _| {
            screen.color == Some(expected)
        });
    }

    /// Carries out the graphics commands in the Cells; the text on screen.
    fn read(&mut self) -> String {
        let buffer = self.terminal.backend().inner().buffer().clone();
        let mut plain = Vec::new();
        for y in 0..buffer.area.height {
            for x in 0..buffer.area.width {
                let cell = &buffer[(x, y)];
                if let Some((commands, symbol)) = cell.symbol().rsplit_once("\x1b\\") {
                    self.carry_out(commands);
                    let mut cell = cell.clone();
                    cell.set_symbol(symbol);
                    plain.push((x, y, cell));
                }
            }
        }
        let backend = self.terminal.backend_mut().inner_mut();
        backend
            .draw(plain.iter().map(|(x, y, c)| (*x, *y, c)))
            .unwrap();
        let mut text = String::new();
        for (at, cell) in backend.buffer().content.iter().enumerate() {
            if at > 0 && at % usize::from(buffer.area.width) == 0 {
                text.push('\n');
            }
            text.push(cell.symbol().chars().next().unwrap_or(' '));
        }
        text
    }

    fn carry_out(&mut self, commands: &str) {
        let mut data = String::new();
        for command in commands.split("\x1b\\") {
            let command = command.strip_prefix("\x1b_G").expect("a graphics command");
            let (head, part) = command.split_once(';').unwrap_or((command, ""));
            if head.starts_with("a=d") {
                continue;
            }
            if head.starts_with("a=T") {
                data.clear();
            }
            data.push_str(part);
            if head.ends_with("m=1") {
                continue;
            }
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(&data)
                .unwrap();
            let picture = image::load_from_memory(&bytes).unwrap().into_rgb8();
            let (width, height) = picture.dimensions();
            self.color = Some(picture.get_pixel(width / 2, height / 2).0);
            self.pictures += 1;
        }
    }

    fn press(&mut self, key: &str, ctrl: bool) {
        self.view.handle(Input::Key {
            key: key.to_owned(),
            modifiers: Modifiers {
                ctrl,
                ..Default::default()
            },
            release: false,
        });
    }

    fn mouse(&mut self, kind: MouseKind, column: u16, row: u16) {
        let mut mouse = MouseInput::default();
        (mouse.kind, mouse.column, mouse.row) = (kind, column, row);
        self.view.handle(Input::Mouse(mouse));
    }

    fn click(&mut self, column: u16, row: u16) {
        self.mouse(MouseKind::Down(MouseButton::Left), column, row);
        self.mouse(MouseKind::Up(MouseButton::Left), column, row);
    }
}

#[derive(Clone, PartialEq, Props)]
struct ShowsProps {
    address: String,
}

/// A page of 40 x 10 Cells above the last things it said, and the app's keys.
#[component]
fn Shows(props: ShowsProps) -> impl IntoElement {
    let log = signal(Vec::<String>::new());
    let page = component_ref::<TerminalWebView>();
    let api = move || page.api::<TerminalWebViewApi>().expect("the page is there");
    on_key("ctrl+p", move |_| api().post_message("hello".to_owned()));
    on_key("ctrl+b", move |_| api().go_back());
    let note = move |line: String| log.update(|log| log.push(line));
    view()
        .flex_1()
        .child(
            terminal_web_view()
                .src(props.address)
                .component_ref(&page)
                .on_navigate(move |at: &PageState| {
                    if !at.loading {
                        let (title, back, forward) = (&at.title, at.can_go_back, at.can_go_forward);
                        note(format!("at {title} {back} {forward}"));
                    }
                })
                .on_focus_change(move |focused: &bool| note(format!("keys {focused}")))
                .on_message(move |data: &SharedString| note(data.to_string()))
                .on_error(move |message: &SharedString| note(format!("error {message}")))
                .w(px(320.0))
                .h(px(160.0)),
        )
        .child(text(move || {
            let log = log.get();
            let last: Vec<_> = log.iter().rev().take(4).cloned().collect();
            last.join("\n")
        }))
}

fn has_browser() -> bool {
    let has = browser_available();
    if !has {
        eprintln!("skipped: this machine has no browser");
    }
    has
}

#[test]
fn a_page_shows_live_and_takes_the_input() {
    if !has_browser() {
        return;
    }
    let mut screen = Screen::new(serve());
    screen.until_text("at First false false");
    screen.until_color([255, 0, 0]);
    screen.click(20, 7);
    screen.until_text("down true");
    // The click gave it the keyboard.
    screen.until_text("keys true");
    screen.press("Tab", false);
    screen.until_text("key Tab Tab");
    screen.press("b", false);
    screen.until_color([0, 0, 255]);
    screen.mouse(MouseKind::Wheel { x: 0, y: 1 }, 20, 7);
    screen.until_color([0, 255, 0]);
    // A field: typed, cut and pasted.
    screen.click(5, 3);
    screen.press("h", false);
    screen.press("I", false);
    screen.until_text("field hI");
    screen.press("a", true);
    screen.press("x", true);
    screen.until("a cut", |screen, _| {
        screen.clipboard.text().as_deref() == Some("hI")
    });
    screen.press("v", true);
    screen.press("v", true);
    screen.until_text("field hIhI");
    // The keyboard goes back to the app.
    screen.press("g", true);
    screen.until_text("left the field");
    screen.until_text("keys false");
    screen.press("Tab", false);
    screen.until_text("keys true");
}

#[test]
fn the_app_moves_through_the_history() {
    if !has_browser() {
        return;
    }
    let mut screen = Screen::new(serve());
    screen.until_text("at First false false");
    screen.click(2, 0);
    screen.until_text("at Second true false");
    screen.until_color([255, 255, 0]);
    // The app's shortcuts with Ctrl work while the page has the keyboard.
    screen.press("b", true);
    screen.until_text("at First false true");
    screen.press("p", true);
    screen.until_text("heard hello");
}

#[test]
fn ctrl_c_copies_a_selection_and_does_not_quit() {
    if !has_browser() {
        return;
    }
    let mut screen = Screen::new(format!("{}/selects", serve()));
    screen.until_text("at Selects");
    screen.until_color([255, 255, 255]);
    screen.click(5, 6);
    screen.press("c", true);
    screen.until("the copy", |screen, _| {
        screen.clipboard.text().as_deref() == Some("in a field")
    });
    let copied = Instant::now();
    screen.until("a while", |_, _| {
        copied.elapsed() > Duration::from_millis(1200)
    });
    assert!(!screen.view.exit_requested());
}

#[test]
fn ctrl_c_quits_with_nothing_selected() {
    if !has_browser() {
        return;
    }
    let mut screen = Screen::new(format!("{}/selects", serve()));
    screen.until_text("at Selects");
    screen.click(30, 7);
    screen.press("c", true);
    screen.until("the end", |screen, _| screen.view.exit_requested());
    assert_eq!(screen.clipboard.text(), None);
}

#[test]
fn ctrl_c_quits_while_the_page_says_nothing() {
    if !has_browser() {
        return;
    }
    let mut screen = Screen::new(format!("{}/busy", serve()));
    screen.until_text("at Busy");
    screen.click(20, 5);
    screen.until_text("busy");
    let pressed = Instant::now();
    screen.press("c", true);
    screen.until("the end", |screen, _| screen.view.exit_requested());
    let waited = pressed.elapsed();
    assert!(waited > Duration::from_millis(900), "{waited:?}");
    assert!(waited < Duration::from_secs(3), "{waited:?}");
}
