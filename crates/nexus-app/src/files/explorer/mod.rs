//! The explorer (P3-04): the folders the owner's other devices share.
//!
//! Everything here works without a window, so it is tested as it runs:
//!
//! - [`state`]: where the person is, what is loaded, the open question,
//!   and what every answer changes. The window draws it and calls it.
//! - [`worker`]: calls to the devices, each on its own thread.
//! - [`queue`]: downloads and uploads, and the questions about them.
//! - [`devices`]: which devices may be called at all.
//! - [`listing`]: sorting, selection, which actions are possible.
//! - [`names`]: untrusted names made safe to look at.
//! - [`dates`], [`texts`]: the words.
//!
//! The screen is `crate::gui::explorer`.

pub mod dates;
pub mod devices;
pub mod listing;
pub mod names;
pub mod queue;
pub mod state;
#[cfg(test)]
mod state_tests;
pub mod texts;
pub mod worker;
