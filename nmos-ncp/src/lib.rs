// SPDX-FileCopyrightText: 2026 Contributors to the Media eXchange Layer project.
// SPDX-License-Identifier: Apache-2.0

//! The device side of NMOS IS-12 (NMOS Control Protocol) for our MXL / NMOS apps: an MS-05-02
//! object model with the device and class managers, and the BCP-008 monitors (receivers:
//! BCP-008-01, senders: BCP-008-02) with our per-channel audio presence (spec/vendor), so the
//! router's BCP-008 view - and any IS-12 controller - sees each app's receivers' and senders'
//! health. Design: GBA-TAB/mxl-audio-meter docs/METERING.md. Also Mordor Audio's `MaMatrix`
//! (matrix.rs): an app's XY matrices (crate `xy-matrix`) as IS-12 objects.
//!
//! ```ignore
//! let ncp = nmos_ncp::Ncp::new(info);
//! let mon = ncp.add_monitor(nmos_ncp::Kind::Receiver, "s03-in", &receiver_id, 8);
//! app_router = app_router.merge(nmos_ncp::router(ncp.clone()));        // the WebSocket
//! device_json["controls"].push(nmos_ncp::control("ws://10.0.0.7:9510")); // IS-04
//! // in the sample loop: presence.feed_interleaved(&samples);
//! // every ~250 ms: let (on, peaks) = presence.report(now); mon.set_channels(&on, &peaks);
//! ```

pub mod annotation;
pub mod classes;
pub mod device;
pub mod edge;
pub mod health;
pub mod matrix;
pub mod monitor;
pub mod panel;
pub mod presence;
mod spec_files;
pub mod worker;
pub mod writers;
pub mod ws;

pub use device::{DeviceInfo, MethodResult, Ncp, SessionStats};
pub use edge::{ChannelRef, EdgePort, EdgePortInfo, PeerReport};
pub use matrix::{Caller, MatrixObject, SetFn, set_fn};
pub use panel::{Banks, Cause, Fader, FadersInfo, Law, Meter, MeterScale, MetersInfo, PanelFaders, PanelMeters, PanelWrite, PanelWriteFn, panel_write_fn};
pub use monitor::{ChannelReporter, Counter, Domain, FOREIGN_CLOCK_PPM_INTERVAL, FOREIGN_CLOCK_PPM_STEP, FOREIGN_CLOCK_PROPERTY, FOREIGN_CLOCK_SLIP, FOREIGN_CLOCK_SLIP_WINDOW, FollowState, ForeignClock, Kind, LinkStatus, Monitor, Status, touchpoint};
pub use presence::Presence;
pub use worker::{MethodCall, MethodFn, PropertySet, PropertySetFn, Worker, method_fn, number_constraint, property_set_fn};
pub use writers::WriterPolicy;
pub use ws::{AuthFn, PATH, auth_fn, control, router, router_with_auth, router_with_writers};
