# Changelog

## 0.1.0

The first release. Needs Native Shell 0.12.0 or later, which replaces a changing picture in place
([longbridge/nsh#8724](https://github.com/longbridge/nsh/pull/8724)).

- `TerminalWebView`: a live web page in a terminal app, drawn by the machine's own Chrome, Chromium, Edge or Brave.
- The terminal's mouse and keys go to the page; Ctrl+G gives the keyboard back to the app.
- Events for navigation, messages, focus and errors; methods for history, loading, scripts and messages.
- For Rust and TSX apps, on Linux and macOS.
