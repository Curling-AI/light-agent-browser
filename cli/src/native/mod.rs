#[allow(dead_code)]
pub mod a11y;
#[allow(dead_code)]
pub mod actions;
pub mod attach_record;
#[allow(dead_code)]
pub mod auth;
#[allow(dead_code)]
pub mod browser;
#[allow(dead_code)]
pub(crate) mod browser_process;
#[allow(dead_code)]
pub mod cdp;
#[allow(dead_code)]
pub mod click_point;
pub mod command_spec;
pub mod connect;
#[allow(dead_code)]
pub mod cookies;
#[allow(dead_code)]
pub mod daemon;
#[allow(dead_code)]
pub mod diff;
#[allow(dead_code)]
pub mod dom_walk;
#[allow(dead_code)]
pub mod downloads;
#[allow(dead_code)]
pub mod element;
pub(crate) mod error_code;

pub mod bidi;
#[allow(dead_code)]
pub mod engine;
#[allow(dead_code)]
pub mod file_url;
#[allow(dead_code)]
pub mod flow;
pub mod forms;
#[allow(dead_code)]
pub mod inspect_server;
#[allow(dead_code)]
pub mod interaction;
#[allow(dead_code)]
pub mod network;
pub(crate) mod observe;
pub(crate) mod page;
pub(crate) mod page_commands;
// Fork: several tabs on Lightpanda.
pub mod lightpanda_tabs;
// Fork: fallback hit test for Lightpanda ref clicks.
pub mod page_hit_test;
// Fork: the click-point scroll keeps `block` on engines that ignore it.
pub(crate) mod scroll_align;
#[cfg(test)]
mod scroll_align_e2e_tests;
// Fork: off-the-record pages for Chrome on a fresh profile.
pub mod private_context;
// Fork: the stream's `action` message.
pub(crate) mod action_event;
#[cfg(test)]
mod action_event_tests;
// Fork: human-like input (--human-mode).
pub mod human;
// Fork: commands that finish before the CLI stops waiting.
pub mod deadlines;
// Fork: the Bright Data Browser API as a provider.
pub mod brightdata;
// Fork: macOS process names for `connection::is_agent_browser_process`.
pub(crate) mod process_name;
// Fork: sealed fields (fill --sealed).
#[cfg(test)]
mod deadlines_e2e_tests;
#[allow(dead_code)]
pub mod pointer;
#[allow(dead_code)]
pub mod policy;
pub mod poppy;
pub(crate) mod poppy_proxy;
#[allow(dead_code)]
pub mod providers;
#[allow(dead_code)]
pub mod react;
#[allow(dead_code)]
pub mod recording;
#[allow(dead_code)]
pub mod render;
#[allow(dead_code)]
pub mod screenshot;
pub(crate) mod scroll_settle;
pub mod sealed;
#[cfg(test)]
mod sealed_e2e_tests;
#[allow(dead_code)]
pub mod snapshot;
#[allow(dead_code)]
pub mod state;
#[allow(dead_code)]
pub mod stream;
// Fork: the screencast paused between frames (stream/cast.rs).
#[cfg(test)]
mod stream_cast_e2e_tests;
#[allow(dead_code)]
pub mod tab_binding;
#[allow(dead_code)]
pub mod tracing;
#[allow(dead_code)]
pub mod webdriver;
#[allow(dead_code)]
pub mod webmcp;

#[cfg(test)]
mod e2e_tests;
#[cfg(test)]
mod parity_tests;
#[cfg(test)]
pub(crate) mod test_wire;
