//! ScreenShark projects without a window: where they live (`paths`), the settings (`prefs`),
//! frames drawn from them (`frames`), exporting (`export`), sharing with a link (`share`) and
//! the account it's shared with (`account`). The apps' editor and the command line
//! (`screenshark-cli`) both build on it; nothing here needs a UI toolkit.

pub mod account;
pub mod api;
pub mod clipboard;
pub mod export;
pub mod frames;
pub mod net;
pub mod paths;
pub mod prefs;
pub mod share;
pub mod thumbs;
pub mod toolbar_defaults;
