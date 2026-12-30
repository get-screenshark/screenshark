//! Receiving a screen cast from PipeWire: video frames as BGRA, and the pointer's position
//! and image from the stream's cursor metadata (so the cursor isn't baked into the video).

use std::os::fd::OwnedFd;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use screenshark_raster::Image;
use pipewire as pw;
use pw::spa;
use pw::spa::buffer::meta::{MetaCursor, MetaHeader};
use pw::spa::param::video::{VideoFormat, VideoInfoRaw};
use pw::spa::pod::{ChoiceValue, Object, Property, PropertyFlags, Value};
use pw::spa::utils::{Choice, ChoiceEnum, ChoiceFlags, Fraction, Id, Rectangle, SpaTypes};

use crate::CaptureError;

/// The largest cursor image accepted, in pixels per side (as GNOME offers).
const MAX_CURSOR: i32 = 384;

/// What the stream delivers, on the PipeWire thread.
pub trait ScreenSink: Send + 'static {
    /// A new video frame (tightly packed BGRA, opaque) captured at host time `host`.
    fn frame(&mut self, host: f64, image: Image);
    /// The pointer at `position` stream pixels; `image` with its hotspot when it changed.
    fn cursor(&mut self, host: f64, position: (i32, i32), image: Option<(Image, (i32, i32))>);
}

/// A running screen-cast stream; stops when dropped.
pub struct ScreenStream {
    quit: pw::channel::Sender<()>,
    thread: Option<JoinHandle<()>>,
    ended: Arc<AtomicBool>,
}

impl ScreenStream {
    /// Connects to PipeWire node `node` (through the portal's `fd`, if it gave one) and
    /// delivers to `sink`.
    pub fn start(fd: Option<OwnedFd>, node: u32, sink: impl ScreenSink) -> Result<Self, CaptureError> {
        let (quit, quit_rx) = pw::channel::channel::<()>();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel::<Result<(), String>>();
        let ended = Arc::new(AtomicBool::new(false));
        let flag = ended.clone();
        let thread = std::thread::Builder::new()
            .name("screen-cast".into())
            .spawn(move || {
                if let Err(e) = run(fd, node, sink, quit_rx, &ready_tx, &flag) {
                    let _ = ready_tx.send(Err(e.to_string()));
                }
            })
            .map_err(|e| CaptureError::Stream(e.to_string()))?;
        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                quit,
                thread: Some(thread),
                ended,
            }),
            Ok(Err(e)) => Err(CaptureError::Stream(e)),
            Err(_) => Err(CaptureError::Stream("the screen-cast thread ended".into())),
        }
    }

    /// Whether the desktop ended the cast (e.g. its "stop sharing" button) or the source went
    /// away.
    pub fn has_ended(&self) -> bool {
        self.ended.load(Ordering::Relaxed)
    }

    /// Stops the stream and waits for its thread.
    pub fn stop(mut self) {
        self.shutdown();
    }

    fn shutdown(&mut self) {
        let _ = self.quit.send(());
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl Drop for ScreenStream {
    fn drop(&mut self) {
        self.shutdown();
    }
}

struct State<S> {
    sink: S,
    format: VideoInfoRaw,
}

fn serialize(object: Object) -> Result<Vec<u8>, pw::Error> {
    Ok(spa::pod::serialize::PodSerializer::serialize(
        std::io::Cursor::new(Vec::new()),
        &Value::Object(object),
    )
    .map_err(|_| pw::Error::CreationFailed)?
    .0
    .into_inner())
}

/// The formats we take: 8-bit RGB with or without alpha, any size, up to 60 fps.
fn format_param() -> Object {
    spa::pod::object!(
        SpaTypes::ObjectParamFormat,
        spa::param::ParamType::EnumFormat,
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaType,
            Id,
            spa::param::format::MediaType::Video
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::MediaSubtype,
            Id,
            spa::param::format::MediaSubtype::Raw
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFormat,
            Choice,
            Enum,
            Id,
            VideoFormat::BGRx,
            VideoFormat::BGRx,
            VideoFormat::BGRA,
            VideoFormat::RGBx,
            VideoFormat::RGBA,
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoSize,
            Choice,
            Range,
            Rectangle,
            Rectangle {
                width: 1920,
                height: 1080
            },
            Rectangle {
                width: 1,
                height: 1
            },
            Rectangle {
                width: 8192,
                height: 8192
            }
        ),
        spa::pod::property!(
            spa::param::format::FormatProperties::VideoFramerate,
            Choice,
            Range,
            Fraction,
            Fraction { num: 60, denom: 1 },
            Fraction { num: 0, denom: 1 },
            Fraction { num: 60, denom: 1 }
        ),
    )
}

/// Asks for a metadata block of `meta_type` sized within `sizes` (default, min, max).
fn meta_param(meta_type: u32, sizes: (i32, i32, i32)) -> Object {
    let size = if sizes.1 == sizes.2 {
        Value::Int(sizes.0)
    } else {
        Value::Choice(ChoiceValue::Int(Choice(
            ChoiceFlags::empty(),
            ChoiceEnum::Range {
                default: sizes.0,
                min: sizes.1,
                max: sizes.2,
            },
        )))
    };
    Object {
        type_: SpaTypes::ObjectParamMeta.as_raw(),
        id: spa::param::ParamType::Meta.as_raw(),
        properties: vec![
            Property {
                key: spa::sys::SPA_PARAM_META_type,
                flags: PropertyFlags::empty(),
                value: Value::Id(Id(meta_type)),
            },
            Property {
                key: spa::sys::SPA_PARAM_META_size,
                flags: PropertyFlags::empty(),
                value: size,
            },
        ],
    }
}

/// Size of cursor metadata holding a `side × side` bitmap.
fn cursor_meta_size(side: i32) -> i32 {
    (std::mem::size_of::<spa::sys::spa_meta_cursor>()
        + std::mem::size_of::<spa::sys::spa_meta_bitmap>()) as i32
        + side * side * 4
}

/// Copies 32-bit pixels in `format` into tight BGRA, opaque where the format has no alpha.
fn to_bgra(
    src: &[u8],
    width: u32,
    height: u32,
    stride: usize,
    format: VideoFormat,
) -> Option<Image> {
    let row = width as usize * 4;
    if stride < row || src.len() < stride * (height as usize - 1) + row {
        return None;
    }
    let (swap, opaque) = match format {
        VideoFormat::BGRx => (false, true),
        VideoFormat::BGRA => (false, false),
        VideoFormat::RGBx => (true, true),
        VideoFormat::RGBA => (true, false),
        _ => return None,
    };
    let mut bytes = Vec::with_capacity(row * height as usize);
    for y in 0..height as usize {
        bytes.extend_from_slice(&src[y * stride..y * stride + row]);
    }
    for px in bytes.as_chunks_mut::<4>().0 {
        if swap {
            px.swap(0, 2);
        }
        if opaque {
            px[3] = 255;
        }
    }
    Some(Image {
        width,
        height,
        bytes,
    })
}

fn run<S: ScreenSink>(
    fd: Option<OwnedFd>,
    node: u32,
    sink: S,
    quit: pw::channel::Receiver<()>,
    ready: &std::sync::mpsc::Sender<Result<(), String>>,
    ended: &Arc<AtomicBool>,
) -> Result<(), pw::Error> {
    pw::init();
    let mainloop = pw::main_loop::MainLoopRc::new(None)?;
    let context = pw::context::ContextBox::new(mainloop.loop_(), None)?;
    let core = match fd {
        Some(fd) => context.connect_fd(fd, None)?,
        None => context.connect(None)?,
    };
    let stream = pw::stream::StreamBox::new(
        &core,
        "screenshark",
        pw::properties::properties! {
            *pw::keys::MEDIA_TYPE => "Video",
            *pw::keys::MEDIA_CATEGORY => "Capture",
            *pw::keys::MEDIA_ROLE => "Screen",
        },
    )?;

    let _listener = stream
        .add_local_listener_with_user_data(State {
            sink,
            format: VideoInfoRaw::default(),
        })
        .state_changed({
            let ended = ended.clone();
            move |_, _, old, new| {
                // Once it has streamed, losing the connection means the cast is over.
                let was_live = matches!(
                    old,
                    pw::stream::StreamState::Streaming | pw::stream::StreamState::Paused
                );
                if matches!(new, pw::stream::StreamState::Error(_))
                    || (was_live && matches!(new, pw::stream::StreamState::Unconnected))
                {
                    ended.store(true, Ordering::Relaxed);
                }
            }
        })
        .param_changed(|stream, state, id, param| {
            let Some(param) = param else { return };
            if id != spa::param::ParamType::Format.as_raw() {
                return;
            }
            if state.format.parse(param).is_err() {
                return;
            }
            // Now that the format is known, ask for timestamps and the cursor.
            let header = meta_param(spa::sys::SPA_META_Header, {
                let n = std::mem::size_of::<spa::sys::spa_meta_header>() as i32;
                (n, n, n)
            });
            let cursor = meta_param(
                spa::sys::SPA_META_Cursor,
                (
                    cursor_meta_size(64),
                    cursor_meta_size(1),
                    cursor_meta_size(MAX_CURSOR),
                ),
            );
            // Buffers in shared memory we can map (not GPU memory).
            let buffers = Object {
                type_: SpaTypes::ObjectParamBuffers.as_raw(),
                id: spa::param::ParamType::Buffers.as_raw(),
                properties: vec![Property {
                    key: spa::sys::SPA_PARAM_BUFFERS_dataType,
                    flags: PropertyFlags::empty(),
                    value: Value::Choice(ChoiceValue::Int(Choice(
                        ChoiceFlags::empty(),
                        ChoiceEnum::Flags {
                            default: (1 << spa::sys::SPA_DATA_MemFd)
                                | (1 << spa::sys::SPA_DATA_MemPtr),
                            flags: vec![],
                        },
                    ))),
                }],
            };
            let (Ok(header), Ok(cursor), Ok(buffers)) =
                (serialize(header), serialize(cursor), serialize(buffers))
            else {
                return;
            };
            let (Some(h), Some(c), Some(b)) = (
                spa::pod::Pod::from_bytes(&header),
                spa::pod::Pod::from_bytes(&cursor),
                spa::pod::Pod::from_bytes(&buffers),
            ) else {
                return;
            };
            let _ = stream.update_params(&mut [b, h, c]);
        })
        .process(|stream, state| {
            let Some(mut buffer) = stream.dequeue_buffer() else {
                return;
            };
            let now = screenshark_capture::now();
            // Header timestamps are on the monotonic clock; fall back to the arrival time.
            let host = buffer
                .find_meta::<MetaHeader>()
                .map(|h| h.pts() as f64 / 1e9)
                .filter(|t| (now - t).abs() < 1.0)
                .unwrap_or(now);

            if let Some(cursor) = buffer.find_meta::<MetaCursor>()
                && cursor.is_valid()
            {
                let image = cursor.bitmap().and_then(|b| {
                    let size = b.size();
                    let data = b.bitmap_data()?;
                    let image = to_bgra(
                        data,
                        size.width,
                        size.height,
                        b.stride().unsigned_abs() as usize,
                        b.format(),
                    )?;
                    let hot = cursor.hotspot();
                    Some((image, (hot.x, hot.y)))
                });
                let p = cursor.position();
                state.sink.cursor(host, (p.x, p.y), image);
            }

            let format = state.format;
            let size = format.size();
            let datas = buffer.datas_mut();
            let Some(data) = datas.first_mut() else {
                return;
            };
            let (offset, length, stride) = {
                let chunk = data.chunk();
                (
                    chunk.offset() as usize,
                    chunk.size() as usize,
                    chunk.stride(),
                )
            };
            // Cursor-only updates carry no picture.
            if length == 0 || size.width == 0 || size.height == 0 {
                return;
            }
            let stride = if stride > 0 {
                stride as usize
            } else {
                size.width as usize * 4
            };
            let Some(bytes) = data.data() else { return };
            let end = (offset + length).min(bytes.len());
            if let Some(image) = to_bgra(
                &bytes[offset.min(end)..end],
                size.width,
                size.height,
                stride,
                format.format(),
            ) {
                state.sink.frame(host, image);
            }
        })
        .register()?;

    let format = serialize(format_param())?;
    let mut params = [spa::pod::Pod::from_bytes(&format).ok_or(pw::Error::CreationFailed)?];
    // Not re-linked when the cast goes away: the session manager would pick another video
    // source (a camera) to record instead.
    stream.connect(
        spa::utils::Direction::Input,
        Some(node),
        pw::stream::StreamFlags::AUTOCONNECT
            | pw::stream::StreamFlags::MAP_BUFFERS
            | pw::stream::StreamFlags::DONT_RECONNECT,
        &mut params,
    )?;

    let main = mainloop.clone();
    let _quit = quit.attach(mainloop.loop_(), move |()| main.quit());
    let _ = ready.send(Ok(()));
    mainloop.run();
    Ok(())
}
