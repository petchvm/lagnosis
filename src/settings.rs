//! Remembers choices under HKEY_CURRENT_USER.

use std::path::Path;
use std::ptr::null_mut;

use windows_sys::Win32::System::Registry::*;

use crate::engine::{Choices, Error};

const APP_KEY: &str = r"Software\Lagnosis";
const RUN_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\Run";
const RUN_VALUE: &str = "Lagnosis";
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
    read_number(COLOURS_KEY, "AppsUseLightTheme") == Some(0)
}

pub struct Store {
    app_key: String,
    run_key: String,
}

impl Default for Store {
    fn default() -> Self {
        Store {
            app_key: APP_KEY.into(),
            run_key: RUN_KEY.into(),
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
            theme: read_number(&self.app_key, "Theme")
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
        read_string(&self.run_key, RUN_VALUE).is_some_and(|v| v.eq_ignore_ascii_case(&command(exe)))
    }

    pub fn set_starts_with_windows(&self, exe: &Path, on: bool) -> Result<(), Error> {
        if on {
            let value = wide(&command(exe));
            write(
                &self.run_key,
                RUN_VALUE,
                REG_SZ,
                value.as_ptr().cast(),
                value.len() * 2,
            )
        } else if self.starts_with_windows(exe) {
            // SAFETY: both strings are NUL-terminated and outlive the call.
            let code = unsafe {
                RegDeleteKeyValueW(
                    HKEY_CURRENT_USER,
                    wide(&self.run_key).as_ptr(),
                    wide(RUN_VALUE).as_ptr(),
                )
            };
            check("RegDeleteKeyValueW", code)
        } else {
            Ok(())
        }
    }

    fn flag(&self, name: &str) -> Option<bool> {
        read_number(&self.app_key, name).map(|n| n != 0)
    }

    fn set_flag(&self, name: &str, on: bool) -> Result<(), Error> {
        self.set_number(name, on.into())
    }

    fn set_number(&self, name: &str, value: u32) -> Result<(), Error> {
        write(&self.app_key, name, REG_DWORD, (&raw const value).cast(), 4)
    }
}

fn command(exe: &Path) -> String {
    format!("\"{}\"", exe.display())
}

fn read_number(key: &str, name: &str) -> Option<u32> {
    let (mut value, mut size) = (0u32, 4u32);
    // SAFETY: RRF_RT_REG_DWORD limits the write to the 4 bytes of `value`.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_DWORD,
            null_mut(),
            (&raw mut value).cast(),
            &mut size,
        )
    };
    (code == 0).then_some(value)
}

fn read_string(key: &str, name: &str) -> Option<String> {
    let mut buffer = [0u16; 1024];
    let mut size = size_of_val(&buffer) as u32;
    // SAFETY: `size` is the buffer's real size in bytes; Windows guarantees
    // NUL termination for RRF_RT_REG_SZ.
    let code = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            RRF_RT_REG_SZ,
            null_mut(),
            buffer.as_mut_ptr().cast(),
            &mut size,
        )
    };
    (code == 0).then(|| {
        let len = buffer.iter().position(|&c| c == 0).unwrap_or(0);
        String::from_utf16_lossy(&buffer[..len])
    })
}

/// Creates the key if needed.
fn write(key: &str, name: &str, kind: u32, data: *const u8, size: usize) -> Result<(), Error> {
    // SAFETY: callers pass a pointer to `size` readable bytes.
    let code = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            wide(key).as_ptr(),
            wide(name).as_ptr(),
            kind,
            data.cast(),
            size as u32,
        )
    };
    check("RegSetKeyValueW", code)
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}

fn check(call: &'static str, code: u32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error { call, code })
    }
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
