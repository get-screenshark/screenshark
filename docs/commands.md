# Commands

Every tool, as a command and as an MCP tool (there with `_` for `-`). `screenshark help <command>`
shows the same from the version you have.

- **Times** are seconds of the edited video; **positions** are 0…1 of the screen, from the top left.
- **`--project`** takes a path or a name. Left out, it's the newest recording.
- **Arguments as JSON** work too: `screenshark add-zoom --json '{"start": 2, "end": 5}'`.
- **Output** is JSON. Every edit is saved at once, and `undo` reverts the last one.

## Record

### `list-sources`

What can be recorded: the displays and the open windows (with ids, app names, titles and positions).

### `start-recording`

Start recording the screen: a display (the main one by default), part of it, or one app's window. Returns once it's recording. Then do what should be recorded, and call stop_recording. For a browser, first close its automation banner ("started debugging this browser" / "controlled by automated software") and bring the tab you will drive to the front. For a single browser tab, default to area = just the page content (no address bar, tabs or toolbar); include the address bar only if the user asks. Pause while you think or wait; resume right before acting.

| Argument | Type | |
|---|---|---|
| `--app` | string | Record this app's front window (part of its name, like "Chrome"). |
| `--area` | object | Part of the display: {x, y, width, height} as fractions 0…1. |
| `--countdown` | number | Seconds of countdown first (default 0). |
| `--display` | number | A display id (list_sources). |
| `--title` | string | With app: the window whose title contains this. |
| `--window` | number | A window id (list_sources). |

### `stop-recording`

Stop recording and save it as a project. Returns the project's path, ready for the editing tools.

### `pause-recording`

Pause the recording (resume_recording carries on). Pause whenever you are thinking, planning or doing nothing on screen, and while closing a browser's automation banner, so the video has no dead time.

### `resume-recording`

Resume a paused recording.

### `cancel-recording`

Stop recording and throw it away.

### `recording-status`

Whether the app is recording (or getting ready, or paused).

## Projects

### `list-projects`

List ScreenShark recordings (projects), newest first, with their names, paths and lengths.

| Argument | Type | |
|---|---|---|
| `--limit` | number | At most this many (default 20). |

### `inspect-project`

Everything about a project: its length, clips (cuts and speed), zooms, text, masks, transcript state, style, and what happened in the recording (clicks with times and positions, typing). Start here before editing. All times are output seconds of the edited video.

### `get-project`

The project's raw project.json (times in it are SOURCE seconds of the recording, not output seconds). Use with update_project for edits no other tool covers.

### `update-project`

Merge a JSON patch into project.json (RFC 7396 merge patch: objects merge, null deletes, arrays replace). Times in project.json are SOURCE seconds. Validated before saving.

| Argument | Type | |
|---|---|---|
| `--patch` | object | The merge patch. **Required.** |

### `undo`

Undo the last change a tool saved to the project (repeatable).

## Look at an edit

### `render-frame`

Render one frame of the edited video at a time, as a PNG (shown to you, and saved). Use it to check an edit.

| Argument | Type | |
|---|---|---|
| `--out` | string | Where to save the PNG (default: a temporary file). |
| `--time` | number | Output seconds (default 0). |

### `contact-sheet`

Render evenly spaced frames of the edited video as one grid image (JPEG), to see the whole video at a glance. Returns each tile's time.

| Argument | Type | |
|---|---|---|
| `--columns` | number | Frames per row (default 4). |
| `--count` | number | How many frames (default 12, at most 48). |
| `--end` | number | Output seconds (default: the end). |
| `--out` | string | Where to save the JPEG (default: a temporary file). |
| `--start` | number | Output seconds (default 0). |

## Cut and speed

### `cut`

Remove a stretch of the video, start to end (output seconds).

| Argument | Type | |
|---|---|---|
| `--end` | number | Output seconds. **Required.** |
| `--start` | number | Output seconds. **Required.** |

### `trim`

Keep only start to end (output seconds): everything before and after goes.

| Argument | Type | |
|---|---|---|
| `--end` | number | Output seconds (default: the end). |
| `--start` | number | Output seconds (default 0). |

### `set-speed`

Play start to end (output seconds) at a speed: 2 is twice as fast, 0.5 half. Omit start and end for the whole video.

| Argument | Type | |
|---|---|---|
| `--end` | number | Output seconds. |
| `--speed` | number | 0.25 to 16. **Required.** |
| `--start` | number | Output seconds. |

### `speed-up-typing`

Speed up every stretch of typing in the recording.

| Argument | Type | |
|---|---|---|
| `--speed` | number | Speed (default 3). |

### `reset-cuts`

Undo every cut and speed change: the whole recording, at normal speed.

## Speech

### `transcribe`

Recognize the recording's speech (on this computer; downloads the speech model the first time). Makes the transcript that captions, get_transcript, delete_words, remove_filler_words and tighten_pauses use. Can take a while.

### `get-transcript`

The transcript: every word with its id and output time (null when cut), and whether it's deleted (cut from the video) or hidden (left out of captions).

### `delete-words`

Cut words from the video by their ids (from get_transcript): their part of the video goes.

| Argument | Type | |
|---|---|---|
| `--ids` | array | Word ids. **Required.** |

### `remove-filler-words`

Cut filler words (um, uh, …) from the video. Needs a transcript.

### `tighten-pauses`

Shorten long silences between words. Needs a transcript.

## Zooms, text and masks

### `auto-zoom`

Replace the automatic zooms with new ones around the recording's clicks (the zooms you added stay).

### `add-zoom`

Zoom in from start to end (output seconds). Give x and y (0…1 of the screen) to zoom on that point, or leave them out to follow the cursor.

| Argument | Type | |
|---|---|---|
| `--end` | number | Output seconds. **Required.** |
| `--instant` | boolean | Snap in and out instead of animating. |
| `--loupe` | boolean | A round magnifier instead of zooming the whole screen. |
| `--scale` | number | How far in: 1.25 to 4 (default 2). |
| `--start` | number | Output seconds. **Required.** |
| `--x` | number | Point to zoom on, 0…1 from the left. |
| `--y` | number | Point to zoom on, 0…1 from the top. |

### `add-text`

Show text over the video from start to end (output seconds).

| Argument | Type | |
|---|---|---|
| `--background` | boolean | A dark box behind it (default true). |
| `--color` | string | Hex colour (default #FFFFFF). |
| `--end` | number | Output seconds. **Required.** |
| `--size` | number | Height as a fraction of the video's (default 0.06). |
| `--start` | number | Output seconds. **Required.** |
| `--text` | string | The text. **Required.** |
| `--x` | number | Centre, 0…1 from the left (default 0.5). |
| `--y` | number | Centre, 0…1 from the top (default 0.12). |

### `add-mask`

Blur part of the screen (to hide something private), or highlight it (dim everything else), from start to end (output seconds). The area is x, y, width, height as fractions of the screen.

| Argument | Type | |
|---|---|---|
| `--end` | number | Output seconds. **Required.** |
| `--height` | number | 0…1. **Required.** |
| `--kind` | string | Default blur. |
| `--start` | number | Output seconds. **Required.** |
| `--width` | number | 0…1. **Required.** |
| `--x` | number | Left edge, 0…1. **Required.** |
| `--y` | number | Top edge, 0…1. **Required.** |

### `remove-items`

Remove zooms, text, masks, captions or clips by id (ids from inspect_project), or every item of a kind.

| Argument | Type | |
|---|---|---|
| `--all` | string | Remove every item of this kind instead. |
| `--ids` | array | Item ids. |

## Style

### `set-style`

Change the look: merge a JSON patch into the project's style (background, padding, cornerRadius, shadow, aspect, cursor, zoom, camera, captions, keystrokes, audio…). get_project or inspect_project shows the current style and its field names. aspect is one of auto, wide16x9, vertical9x16, square, classic4x3, portrait3x4, portrait4x5. For the background use set_background. Examples: {"padding":0.1}, {"aspect":"wide16x9"}, {"cursor":{"size":64}}, {"captions":{"isVisible":true}}.

| Argument | Type | |
|---|---|---|
| `--patch` | object | Merge patch for the style. **Required.** |

### `set-background`

Set what's behind the screen: a built-in wallpaper, a colour, a gradient, an image file, or the desktop picture. Give one of them.

| Argument | Type | |
|---|---|---|
| `--blur` | number | Blur the background, 0…1. |
| `--color` | string | A hex colour, like #1E293B. |
| `--desktop` | boolean | This computer's desktop picture. |
| `--gradient` | array | Two or more hex colours, top-left to bottom-right. |
| `--image` | string | An image file's path. |
| `--wallpaper` | string | A built-in wallpaper. |

## Finish

### `export`

Export the edited video as an MP4 or GIF file. Returns the file's path.

| Argument | Type | |
|---|---|---|
| `--captions` | boolean | Also write the captions as an .srt file. |
| `--format` | string | Default mp4. |
| `--fps` | number | Frames per second: 24, 30 or 60 (default 60; GIF 15). |
| `--out` | string | The file to write (default: the exports folder). |
| `--quality` | string | Default social. |
| `--resolution` | number | Height in pixels: 480, 720, 1080, 1440 or 2160 (default 1080; GIF 480). |

### `share`

Upload the edited video and get a public link anyone can watch (needs signing in: `screenshark login` once, or the app signed in). Returns the link.

| Argument | Type | |
|---|---|---|
| `--title` | string | The video's title (default: the project's name). |
