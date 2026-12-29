//! A web page shown live in a terminal that has the kitty graphics protocol
//! (kitty, Ghostty), by the Chrome, Chromium, Edge or Brave of the machine:
//!
//! ```sh
//! cargo run --release --example live-page
//! cargo run --release --example live-page -- https://example.com
//! ```
//!
//! Without an address it serves a page of its own, with motion, a form, a
//! link and a long list.

use std::{
    io::{self, BufRead, BufReader, Write},
    net::{TcpListener, TcpStream},
};

use nsh_core::prelude::*;
use nsh_platform_tui::{AppOptions, Root};
use nsh_terminal_webview::{PageState, TerminalWebView, TerminalWebViewApi, terminal_web_view};
use nsh_tui_host::Args;

fn main() -> io::Result<()> {
    let address = match std::env::args().nth(1) {
        Some(address) if address.contains("://") => address,
        Some(host) => format!("http://{host}"),
        None => serve()?,
    };
    let mut options = AppOptions::default();
    options.root = Some(Root::new::<LivePage>(move || LivePageProps {
        address: address.clone(),
    }));
    let mut args = Args::default();
    args.fps = true;
    nsh_tui_host::main_with_args(options, args)
}

#[derive(Clone, PartialEq, Props)]
struct LivePageProps {
    address: String,
}

#[component]
fn LivePage(props: LivePageProps) -> impl IntoElement {
    let title = signal(String::new());
    let said = signal(String::new());
    let page = component_ref::<TerminalWebView>();

    let tell = move |act: fn(&TerminalWebViewApi)| {
        if let Some(page) = page.api::<TerminalWebViewApi>() {
            act(&page);
        }
    };
    on_key("alt+left", move |_| tell(|page| page.go_back()));
    on_key("alt+right", move |_| tell(|page| page.go_forward()));
    on_key("ctrl+r", move |_| tell(|page| page.reload()));

    view()
        .flex_1()
        .child(text(move || title.get()))
        .child(
            terminal_web_view()
                .src(props.address)
                .component_ref(&page)
                .on_navigate(move |at: &PageState| {
                    let state = if at.loading { "loading" } else { &at.title };
                    title.set(format!("{state}  {}", at.url));
                })
                .on_message(move |data: &SharedString| said.set(format!("the page says: {data}")))
                .on_error(move |message: &SharedString| said.set(format!("error: {message}")))
                .flex_1(),
        )
        .child(text(move || said.get()))
        .child(text(
            "click or tab: keys to the page   ctrl+g: keys back   alt+left, alt+right: history   \
             ctrl+r: reload   ctrl+c: copy, or quit",
        ))
}

/// Serves the example's pages to this machine; the address of the first.
fn serve() -> io::Result<String> {
    let server = TcpListener::bind("127.0.0.1:0")?;
    let address = format!("http://{}", server.local_addr()?);
    std::thread::spawn(move || {
        for stream in server.incoming().flatten() {
            // A browser opens connections ahead that ask nothing yet.
            std::thread::spawn(move || answer(stream));
        }
    });
    Ok(address)
}

fn answer(stream: TcpStream) -> io::Result<()> {
    let mut lines = BufReader::new(&stream).lines();
    let request = lines.next().transpose()?.unwrap_or_default();
    for line in lines {
        if line?.is_empty() {
            break;
        }
    }
    let (status, body) = match request.split(' ').nth(1) {
        Some("/") => ("200 OK", include_str!("index.html")),
        Some("/second") => ("200 OK", include_str!("second.html")),
        _ => ("404 Not Found", ""),
    };
    write!(
        &stream,
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}
