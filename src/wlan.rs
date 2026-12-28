//! The Windows side: a thin, safe wrapper over the documented Native Wifi API.

use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::{ERROR_INVALID_DATA, ERROR_NOT_FOUND, HANDLE, HWND};
use windows_sys::Win32::NetworkManagement::WiFi::*;
use windows_sys::Win32::UI::WindowsAndMessaging::PostMessageW;

use crate::engine::{Adapter, AdapterId, Error, Link, Radio, Tweak};

const CLIENT_VERSION: u32 = 2; // Windows Vista and later

/// A session with the Windows Wi-Fi service.
pub struct Client(HANDLE);

impl Client {
    pub fn open() -> Result<Self, Error> {
        let mut handle = null_mut();
        let mut negotiated = 0;
        // SAFETY: both out-pointers are valid for the duration of the call.
        let code = unsafe { WlanOpenHandle(CLIENT_VERSION, null(), &mut negotiated, &mut handle) };
        check("WlanOpenHandle", code)?;
        Ok(Client(handle))
    }

    /// Posts `message` to the window with handle `window` whenever something happens that could reset
    /// our changes. Ends when the client is dropped.
    pub fn notify(&self, window: isize, message: u32) -> Result<(), Error> {
        // The callback runs on a Windows thread, so it gets no pointers into
        // our state: only the window, with the message number held globally.
        MESSAGE.store(message, std::sync::atomic::Ordering::Relaxed);
        // SAFETY: `window` is an opaque window handle and never dereferenced.
        let code = unsafe {
            WlanRegisterNotification(
                self.0,
                WLAN_NOTIFICATION_SOURCE_ACM,
                0,
                Some(on_event),
                window as HWND,
                null(),
                null_mut(),
            )
        };
        check("WlanRegisterNotification", code)
    }

    /// Signal strength in dBm.
    pub fn signal(&self, id: AdapterId) -> Result<i32, Error> {
        // SAFETY: this opcode returns a LONG.
        unsafe { self.query(id, wlan_intf_opcode_rssi) }
    }

    /// The middle of the card's channel, in MHz. Windows only gives its number
    /// here, and the 6 GHz band uses some of the low ones again.
    pub fn frequency(&self, id: AdapterId) -> Result<u32, Error> {
        // SAFETY: this opcode returns a ULONG.
        let channel: u32 = unsafe { self.query(id, wlan_intf_opcode_channel_number)? };
        Ok(if channel < 14 { 2407 } else { 5000 } + 5 * channel)
    }

    /// Looks at the list of networks the card has heard. Windows refuses this
    /// without location access, because the list gives away where the PC is.
    pub fn nearby(&self, id: AdapterId) -> Result<Sighting, Error> {
        // SAFETY: this opcode returns a WLAN_CONNECTION_ATTRIBUTES.
        let connection: WLAN_CONNECTION_ATTRIBUTES =
            unsafe { self.query(id, wlan_intf_opcode_current_connection)? };
        let router = connection.wlanAssociationAttributes.dot11Bssid;

        let guid = GUID::from_u128(id.0);
        let mut list: *mut WLAN_BSS_LIST = null_mut();
        // SAFETY: valid handle, GUID and out-pointer.
        let code = unsafe {
            WlanGetNetworkBssList(
                self.0,
                &guid,
                null(),
                dot11_BSS_type_any,
                0,
                null(),
                &mut list,
            )
        };
        check("WlanGetNetworkBssList", code)?;
        // SAFETY: on success `list` points to a header followed by
        // `dwNumberOfItems` entries, owned by us until WlanFreeMemory. Each
        // has its elements at the stated distance from its own start.
        unsafe {
            let first = (&raw const (*list).wlanBssEntries).cast::<WLAN_BSS_ENTRY>();
            let entries = (0..(*list).dwNumberOfItems as usize).map(|i| first.add(i));
            let own = entries.clone().find(|e| (**e).dot11Bssid == router);
            let sighting = own.map(|own| {
                let announced = std::slice::from_raw_parts(
                    own.cast::<u8>().add((*own).ulIeOffset as usize),
                    (*own).ulIeSize as usize,
                );
                Sighting {
                    router,
                    far: entries
                        .filter(|e| is_far((**e).ulChCenterFrequency, (*own).ulChCenterFrequency))
                        .map(|e| system_time((*e).ullHostTimestamp))
                        .collect(),
                    router_uses_80211k: element(announced, RADIO_MEASUREMENT).is_some(),
                    mhz: (*own).ulChCenterFrequency / 1000,
                    busy: element(announced, CHANNEL_LOAD).and_then(busy),
                }
            });
            WlanFreeMemory(list.cast());
            sighting.ok_or(Error {
                call: "Finding our own network",
                code: ERROR_NOT_FOUND,
            })
        }
    }

    /// # Safety
    /// `T` must be the plain data type documented for `opcode`.
    unsafe fn query<T: Copy>(&self, id: AdapterId, opcode: WLAN_INTF_OPCODE) -> Result<T, Error> {
        let guid = GUID::from_u128(id.0);
        let mut size = 0u32;
        let mut data: *mut c_void = null_mut();
        // SAFETY: valid handle, GUID and out-pointers.
        let code = unsafe {
            WlanQueryInterface(
                self.0,
                &guid,
                opcode,
                null(),
                &mut size,
                &mut data,
                null_mut(),
            )
        };
        check("WlanQueryInterface", code)?;
        // SAFETY: the size is checked before reading, the caller vouches for
        // the type, and the buffer is freed exactly once.
        unsafe {
            let fits = size as usize >= size_of::<T>() && !data.is_null();
            let value = fits.then(|| data.cast::<T>().read());
            WlanFreeMemory(data);
            value.ok_or(Error {
                call: "WlanQueryInterface",
                code: ERROR_INVALID_DATA,
            })
        }
    }
}

/// One look at the list of nearby networks.
pub struct Sighting {
    /// The address of the access point that the card is connected to.
    pub router: [u8; 6],
    /// When each network far from our own channel was last heard.
    pub far: Vec<SystemTime>,
    pub router_uses_80211k: bool,
    /// The middle of our own channel.
    pub mhz: u32,
    /// How much of the time the router finds that channel busy, up to 1. Not
    /// every router says so.
    pub busy: Option<f32>,
}

// Two of the elements in what a router announces. Officially they are called
// "BSS Load" and "RM Enabled Capabilities", which means 802.11k is in use.
const CHANNEL_LOAD: u8 = 11;
const RADIO_MEASUREMENT: u8 = 70;

/// Whether hearing one frequency (in kHz) means having left the other. Even
/// the widest common channels, 160 MHz, don't reach this far.
fn is_far(a: u32, b: u32) -> bool {
    a.abs_diff(b) > 160_000
}

/// The contents of an element in what a router announces about itself: a series
/// of number, length and contents.
fn element(mut announced: &[u8], wanted: u8) -> Option<&[u8]> {
    while let [number, length, rest @ ..] = announced {
        let (contents, rest) = rest.split_at_checked(usize::from(*length))?;
        if *number == wanted {
            return Some(contents);
        }
        announced = rest;
    }
    None
}

/// The number of connected devices comes first, in two bytes, then the load. A
/// load of 0 means that the router doesn't measure it: what it sends by itself
/// would already add up to more.
fn busy(channel_load: &[u8]) -> Option<f32> {
    let load = channel_load.get(2).filter(|load| **load > 0)?;
    Some(f32::from(*load) / 255.0)
}

/// Windows counts in steps of 100 ns, starting in 1601.
fn system_time(filetime: u64) -> SystemTime {
    const IN_1970: u64 = 116_444_736_000_000_000;
    UNIX_EPOCH + Duration::from_nanos(filetime.saturating_sub(IN_1970).saturating_mul(100))
}

impl Drop for Client {
    fn drop(&mut self) {
        // SAFETY: the handle came from WlanOpenHandle and is closed only here.
        // Closing also unregisters the notification callback.
        unsafe { WlanCloseHandle(self.0, null()) };
    }
}

static MESSAGE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

unsafe extern "system" fn on_event(data: *mut L2_NOTIFICATION_DATA, window: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: Windows passes a valid structure for the duration of the call.
    let code = unsafe { (*data).NotificationCode } as WLAN_NOTIFICATION_ACM;
    let relevant = matches!(
        code,
        c if c == wlan_notification_acm_autoconf_enabled
            || c == wlan_notification_acm_autoconf_disabled
            || c == wlan_notification_acm_background_scan_enabled
            || c == wlan_notification_acm_background_scan_disabled
            || c == wlan_notification_acm_connection_start
            || c == wlan_notification_acm_connection_complete
            || c == wlan_notification_acm_connection_attempt_fail
            || c == wlan_notification_acm_interface_arrival
            || c == wlan_notification_acm_interface_removal
            || c == wlan_notification_acm_disconnected
    );
    if relevant {
        let message = MESSAGE.load(std::sync::atomic::Ordering::Relaxed);
        // SAFETY: posting to a window from any thread is allowed, and a stale
        // window handle only makes the call fail.
        unsafe { PostMessageW(window, message, 0, 0) };
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    ScanFinished,
    Disconnected,
}

type Events = Mutex<Vec<(Instant, AdapterId, Event)>>;

/// Notes finished scans and lost connections for as long as it exists.
pub struct EventLog {
    // Dropped in this order: closing the session waits until Windows has
    // finished writing to `events`, which it has a pointer to.
    _client: Client,
    events: Arc<Events>,
}

impl EventLog {
    pub fn open() -> Result<Self, Error> {
        let client = Client::open()?;
        let events = Arc::<Events>::default();
        // SAFETY: `events` stays in place until the session is closed.
        let code = unsafe {
            WlanRegisterNotification(
                client.0,
                WLAN_NOTIFICATION_SOURCE_ACM,
                0,
                Some(log_event),
                Arc::as_ptr(&events).cast(),
                null(),
                null_mut(),
            )
        };
        check("WlanRegisterNotification", code)?;
        Ok(EventLog {
            _client: client,
            events,
        })
    }

    pub fn events(&self, id: AdapterId) -> Vec<(Instant, Event)> {
        let events = self.events.lock().unwrap_or_else(|e| e.into_inner());
        let ours = events.iter().filter(|(_, adapter, _)| *adapter == id);
        ours.map(|&(at, _, event)| (at, event)).collect()
    }
}

unsafe extern "system" fn log_event(data: *mut L2_NOTIFICATION_DATA, events: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: Windows passes a valid structure, and what `open` registered.
    let (data, events) = unsafe { (&*data, &*events.cast::<Events>()) };
    let event = match data.NotificationCode as WLAN_NOTIFICATION_ACM {
        c if c == wlan_notification_acm_scan_complete => Event::ScanFinished,
        // An adapter that is pulled out or turned off is gone just the same.
        c if c == wlan_notification_acm_disconnected
            || c == wlan_notification_acm_interface_removal =>
        {
            Event::Disconnected
        }
        _ => return,
    };
    let id = AdapterId(to_u128(&data.InterfaceGuid));
    let mut events = events.lock().unwrap_or_else(|e| e.into_inner());
    events.push((Instant::now(), id, event));
}

impl Radio for Client {
    fn adapters(&self) -> Result<Vec<Adapter>, Error> {
        let mut list: *mut WLAN_INTERFACE_INFO_LIST = null_mut();
        // SAFETY: valid handle and out-pointer.
        let code = unsafe { WlanEnumInterfaces(self.0, null(), &mut list) };
        check("WlanEnumInterfaces", code)?;
        // SAFETY: on success `list` points to a header followed by
        // `dwNumberOfItems` entries, owned by us until WlanFreeMemory.
        unsafe {
            let first = (&raw const (*list).InterfaceInfo).cast::<WLAN_INTERFACE_INFO>();
            let items = std::slice::from_raw_parts(first, (*list).dwNumberOfItems as usize);
            let adapters = items.iter().map(adapter).collect();
            WlanFreeMemory(list.cast());
            Ok(adapters)
        }
    }

    fn get(&self, id: AdapterId, tweak: Tweak) -> Result<bool, Error> {
        // SAFETY: these opcodes return a BOOL.
        let value: i32 = unsafe { self.query(id, opcode(tweak))? };
        Ok(value != 0)
    }

    fn set(&self, id: AdapterId, tweak: Tweak, value: bool) -> Result<(), Error> {
        let guid = GUID::from_u128(id.0);
        let value = i32::from(value);
        // SAFETY: valid handle and GUID; `value` is a BOOL of the stated size.
        let code = unsafe {
            WlanSetInterface(
                self.0,
                &guid,
                opcode(tweak),
                size_of::<i32>() as u32,
                (&raw const value).cast(),
                null(),
            )
        };
        check("WlanSetInterface", code)
    }
}

fn opcode(tweak: Tweak) -> WLAN_INTF_OPCODE {
    match tweak {
        Tweak::Autoconfig => wlan_intf_opcode_autoconf_enabled,
        Tweak::BackgroundScan => wlan_intf_opcode_background_scan_enabled,
        Tweak::StreamingMode => wlan_intf_opcode_media_streaming_mode,
    }
}

#[allow(non_upper_case_globals)] // names from the Windows headers
fn adapter(info: &WLAN_INTERFACE_INFO) -> Adapter {
    let name = &info.strInterfaceDescription;
    let len = name.iter().position(|&c| c == 0).unwrap_or(name.len());
    Adapter {
        id: AdapterId(to_u128(&info.InterfaceGuid)),
        name: String::from_utf16_lossy(&name[..len]),
        link: match info.isState {
            wlan_interface_state_connected => Link::Connected,
            wlan_interface_state_associating
            | wlan_interface_state_discovering
            | wlan_interface_state_authenticating => Link::Connecting,
            wlan_interface_state_not_ready => Link::NotReady,
            _ => Link::Disconnected,
        },
    }
}

fn to_u128(g: &GUID) -> u128 {
    (u128::from(g.data1) << 96)
        | (u128::from(g.data2) << 80)
        | (u128::from(g.data3) << 64)
        | u128::from(u64::from_be_bytes(g.data4))
}

pub(crate) fn check(call: &'static str, code: u32) -> Result<(), Error> {
    if code == 0 {
        Ok(())
    } else {
        Err(Error { call, code })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn guid_survives_the_round_trip() {
        let n = 0xabe95b01_9974_418f_b934_f79f5bf8e79b;
        assert_eq!(to_u128(&GUID::from_u128(n)), n);
    }

    #[test]
    fn finds_what_a_router_announces() {
        // Its name, "ab", then the load, then 802.11k, then a damaged element.
        let announced = [
            0, 2, b'a', b'b', 11, 5, 4, 0, 51, 0, 0, 70, 1, 0x02, 9, 200, 1,
        ];
        assert_eq!(element(&announced, 0), Some(&b"ab"[..]));
        assert_eq!(element(&announced, RADIO_MEASUREMENT), Some(&[0x02][..]));
        let load = element(&announced, CHANNEL_LOAD).and_then(busy);
        assert_eq!(load, Some(0.2));
        assert_eq!(element(&announced, b'a'), None, "that is contents");
        assert_eq!(element(&announced, 9), None, "that is cut off");
        assert_eq!(element(&[], 0), None);
        assert_eq!(busy(&[4, 0]), None);
        assert_eq!(busy(&[4, 0, 0, 0, 0]), None, "that is not measured");
    }

    #[test]
    fn converts_windows_time() {
        let day = Duration::from_secs(24 * 60 * 60);
        assert_eq!(system_time(116_445_600_000_000_000), UNIX_EPOCH + day);
        assert_eq!(system_time(0), UNIX_EPOCH);
    }
}
