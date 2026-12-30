//! Recording, independent of the platform: the shared clock, input events, the cursor image
//! library, audio track writing, snapshots and crash recovery, and turning a finished
//! recording into a project, and the real-time video writer.
//! Platform crates (`capture-linux`, `capture-windows`) feed it from the system's capture APIs.

#![forbid(unsafe_code)]

pub mod audio_track;
pub mod clock;
pub mod cursors;
pub mod events;
pub mod folder;
pub mod project;
pub mod writer;

pub use audio_track::AudioWriter;
pub use clock::{RecordingClock, now};
pub use cursors::CursorLibrary;
pub use events::EventLog;
pub use folder::{PARTIAL_FILE, RecordingFolder, RecoveryError, recover, unfinished};
pub use project::{QUIET_MICROPHONE, create_project, package_base_name};
pub use writer::{VideoWriter, Written};
