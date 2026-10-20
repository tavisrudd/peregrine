//! This module provides platform related functions.

#[cfg(all(
    any(unix, all(target_os = "wasi", target_vendor = "wasmer")),
    feature = "events"
))]
mod keyboard;
#[cfg(all(
    any(unix, all(target_os = "wasi", target_vendor = "wasmer")),
    feature = "events"
))]
pub use self::keyboard::supports_keyboard_enhancement;
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
mod wasix;
#[cfg(unix)]
pub(crate) use self::unix::{
    disable_raw_mode, enable_raw_mode, is_raw_mode_enabled, size, window_size,
};
#[cfg(all(target_os = "wasi", target_vendor = "wasmer"))]
pub(crate) use self::wasix::{
    adopt_size, disable_raw_mode, enable_raw_mode, is_raw_mode_enabled, size, window_size,
};
#[cfg(windows)]
#[cfg(feature = "events")]
pub use self::windows::supports_keyboard_enhancement;
#[cfg(all(windows, test))]
pub(crate) use self::windows::temp_screen_buffer;
#[cfg(windows)]
pub(crate) use self::windows::{
    clear, disable_raw_mode, enable_raw_mode, is_raw_mode_enabled, scroll_down, scroll_up,
    set_size, set_window_title, size, window_size,
};

#[cfg(windows)]
mod windows;

#[cfg(unix)]
pub mod file_descriptor;
#[cfg(unix)]
mod unix;
