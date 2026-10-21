// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! NMOS IS-08 (Audio Channel Mapping) v1.0 for our MXL functions: one implementation of the API, of
//! its validation and of a persisted map, over a function's own inputs and outputs.
//!
//! A function describes itself through [`Device`]:
//! - its **inputs**, each with a parent (one of its receivers, or a source) and channels;
//! - its **outputs**, each a pool its processing reads (post-RX: `source_id` none) or one of its own
//!   sources (pre-TX), with the inputs that may feed it;
//! - and how a complete map is made live ([`Device::apply`], called with a validated map only).
//!
//! [`ChannelMap`] serves the API (every resource with and without its trailing slash), validates a
//! whole action before anything changes, runs scheduled activations, keeps the map on disk (atomic
//! write) and refits it to the device's current shape on start. [`ChannelMap::control`] gives the
//! IS-04 `device.controls` entry, only while there are outputs to map.
//!
//! [`reader::MappedReader`] (feature `reader`) is the read side of a post-RX map: the picked channels
//! of several MXL flows, read as one block, silence for what is not readable.
//!
//! The rules it follows are the contract proposal C-AUD-* (mxl-orchestrator
//! `PROPOSAL-2026-10-12-AUDIO-CHANNEL-MAPPING.md`).
//!
//! ```ignore
//! let map = nmos_channelmap::ChannelMap::new(Arc::new(MyDevice { .. }), Some("/config/is08.json".into()));
//! app_router = app_router.merge(map.clone().router());
//! if let Some(c) = map.control("http://10.0.0.7:9090") { device_json["controls"].push(c) }
//! ```

mod api;
mod model;
#[cfg(feature = "reader")]
pub mod reader;
mod store;
mod time;

pub use api::BASE;
pub use model::{Activation, ChannelMap, Device, Entry, Input, Map, Output, Parent, RENDER_TAG};
pub use time::tai_now;
