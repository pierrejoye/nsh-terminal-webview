//! The browser process behind a web view: found among the programs of the
//! machine, started without a window, and driven with the DevTools protocol
//! over two pipes of its own (`--remote-debugging-pipe`: JSON messages ended
//! by NUL), so no port is open that another program could reach.
//!
//! Two threads serve the pipes; the app's thread waits for neither. The
//! reading one also decodes each picture of the page and leaves the newest in
//! the [`Mailbox`].

use std::{
    collections::VecDeque,
    ffi::OsStr,
    future::poll_fn,
    io::{BufRead, BufReader, Write},
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    task::{Poll, Waker},
    time::Instant,
};

use base64::{Engine as _, engine::general_purpose::STANDARD};
use serde_json::{Value, json};

/// What the browser says, for the app's thread.
#[derive(Debug)]
pub(crate) enum Incoming {
    /// The answer to message `id`: its result, or the error's text.
    Reply {
        id: u64,
        result: Result<Value, String>,
    },
    /// An event of the page.
    Event { method: String, params: Value },
    /// The newest picture of the page.
    Frame(Frame),
    /// The browser ended.
    Gone,
}

/// The events passed on; the browser has many more.
const EVENTS: [&str; 7] = [
    "Inspector.targetCrashed",
    "Page.frameNavigated",
    "Page.frameStartedLoading",
    "Page.frameStoppedLoading",
    "Page.javascriptDialogOpening",
    "Page.navigatedWithinDocument",
    "Runtime.bindingCalled",
];

/// A decoded picture of the page, and what its page needs to know of it.
#[derive(Debug)]
pub(crate) struct Frame {
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) rgba: Vec<u8>,
    /// Its size as the browser sent it, in bytes.
    pub(crate) bytes: usize,
    /// The page's viewport it shows, in CSS pixels.
    pub(crate) viewport: (f64, f64),
    pub(crate) arrived: Instant,
    /// The numbers the browser waits to hear before it sends more: its own,
    /// and those of the pictures it took the place of.
    pub(crate) acks: Vec<i64>,
}

/// Where the reading thread leaves what the browser says.
#[derive(Default)]
pub(crate) struct Mailbox(Mutex<Mail>);

#[derive(Default)]
struct Mail {
    messages: VecDeque<Incoming>,
    /// The newest picture not taken yet.
    frame: Option<Frame>,
    waker: Option<Waker>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

impl Mailbox {
    fn put(&self, incoming: Incoming) {
        let mut mail = lock(&self.0);
        match incoming {
            Incoming::Frame(mut frame) => {
                // One not taken in time is dropped, the newest shows.
                if let Some(late) = mail.frame.take() {
                    frame.acks.splice(0..0, late.acks);
                }
                mail.frame = Some(frame);
            }
            other => mail.messages.push_back(other),
        }
        let waker = mail.waker.take();
        drop(mail);
        if let Some(waker) = waker {
            waker.wake();
        }
    }

    pub(crate) fn take(&self) -> Option<Incoming> {
        let mut mail = lock(&self.0);
        let message = mail.messages.pop_front();
        message.or_else(|| mail.frame.take().map(Incoming::Frame))
    }

    /// The next message: those of the page in their order, a picture when no
    /// other waits.
    pub(crate) async fn next(&self) -> Incoming {
        poll_fn(|cx| match self.take() {
            Some(incoming) => Poll::Ready(incoming),
            None => {
                lock(&self.0).waker = Some(cx.waker().clone());
                // One may have come in between.
                self.take().map_or(Poll::Pending, Poll::Ready)
            }
        })
        .await
    }
}

/// Sends messages to the browser.
#[derive(Clone)]
pub(crate) struct Line {
    out: mpsc::Sender<Vec<u8>>,
    next: Arc<AtomicU64>,
}

impl Line {
    pub(crate) fn new() -> (Self, mpsc::Receiver<Vec<u8>>) {
        let (out, messages) = mpsc::channel();
        let next = Arc::new(AtomicU64::new(1));
        (Self { out, next }, messages)
    }

    /// Sends `method` to the page attached as `session`, or to the browser
    /// itself; the number its answer will have.
    pub(crate) fn send(&self, session: Option<&str>, method: &str, params: Value) -> u64 {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let mut message = json!({ "id": id, "method": method, "params": params });
        if let Some(session) = session {
            message["sessionId"] = session.into();
        }
        let mut bytes = message.to_string().into_bytes();
        bytes.push(0);
        // Fails once the browser ended, which it reports itself.
        let _ = self.out.send(bytes);
        id
    }
}

/// A browser process; it ends with this, and what it stored goes too.
pub(crate) struct Browser {
    child: Child,
    /// Its data: cookies, caches.
    profile: PathBuf,
    pub(crate) line: Line,
}

impl Browser {
    /// Starts `program`. What it says goes to `mailbox`.
    pub(crate) fn start(program: &Path, mailbox: Arc<Mailbox>) -> std::io::Result<Self> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let profile = std::env::temp_dir().join(format!(
            "nsh-terminal-webview-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        #[cfg_attr(not(unix), allow(unused_mut))]
        let mut folder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut folder, 0o700);
        folder.create(&profile)?;
        let (child, mut input, output) = spawn(program, &profile).inspect_err(|_| {
            let _ = std::fs::remove_dir(&profile);
        })?;
        let (line, messages) = Line::new();
        let this = Self {
            child,
            profile,
            line,
        };
        // Both end with the browser, or with the last sender.
        std::thread::Builder::new()
            .name("webview-out".into())
            .spawn(move || {
                for message in messages {
                    if input.write_all(&message).is_err() {
                        break;
                    }
                }
            })?;
        std::thread::Builder::new()
            .name("webview-in".into())
            .spawn(move || {
                let mut output = BufReader::with_capacity(1 << 20, output);
                let mut message = Vec::new();
                loop {
                    message.clear();
                    match output.read_until(0, &mut message) {
                        Ok(n) if n > 0 => {}
                        _ => break,
                    }
                    message.pop_if(|last| *last == 0);
                    if let Some(incoming) = serde_json::from_slice(&message).ok().and_then(read) {
                        mailbox.put(incoming);
                    }
                }
                mailbox.put(Incoming::Gone);
            })?;
        Ok(this)
    }
}

impl Drop for Browser {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        // Its other processes end on their own, a moment later, and may
        // still write into the folder meanwhile, or make it again: under
        // another name they do not find it.
        let aside = self.profile.with_extension("ended");
        for _ in 0..20 {
            let _ = std::fs::rename(&self.profile, &aside);
            let _ = std::fs::remove_dir_all(&aside);
            std::thread::sleep(std::time::Duration::from_millis(5));
            if !self.profile.exists() && !aside.exists() {
                break;
            }
        }
    }
}

/// One message of the browser, if it matters here.
fn read(mut message: Value) -> Option<Incoming> {
    if let Some(id) = message["id"].as_u64() {
        let result = match message.get("error") {
            Some(error) => Err(error["message"].as_str().unwrap_or("failed").to_owned()),
            None => Ok(message["result"].take()),
        };
        return Some(Incoming::Reply { id, result });
    }
    let method = message["method"].as_str()?.to_owned();
    let mut params = message["params"].take();
    if method == "Page.screencastFrame" {
        return frame(&mut params);
    }
    EVENTS
        .contains(&&*method)
        .then_some(Incoming::Event { method, params })
}

/// A picture of the page. One that cannot be decoded is an empty one, which
/// is not shown: the browser still waits to hear of it.
fn frame(params: &mut Value) -> Option<Incoming> {
    let Value::String(data) = params["data"].take() else {
        return None;
    };
    let viewport = (
        params["metadata"]["deviceWidth"].as_f64()?,
        params["metadata"]["deviceHeight"].as_f64()?,
    );
    let ack = params["sessionId"].as_i64()?;
    let arrived = Instant::now();
    let (width, height, rgba) = decode(&data).unwrap_or_else(|e| {
        log::warn!("web view: a picture is not shown: {e}");
        (0, 0, Vec::new())
    });
    Some(Incoming::Frame(Frame {
        width,
        height,
        rgba,
        bytes: data.len() / 4 * 3,
        viewport,
        arrived,
        acks: vec![ack],
    }))
}

/// The pixels of the browser's PNG or JPEG, in base64.
fn decode(data: &str) -> Result<(u32, u32, Vec<u8>), String> {
    let encoded = STANDARD.decode(data).map_err(|e| e.to_string())?;
    let picture = image::load_from_memory(&encoded)
        .map_err(|e| e.to_string())?
        .into_rgba8();
    let (width, height) = picture.dimensions();
    Ok((width, height, picture.into_raw()))
}

type Pipes = (Child, std::process::ChildStdin, std::process::ChildStdout);

/// Starts `program` with its pipes as the descriptors 3 and 4 the protocol
/// uses: a shell hands it the ones it was given as its own input and output.
#[cfg(unix)]
fn spawn(program: &Path, profile: &Path) -> std::io::Result<Pipes> {
    let mut profile_flag = std::ffi::OsString::from("--user-data-dir=");
    profile_flag.push(profile);
    let mut child = Command::new("/bin/sh")
        .arg("-c")
        .arg(r#"exec "$0" "$@" 3<&0 4>&1 </dev/null >/dev/null"#)
        .arg(program)
        .args(FLAGS)
        .arg(profile_flag)
        .arg("about:blank")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    match (child.stdin.take(), child.stdout.take()) {
        (Some(input), Some(output)) => Ok((child, input, output)),
        _ => Err(std::io::Error::other("the browser has no pipes")),
    }
}

/// Windows hands descriptors to a child another way.
#[cfg(not(unix))]
fn spawn(_program: &Path, _profile: &Path) -> std::io::Result<Pipes> {
    let _ = (FLAGS, Command::new(""), Stdio::null());
    Err(std::io::ErrorKind::Unsupported.into())
}

/// The browser keeps its sandbox: where the system refuses it one, it does
/// not start and the web view reports that.
const FLAGS: [&str; 17] = [
    "--headless=new",
    "--remote-debugging-pipe",
    "--no-first-run",
    "--no-default-browser-check",
    "--disable-background-networking",
    "--disable-component-update",
    "--disable-default-apps",
    "--disable-extensions",
    "--disable-sync",
    "--disable-breakpad",
    // A page restored whole reports no load.
    "--disable-features=BackForwardCache,Translate",
    // It is on screen, whatever the browser thinks.
    "--disable-backgrounding-occluded-windows",
    "--disable-renderer-backgrounding",
    // New windows open nothing.
    "--block-new-web-contents",
    // Nothing of the person's own browser: neither its keychain nor data.
    "--password-store=basic",
    "--use-mock-keychain",
    "--window-size=800,600",
];

/// The browsers that can show pages, by the names they are installed under.
const NAMES: [&str; 8] = [
    "google-chrome-stable",
    "google-chrome",
    "chromium",
    "chromium-browser",
    "chrome",
    "microsoft-edge-stable",
    "microsoft-edge",
    "brave-browser",
];

/// The browser to use, `None` when the machine has none.
pub(crate) fn find() -> Option<PathBuf> {
    if !cfg!(unix) {
        return None;
    }
    #[cfg(target_os = "macos")]
    for app in [
        "Google Chrome",
        "Chromium",
        "Microsoft Edge",
        "Brave Browser",
    ] {
        let program = PathBuf::from(format!("/Applications/{app}.app/Contents/MacOS/{app}"));
        if program.is_file() {
            return Some(program);
        }
    }
    in_path(&std::env::var_os("PATH")?)
}

/// The first of [`NAMES`] in the folders of `path`.
fn in_path(path: &OsStr) -> Option<PathBuf> {
    let folders: Vec<PathBuf> = std::env::split_paths(path).collect();
    NAMES
        .iter()
        .flat_map(|name| folders.iter().map(move |folder| folder.join(name)))
        .find(|program| program.is_file())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// One pixel red over one pixel blue.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAACCAIAAAAW4yFwAAAADUlEQVR4nGP4zwAC/wEIAAH/2ZC7NQAAAABJRU5ErkJggg==";

    fn picture(data: &str, ack: i64) -> Value {
        json!({
            "method": "Page.screencastFrame",
            "sessionId": "page",
            "params": {
                "data": data,
                "metadata": { "deviceWidth": 1, "deviceHeight": 2 },
                "sessionId": ack,
            },
        })
    }

    #[test]
    fn a_picture_is_decoded_to_its_pixels() {
        let Some(Incoming::Frame(frame)) = read(picture(PNG, 7)) else {
            panic!("no picture");
        };
        assert_eq!((frame.width, frame.height), (1, 2));
        assert_eq!(frame.rgba, [255, 0, 0, 255, 0, 0, 255, 255]);
        assert_eq!(frame.viewport, (1.0, 2.0));
        assert_eq!(frame.acks, [7]);
        // A JPEG as well, which the browser sends of a page that moves.
        let mut jpeg = Vec::new();
        image::codecs::jpeg::JpegEncoder::new(&mut jpeg)
            .encode(&[200; 8 * 8 * 3], 8, 8, image::ExtendedColorType::Rgb8)
            .unwrap();
        let (width, height, rgba) = decode(&STANDARD.encode(&jpeg)).unwrap();
        assert_eq!((width, height, rgba.len()), (8, 8, 8 * 8 * 4));
    }

    #[test]
    fn a_broken_picture_is_still_acknowledged() {
        let Some(Incoming::Frame(frame)) = read(picture("AAAA", 3)) else {
            panic!("no picture");
        };
        assert_eq!((frame.width, frame.acks), (0, vec![3]));
    }

    #[test]
    fn the_newest_picture_waits_behind_the_messages() {
        let mailbox = Mailbox::default();
        mailbox.put(read(picture(PNG, 1)).unwrap());
        mailbox.put(read(picture(PNG, 2)).unwrap());
        mailbox.put(Incoming::Gone);
        assert!(matches!(mailbox.take(), Some(Incoming::Gone)));
        let Some(Incoming::Frame(frame)) = mailbox.take() else {
            panic!("no picture");
        };
        assert_eq!(frame.acks, [1, 2], "the browser counts the dropped one too");
        assert!(mailbox.take().is_none());
    }

    #[test]
    fn only_the_events_used_are_passed_on() {
        let event = |method: &str| json!({ "method": method, "params": { "frame": 1 } });
        assert!(matches!(
            read(event("Page.frameNavigated")),
            Some(Incoming::Event { params, .. }) if params["frame"] == 1
        ));
        assert!(read(event("Runtime.consoleAPICalled")).is_none());
        assert!(matches!(
            read(json!({ "id": 7, "error": { "message": "no" } })),
            Some(Incoming::Reply { id: 7, result: Err(message) }) if message == "no"
        ));
    }

    #[test]
    fn a_machine_without_a_browser_has_none() {
        assert_eq!(in_path(OsStr::new("/nonexistent")), None);
    }
}
