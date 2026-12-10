//! Restricted algorithm endpoints and runtime admission policy.
pub mod policy;
pub mod socket;
pub use policy::{Service, global};
