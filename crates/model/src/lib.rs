//! Domain model: sites, assets, capabilities, commands, goals, grid rules, live state and
//! events.
//!
//! Sign convention: power is positive *into* the thing it describes. A grid meter reads
//! positive on import, a battery positive while charging, a PV inverter negative while
//! producing, a wallbox positive while charging.

pub mod asset;
pub mod capability;
pub mod command;
pub mod event;
pub mod goal;
pub mod grid;
pub mod session;
pub mod site;
pub mod state;

pub use asset::*;
pub use capability::*;
pub use command::*;
pub use event::*;
pub use goal::*;
pub use grid::*;
pub use session::*;
pub use site::*;
pub use state::*;
