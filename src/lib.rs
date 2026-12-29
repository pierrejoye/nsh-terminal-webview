//! A live web page as a Native Shell component for terminal apps.
//!
//! [`TerminalWebView`] shows a page drawn by the Chrome, Chromium, Edge or
//! Brave already on the machine: a process of its own without a window. The
//! browser sends a picture each time the page changes, which an `image`
//! shows; the terminal's mouse and keys go the other way, to the real page.
//! It is made of Native Shell's public API alone.
//!
//! ```no_run
//! use nsh_core::prelude::*;
//! use nsh_terminal_webview::terminal_web_view;
//!
//! #[component]
//! fn App() -> impl IntoElement {
//!     view().flex_1().child(
//!         terminal_web_view()
//!             .src("https://example.com")
//!             .flex_1(),
//!     )
//! }
//! ```

mod browser;
mod input;
mod page;

use std::{cell::RefCell, path::PathBuf, rc::Rc, sync::Arc};

use nsh_core::{
    element::{ImageSrc, desktop::quit},
    platform::Idiom,
    prelude::*,
};

use crate::{
    browser::{Browser, Incoming, Mailbox},
    input::Pointer,
    page::{Notice, Page, PageSize, SELECTED_WITHIN, STILL},
};

#[native_module("nsh-terminal-webview")]
fn native(registry: &mut Registry) {
    registry.register::<TerminalWebView>();
}

/// Whether this machine has a browser [`TerminalWebView`] can show pages
/// with.
pub fn browser_available() -> bool {
    browser::find().is_some()
}

/// Where a page is.
#[derive(Debug, Clone, Default, PartialEq, JsObject)]
pub struct PageState {
    /// The page's URL.
    pub url: String,
    /// Its title; empty while it loads.
    pub title: String,
    /// Still loading.
    pub loading: bool,
    /// `go_back` would do something.
    pub can_go_back: bool,
    /// `go_forward` would do something.
    pub can_go_forward: bool,
}

/// The props of [`TerminalWebView`].
#[derive(Clone, PartialEq, Props)]
pub struct TerminalWebViewProps {
    /// The page's address. A new one loads.
    #[prop(default)]
    pub src: Prop<SharedString>,
    /// The browser's program. Empty (default): the first of Chrome,
    /// Chromium, Edge and Brave found on the machine. Read when the browser
    /// starts.
    #[prop(default)]
    pub browser: Prop<SharedString>,
    /// The page's pixels per point. 0 (default): as many as the terminal
    /// has. Fewer make a large page faster, and less sharp.
    #[prop(default)]
    pub scale: Prop<f32>,
    /// Ctrl+C quits the app when nothing is selected in the page (default),
    /// as it does everywhere else in a terminal app. `false`: the app hears
    /// `interrupt` only.
    #[prop(default = true)]
    pub quit_on_interrupt: Prop<bool>,
}

/// The events of a [`TerminalWebView`].
#[derive(Debug, Clone, PartialEq, Event)]
pub enum TerminalWebViewEvent {
    /// The page went elsewhere, started or ended loading, or has a title.
    #[args(state)]
    Navigate(PageState),
    /// The page called `window.nsh.postMessage(data)`.
    #[args(data)]
    Message(SharedString),
    /// Whether the page has the keyboard. Native Shell gives a key to the
    /// app's own shortcuts first: an app with shortcuts of a letter alone
    /// leaves them out while this is `true`, or the page cannot be typed
    /// that letter.
    #[args(focused)]
    FocusChange(bool),
    /// There is no browser, it ended, or a page could not be loaded.
    #[args(message)]
    Error(SharedString),
    /// Ctrl+C with nothing selected in the page, or no answer from it within
    /// a second.
    Interrupt,
}

/// The browser and the page of a view.
struct Live {
    page: Page,
    /// Ends the browser with the view.
    _browser: Browser,
}

/// What the view's listeners share.
struct Shared {
    props: TerminalWebViewProps,
    cx: Scope<TerminalWebViewEvent>,
    mailbox: Arc<Mailbox>,
    live: RefCell<Option<Live>>,
    size: RefCell<Option<PageSize>>,
    picture: Signal<ImageSrc>,
    /// Why no page shows, for the box.
    trouble: Signal<String>,
}

impl Shared {
    /// Lets `act` tell the page something, then does what came of it.
    fn with<R>(&self, act: impl FnOnce(&mut Page) -> R) -> Option<R> {
        let (result, notices) = {
            let mut live = self.live.borrow_mut();
            let page = &mut live.as_mut()?.page;
            (act(page), page.notices())
        };
        // Outside the borrow: a listener may call the page's methods.
        for notice in notices {
            self.notice(notice);
        }
        Some(result)
    }

    fn notice(&self, notice: Notice) {
        match notice {
            Notice::State(state) => self.cx.emit(TerminalWebViewEvent::Navigate(state)),
            Notice::Message(data) => self.cx.emit(TerminalWebViewEvent::Message(data.into())),
            Notice::Error(message) => self.fail(message),
            Notice::Copy(text) => {
                // The clipboard takes it either way.
                drop(set_clipboard_text(text));
            }
            Notice::Interrupt => {
                self.cx.emit(TerminalWebViewEvent::Interrupt);
                if self.props.quit_on_interrupt.get_untracked() {
                    quit();
                }
            }
        }
    }

    fn fail(&self, message: String) {
        log::warn!("web view: {message}");
        if self.live.borrow().as_ref().is_none_or(|l| l.page.is_gone()) {
            self.trouble.set(message.clone());
        }
        self.cx.emit(TerminalWebViewEvent::Error(message.into()));
    }

    /// Starts the browser, in place of one that ended.
    fn start(&self) {
        self.live.take();
        self.trouble.set(String::new());
        let named = self.props.browser.get_untracked();
        let program = match named.is_empty() {
            true => browser::find(),
            false => Some(PathBuf::from(&*named)),
        };
        let Some(program) = program else {
            self.fail("needs Chrome, Chromium, Edge or Brave".to_owned());
            return;
        };
        match Browser::start(&program, self.mailbox.clone()) {
            Ok(browser) => {
                let src = self.props.src.get_untracked();
                let mut page = Page::new(browser.line.clone(), &src, untracked(dark));
                if let Some(size) = *self.size.borrow() {
                    page.set_size(size);
                }
                *self.live.borrow_mut() = Some(Live {
                    page,
                    _browser: browser,
                });
            }
            Err(e) => self.fail(format!(
                "the browser {} did not start: {e}",
                program.display()
            )),
        }
    }

    fn is_gone(&self) -> bool {
        self.live
            .borrow()
            .as_ref()
            .is_none_or(|live| live.page.is_gone())
    }

    fn load(&self, url: &str) {
        if self.is_gone() {
            self.start();
        }
        self.with(|page| page.load(url));
    }

    fn lay_out(&self, bounds: &Bounds<Points>) {
        let scale = match self.props.scale.get_untracked() {
            scale if scale > 0.0 => scale,
            _ => terminal_scale(),
        };
        let size = PageSize {
            width: bounds.size.width.0.round() as u32,
            height: bounds.size.height.0.round() as u32,
            scale: f64::from(scale.clamp(0.25, 4.0)),
        };
        *self.size.borrow_mut() = Some(size);
        self.with(|page| page.set_size(size));
    }

    fn key(self: &Rc<Self>, event: &KeyEvent) {
        let held = event.modifiers;
        let command = !held.alt && (held.ctrl || cfg!(target_os = "macos") && held.cmd);
        match &*event.key {
            "c" if held.ctrl && !held.alt && !held.shift && !held.cmd => self.interrupt(),
            "c" | "C" | "x" | "X" if command => {
                let cut = event.key.eq_ignore_ascii_case("x");
                self.with(|page| page.copy(&event.key, held, cut));
            }
            "v" | "V" if command => {
                let shared = self.clone();
                let (key, repeat) = (event.key.clone(), event.repeat);
                spawn(async move {
                    let text = clipboard_text().await;
                    shared.with(|page| match text.is_empty() {
                        true => page.key(&key, held, repeat),
                        false => page.type_text(&text),
                    });
                });
            }
            key => {
                self.with(|page| page.key(key, held, event.repeat));
            }
        }
    }

    fn interrupt(self: &Rc<Self>) {
        // With no page at all the key is the app's as well.
        let Some(asked) = self.with(Page::interrupt) else {
            self.notice(Notice::Interrupt);
            return;
        };
        if let Some(sent) = asked {
            let shared = self.clone();
            set_timeout(SELECTED_WITHIN, move || {
                shared.with(|page| page.expire(sent));
            });
        }
    }

    /// Shows a picture, or takes a message.
    fn heard(self: &Rc<Self>, incoming: Incoming) {
        let Incoming::Frame(frame) = incoming else {
            self.with(|page| page.heard(incoming));
            return;
        };
        let taken = self.with(|page| {
            let moved = page.is_moving();
            let taken = page.takes(&frame);
            (taken, !moved && page.is_moving())
        });
        let Some((taken, starts)) = taken else { return };
        if taken {
            self.picture
                .set(ImageSrc::rgba(frame.width, frame.height, frame.rgba));
        }
        if starts {
            self.settle();
        }
    }

    /// Looks again and again whether a page that moves is still.
    fn settle(self: &Rc<Self>) {
        let shared = self.clone();
        spawn(async move {
            loop {
                timer(STILL).await;
                if shared.with(Page::settle) != Some(true) {
                    return;
                }
            }
        });
    }
}

/// The terminal's pixels per point: those of a Cell, where the terminal tells
/// them, and as many as Native Shell takes for a Cell elsewhere.
fn terminal_scale() -> f32 {
    let cell = nsh_core::element::cell_size().filter(|_| idiom() == Idiom::Terminal);
    let Some(cell) = cell else {
        return pixel_ratio();
    };
    #[cfg(unix)]
    if let Ok(size) = crossterm::terminal::window_size()
        && size.width > 0
        && size.columns > 0
    {
        return f32::from(size.width) / f32::from(size.columns) / cell.width.0;
    }
    10.0 / cell.width.0
}

/// The methods of a [`TerminalWebView`]'s ref.
pub struct TerminalWebViewApi {
    shared: Rc<Shared>,
}

#[methods]
impl TerminalWebViewApi {
    /// The page before this one in the history.
    pub fn go_back(&self) {
        self.shared.with(|page| page.go_back());
    }

    /// The page after this one in the history.
    pub fn go_forward(&self) {
        self.shared.with(|page| page.go_forward());
    }

    /// Loads the page again; starts the browser again when it ended.
    pub fn reload(&self) {
        if self.shared.is_gone() {
            self.shared.start();
        } else {
            self.shared.with(|page| page.reload());
        }
    }

    /// Shows the page at `url`.
    pub fn load(&self, url: String) {
        self.shared.load(&url);
    }

    /// Runs `script` in the page.
    pub fn inject_java_script(&self, script: String) {
        self.shared.with(|page| page.run(&script));
    }

    /// Sends `data` to the page, a `message` event of its `window`.
    pub fn post_message(&self, data: String) {
        self.shared.with(|page| page.post(&data));
    }
}

/// A live web page in a terminal, drawn by the machine's own browser. Click
/// it or move to it with Tab to give it the keyboard, and take the keyboard
/// back with Ctrl+G. Ctrl+C copies what is selected in the page; with nothing
/// selected it is the app's, and quits. Give it a size with its style.
#[component(methods = TerminalWebViewApi)]
pub fn TerminalWebView(
    props: TerminalWebViewProps,
    cx: Scope<TerminalWebViewEvent>,
) -> impl IntoElement {
    let element = element_ref();
    let shared = Rc::new(Shared {
        props: props.clone(),
        cx,
        mailbox: Arc::default(),
        live: RefCell::default(),
        size: RefCell::default(),
        // Nothing, until the first picture comes.
        picture: signal(ImageSrc::rgba(1, 1, [0; 4])),
        trouble: signal(String::new()),
    });
    cx.methods(TerminalWebViewApi {
        shared: shared.clone(),
    });
    shared.start();

    let on = shared.clone();
    spawn(async move {
        loop {
            let incoming = on.mailbox.next().await;
            on.heard(incoming);
        }
    });
    let on = shared.clone();
    let loaded = RefCell::new(props.src.get_untracked());
    effect(move || {
        let src = on.props.src.get();
        if loaded.replace(src.clone()) != src {
            untracked(|| on.load(&src));
        }
    });
    let on = shared.clone();
    effect(move || {
        let dark = dark();
        untracked(|| on.with(|page| page.set_dark(dark)));
    });
    // The browser goes with the view, whoever still holds its ref.
    let on = shared.clone();
    cleanup(move || {
        on.live.take();
    });

    let (picture, trouble) = (shared.picture, shared.trouble);
    let on = |act: fn(&Rc<Shared>)| {
        let shared = shared.clone();
        move || act(&shared)
    };
    let pointer = |act: fn(&mut Page, &MouseEvent)| {
        let shared = shared.clone();
        move |event: &MouseEvent| {
            shared.with(|page| act(page, event));
        }
    };
    let (layout, keys, press, aux, wheel) = (
        shared.clone(),
        shared.clone(),
        shared.clone(),
        shared.clone(),
        shared.clone(),
    );
    view()
        .size_full()
        .element_ref(&element)
        .focusable(true)
        .capture_keys(KeyCapture::All)
        .on_layout(move |bounds: &Bounds<Points>| layout.lay_out(bounds))
        .on_focus(on(|shared| {
            shared.with(|page| page.set_focused(true));
            shared.cx.emit(TerminalWebViewEvent::FocusChange(true));
        }))
        .on_blur(on(|shared| {
            shared.with(|page| page.set_focused(false));
            shared.cx.emit(TerminalWebViewEvent::FocusChange(false));
        }))
        .on_key_down(move |event: &KeyEvent| {
            if &*event.key == "g" && event.modifiers.ctrl {
                element.blur();
            } else {
                keys.key(event);
            }
        })
        .on_press_down(move |event: &PressEvent| {
            let down = Pointer::Down(MouseButton::Left, event.clicks);
            press.with(|page| page.pointer(event.position, event.modifiers, down));
        })
        .on_mouse_up(pointer(|page, event| {
            if event.button == Some(MouseButton::Left) {
                let up = Pointer::Up(MouseButton::Left, page.clicks());
                page.pointer(event.position, event.modifiers, up);
            }
        }))
        .on_press_up(on(|shared| {
            shared.with(Page::let_go);
        }))
        .on_mouse_move(pointer(|page, event| {
            let held = Pointer::Move(event.pressed_button);
            page.pointer(event.position, event.modifiers, held);
        }))
        .on_aux_click(move |event: &AuxClickEvent| {
            let button = match event.button {
                AuxClickButton::Right => MouseButton::Right,
                AuxClickButton::Middle => MouseButton::Middle,
                _ => return,
            };
            aux.with(|page| {
                for action in [Pointer::Down(button, 1), Pointer::Up(button, 1)] {
                    page.pointer(event.position, event.modifiers, action);
                }
            });
        })
        .on_wheel(move |event: &WheelEvent| {
            let action = Pointer::Wheel(event.delta);
            wheel.with(|page| page.pointer(event.position, event.modifiers, action));
        })
        .child(
            image(move || picture.get())
                .size_full()
                .object_fit(ResizeMode::Stretch)
                .on_load_end(on(|shared| {
                    shared.with(Page::drawn);
                })),
        )
        .child(when(
            move || !trouble.get().is_empty(),
            move || {
                view()
                    .absolute()
                    .inset_0()
                    .items_center()
                    .justify_center()
                    .child(text(move || trouble.get()))
            },
        ))
}
