//! Calculations and decisions over authorized, revision-pinned project evidence.
mod validity;

pub use validity::{assess, condition_identity, validate_snapshot};
