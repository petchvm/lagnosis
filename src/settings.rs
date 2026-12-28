//! Remembers choices under HKEY_CURRENT_USER.

use std::path::Path;

use windows_sys::Win32::System::Registry::*;

use crate::engine::{Choices, Error};
use crate::registry::{delete, read_first_byte, read_number, read_string, wide, write};

const APP_KEY: &str = r"Software\Lagnosis";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Lagnosis";
/// Where Windows keeps what the user turned off among the start-up apps.
const APPROVED_KEY: &str =
    r"Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run";
const COLOURS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Settings {
    pub choices: Choices,
    pub start_minimized: bool,
    pub theme: Theme,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Theme {
    /// Light or dark, as set in Windows.
    #[default]
    MatchWindows,
    Light,
    Dark,
    GruvboxLight,
    GruvboxDark,
}

impl Theme {
    pub const ALL: [Theme; 5] = [
        Theme::MatchWindows,
        Theme::Light,
        Theme::Dark,
        Theme::GruvboxLight,
        Theme::GruvboxDark,
    ];
}

/// Whether Windows is set to show apps in dark mode.
pub fn windows_is_dark() -> bool {
    read_number(HKEY_CURRENT_USER, COLOURS_KEY, "AppsUseLightTheme") == Some(0)
}

pub struct Store {
    app_key: String,
    run_key: String,
    approved_key: String,
}

impl Default for Store {
    fn default() -> Self {
        Store {
            app_key: APP_KEY.into(),
            run_key: RUN_KEY.into(),
            approved_key: APPROVED_KEY.into(),
        }
    }
}

impl Store {
    pub fn load(&self) -> Settings {
        let d = Settings::default();
        let flag = |name, default| self.flag(name).unwrap_or(default);
        Settings {
            choices: Choices {
                disable_autoconfig: flag("DisableAutoconfig", d.choices.disable_autoconfig),
                disable_background_scan: flag(
                    "DisableBackgroundScan",
                    d.choices.disable_background_scan,
                ),
                enable_streaming_mode: flag("EnableStreamingMode", d.choices.enable_streaming_mode),
            },
            start_minimized: flag("StartMinimized", d.start_minimized),
            theme: read_number(HKEY_CURRENT_USER, &self.app_key, "Theme")
                .and_then(|n| Theme::ALL.get(n as usize).copied())
                .unwrap_or(d.theme),
        }
    }

    pub fn save(&self, s: &Settings) -> Result<(), Error> {
        self.set_flag("DisableAutoconfig", s.choices.disable_autoconfig)?;
        self.set_flag("DisableBackgroundScan", s.choices.disable_background_scan)?;
        self.set_flag("EnableStreamingMode", s.choices.enable_streaming_mode)?;
        self.set_flag("StartMinimized", s.start_minimized)?;
        self.set_number("Theme", s.theme as u32)
    }

    /// Set while we have autoconfig switched off, so that the next start can
    /// repair it if this run ends without cleaning up.
    pub fn autoconfig_left_off(&self) -> bool {
        self.flag("AutoconfigLeftOff").unwrap_or(false)
    }

    pub fn set_autoconfig_left_off(&self, on: bool) -> Result<(), Error> {
        self.set_flag("AutoconfigLeftOff", on)
    }

    /// Whether Windows starts this very copy of the program at sign-in.
    pub fn starts_with_windows(&self, exe: &Path) -> bool {
        self.is_registered(exe) && !self.turned_off_in_windows()
    }

    fn is_registered(&self, exe: &Path) -> bool {
        read_string(HKEY_CURRENT_USER, &self.run_key, RUN_VALUE)
            .is_some_and(|v| v.eq_ignore_ascii_case(&command(exe)))
    }

    /// Whether someone turned our start-up entry off in Task Manager or in the
    /// settings of Windows. An odd first byte stands for that.
    fn turned_off_in_windows(&self) -> bool {
        read_first_byte(HKEY_CURRENT_USER, &self.approved_key, RUN_VALUE)
            .is_some_and(|b| b % 2 == 1)
    }

    pub fn set_starts_with_windows(&self, exe: &Path, on: bool) -> Result<(), Error> {
        if on {
            if self.turned_off_in_windows() {
                delete(HKEY_CURRENT_USER, &self.approved_key, RUN_VALUE)?;
            }
            let value = wide(&command(exe));
            write(
                HKEY_CURRENT_USER,
                &self.run_key,
                RUN_VALUE,
                REG_SZ,
                value.as_ptr().cast(),
                value.len() * 2,
            )
        } else if self.is_registered(exe) {
            delete(HKEY_CURRENT_USER, &self.run_key, RUN_VALUE)
        } else {
            Ok(())
        }
    }

    fn flag(&self, name: &str) -> Option<bool> {
        read_number(HKEY_CURRENT_USER, &self.app_key, name).map(|n| n != 0)
    }

    fn set_flag(&self, name: &str, on: bool) -> Result<(), Error> {
        self.set_number(name, on.into())
    }

    fn set_number(&self, name: &str, value: u32) -> Result<(), Error> {
        write(
            HKEY_CURRENT_USER,
            &self.app_key,
            name,
            REG_DWORD,
            (&raw const value).cast(),
            4,
        )
    }
}

fn command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A throwaway corner of the registry, removed afterwards.
    struct Scratch(Store);

    impl Scratch {
        fn new(name: &str) -> Self {
            let root = format!(r"{APP_KEY} test {name} {}", std::process::id());
            Scratch(Store {
                app_key: format!(r"{root}\app"),
                run_key: format!(r"{root}\run"),
                approved_key: format!(r"{root}\approved"),
            })
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            let root = self.0.app_key.trim_end_matches(r"\app");
            // SAFETY: NUL-terminated path of a key only this test uses.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(root).as_ptr()) };
        }
    }

    #[test]
    fn first_run_changes_nothing() {
        let s = Scratch::new("defaults").0.load();
        assert!(!s.choices.disable_background_scan);
        assert!(!s.choices.disable_autoconfig);
        assert!(!s.choices.enable_streaming_mode);
        assert!(!s.start_minimized);
        assert_eq!(s.theme, Theme::MatchWindows);
    }

    #[test]
    fn saved_settings_come_back() {
        let scratch = Scratch::new("roundtrip");
        let s = Settings {
            choices: Choices {
                disable_autoconfig: true,
                disable_background_scan: false,
                enable_streaming_mode: true,
            },
            start_minimized: true,
            theme: Theme::GruvboxDark,
        };
        scratch.0.save(&s).unwrap();
        assert_eq!(scratch.0.load(), s);

        // Such as one that a later version may add.
        scratch.0.set_number("Theme", 7).unwrap();
        assert_eq!(scratch.0.load().theme, Theme::MatchWindows);
    }

    #[test]
    fn autostart_belongs_to_one_copy_of_the_program() {
        let scratch = Scratch::new("autostart");
        let store = &scratch.0;
        let (mine, other) = (Path::new(r"C:\My Apps\a.exe"), Path::new(r"C:\b.exe"));
        assert!(!store.starts_with_windows(mine));
        store.set_starts_with_windows(mine, true).unwrap();
        assert!(store.starts_with_windows(mine));
        store.set_starts_with_windows(other, false).unwrap();
        assert!(
            store.starts_with_windows(mine),
            "removed someone else's entry"
        );
        let mark = |state: u8| {
            let (root, value) = (HKEY_CURRENT_USER, [state, 0, 0, 0]);
            let key = &store.approved_key;
            write(root, key, RUN_VALUE, REG_BINARY, value.as_ptr(), 4).unwrap();
        };
        mark(2);
        assert!(store.starts_with_windows(mine));
        mark(3);
        assert!(!store.starts_with_windows(mine), "off in Task Manager");
        store.set_starts_with_windows(mine, true).unwrap();
        assert!(store.starts_with_windows(mine));
        store.set_starts_with_windows(mine, false).unwrap();
        assert!(!store.starts_with_windows(mine));
    }

    #[test]
    fn repair_marker_round_trips() {
        let scratch = Scratch::new("marker");
        assert!(!scratch.0.autoconfig_left_off());
        scratch.0.set_autoconfig_left_off(true).unwrap();
        assert!(scratch.0.autoconfig_left_off());
    }
}
