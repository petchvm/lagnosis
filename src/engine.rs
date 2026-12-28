//! Decides which Wi-Fi settings to change, and undoes only what it changed.
//!
//! Windows drops "background scan off" and "streaming mode on" by itself when
//! an adapter disconnects, and accepts them only while it is connected. So the
//! engine is run again after every connection change, and each run is safe to
//! repeat.

use std::collections::HashSet;
use std::fmt;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tweak {
    Autoconfig,
    BackgroundScan,
    StreamingMode,
}

impl Tweak {
    pub const ALL: [Tweak; 3] = [
        Tweak::Autoconfig,
        Tweak::BackgroundScan,
        Tweak::StreamingMode,
    ];

    /// What the tweak is called in Settings.
    pub fn name(self) -> &'static str {
        match self {
            Tweak::Autoconfig => "Stop autoconfig",
            Tweak::BackgroundScan => "Stop background scans",
            Tweak::StreamingMode => "Streaming mode",
        }
    }

    /// The value Windows reports for the setting while the tweak is in effect.
    pub fn active_value(self) -> bool {
        match self {
            Tweak::Autoconfig | Tweak::BackgroundScan => false,
            Tweak::StreamingMode => true,
        }
    }
}

/// Which tweaks the user has asked for. None at first, so that a lag check
/// sees the PC as it is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Choices {
    pub disable_autoconfig: bool,
    pub disable_background_scan: bool,
    pub enable_streaming_mode: bool,
}

impl Choices {
    pub fn wants(&self, tweak: Tweak) -> bool {
        match tweak {
            Tweak::Autoconfig => self.disable_autoconfig,
            Tweak::BackgroundScan => self.disable_background_scan,
            Tweak::StreamingMode => self.enable_streaming_mode,
        }
    }
}

/// An adapter's GUID, as a plain number so it can be compared and hashed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AdapterId(pub u128);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Link {
    Connected,
    Connecting,
    Disconnected,
    NotReady,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Adapter {
    pub id: AdapterId,
    pub name: String,
    pub link: Link,
}

/// A Windows error code, and the call that returned it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Error {
    pub call: &'static str,
    pub code: u32,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{} failed (Windows error {})", self.call, self.code)
    }
}

impl std::error::Error for Error {}

/// The Wi-Fi operations the engine needs. Tests replace this with a fake.
pub trait Radio {
    fn adapters(&self) -> Result<Vec<Adapter>, Error>;
    fn get(&self, id: AdapterId, tweak: Tweak) -> Result<bool, Error>;
    fn set(&self, id: AdapterId, tweak: Tweak, value: bool) -> Result<(), Error>;
}

/// What one adapter looks like after a run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub adapter: Adapter,
    /// Current values in `Tweak::ALL` order. `None` means Windows won't say,
    /// usually because the driver doesn't support the setting.
    pub values: [Option<bool>; 3],
    /// The first change Windows refused, if any.
    pub refused: Option<Error>,
}

pub struct Engine {
    elevated: bool,
    held: HashSet<(AdapterId, Tweak)>,
    /// Whether to look for adapters whose autoconfig was left off.
    repairing: bool,
}

impl Engine {
    /// `elevated`: whether we run as administrator, which autoconfig requires.
    pub fn new(elevated: bool) -> Self {
        Engine {
            elevated,
            held: HashSet::new(),
            repairing: false,
        }
    }

    /// Brings every adapter in line with `choices` and reports the result.
    pub fn apply(&mut self, radio: &impl Radio, choices: &Choices) -> Result<Vec<Report>, Error> {
        let mut reports = Vec::new();
        let adapters = radio.adapters()?;
        if self.repairing && !adapters.is_empty() {
            for adapter in &adapters {
                if radio.get(adapter.id, Tweak::Autoconfig) == Ok(false) {
                    self.held.insert((adapter.id, Tweak::Autoconfig));
                }
            }
            self.repairing = false;
        }
        for adapter in adapters {
            let mut refused = None;
            let values = Tweak::ALL.map(|tweak| {
                if let Err(e) = self.apply_one(radio, choices, &adapter, tweak) {
                    refused.get_or_insert(e);
                }
                radio.get(adapter.id, tweak).ok()
            });
            reports.push(Report {
                adapter,
                values,
                refused,
            });
        }
        Ok(reports)
    }

    fn apply_one(
        &mut self,
        radio: &impl Radio,
        choices: &Choices,
        adapter: &Adapter,
        tweak: Tweak,
    ) -> Result<(), Error> {
        let key = (adapter.id, tweak);
        let connected = adapter.link == Link::Connected;
        let allowed = tweak != Tweak::Autoconfig || self.elevated;

        // Autoconfig is what reconnects Wi-Fi, so it too is only switched off
        // while connected. Otherwise a dropped connection would stay dropped.
        if choices.wants(tweak) && connected && allowed {
            let Ok(current) = radio.get(adapter.id, tweak) else {
                return Ok(()); // not supported here; shown as n/a
            };
            // Another program may already have made the change. Ask for it
            // ourselves too, so that it survives that program closing.
            if current != tweak.active_value() || !self.held.contains(&key) {
                radio.set(adapter.id, tweak, tweak.active_value())?;
                self.held.insert(key);
            }
            return Ok(());
        }

        if self.held.contains(&key) {
            if tweak == Tweak::Autoconfig {
                // Stays held if this fails, so the next run tries again.
                radio.set(adapter.id, tweak, !tweak.active_value())?;
            } else if connected {
                radio.set(adapter.id, tweak, !tweak.active_value())?;
            } // else Windows has already reset it
            self.held.remove(&key);
        }
        Ok(())
    }

    /// Undoes every change still in effect. Call before exiting.
    pub fn release_all(&mut self, radio: &impl Radio) {
        self.held.retain(|&(id, tweak)| {
            radio.set(id, tweak, !tweak.active_value()).is_err() && tweak == Tweak::Autoconfig
        });
    }

    /// The Wi-Fi service went away and took our session's changes with it.
    /// Autoconfig is stored by Windows itself, so that one is still ours to undo.
    pub fn session_lost(&mut self) {
        self.held.retain(|&(_, tweak)| tweak == Tweak::Autoconfig);
    }

    /// Whether autoconfig is currently off because of us, or may still be.
    pub fn holds_autoconfig(&self) -> bool {
        self.repairing || self.held.iter().any(|&(_, t)| t == Tweak::Autoconfig)
    }

    /// Takes responsibility for autoconfig left off by a run that never got to
    /// clean up (crash, power loss), so that `apply` can switch it back on, as
    /// soon as there is an adapter.
    pub fn adopt_autoconfig(&mut self) {
        self.repairing = self.elevated;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::{Cell, RefCell};
    use std::collections::HashMap;

    const ID: AdapterId = AdapterId(1);
    const UNSUPPORTED: u32 = 50;
    const INVALID_STATE: u32 = 5023;

    /// Behaves like Windows as documented for WLAN_INTF_OPCODE.
    struct Fake {
        link: Cell<Link>,
        present: Cell<bool>,
        values: RefCell<HashMap<Tweak, bool>>,
        sets: Cell<usize>,
    }

    impl Fake {
        fn new() -> Self {
            Fake {
                link: Cell::new(Link::Connected),
                present: Cell::new(true),
                values: RefCell::new(HashMap::from([
                    (Tweak::Autoconfig, true),
                    (Tweak::BackgroundScan, true),
                    (Tweak::StreamingMode, false),
                ])),
                sets: Cell::new(0),
            }
        }
        fn disconnect(&self) {
            self.link.set(Link::Disconnected);
            let mut v = self.values.borrow_mut();
            v.insert(Tweak::BackgroundScan, true);
            v.insert(Tweak::StreamingMode, false);
        }
        fn value(&self, t: Tweak) -> bool {
            self.values.borrow()[&t]
        }
    }

    impl Radio for Fake {
        fn adapters(&self) -> Result<Vec<Adapter>, Error> {
            Ok(self
                .present
                .get()
                .then(|| Adapter {
                    id: ID,
                    name: "Fake".into(),
                    link: self.link.get(),
                })
                .into_iter()
                .collect())
        }
        fn get(&self, _: AdapterId, t: Tweak) -> Result<bool, Error> {
            self.values.borrow().get(&t).copied().ok_or(Error {
                call: "get",
                code: UNSUPPORTED,
            })
        }
        fn set(&self, _: AdapterId, t: Tweak, value: bool) -> Result<(), Error> {
            let needs_link = t != Tweak::Autoconfig;
            if !self.present.get() || (needs_link && self.link.get() != Link::Connected) {
                return Err(Error {
                    call: "set",
                    code: INVALID_STATE,
                });
            }
            self.sets.set(self.sets.get() + 1);
            self.values.borrow_mut().insert(t, value);
            Ok(())
        }
    }

    const SCAN_OFF: Choices = Choices {
        disable_autoconfig: false,
        disable_background_scan: true,
        enable_streaming_mode: false,
    };
    const EVERYTHING: Choices = Choices {
        disable_autoconfig: true,
        disable_background_scan: true,
        enable_streaming_mode: true,
    };

    #[test]
    fn changes_only_what_was_asked_for() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        let reports = engine.apply(&radio, &SCAN_OFF).unwrap();
        assert_eq!(reports[0].values, [Some(true), Some(false), Some(false)]);
        assert_eq!(reports[0].refused, None);
    }

    #[test]
    fn repeating_a_run_changes_nothing() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        engine.apply(&radio, &EVERYTHING).unwrap();
        let sets = radio.sets.get();
        engine.apply(&radio, &EVERYTHING).unwrap();
        assert_eq!(radio.sets.get(), sets);
    }

    #[test]
    fn reapplies_after_reconnecting() {
        let (radio, mut engine) = (Fake::new(), Engine::new(false));
        engine.apply(&radio, &SCAN_OFF).unwrap();
        radio.disconnect();
        let reports = engine.apply(&radio, &SCAN_OFF).unwrap();
        assert_eq!(reports[0].refused, None, "must not try while disconnected");
        assert!(radio.value(Tweak::BackgroundScan));
        radio.link.set(Link::Connected);
        engine.apply(&radio, &SCAN_OFF).unwrap();
        assert!(!radio.value(Tweak::BackgroundScan));
    }

    #[test]
    fn reapplies_when_windows_resets_it_without_a_disconnect() {
        let (radio, mut engine) = (Fake::new(), Engine::new(false));
        engine.apply(&radio, &SCAN_OFF).unwrap();
        radio
            .values
            .borrow_mut()
            .insert(Tweak::BackgroundScan, true);
        engine.apply(&radio, &SCAN_OFF).unwrap();
        assert!(!radio.value(Tweak::BackgroundScan));
    }

    #[test]
    fn autoconfig_needs_elevation() {
        let (radio, mut engine) = (Fake::new(), Engine::new(false));
        engine.apply(&radio, &EVERYTHING).unwrap();
        assert!(radio.value(Tweak::Autoconfig));
        assert!(!engine.holds_autoconfig());
    }

    #[test]
    fn autoconfig_comes_back_when_the_connection_drops() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        engine.apply(&radio, &EVERYTHING).unwrap();
        assert!(!radio.value(Tweak::Autoconfig));
        radio.disconnect();
        engine.apply(&radio, &EVERYTHING).unwrap();
        assert!(radio.value(Tweak::Autoconfig), "Wi-Fi could not reconnect");
        assert!(!engine.holds_autoconfig());
    }

    #[test]
    fn unticking_undoes_our_change() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        engine.apply(&radio, &EVERYTHING).unwrap();
        let reports = engine.apply(&radio, &Choices::default()).unwrap();
        assert_eq!(reports[0].values, [Some(true), Some(true), Some(false)]);
    }

    #[test]
    fn leaves_other_peoples_changes_alone() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        radio.values.borrow_mut().insert(Tweak::Autoconfig, false);
        engine.apply(&radio, &Choices::default()).unwrap();
        engine.release_all(&radio);
        assert!(!radio.value(Tweak::Autoconfig));
        assert_eq!(radio.sets.get(), 0);
    }

    #[test]
    fn exit_restores_everything() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        engine.apply(&radio, &EVERYTHING).unwrap();
        engine.release_all(&radio);
        assert!(radio.value(Tweak::Autoconfig));
        assert!(radio.value(Tweak::BackgroundScan));
        assert!(!radio.value(Tweak::StreamingMode));
        assert!(!engine.holds_autoconfig());
    }

    #[test]
    fn recovers_autoconfig_after_a_crash() {
        let radio = Fake::new();
        Engine::new(true).apply(&radio, &EVERYTHING).unwrap(); // never released
        let mut next = Engine::new(true);
        next.adopt_autoconfig();
        radio.present.set(false); // such as a USB adapter
        next.apply(&radio, &Choices::default()).unwrap();
        assert!(next.holds_autoconfig(), "forgot what to repair");
        radio.present.set(true);
        next.apply(&radio, &Choices::default()).unwrap();
        assert!(radio.value(Tweak::Autoconfig));
        assert!(!next.holds_autoconfig());
    }

    #[test]
    fn unplugged_adapter_gets_autoconfig_back_when_it_returns() {
        let (radio, mut engine) = (Fake::new(), Engine::new(true));
        engine.apply(&radio, &EVERYTHING).unwrap();
        radio.disconnect();
        radio.present.set(false);
        engine.apply(&radio, &EVERYTHING).unwrap();
        assert!(engine.holds_autoconfig());
        radio.present.set(true);
        engine.apply(&radio, &EVERYTHING).unwrap();
        assert!(radio.value(Tweak::Autoconfig));
    }

    #[test]
    fn unsupported_setting_is_reported_not_retried() {
        let (radio, mut engine) = (Fake::new(), Engine::new(false));
        radio.values.borrow_mut().remove(&Tweak::StreamingMode);
        let reports = engine.apply(&radio, &EVERYTHING).unwrap();
        assert_eq!(reports[0].values[2], None);
        assert_eq!(reports[0].refused, None);
    }

    #[test]
    fn asks_again_after_the_service_restarts() {
        let (radio, mut engine) = (Fake::new(), Engine::new(false));
        engine.apply(&radio, &SCAN_OFF).unwrap();
        engine.session_lost();
        let sets = radio.sets.get();
        engine.apply(&radio, &SCAN_OFF).unwrap();
        assert_eq!(radio.sets.get(), sets + 1);
    }
}
