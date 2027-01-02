//! Patchbay.app views and components. Talks only RPC.

use pb_term as _;

#[cfg(all(target_os = "macos", feature = "offscreen"))]
pub mod bench;
pub(crate) mod card;
pub mod components;
pub(crate) mod composer;
mod conductor;
pub(crate) mod dock;
pub mod gallery;
pub(crate) mod graph;
pub(crate) mod handoffs;
pub mod icons;
pub(crate) mod layer;
pub(crate) mod layout;
pub mod link;
pub(crate) mod menus;
mod motion;
pub mod page;
pub(crate) mod patches;
pub mod rail;
pub(crate) mod review;
pub(crate) mod search;
pub(crate) mod session;
pub(crate) mod settings;
pub(crate) mod sheet;
pub mod shell;
#[cfg(all(target_os = "macos", feature = "offscreen"))]
pub mod shots;
pub mod skin;
pub mod store;
mod tabs;
pub(crate) mod toolbar;
pub(crate) mod tree;
#[cfg(test)]
mod widgets_tests;
pub mod window;
