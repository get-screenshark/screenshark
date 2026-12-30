<p align="center">
  <a href="https://getscreenshark.com"><img src="docs/banner.png" alt="ScreenShark: record your screen and get a polished video, from the command line or your AI agent" width="100%"></a>
</p>

<p align="center">
  <a href="https://getscreenshark.com"><b>Website</b></a> ·
  <a href="#features"><b>Features</b></a> ·
  <a href="#install"><b>Install</b></a> ·
  <a href="#quick-start"><b>Quick start</b></a> ·
  <a href="#use-it-with-your-ai-agent"><b>AI agents</b></a> ·
  <a href="docs/commands.md"><b>Commands</b></a> ·
  <a href="https://github.com/get-screenshark/screenshark/releases/latest"><b>Downloads</b></a>
</p>

<p align="center">
  <a href="https://github.com/get-screenshark/screenshark/releases/latest"><img src="https://img.shields.io/github/v/release/get-screenshark/screenshark?label=release&color=25D7FF&labelColor=18181A" alt="Latest release"></a>
  <a href="https://github.com/get-screenshark/screenshark/actions/workflows/ci.yml"><img src="https://img.shields.io/github/actions/workflow/status/get-screenshark/screenshark/ci.yml?branch=main&label=build&labelColor=18181A" alt="Build"></a>
  <img src="https://img.shields.io/badge/macOS%20·%20Windows%20·%20Linux-18181A" alt="macOS, Windows and Linux">
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-BSL%201.1-B2B2B2?labelColor=18181A" alt="License: BSL 1.1"></a>
</p>

`screenshark` records your screen and turns the recording into a video worth sharing. Run it
yourself, script it, or let Claude Code, Cursor, Codex or another AI agent film and edit the
demo for you.

No account is needed to record, edit or export, and your recordings stay on your computer
unless you share them.

## Features

| | |
|---|---|
| 🎯 **Automatic zooms** | Zooms in around your clicks and glides between them, with a smoothed cursor |
| ⏸️ **No dead time** | Agents pause the recording while they think and resume before they act; pause and resume it yourself too |
| ⏩ **Typing sped up** | Finds every stretch of typing and speeds it up, in one command |
| ✂️ **Edit by transcript** | Speech to text on your computer; delete words and the video is cut to match |
| 🤐 **Filler words and silences** | Cuts the ums and uhs, and shortens long pauses |
| 💬 **Captions** | Styled captions on the video, and an `.srt` file if you want one |
| 🎙️ **Clean audio** | Noise reduction and level voice, with no plugins |
| 🙈 **Blur and highlight** | Hide anything private, or dim everything but what matters |
| 🎨 **Finished look** | Backgrounds, padding, shadows, device frames, webcam overlay, text and keystrokes |
| 🎬 **Export** | MP4 up to 4K at 60 fps, or GIF |
| 🔗 **Share** | Upload and get a link anyone can watch (needs a ScreenShark account) |
| ↩️ **Safe to experiment** | Every edit can be undone; the original recording isn't changed |
| 🤖 **Built for AI agents** | An [MCP](https://modelcontextprotocol.io) server and a skill for Claude Code, Cursor, Codex and more |

## Install

**macOS and Linux**

```sh
curl -fsSL https://raw.githubusercontent.com/get-screenshark/screenshark/main/install.sh | sh
```

**Windows** (PowerShell)

```powershell
irm https://raw.githubusercontent.com/get-screenshark/screenshark/main/install.ps1 | iex
```

Then connect your AI agents, if you use any:

```sh
screenshark setup
```

Run the install command again to update. Nothing needs administrator rights.

### Download it yourself

Each [release](https://github.com/get-screenshark/screenshark/releases/latest) has these files,
with checksums in `SHA256SUMS`:

| System | File |
|---|---|
| macOS 15 or later, Apple silicon | `screenshark-cli-<version>-macos-arm64.tar.gz` |
| macOS 15 or later, Intel | `screenshark-cli-<version>-macos-x64.tar.gz` |
| Windows, 64-bit | `screenshark-cli-<version>-windows-x64.zip` |
| Linux, 64-bit (Ubuntu 24.04 or as new, with PipeWire) | `screenshark-cli-<version>-linux-x64.tar.gz` |

Unpack it anywhere and keep its files together. The program is called `screenshark-cli`;
`screenshark-cli setup` adds it to your PATH as `screenshark` and connects your agents.

### Permissions

- **macOS** asks for Screen Recording the first time. Allow it for the app you run
  `screenshark` from (your terminal, or the agent's app), then restart that app.
- **Linux** shows the desktop's sharing dialog, where you choose the display. It's remembered.
- **Windows** needs nothing.

## Quick start

```sh
screenshark list-sources                    # displays and windows you can record
screenshark start-recording --app Safari    # one app's window; leave --app out for the display
screenshark stop-recording                  # saves a project

screenshark auto-zoom                       # zooms around your clicks
screenshark transcribe                      # speech to text, on this computer
screenshark remove-filler-words             # cuts the ums and uhs
screenshark contact-sheet                   # the whole video at a glance, as one image

screenshark export                          # an MP4 (--format gif for a GIF)
```

Edits apply to the newest recording unless you add `--project <name>`. Each one is saved at
once, and `screenshark undo` takes back the last. A few more:

```sh
screenshark cut --start 4 --end 9.5                                  # remove 4s to 9.5s
screenshark set-speed --start 12 --end 20 --speed 3                  # hurry through a stretch
screenshark add-zoom --start 2 --end 5 --x 0.7 --y 0.3               # zoom in on a point
screenshark add-text --start 0 --end 3 --text "Meet the new editor"  # a title
screenshark add-mask --start 0 --end 8 --x 0.1 --y 0.1 --width 0.3 --height 0.1  # blur an area
```

Every command prints JSON, so it's easy to script. **[All commands and their options →](docs/commands.md)**

`transcribe` downloads a speech model the first time. `share` uploads the video to a
ScreenShark account and returns a link (`screenshark login` first).

## Use it with your AI agent

`screenshark setup` finds the agents on your computer, connects them to ScreenShark and
installs the skill. `screenshark agents` shows which are connected.

It knows **Claude Code, Claude Desktop, Cursor, VS Code (Copilot), Windsurf, Codex** and
**Gemini CLI**. Restart the agent, then ask:

> Record a 30-second demo of signing up on localhost:3000, zoom in on the form, and export it.

For Claude Code by hand:

```sh
claude mcp add --scope user screenshark -- screenshark mcp
```

For any other MCP client, add this to its settings:

```json
{
  "mcpServers": {
    "screenshark": { "command": "screenshark", "args": ["mcp"] }
  }
}
```

If the client can't find `screenshark`, use the full path that `screenshark agents` prints. The
skill is [`agent/skill/SKILL.md`](agent/skill/SKILL.md).

## Prefer an app?

The [ScreenShark app](https://getscreenshark.com) has a recording toolbar and a full visual
editor, built on this engine. Recordings made here open there too.

## Build from source

You need Rust (stable), CMake, and FFmpeg 8's libraries.

- **macOS:** `brew install ffmpeg@8 cmake`, then
  `export PKG_CONFIG_PATH="$(brew --prefix)/opt/ffmpeg@8/lib/pkgconfig"`.
- **Linux (Debian/Ubuntu):**
  `sudo apt install pkg-config clang cmake libpipewire-0.3-dev libavcodec-dev libavformat-dev libavutil-dev libavfilter-dev libavdevice-dev libswscale-dev libswresample-dev libwayland-dev libxkbcommon-dev`.
- **Windows:** a shared FFmpeg 8 build (for example from
  [BtbN/FFmpeg-Builds](https://github.com/BtbN/FFmpeg-Builds)), with `FFMPEG_DIR` pointing at it.

```sh
cargo build --release -p screenshark-agent
target/release/screenshark-cli setup
```

`packaging/package.sh` (macOS, Linux) and `packaging/package.ps1` (Windows) make the same
archives the releases have.

<details>
<summary><b>What's in this repository</b></summary>

| Folder | What |
|---|---|
| [`agent/`](agent) | `screenshark`: the command line, the MCP server and the agent skill ([`agent/skill/SKILL.md`](agent/skill/SKILL.md)) |
| [`core/core`](core/core) | The project model, motion and zoom simulation |
| [`core/render`](core/render) | The GPU compositor (wgpu, WGSL) |
| [`core/raster`](core/raster) | Fonts, images and CPU drawing |
| [`core/media`](core/media), [`core/media-ffmpeg`](core/media-ffmpeg) | Decoding, mixing, audio cleanup and export (FFmpeg) |
| [`core/capture`](core/capture) | Recording on any system: event logs, cursors, recovery, making projects |
| [`core/transcribe`](core/transcribe) | Speech recognition for captions (whisper.cpp; models download on first use) |
| [`core/project`](core/project) | Projects on disk: settings, export, sharing, previews |
| [`core/recorder`](core/recorder) | The background recorder the command line starts |
| [`macos/capture`](macos/capture) | Recording on macOS: ScreenCaptureKit, AVFoundation |
| [`windows/capture`](windows/capture) | Recording on Windows: Windows.Graphics.Capture, WASAPI, Media Foundation |
| [`linux/capture`](linux/capture) | Recording on Linux: the screen-cast portal and PipeWire |

</details>

Contributions are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md).

## License

ScreenShark is source-available under the [Business Source License 1.1](LICENSE),
© 2026 SPECTRALHELIX TECHNOLABS LLP. In short:

- ✅ Use it for free, at home or inside your company, and change it as you like.
- ✅ Publish and sell the videos you make with it, including for clients.
- ❌ Don't build it into, or offer it as, a product or service for others.
  [Ask us](https://getscreenshark.com) for a commercial license.
- 🕓 Each version becomes [Apache 2.0](https://www.apache.org/licenses/LICENSE-2.0) four years after it's published.

The [LICENSE](LICENSE) file is what counts. The downloads include FFmpeg under the LGPL; its
license and those of the other libraries are in their `licenses` folder. The ScreenShark name
and logo aren't covered by the license.
