# Core

The cross-platform engine behind ScreenShark: project model, motion and zoom simulation,
rendering and export, written in Rust, used by the command line (`../agent`) and the Screen
Shark apps.

- `core` — the project model, motion and zoom simulation.
- `render` — the GPU compositor (wgpu, WGSL).
- `raster` — fonts, images and CPU drawing.
- `media`, `media-ffmpeg` — decoding, mixing, audio cleanup and export (FFmpeg).
- `capture` — platform-independent recording: event logs, cursors, recovery, project creation.
- `project` — projects on disk without a window: settings, export, sharing, preview frames,
  the account sign-in.
- `recorder` — the background recorder `screenshark-cli recorder` runs, so the command line
  records without the app.
- `transcribe` — speech recognition for captions and transcripts: Whisper (whisper.cpp, built
  with CMake), Metal on macOS. Models are downloaded on first use. To try it on a file:
  `cargo run --release -p screenshark-transcribe --example transcribe -- <audio>`.
- `ffi` — UniFFI bindings to the engine.

From the workspace root (`oss/`):

```sh
cargo test
```
