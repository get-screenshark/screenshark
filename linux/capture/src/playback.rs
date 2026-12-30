//! Playing audio through PipeWire: a stereo 48 kHz output stream filled by a callback (the
//! editor's preview sound).

use std::thread::JoinHandle;

use screenshark_media::audio::SAMPLE_RATE;
use pipewire as pw;
use pw::spa;

use crate::CaptureError;

/// A running output; stops when dropped.
pub struct AudioOutput {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
}

impl AudioOutput {
    /// Starts playing: `make` runs on the audio thread and returns the function that fills
    /// each stereo interleaved buffer (they start silent). Made there, it may hold things that
    /// can't move between threads (decoders).
    pub fn start<F: FnMut(&mut [f32]) + 'static>(
        make: impl FnOnce() -> F + Send + 'static,
    ) -> Result<Self, CaptureError> {
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let thread = std::thread::Builder::new()
            .name("audio-output".into())
            .spawn(move || {
                if let Err(e) = run(make(), quit_rx, &ready_tx) {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                quit,
                thread: Some(thread),
            }),
            Ok(Err(e)) => Err(CaptureError::Stream(format!("audio output: {e}"))),
            Err(_) => Err(CaptureError::Stream("the audio output thread ended".into())),
        }
    }
}

impl Drop for AudioOutput {
    fn drop(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Frames per buffer (matches `node.latency`).
const QUANTUM: usize = 1024;

/// Bytes per stereo `f32` frame.
const STRIDE: usize = 8;

fn run(
    mut fill: impl FnMut(&mut [f32]) + 'static,
    quit: pw::channel::Receiver<()>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextRc::new(&mainloop, None)?;
    let core = context.connect_rc(None)?;
    let props = pw::properties::properties! {
        *pw::keys::MEDIA_TYPE => "Audio",
        *pw::keys::MEDIA_CATEGORY => "Playback",
        *pw::keys::MEDIA_ROLE => "Movie",
        *pw::keys::APP_NAME => "ScreenShark",
        *pw::keys::NODE_NAME => "screenshark-preview",
        // Small buffers, so starting and stopping follow the transport closely.
        "node.latency" => "1024/48000",
    };
    let stream = pw::stream::StreamBox::new(&core, "screenshark-preview", props)?;
    let mut samples = Vec::new();
    let _listener = stream
        .add_local_listener()
        .process(move |stream, _: &mut ()| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let frames = {
                let Some(slice) = data.data() else { return };
                // At most a quantum: the buffers can be larger than what's asked for.
                let frames = (slice.len() / STRIDE).min(QUANTUM);
                samples.clear();
                samples.resize(frames * 2, 0.0f32);
                fill(&mut samples);
                for (dst, s) in slice.as_chunks_mut::<4>().0.iter_mut().zip(&samples) {
                    *dst = s.to_le_bytes();
                }
                frames
            };
            let chunk = data.chunk_mut();
            *chunk.offset_mut() = 0;
            *chunk.stride_mut() = STRIDE as _;
            *chunk.size_mut() = (STRIDE * frames) as _;
        })
        .register()?;

    let mut info = spa::param::audio::AudioInfoRaw::new();
    info.set_format(spa::param::audio::AudioFormat::F32LE);
    info.set_rate(SAMPLE_RATE);
    info.set_channels(2);
    let mut position = [0; spa::param::audio::MAX_CHANNELS];
    // SPA_AUDIO_CHANNEL_FL, _FR.
    position[0] = 3;
    position[1] = 4;
    info.set_position(position);
    let obj = spa::pod::Object {
        type_: spa::utils::SpaTypes::ObjectParamFormat.as_raw(),
        id: spa::param::ParamType::EnumFormat.as_raw(),
        properties: info.into(),
    };
    let bytes = spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &spa::pod::Value::Object(obj),
    )
    .map_err(|_| pw::Error::CreationFailed)?
    .0
    .into_inner();
    let mut params = [spa::pod::Pod::from_bytes(&bytes).ok_or(pw::Error::CreationFailed)?];
    stream.connect(
        spa::utils::Direction::Output,
        None,
        pw::stream::StreamFlags::AUTOCONNECT | pw::stream::StreamFlags::MAP_BUFFERS,
        &mut params,
    )?;
    let main = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| main.quit());
    let _ = ready.send(Ok(()));
    mainloop.run();
    Ok(())
}
