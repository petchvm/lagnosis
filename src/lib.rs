//! Everything except the window: what to change (`engine`), how to talk to
//! Windows (`wlan`, `registry`), where choices are remembered (`settings`), and
//! the lag check (`measure` takes the measurements, `driver` looks up the card's
//! driver, `lag` works out the cause).

pub mod driver;
pub mod engine;
pub mod lag;
pub mod measure;
mod registry;
pub mod settings;
pub mod wlan;
