# Helping with CutLoop

Bug reports, notes and code are all welcome.

## Run it from source

You need Rust 1.88 or newer and FFmpeg. On a Mac, get `ffmpeg-full` from Homebrew and put
`$(brew --prefix ffmpeg-full)/bin` on your `PATH`. The plain one can't draw captions.

```bash
cargo run            # opens CutLoop
cargo test           # every test, no accounts or internet needed
```

The dashboard is plain HTML, CSS and JavaScript in `assets/web`. In a debug build, refresh the page to see a change.

## Add or fix a note

The starter notes are Markdown files in `assets/library`. Write in plain words. If you use a number, say where it came from and when. A niche needs eight ideas and six name words, and `cargo test library` checks that for you.

## Before you open a pull request

- `cargo test` passes and `cargo clippy --all-targets` is quiet.
- New text in the app is something a ten-year-old could follow.
- Never commit `.env`, keys, videos, or anything from your own `vault/channels`.
- CutLoop must keep working with no account and no paid service.
