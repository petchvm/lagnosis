//! Everything except the window: what to change (`engine`), how to talk to
//! Windows (`wlan`), where choices are remembered (`settings`), and the lag
//! check (`measure` takes the measurements, `lag` works out the cause).

pub mod engine;
pub mod lag;
pub mod measure;
pub mod settings;
pub mod wlan;
