mod adapter;
#[cfg_attr(not(test), allow(dead_code))]
mod controller;
mod events;

pub use adapter::*;
pub use events::*;
mod requests;
pub use requests::*;
mod state;
pub use controller::{ControllerError, SwitchTarget};
pub use state::*;
