//! Patchbay.app views and components. Talks only RPC.

use pb_term as _;

pub(crate) mod card;
pub mod components;
pub mod gallery;
pub(crate) mod graph;
pub(crate) mod layer;
pub(crate) mod layout;
pub mod link;
pub mod page;
pub mod rail;
pub(crate) mod review;
pub(crate) mod session;
pub mod shell;
pub mod skin;
#[cfg(target_os = "macos")]
pub mod shots;
pub mod store;
pub mod window;
