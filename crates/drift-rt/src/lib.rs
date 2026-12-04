#[cfg(windows)]
pub mod hidhide;
#[cfg(windows)]
pub mod pipeline;

#[cfg(not(windows))]
mod unsupported;
#[cfg(not(windows))]
pub use unsupported::{hidhide, pipeline};
