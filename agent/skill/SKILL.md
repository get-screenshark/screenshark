---
name: screenshark
description: Record the screen, a window or a browser tab with ScreenShark and edit it into a polished demo video (cuts, zooms, captions, masks, export, share). Use whenever the user asks to record, screen-capture, film a demo or walkthrough, or edit/export a ScreenShark recording. Needs the screenshark MCP server.
---

# ScreenShark

ScreenShark records the screen and turns recordings into polished videos through the `screenshark` MCP tools (`mcp__screenshark__*`). Times are output seconds of the edited video; positions and areas are fractions 0…1 of the screen. Every edit is saved at once; `undo` reverts the last one.

## Rules for every recording

1. **No dead time.** Call `pause_recording` whenever you are about to think, plan, read tool output, wait on a slow tool, or otherwise not act on screen. Call `resume_recording` right before the next visible action. When in doubt, pause.
2. **Prepare the screen first.** Everything below happens *before* `start_recording`, or with the recording paused:
   - Close notifications, banners and popups that aren't part of the demo.
   - For a browser: close its automation banner (Chrome: "… started debugging this browser" / "Chrome is being controlled by automated test software"; similar bars in Edge, Brave, Arc, Firefox).
   - Bring the window and the tab you'll drive to the front. Browser automation often works in a background tab, and the recording only shows what's visible.
3. **A browser tab: record only its page content.** By default, set `area` to the page viewport (on Linux, which has no `area`, crop to it after recording). Leave out the address bar, tab strip, toolbar, bookmarks bar and side panels. Include the address bar (record from the top of the toolbar down) only when the user asks for it.
4. **Check before calling it done.** After `stop_recording`, look at a `contact_sheet` of the project. If it shows the wrong window or tab, record it again rather than handing over a broken video. Tell the user about anything private on screen (other tabs, emails, notifications) and offer `add_mask`.

## Recording a browser tab

`list_sources` says which `platform` ScreenShark is on. macOS and Windows record an `area` directly. Linux can't (the desktop's screen-sharing dialog picks what's recorded), so there you record the display and crop it afterwards.

### Prepare (every platform, before recording)

1. Bring the tab to the front. Use your browser tool's tab activation if it has one. Otherwise:
   - **macOS:** AppleScript can set `active tab index` on the Chrome window that holds the tab's URL.
   - **Windows / Linux:** click the tab, or press Ctrl+1…8 / Ctrl+Tab in the browser. If you can't, ask the user to click it.
2. Close the automation banner. It changes the page's size, so do this before measuring.
3. Keep the page at 100% zoom (Ctrl/Cmd+0).

### Measure the page area

Run this in the page. It gives the page's position as **fractions of the browser window**, which have no units, so they're right at any display scaling (Retina, Windows 125%/150%, HiDPI):

```js
(() => {
  const win = navigator.userAgent.includes('Windows');
  // Windows: outerWidth/outerHeight include invisible ~8px resize borders (left, right, bottom).
  const border = win ? Math.max(0, Math.min(8, (outerWidth - innerWidth) / 2)) : 0;
  const w = outerWidth - 2 * border, h = outerHeight - border;  // the visible window
  const side = w - innerWidth;                                   // a side panel or vertical tabs
  const top = outerHeight - border - innerHeight;                // tab strip + toolbar
  return { visible: document.visibilityState, title: document.title, side,
           page: { x: 0, y: top / h, w: innerWidth / w, h: innerHeight / h } };
})()
```

- `visible` must be `"visible"`. If it's `"hidden"`, the tab is in the background or in another window, so bring it to the front first.
- If `side` is more than a few pixels, a side panel or vertical tab strip is open. A screenshot shows which side: if it's on the left, set `page.x` to `side / (innerWidth + side)`.
- **With the address bar** (only when the user asks): move `page.y` up to just below the tab strip (its height from a screenshot, divided by the window height), and grow `page.h` by the same amount.

Then turn it into an area of the display with `list_sources`. Pick the browser window whose `title` contains the page's title (bounds `B`), and the display whose `bounds` contain it (bounds `D`). Both are in the same units, whatever the platform. If no window's title matches, the tab isn't on screen: automation tools sometimes drive a separate, hidden window, which reports `visible` and has `outerHeight` equal to `innerHeight`. Bring the tab into the user's visible browser window first.

```
area.x      = (B.x + page.x * B.width  - D.x) / D.width
area.y      = (B.y + page.y * B.height - D.y) / D.height
area.width  = page.w * B.width  / D.width
area.height = page.h * B.height / D.height
```

### Record

- **macOS, Windows:** `start_recording` with `area` and that display's `display` id.
- **Linux:** `area` isn't available. Either:
  - put the browser in full screen (F11). The page then fills the display: record the display, with no crop. This only works when the address bar isn't wanted.
  - or maximize the window, record the display, and after `stop_recording` crop to the page with `set_style` `{"crop": [[x, y], [w, h]]}` (fractions of the recording, top-left origin). Wayland hides window positions from pages (`screenX` is 0), so measure the crop from a `render_frame` of the recording rather than from the script.

  The first recording on Linux shows the desktop's sharing dialog, so tell the user to pick the display.

Then, on every platform:

1. Right after `start_recording`, `pause_recording` if you still need to think about the first step. Resume right before each action.
2. Drive the page (navigate, click, type, scroll). Give each result about 1–2 s on screen so viewers can see it.
3. `stop_recording`, then check `render_frame` at 0 s and a `contact_sheet`. If the edges show toolbar or desktop, or cut into the page, tighten with `set_style` `crop`, or record again with a corrected `area`.

Recording the window instead (`app: "Chrome"` plus `title`, on macOS and Windows) also works: crop it to `page` with `set_style` `{"crop": [[page.x, page.y], [page.w, page.h]]}`. If you can't run page JavaScript, measure the crop from a `render_frame`.

## Editing

Typical flow: `inspect_project` → edit → check with `render_frame` / `contact_sheet` → `export` or `share`.

- **Tighten:** `trim` the start and end; `cut` dead stretches; `set_speed` for slow waits; `speed_up_typing` for long typing.
- **Narration:** `transcribe` → `remove_filler_words`, `tighten_pauses`, `delete_words`.
- **Focus:** `auto_zoom` follows clicks and typing; `add_zoom` targets a specific moment or region.
- **Explain:** `add_text` for captions or titles.
- **Privacy:** `add_mask` over emails, tokens, other tabs and notifications.
- **Look:** `set_style`, `set_background`.
- Check every edit you're unsure of with `render_frame` at that time.
- **Share:** `share` uploads to the user's ScreenShark account. If it says they aren't signed in, run `screenshark login` (it opens their browser to sign in), or use `export` for a file instead.
