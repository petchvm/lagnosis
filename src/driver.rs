//! What Windows has on record about the Wi-Fi card's driver. Every program may
//! read that, without administrator rights or location access.

use windows_sys::Win32::System::Registry::{HKEY, HKEY_LOCAL_MACHINE};

use crate::engine::AdapterId;
use crate::registry::{keys_below, read_string};

/// Has a numbered key for every network adapter.
const ADAPTERS: &str =
    r"SYSTEM\CurrentControlSet\Control\Class\{4d36e972-e325-11ce-bfc1-08002be10318}";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Driver {
    pub version: String,
    /// Year, month and day.
    pub date: String,
    /// How the card is connected, and which model it is.
    pub device: String,
    /// Settings from Device Manager that differ from the driver's defaults, such
    /// as "Power Saving = Disabled".
    pub changes: Vec<String>,
}

impl Driver {
    pub fn of(adapter: AdapterId) -> Option<Self> {
        Self::find(HKEY_LOCAL_MACHINE, ADAPTERS, adapter)
    }

    pub fn is_on_pci_express(&self) -> bool {
        self.device.starts_with(r"PCI\")
    }

    fn find(root: HKEY, adapters: &str, adapter: AdapterId) -> Option<Self> {
        let read = |key: &str, name: &str| read_string(root, key, name);
        let id = in_braces(adapter);
        let key = keys_below(root, adapters)
            .into_iter()
            .map(|number| format!(r"{adapters}\{number}"))
            .find(|key| {
                read(key, "NetCfgInstanceId").is_some_and(|i| i.eq_ignore_ascii_case(&id))
            })?;

        let settings = format!(r"{key}\Ndi\Params");
        let changes = keys_below(root, &settings)
            .into_iter()
            .filter_map(|setting| {
                let about = format!(r"{settings}\{setting}");
                let value = read(&key, &setting)?;
                if value == read(&about, "default")? {
                    return None;
                }
                // Only what is picked from a list has a name there. Whatever someone
                // typed in, such as an address for the card, stays private.
                let picked = read(&format!(r"{about}\enum"), &value)?;
                Some(format!("{} = {picked}", read(&about, "ParamDesc")?))
            });
        Some(Driver {
            changes: changes.collect(),
            version: read(&key, "DriverVersion")?,
            date: year_first(&read(&key, "DriverDate")?),
            device: model(&read(&key, "MatchingDeviceId")?),
        })
    }
}

/// An adapter's GUID as the registry spells it.
fn in_braces(AdapterId(id): AdapterId) -> String {
    let hex = format!("{id:032X}");
    let parts = [0..8, 8..12, 12..16, 16..20, 20..32].map(|part| &hex[part]);
    format!("{{{}}}", parts.join("-"))
}

/// Turns 1-27-2026 into 2026-01-27.
fn year_first(date: &str) -> String {
    match date.split('-').collect::<Vec<_>>()[..] {
        [month, day, year] => format!("{year}-{month:0>2}-{day:0>2}"),
        _ => date.into(),
    }
}

/// Drops everything behind the maker and the model, such as who built the PC.
fn model(device: &str) -> String {
    let parts: Vec<_> = device.split('&').take(2).collect();
    parts.join("&").to_uppercase()
}

#[cfg(test)]
mod tests {
    use windows_sys::Win32::System::Registry::*;

    use super::*;
    use crate::registry::{wide, write};

    /// A throwaway corner of the registry, removed afterwards.
    struct Scratch(String);

    impl Scratch {
        fn set(&self, key: &str, name: &str, value: &str) {
            let (key, value) = (format!("{}{key}", self.0), wide(value));
            let (data, size) = (value.as_ptr().cast(), size_of_val(&value[..]));
            write(HKEY_CURRENT_USER, &key, name, REG_SZ, data, size).unwrap();
        }
    }

    impl Drop for Scratch {
        fn drop(&mut self) {
            // SAFETY: NUL-terminated path of a key only this test uses.
            unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, wide(&self.0).as_ptr()) };
        }
    }

    #[test]
    fn finds_the_driver_and_what_was_changed() {
        const ID: AdapterId = AdapterId(0x0a1b2c3d_1111_2222_3333_444455556666);
        let scratch = Scratch(format!(
            r"Software\Lagnosis test driver {}",
            std::process::id()
        ));
        let find = |id| Driver::find(HKEY_CURRENT_USER, &scratch.0, id);
        assert_eq!(find(ID), None);

        let other = "{99999999-1111-2222-3333-444455556666}";
        scratch.set(r"\0000", "NetCfgInstanceId", other);
        scratch.set(r"\Properties", "Something", "else");
        for (name, value) in [
            ("NetCfgInstanceId", "{0a1b2c3d-1111-2222-3333-444455556666}"),
            ("DriverVersion", "3.5.0.1234"),
            ("DriverDate", "3-7-2025"),
            (
                "MatchingDeviceId",
                r"pci\ven_14c3&dev_0616&subsys_e0c614c3&rev_00",
            ),
            ("PowerSave", "0"),
            ("Roaming", "2"),
            ("NetworkAddress", "0A1B2C3D4E5F"),
        ] {
            scratch.set(r"\0001", name, value);
        }
        for (key, name, default) in [
            ("PowerSave", "Power Saving", "1"),
            ("Roaming", "Roaming Aggressiveness", "2"),
            ("Band", "Preferred Band", "0"), // never touched
            ("NetworkAddress", "Network Address", ""),
        ] {
            let about = format!(r"\0001\Ndi\Params\{key}");
            scratch.set(&about, "ParamDesc", name);
            scratch.set(&about, "default", default);
            if key != "NetworkAddress" {
                let names = [("0", "Disabled"), ("1", "Enabled"), ("2", "Medium")];
                for (value, name) in names {
                    scratch.set(&format!(r"{about}\enum"), value, name);
                }
            }
        }
        let driver = find(ID).expect("it is there");
        let expected = Driver {
            version: "3.5.0.1234".into(),
            date: "2025-03-07".into(),
            device: r"PCI\VEN_14C3&DEV_0616".into(),
            changes: vec!["Power Saving = Disabled".into()],
        };
        assert_eq!(driver, expected);
        assert!(driver.is_on_pci_express());
    }

    #[test]
    fn spells_things_like_the_registry() {
        let id = AdapterId(0x0000000d_0001_0002_0003_000000000004);
        assert_eq!(in_braces(id), "{0000000D-0001-0002-0003-000000000004}");
        assert_eq!(year_first("12-3-2024"), "2024-12-03");
        assert_eq!(year_first("unknown"), "unknown");
        assert_eq!(model(r"usb\vid_0bda&pid_b832"), r"USB\VID_0BDA&PID_B832");
    }
}
