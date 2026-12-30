//! Playing audio through WASAPI: a stereo 48 kHz shared-mode stream on the default output,
//! filled by a callback (the editor's preview sound, the app's cues). Windows converts it to
//! the device's own format.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, IAudioClient,
    IAudioRenderClient, IMMDeviceEnumerator, MMDeviceEnumerator, eConsole, eRender,
};
use windows::Win32::System::Com::{CLSCTX_ALL, CoCreateInstance};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows_core::PCWSTR;

use crate::CaptureError;

/// Frames per fill, at most (as the Linux output's quantum).
const QUANTUM: usize = 1024;
/// The buffer asked for (100 ns units): 50 ms, so starting and stopping follow the transport.
const BUFFER: i64 = 500_000;

/// A running output; stops when dropped.
pub struct AudioOutput {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl AudioOutput {
    /// Starts playing: `make` runs on the audio thread and returns the function that fills
    /// each stereo interleaved buffer (they start silent). Made there, it may hold things that
    /// can't move between threads (decoders).
    pub fn start<F: FnMut(&mut [f32]) + 'static>(
        make: impl FnOnce() -> F + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("audio-output".into())
            .spawn(move || {
                crate::com_init();
                if let Err(e) = run(make(), &flag, &ready_tx) {
                    let _ = ready_tx.send(Err(e.message()));
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                thread: Some(thread),
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(CaptureError::Stream(format!("audio output: {e}")))
            }
            Err(_) => Err(CaptureError::Stream("the audio output thread ended".into())),
        }
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn run(
    fill: impl FnMut(&mut [f32]),
    stop: &AtomicBool,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> windows_core::Result<()> {
    let format = crate::audio::float_format(2);
    // SAFETY: COM calls on live objects; the event is closed below.
    unsafe {
        let enumerator: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
        let device = enumerator.GetDefaultAudioEndpoint(eRender, eConsole)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
        client.Initialize(
            AUDCLNT_SHAREMODE_SHARED,
            AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
            BUFFER,
            0,
            &format,
            None,
        )?;
        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        // Closed whether or not the stream got going.
        let result = play(&client, event, fill, stop, ready);
        let _ = client.Stop();
        let _ = CloseHandle(event);
        result
    }
}

/// Plays on `client` until `stop`, woken by `event`.
///
/// # Safety
/// `client` is initialized for event-driven shared-mode float stereo, and `event` is open.
unsafe fn play(
    client: &IAudioClient,
    event: HANDLE,
    mut fill: impl FnMut(&mut [f32]),
    stop: &AtomicBool,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> windows_core::Result<()> {
    // SAFETY: see the function's contract.
    unsafe {
        client.SetEventHandle(event)?;
        let render: IAudioRenderClient = client.GetService()?;
        let size = client.GetBufferSize()? as usize;
        let mut samples = Vec::with_capacity(QUANTUM * 2);
        // Prime the buffer with silence so the stream starts cleanly.
        if let Ok(data) = render.GetBuffer(size as u32) {
            std::ptr::write_bytes(data, 0, size * 8);
            let _ = render.ReleaseBuffer(size as u32, 0);
        }
        client.Start()?;
        let _ = ready.send(Ok(()));
        while !stop.load(Ordering::Relaxed) {
            if WaitForSingleObject(event, 100) != WAIT_OBJECT_0 {
                continue;
            }
            let padding = client.GetCurrentPadding().unwrap_or(size as u32) as usize;
            let frames = size.saturating_sub(padding).min(QUANTUM);
            if frames == 0 {
                continue;
            }
            samples.clear();
            samples.resize(frames * 2, 0.0f32);
            fill(&mut samples);
            let Ok(data) = render.GetBuffer(frames as u32) else {
                continue;
            };
            std::ptr::copy_nonoverlapping(samples.as_ptr(), data as *mut f32, frames * 2);
            let _ = render.ReleaseBuffer(frames as u32, 0);
        }
    }
    Ok(())
}
