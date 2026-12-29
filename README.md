# nsh-terminal-webview

A live web page as a component for [Native Shell](https://github.com/longbridge/nsh) apps in a terminal, packaged as an
nshm (an NSH module).

The sample app showing a YouTube live stream in Ghostty:

GIF recording

![A YouTube live webcam playing in the sample app, in a Ghostty window](docs/web-view-in-a-terminal.gif)

([The mp4 screen recording, to make justice of the fps](docs/web-view-in-a-terminal.mp4)).

The page is drawn by the Chrome, Chromium, Edge or Brave already on the machine, in a process of its own without a
window. The browser sends a picture each time the page changes, and an `image` shows it. The terminal's mouse and keys
go the other way, to the real page. The browser is driven over two pipes, so no port is open to other programs.

It uses Native Shell's public API only.

## Status

Not released yet. It builds and passes its tests with Native Shell 0.11.1, the newest release, but works fully only once
Native Shell replaces changing pictures in place, proposed in
[longbridge/nsh#8724](https://github.com/longbridge/nsh/pull/8724). Until then, a page that moves shows in half blocks
only, never sharp; see [Speed](#speed).

At the first Native Shell release with that change:

- `nsh-core` and the other Native Shell crates in `Cargo.toml`, now `"0.11.1"`, ask for that release;
- this section and the local override under [Speed](#speed) go;
- `v0.1.0` is tagged. There is no version tag before.

## Install

In an app's directory, with `nsh` 0.11.1 or later:

```sh
nsh add github:pierrejoye/nsh-terminal-webview
```

This takes the default branch while there is no version tag. After the first tag the same command takes the newest
version, and `nsh add github:pierrejoye/nsh-terminal-webview@v0.1.0` takes that one. Installing it into an app this way
has not been tried yet.

## Needs

- A terminal with the kitty graphics protocol and Unicode placeholders: kitty or Ghostty, not inside tmux. Others show
  the page in half blocks.
- Chrome, Chromium, Edge or Brave.
- Linux or macOS. On Windows it reports an error in place of the page.
- For speed, a Native Shell that replaces changing pictures in place; see [Speed](#speed).

## Use it

From Rust, add the crate to the app's `Cargo.toml` with the same Native Shell the app uses:

```toml
nsh-terminal-webview = { git = "https://github.com/pierrejoye/nsh-terminal-webview" }
```

```rust
use nsh_core::prelude::*;
use nsh_terminal_webview::{PageState, terminal_web_view};

#[component]
fn App() -> impl IntoElement {
    let title = signal(String::new());
    view()
        .flex_1()
        .child(text(move || title.get()))
        .child(
            terminal_web_view()
                .src("https://example.com")
                .on_navigate(move |at: &PageState| title.set(at.title.clone()))
                .flex_1(),
        )
}
```

An app with TSX adds it with `nsh add` ([Install](#install)) and imports `TerminalWebView` from `nsh-terminal-webview`.
This has not been tried.

It does not stand in for `<WebView>`: an app that runs on the desktop too picks one per target, by
`idiom() == Idiom::Terminal` in Rust or `platform.idiom === "terminal"` in TSX.

| Props | |
|---|---|
| `src` | the page's address; a new one loads |
| `browser` | the browser's program; empty finds one |
| `scale` | the page's pixels per point; 0 takes the terminal's |
| `quit_on_interrupt` | Ctrl+C with nothing selected quits the app (default) |

| Events | |
|---|---|
| `navigate` | the address, the title, loading, and whether there is a page behind or ahead |
| `message` | the page called `window.nsh.postMessage(data)` |
| `focus_change` | whether the page has the keyboard |
| `interrupt` | Ctrl+C with nothing selected in the page |
| `error` | no browser, the browser ended, or a page could not be loaded |

Methods of its ref: `go_back`, `go_forward`, `reload`, `load`, `inject_java_script`, `post_message`.

## Keys

| | |
|---|---|
| Click, or Tab to it | gives the page the keyboard |
| Ctrl+G | gives it back to the app |
| Ctrl+C | copies what is selected in the page. With nothing selected, or no answer from the page within a second, it is the app's: `interrupt`, then the app quits |
| Ctrl+X, Ctrl+V | cut and paste through the app's clipboard |
| everything else | the page's, unless the app has a shortcut for it |

The app's shortcuts come before the page, also those of a letter alone. An app that has such shortcuts should leave them
out while `focus_change` said `true`, or that letter cannot be typed in the page.

## Try it

```sh
cargo run --release --example live-page
cargo run --release --example live-page -- https://example.com
```

Alt+Left and Alt+Right move through the history, Ctrl+R loads the page again.

The example needs a Native Shell whose terminal host runs a Rust root without a development server. 0.11.1 does not do
that yet: use the override below.

## Speed

The component builds and passes its tests with Native Shell 0.11.1, but a page that moves is not usable without the
picture change: each new picture deletes the one before and starts as half blocks, so the sharp picture is never
reached. The change that replaces pictures in place is proposed in
[longbridge/nsh#8724](https://github.com/longbridge/nsh/pull/8724). The numbers below are from Native Shell's `main`, not
from the release.

The example's page, which moves all the time, in 100 x 40 Cells of 10 x 20 pixels; debug build with optimised
dependencies, Linux, Chrome 157, read by a program that answers as kitty for 8 seconds:

| Native Shell | Pictures a second | Pictures deleted | Half blocks written |
|---|---|---|---|
| `main`, 8d255c01c | 0 | 0 | 2,926,800 |
| with the picture change | 60 | 0 | 0 |

Until it is merged, point the build at a checkout that has it, in `.cargo/config.toml` (ignored by git here):

```toml
[patch.crates-io]
nsh-core = { path = "<checkout>/crates/nsh-core" }
nsh-engine = { path = "<checkout>/crates/nsh-engine" }
nsh-platform-tui = { path = "<checkout>/crates/nsh-platform-tui" }
nsh-tui-host = { path = "<checkout>/crates/nsh-tui-host" }
```

## Tests

`cargo test`. The unit tests need no browser: keys and pointer, decoding, the rule for Ctrl+C, history, pacing. Those in
`tests/browser.rs` start a real browser on pages they serve themselves, and say "skipped" where there is none.

## Releasing

For the maintainer of this repository. The version is set with the first change of the API after a release, not at the
end, as a new name is dated with it.

1. Set `version` in `Cargo.toml`.
2. Run `nsh compat record`, which writes `nsh-api/`, in a clone without the local override of [Speed](#speed).
3. Commit both, push, and wait for CI: `nsh compat check` compares the API with the last version tag.
4. Tag that commit and push the tag:

   ```sh
   git tag v0.1.0
   git push origin v0.1.0
   ```

A tag is never moved. Publishing to crates.io too is optional and for later: remove `publish = false` from `Cargo.toml`,
then `cargo publish`. From then on `nsh compat check` compares with crates.io, not with the tags.

## Differences from the in-tree version

The web view was first written inside Native Shell's terminal backend. As a component of its own:

- It is `TerminalWebView`, not `<WebView>`, with fewer events and methods: no `evaluate` with an answer, request
  headers, `sendInput` or HTML given as text.
- The app's shortcuts of a letter alone come before the page. In the tree the page had them.
- Ctrl+C with nothing selected quits through `quit()`; the key itself cannot be handed on, so an app reacts to
  `interrupt`.
- Text pasted by the terminal itself (Ctrl+Shift+V, the middle button) does not reach the page. Ctrl+V does.
- Pictures always go through the terminal inline, never through a file in shared memory, and are encoded once more on
  the way. Large pages that move all over will be slower.
- The `webview` capability and its list of allowed hosts do not apply: the page can go anywhere.
- One browser for each view, not one for all: more memory with several, and no shared cookies.
- The browser is chosen by the `browser` prop, not by an app option or an environment variable.
- The performance line does not count the page's pictures.

## Limits

- The pointer is exact to one Cell. Keys have no release of their own: each press is sent as down and up.
- Cookies last until the view goes. Downloads and links that open a new window do nothing.
- The list of a `<select>` is not drawn; the arrow keys choose from it.
- Page dialogs are answered at once and not shown.

## Not proven yet

- A real kitty or Ghostty window: a program that answers as kitty was used.
- macOS, Edge and Brave: only Linux with Chrome was run.
- Use from TSX.
- Speed for large pages that move all over, and over SSH.
- Drag selection in a page, and several views at once.

## Licence

Apache-2.0.
