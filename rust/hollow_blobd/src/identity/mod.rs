//! hollow_core's identity code, included read-only so the node judges a roster
//! exactly as the app does. Nothing here is edited in this crate.
#![allow(dead_code, unused_imports)]
// Linted where it lives, in hollow_core.
#![allow(clippy::all)]

#[path = "../../../hollow_core/src/identity/native_identity.rs"]
pub(crate) mod native_identity;
#[path = "../../../hollow_core/src/identity/roster.rs"]
pub(crate) mod roster;
