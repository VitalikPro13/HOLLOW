//! hollow_core's HBP authority (canonical bytes, passes, the roster authority),
//! included read-only: the app signs with the same code the node verifies with.
#![allow(dead_code, unused_imports)]
// Linted where it lives, in hollow_core.
#![allow(clippy::all)]

#[path = "../../../hollow_core/src/node/hbp_auth.rs"]
pub(crate) mod hbp_auth;
