//! Foreign-language bindings (Swift, C#, Kotlin…) for the core, generated with UniFFI.
//!
//! The types here are plain records that mirror the core model; they are converted at the
//! boundary so the core stays free of binding concerns.

mod captions;
mod compositor;
mod edits;
mod export;
mod layout;
mod media;
mod motion;
mod scene;
mod types;

pub use captions::*;
pub use compositor::*;
pub use edits::*;
pub use export::*;
pub use layout::*;
pub use media::*;
pub use motion::*;
pub use scene::*;
pub use types::*;

uniffi::setup_scaffolding!();

/// Version of the core library.
#[uniffi::export]
pub fn core_version() -> String {
    env!("CARGO_PKG_VERSION").to_string()
}
