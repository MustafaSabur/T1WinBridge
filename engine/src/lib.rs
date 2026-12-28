//! Native Windows device and session support for T1Bridge.
pub use t1_bridge as protocol;
pub mod awake;
pub mod backup;
pub mod binding;
pub mod biometric;
mod bootcamp;
mod cycle;
pub mod descriptor;
mod device_key;
pub mod diagnose;
pub mod direct;
pub mod factory;
pub mod home;
pub mod hub;
pub mod link;
pub mod ncm;
pub mod old;
mod pause;
pub mod pnp;
pub mod recovery;
mod registry;
pub mod sensor;
mod sep;
pub mod touchbar;
pub mod trial;
pub mod vault;
pub mod xart_store;
#[rustfmt::skip]
#[path = "../t1bridge/crates/t1-daemons/src/xart_protocol.rs"]
mod xart_protocol;
pub mod winusb;
