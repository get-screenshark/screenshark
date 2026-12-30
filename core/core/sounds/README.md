# Click sounds

Recordings of real mice, built into the app by `click_sounds.rs`. Each set has a press
(`down.wav`), a release (`up.wav`) and a quick press-and-release (`click.wav`), as 16-bit mono
WAV at 48 kHz.

| Set | Shown as | Source file |
|---|---|---|
| `mouse` | Mouse | `universfield-computer-mouse-click-352734.mp3` |
| `clicky` | Clicky mouse | `matthewvakaliuk73627-mouse-click-290204.mp3` |
| `magic-mouse` | Magic Mouse | `freesound_community-magic-mouse-71643.mp3` (the click at 5.09 s) |

The sources are from [Pixabay](https://pixabay.com/sound-effects/) (the names are uploader,
title, id) and are used under the
[Pixabay Content License](https://pixabay.com/service/license-summary/), not this repository's
license. That license doesn't allow distributing the sounds on their own.

How they were cut: each source was mixed to mono and resampled to 48 kHz. The press runs from
1.5 ms before its onset to the release's onset; the release runs to where it falls 50 dB below
its peak, at most 150 ms. Each part has a 0.5 ms fade in and an 8 ms fade out. All three sets
are levelled so their presses are equally loud, with no peak above 0.85.
