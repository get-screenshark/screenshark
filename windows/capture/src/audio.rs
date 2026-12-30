//! Recording audio through WASAPI: a microphone, everything the computer plays, or one app's
//! sound. The computer's sound is captured with process loopback (Windows 10 2004 and later)
//! leaving out this app's own process tree, so the app's cues and the editor's playback never
//! end up in a recording, as on the Mac; one app's sound is that app's process tree. Samples
//! go to an [`AudioWriter`](screenshark_capture::AudioWriter) as 48 kHz `f32`.

use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::thread::JoinHandle;

use screenshark_capture::now;
use screenshark_media::audio::SAMPLE_RATE;
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_BUFFERFLAGS_SILENT, AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
    AUDCLNT_STREAMFLAGS_EVENTCALLBACK, AUDCLNT_STREAMFLAGS_LOOPBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDIOCLIENT_ACTIVATION_PARAMS,
    AUDIOCLIENT_ACTIVATION_PARAMS_0, AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
    AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS, ActivateAudioInterfaceAsync, AudioSessionStateActive,
    DEVICE_STATE_ACTIVE, IActivateAudioInterfaceAsyncOperation,
    IActivateAudioInterfaceCompletionHandler, IActivateAudioInterfaceCompletionHandler_Impl,
    IAudioCaptureClient, IAudioClient, IAudioSessionControl2, IAudioSessionManager2, IMMDevice,
    IMMDeviceEnumerator, MMDeviceEnumerator, PROCESS_LOOPBACK_MODE,
    PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE,
    PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE, VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
    WAVEFORMATEX, eCapture, eConsole, eRender,
};
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PropVariantToStringAlloc};
use windows::Win32::System::Com::{BLOB, CLSCTX_ALL, CoCreateInstance, CoTaskMemFree, STGM_READ};
use windows::Win32::System::Threading::{
    CreateEventW, GetCurrentProcessId, WaitForMultipleObjects,
};
use windows::Win32::System::Variant::VT_BLOB;
use windows_core::{HSTRING, Interface, PCWSTR, implement};

use crate::CaptureError;

/// `WAVE_FORMAT_IEEE_FLOAT`.
const FLOAT: u16 = 3;
/// The shared-mode buffer asked for (100 ns units): 100 ms.
const BUFFER: i64 = 1_000_000;

/// A microphone.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Microphone {
    /// The endpoint id, to open it.
    pub id: String,
    pub name: String,
}

/// An app playing audio now (for recording only some apps' sound).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioApp {
    /// The process id playing it.
    pub id: String,
    pub name: String,
}

/// What to capture.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AudioSource {
    /// A microphone by endpoint id, or the default one.
    Microphone(Option<String>),
    /// Everything the computer plays, except this app.
    System,
    /// One app's sound, by process id.
    App(String),
    /// Several apps' sound mixed together (the Mac's "selected apps"), by process id: each
    /// process and its children.
    Apps(Vec<u32>),
}

/// An app that's running, whose sound can be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RunningApp {
    /// Its program file: stable across launches, unlike a process id.
    pub exe: std::path::PathBuf,
    pub name: String,
}

/// Apps with windows on screen or playing sound now, by name, as the Mac lists running apps.
pub fn running_apps() -> Vec<RunningApp> {
    let mut pids: Vec<u32> = crate::sources::windows().iter().map(|w| w.pid).collect();
    pids.extend(audio_apps().iter().filter_map(|a| a.id.parse::<u32>().ok()));
    let mut apps: Vec<RunningApp> = Vec::new();
    for pid in pids {
        let Some(exe) = crate::sources::process_path(pid) else {
            continue;
        };
        if apps.iter().any(|a| a.exe == exe) {
            continue;
        }
        let name = crate::sources::process_name(pid).unwrap_or_else(|| "App".into());
        apps.push(RunningApp { exe, name });
    }
    apps.sort_by_key(|a| a.name.to_lowercase());
    apps
}

/// The processes running `exe` whose parent isn't the same program: recording each with its
/// children covers every process of the app (a browser's audio process, say) once.
pub fn processes_of(exe: &std::path::Path) -> Vec<u32> {
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    let mut all: Vec<(u32, u32)> = Vec::new();
    // SAFETY: a snapshot walked with a sized entry, closed below.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return Vec::new();
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut ok = Process32FirstW(snap, &mut entry).is_ok();
        while ok {
            all.push((entry.th32ProcessID, entry.th32ParentProcessID));
            ok = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    let matching: Vec<(u32, u32)> = all
        .into_iter()
        .filter(|(pid, _)| crate::sources::process_path(*pid).as_deref() == Some(exe))
        .collect();
    matching
        .iter()
        .filter(|(_, parent)| !matching.iter().any(|(p, _)| p == parent))
        .map(|(pid, _)| *pid)
        .collect()
}

fn enumerator() -> windows_core::Result<IMMDeviceEnumerator> {
    crate::com_init();
    // SAFETY: a system COM class.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

/// A device's friendly name.
fn device_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: the property store and the string it gives are released here.
    unsafe {
        let store = device.OpenPropertyStore(STGM_READ).ok()?;
        let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
        let s = PropVariantToStringAlloc(&value).ok()?;
        let name = s.to_string().ok();
        CoTaskMemFree(Some(s.0 as *const _));
        name
    }
}

/// The microphones available now.
pub fn microphones() -> Vec<Microphone> {
    crate::on_mta(list_microphones)
}

fn list_microphones() -> Vec<Microphone> {
    let list = || -> windows_core::Result<Vec<Microphone>> {
        let e = enumerator()?;
        // SAFETY: COM calls on live objects; ids are freed after copying.
        unsafe {
            let devices = e.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
            let mut out = Vec::new();
            for i in 0..devices.GetCount()? {
                let device = devices.Item(i)?;
                let raw = device.GetId()?;
                let id = raw.to_string().unwrap_or_default();
                CoTaskMemFree(Some(raw.0 as *const _));
                let name = device_name(&device).unwrap_or_else(|| "Microphone".into());
                out.push(Microphone { id, name });
            }
            Ok(out)
        }
    };
    list().unwrap_or_default()
}

/// Apps playing audio now, by name (one entry per app).
pub fn audio_apps() -> Vec<AudioApp> {
    crate::on_mta(list_audio_apps)
}

fn list_audio_apps() -> Vec<AudioApp> {
    let list = || -> windows_core::Result<Vec<AudioApp>> {
        let e = enumerator()?;
        // SAFETY: COM calls on live objects.
        unsafe {
            let device = e.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let manager: IAudioSessionManager2 = device.Activate(CLSCTX_ALL, None)?;
            let sessions = manager.GetSessionEnumerator()?;
            let own = GetCurrentProcessId();
            let mut out: Vec<AudioApp> = Vec::new();
            for i in 0..sessions.GetCount()? {
                let Ok(control) = sessions.GetSession(i) else {
                    continue;
                };
                let Ok(control) = control.cast::<IAudioSessionControl2>() else {
                    continue;
                };
                if control.GetState().ok() != Some(AudioSessionStateActive) {
                    continue;
                }
                // Process 0 is the system's own sounds.
                let pid = control.GetProcessId().unwrap_or(0);
                if pid == 0 || pid == own {
                    continue;
                }
                let name =
                    crate::sources::process_name(pid).unwrap_or_else(|| format!("App {pid}"));
                if !out.iter().any(|a| a.name == name) {
                    out.push(AudioApp {
                        id: pid.to_string(),
                        name,
                    });
                }
            }
            Ok(out)
        }
    };
    list().unwrap_or_default()
}

/// Waits for an asynchronous activation.
#[implement(IActivateAudioInterfaceCompletionHandler)]
struct Activated(mpsc::SyncSender<()>);

impl IActivateAudioInterfaceCompletionHandler_Impl for Activated_Impl {
    fn ActivateCompleted(
        &self,
        _: windows_core::Ref<IActivateAudioInterfaceAsyncOperation>,
    ) -> windows_core::Result<()> {
        let _ = self.0.try_send(());
        Ok(())
    }
}

/// An audio client for one process tree's sound (or everything but it).
fn process_loopback(pid: u32, mode: PROCESS_LOOPBACK_MODE) -> windows_core::Result<IAudioClient> {
    let params = AUDIOCLIENT_ACTIVATION_PARAMS {
        ActivationType: AUDIOCLIENT_ACTIVATION_TYPE_PROCESS_LOOPBACK,
        Anonymous: AUDIOCLIENT_ACTIVATION_PARAMS_0 {
            ProcessLoopbackParams: AUDIOCLIENT_PROCESS_LOOPBACK_PARAMS {
                TargetProcessId: pid,
                ProcessLoopbackMode: mode,
            },
        },
    };
    // Never cleared: `PROPVARIANT`'s `Drop` would free the blob, which points at `params` on
    // the stack.
    let mut prop = std::mem::ManuallyDrop::new(PROPVARIANT::default());
    // SAFETY: a VT_BLOB variant pointing at `params`, which outlives the activation (it's
    // awaited below).
    unsafe {
        let inner = &mut *prop.Anonymous.Anonymous;
        inner.vt = VT_BLOB;
        inner.Anonymous.blob = BLOB {
            cbSize: std::mem::size_of::<AUDIOCLIENT_ACTIVATION_PARAMS>() as u32,
            pBlobData: &params as *const _ as *mut u8,
        };
    }
    let (tx, rx) = mpsc::sync_channel(1);
    let handler: IActivateAudioInterfaceCompletionHandler = Activated(tx).into();
    // SAFETY: the parameters stay alive until the operation completes.
    let operation = unsafe {
        ActivateAudioInterfaceAsync(
            VIRTUAL_AUDIO_DEVICE_PROCESS_LOOPBACK,
            &IAudioClient::IID,
            Some(&*prop),
            &handler,
        )?
    };
    rx.recv_timeout(std::time::Duration::from_secs(5))
        .map_err(|_| {
            windows_core::Error::from_hresult(windows_core::HRESULT(0x8000_000Au32 as i32))
        })?;
    let mut result = windows_core::HRESULT(0);
    let mut unknown = None;
    // SAFETY: out-pointers to locals.
    unsafe { operation.GetActivateResult(&mut result, &mut unknown)? };
    result.ok()?;
    unknown
        .ok_or_else(|| {
            windows_core::Error::from_hresult(windows_core::HRESULT(0x8000_4005u32 as i32))
        })?
        .cast()
}

/// 48 kHz `f32` with `channels` channels.
pub(crate) fn float_format(channels: u16) -> WAVEFORMATEX {
    WAVEFORMATEX {
        wFormatTag: FLOAT,
        nChannels: channels,
        nSamplesPerSec: SAMPLE_RATE,
        nAvgBytesPerSec: SAMPLE_RATE * u32::from(channels) * 4,
        nBlockAlign: channels * 4,
        wBitsPerSample: 32,
        cbSize: 0,
    }
}

/// A started capture client and its event.
struct Client {
    client: IAudioClient,
    capture: IAudioCaptureClient,
    event: HANDLE,
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: the client and event are ours.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

/// The clients capturing `source`: one, or one per app.
fn open(source: &AudioSource, channels: u16) -> windows_core::Result<Vec<Client>> {
    if let AudioSource::Apps(pids) = source {
        let clients: Vec<Client> = pids
            .iter()
            .filter_map(|pid| open_one(&AudioSource::App(pid.to_string()), channels).ok())
            .collect();
        if clients.is_empty() {
            return Err(windows_core::Error::new(
                windows_core::HRESULT(0x8007_0490u32 as i32),
                "none of the chosen apps is running",
            ));
        }
        return Ok(clients);
    }
    open_one(source, channels).map(|c| vec![c])
}

fn open_one(source: &AudioSource, channels: u16) -> windows_core::Result<Client> {
    let (client, loopback) = match source {
        AudioSource::Apps(_) => unreachable!("split into apps by `open`"),
        AudioSource::Microphone(id) => {
            let e = enumerator()?;
            // SAFETY: COM calls on live objects.
            let device = unsafe {
                match id {
                    Some(id) => e
                        .GetDevice(&HSTRING::from(id.as_str()))
                        .or_else(|_| e.GetDefaultAudioEndpoint(eCapture, eConsole))?,
                    None => e.GetDefaultAudioEndpoint(eCapture, eConsole)?,
                }
            };
            // SAFETY: as above.
            (
                unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None)? },
                false,
            )
        }
        AudioSource::System => {
            // SAFETY: no arguments.
            let own = unsafe { GetCurrentProcessId() };
            match process_loopback(own, PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE) {
                Ok(c) => (c, true),
                // Before Windows 10 2004: the default output's loopback (with our sounds).
                Err(_) => {
                    let e = enumerator()?;
                    // SAFETY: COM calls on live objects.
                    let device = unsafe { e.GetDefaultAudioEndpoint(eRender, eConsole)? };
                    (
                        unsafe { device.Activate::<IAudioClient>(CLSCTX_ALL, None)? },
                        true,
                    )
                }
            }
        }
        AudioSource::App(pid) => {
            let pid: u32 = pid.parse().map_err(|_| {
                windows_core::Error::from_hresult(windows_core::HRESULT(0x8007_0057u32 as i32))
            })?;
            (
                process_loopback(pid, PROCESS_LOOPBACK_MODE_INCLUDE_TARGET_PROCESS_TREE)?,
                true,
            )
        }
    };
    let format = float_format(channels);
    let mut flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
        | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
        | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
    if loopback {
        flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
    }
    // SAFETY: the format outlives the call; the event is closed with the client.
    unsafe {
        client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER, 0, &format, None)?;
        let event = CreateEventW(None, false, false, PCWSTR::null())?;
        let started = (|| -> windows_core::Result<IAudioCaptureClient> {
            client.SetEventHandle(event)?;
            let capture: IAudioCaptureClient = client.GetService()?;
            client.Start()?;
            Ok(capture)
        })();
        match started {
            Ok(capture) => Ok(Client {
                client,
                capture,
                event,
            }),
            Err(e) => {
                let _ = CloseHandle(event);
                Err(e)
            }
        }
    }
}

/// How long mixed audio waits for every app's packets of a moment (loopback delivers them in
/// ~10 ms periods; an app that's silent sends none, and counts as silence).
const MIX_LATENCY: f64 = 0.15;

/// Sums several apps' audio by capture time.
struct Mixer {
    channels: usize,
    /// Host time of the first frame in `buf`.
    base: Option<f64>,
    buf: std::collections::VecDeque<f32>,
}

impl Mixer {
    fn new(channels: usize) -> Self {
        Self {
            channels,
            base: None,
            buf: std::collections::VecDeque::new(),
        }
    }

    /// Adds samples captured at `host` (late ones, from before what's been sent on, are dropped).
    fn add(&mut self, host: f64, samples: &[f32]) {
        let ch = self.channels;
        let base = *self.base.get_or_insert(host);
        let offset = ((host - base) * f64::from(SAMPLE_RATE)).round() as i64;
        let skip = (-offset).max(0) as usize * ch;
        let start = offset.max(0) as usize * ch;
        let rest = samples.get(skip..).unwrap_or(&[]);
        if self.buf.len() < start + rest.len() {
            self.buf.resize(start + rest.len(), 0.0);
        }
        for (i, s) in rest.iter().enumerate() {
            self.buf[start + i] += s;
        }
    }

    /// Sends on everything captured before `until`.
    fn drain(&mut self, until: f64, out: &mut impl FnMut(f64, &[f32])) {
        let Some(base) = self.base else { return };
        let ch = self.channels;
        let frames = if until.is_finite() {
            (((until - base) * f64::from(SAMPLE_RATE)).floor().max(0.0) as usize)
                .min(self.buf.len() / ch)
        } else {
            self.buf.len() / ch
        };
        if frames == 0 {
            return;
        }
        let chunk: Vec<f32> = self
            .buf
            .drain(..frames * ch)
            .map(|s| s.clamp(-1.0, 1.0))
            .collect();
        out(base, &chunk);
        self.base = Some(base + frames as f64 / f64::from(SAMPLE_RATE));
    }
}

/// A running capture; stops when dropped.
pub struct AudioStream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    /// The latest peak level 0…1, for level meters.
    level: Arc<AtomicU32>,
}

impl AudioStream {
    /// Captures `source` as `channels` channels at 48 kHz and calls `on_samples` with each
    /// buffer (interleaved) and the host time of its first sample.
    pub fn start(
        source: AudioSource,
        channels: u32,
        mut on_samples: impl FnMut(f64, &[f32]) + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let stop = Arc::new(AtomicBool::new(false));
        let level = Arc::new(AtomicU32::new(0));
        let (ready_tx, ready_rx) = mpsc::channel::<Result<(), String>>();
        let (flag, meter) = (stop.clone(), level.clone());
        let ch = channels.clamp(1, 2) as u16;
        let thread = std::thread::Builder::new()
            .name("audio-capture".into())
            .spawn(move || {
                crate::com_init();
                let clients = match open(&source, ch) {
                    Ok(c) => {
                        let _ = ready_tx.send(Ok(()));
                        c
                    }
                    Err(e) => {
                        let _ = ready_tx.send(Err(e.message()));
                        return;
                    }
                };
                let events: Vec<HANDLE> = clients.iter().map(|c| c.event).collect();
                // Several apps are mixed on their capture times; one passes straight through.
                let mut mix = (clients.len() > 1).then(|| Mixer::new(usize::from(ch)));
                let mut samples: Vec<f32> = Vec::new();
                while !flag.load(Ordering::Relaxed) {
                    // SAFETY: our own events.
                    let woke = unsafe { WaitForMultipleObjects(&events, false, 100) };
                    if woke.0 >= WAIT_OBJECT_0.0 + events.len() as u32 {
                        if let Some(m) = &mut mix {
                            m.drain(now() - MIX_LATENCY, &mut on_samples);
                        }
                        continue;
                    }
                    for client in &clients {
                        loop {
                            // SAFETY: each buffer is copied, then released.
                            let packet = unsafe { client.capture.GetNextPacketSize() }.unwrap_or(0);
                            if packet == 0 {
                                break;
                            }
                            let mut data = std::ptr::null_mut();
                            let (mut frames, mut flags, mut qpc) = (0u32, 0u32, 0u64);
                            // SAFETY: out-pointers to locals.
                            if unsafe {
                                client.capture.GetBuffer(
                                    &mut data,
                                    &mut frames,
                                    &mut flags,
                                    None,
                                    Some(&mut qpc),
                                )
                            }
                            .is_err()
                            {
                                break;
                            }
                            let n = frames as usize * usize::from(ch);
                            samples.clear();
                            if flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0 || data.is_null() {
                                samples.resize(n, 0.0);
                            } else {
                                // SAFETY: the buffer holds `frames` frames of `ch` floats.
                                samples.extend_from_slice(unsafe {
                                    std::slice::from_raw_parts(data as *const f32, n)
                                });
                            }
                            // SAFETY: releases what GetBuffer gave.
                            let _ = unsafe { client.capture.ReleaseBuffer(frames) };
                            if samples.is_empty() {
                                continue;
                            }
                            // The packet's capture time, or about its own length ago.
                            let host = crate::qpc::host_from_100ns(qpc as i64)
                                .unwrap_or_else(|| now() - frames as f64 / f64::from(SAMPLE_RATE));
                            let peak = samples.iter().fold(0.0f32, |m, s| m.max(s.abs()));
                            meter.store(peak.min(1.0).to_bits(), Ordering::Relaxed);
                            match &mut mix {
                                Some(m) => m.add(host, &samples),
                                None => on_samples(host, &samples),
                            }
                        }
                    }
                    if let Some(m) = &mut mix {
                        m.drain(now() - MIX_LATENCY, &mut on_samples);
                    }
                }
                if let Some(m) = &mut mix {
                    m.drain(f64::INFINITY, &mut on_samples);
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                stop,
                thread: Some(thread),
                level,
            }),
            Ok(Err(e)) => {
                let _ = thread.join();
                Err(CaptureError::Stream(format!("audio: {e}")))
            }
            Err(_) => Err(CaptureError::Stream("the audio thread ended".into())),
        }
    }

    /// The latest peak level, 0…1.
    pub fn level(&self) -> f32 {
        f32::from_bits(self.level.load(Ordering::Relaxed))
    }

    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for AudioStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    /// Recording what the computer plays works even when nothing plays (it's then silent).
    #[test]
    fn system_audio_opens() {
        let got = Arc::new(Mutex::new(0usize));
        let g = got.clone();
        let stream = AudioStream::start(AudioSource::System, 2, move |_, s| {
            *g.lock().unwrap() += s.len();
        });
        // Machines without an output device can't loop anything back.
        let Ok(stream) = stream else { return };
        std::thread::sleep(std::time::Duration::from_millis(300));
        stream.stop();
    }

    /// Apps' audio adds up by capture time, early packets of one waiting for the other.
    #[test]
    fn mixes_by_time() {
        let mut m = Mixer::new(1);
        let rate = f64::from(SAMPLE_RATE);
        m.add(10.0, &[0.25; 480]);
        // The second app's packet starts 5 ms later.
        m.add(10.0 + 240.0 / rate, &[0.5; 480]);
        let mut out = Vec::new();
        m.drain(f64::INFINITY, &mut |host, s| out.push((host, s.to_vec())));
        let (host, s) = &out[0];
        assert_eq!(*host, 10.0);
        assert_eq!(s.len(), 720);
        assert_eq!((s[0], s[300], s[700]), (0.25, 0.75, 0.5));
        // Later audio continues where the drain left off.
        m.add(10.0 + 720.0 / rate, &[0.1; 48]);
        m.drain(f64::INFINITY, &mut |host, _| {
            assert!((host - (10.0 + 720.0 / rate)).abs() < 1e-9)
        });
    }

    /// Recording one app (here, this test's own process) activates through process loopback.
    #[test]
    fn app_audio_opens() {
        // SAFETY: no arguments.
        let own = unsafe { GetCurrentProcessId() };
        let stream = AudioStream::start(AudioSource::App(own.to_string()), 2, |_, _| {});
        let Ok(stream) = stream else { return };
        std::thread::sleep(std::time::Duration::from_millis(200));
        stream.stop();
    }

    #[test]
    fn lists_without_failing() {
        let _ = microphones();
        let _ = audio_apps();
    }
}
