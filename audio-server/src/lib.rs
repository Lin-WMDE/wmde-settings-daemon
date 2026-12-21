// Copyright 2026 System76 <info@system76.com>
// SPDX-License-Identifier: GPL-3.0-only

pub mod backend;

pub mod context;
pub use context::Context;

pub mod config;

pub mod codec;
pub use codec::EventCodec;

pub mod server;
pub use server::Server;

/// WMDE: sounds of system events.
pub mod sounds;

/// WMDE: numbers that tell identical devices apart.
pub mod labels;
