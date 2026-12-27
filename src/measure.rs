//! Takes the measurements for a lag check: pings the router and the internet
//! for about a minute, and notes what Windows and the Wi-Fi card do meanwhile.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::Networking::WinSock::{
    AF_INET, SOCKADDR_IN, SOCKADDR_INET, SOCKET_ADDRESS,
};
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;

use crate::engine::{AdapterId, Error, Radio, Tweak};
use crate::lag::{Nearby, Ping, PowerSaving, Recording};
use crate::wlan::{check, Client, Event, EventLog};

/// Windows scans once a minute, so this is sure to include a whole scan.
pub const LENGTH: Duration = Duration::from_secs(65);
/// About as often as a game talks to its server.
const PING_EVERY: Duration = Duration::from_millis(40);
/// Often enough to notice a freeze, without bothering someone else's server.
const PING_INTERNET_EVERY: Duration = Duration::from_millis(200);
/// Public servers that answer pings all over the world, Cloudflare's and
/// Google's. With two of them, trouble at one isn't mistaken for lag.
const INTERNET: [[u8; 4]; 2] = [[1, 1, 1, 1], [8, 8, 8, 8]];
const LOOK_EVERY: Duration = Duration::from_secs(5);
const TIMEOUT: Duration = Duration::from_secs(1);

/// Measures for `LENGTH`, or until `on_ping` returns false. That is called on
/// other threads with every ping as it comes in, and with what was pinged: 0
/// is the router, 1 and 2 are servers on the internet.
pub fn run(
    id: AdapterId,
    on_ping: impl Fn(usize, Ping) -> bool + Sync,
) -> Result<Recording, Error> {
    let adapter = luid(id)?;
    let router = Route::through(adapter)?;
    let [cloudflare, google] = INTERNET.map(|address| Route {
        to: u32::from_ne_bytes(address),
        ..router
    });
    let targets = [
        (router, PING_EVERY),
        (cloudflare, PING_INTERNET_EVERY),
        (google, PING_INTERNET_EVERY),
    ];
    let client = Client::open()?;
    let log = EventLog::open()?;
    let settings = Tweak::ALL.map(|tweak| client.get(id, tweak).ok());
    let traffic_before = traffic(adapter);
    let (start, clock) = (Instant::now(), SystemTime::now());

    let mut signals = Vec::new();
    let mut mhz = client.frequency(id).ok();
    let mut loads = Vec::new();
    let mut nearby: Option<Nearby> = None;
    let mut list_error = None;
    let mut look = || {
        signals.extend(client.signal(id));
        match client.nearby(id) {
            Ok(seen) => {
                let nearby = nearby.get_or_insert_default();
                nearby.uses_80211k |= seen.router_uses_80211k;
                mhz = Some(seen.mhz);
                loads.extend(seen.busy);
                let heard = seen.far.iter().filter_map(|t| t.duration_since(clock).ok());
                nearby.away.extend(heard.map(|t| t.as_secs_f32()));
            }
            Err(e) => list_error = Some(e.code),
        }
    };

    let ping_along = |target: usize| {
        let (route, every) = targets[target];
        let mut pinger = Pinger::new(route)?;
        let mut pings = Vec::new();
        let (mut next, mut wanted) = (Duration::ZERO, true);
        loop {
            let now = start.elapsed();
            wanted &= now < LENGTH;
            if wanted && now >= next {
                pinger.send(now.as_secs_f32());
                next = (next + every).max(now);
            }
            if !wanted && (pinger.waiting.is_empty() || now > LENGTH + 2 * TIMEOUT) {
                return Ok(pings);
            }
            pinger.wait(if wanted { next - now } else { every });
            while let Some(ping) = pinger.oldest_done() {
                pings.push(ping);
                wanted &= on_ping(target, ping);
            }
        }
    };

    // Looking around may take a moment, so the pings get their own threads.
    // Nothing is sent over the channel: it closes when they are done.
    let (pinging, pings_done) = mpsc::channel::<()>();
    let [pings, cloudflare, google] = thread::scope(|scope| {
        let threads = [0, 1, 2].map(|target| {
            let (ping_along, pinging) = (&ping_along, pinging.clone());
            scope.spawn(move || {
                let _pinging = pinging;
                ping_along(target)
            })
        });
        drop(pinging);
        look();
        while pings_done.recv_timeout(LOOK_EVERY) == Err(RecvTimeoutError::Timeout) {
            look();
        }
        look();
        threads.map(|thread| thread.join().expect("the ping threads do not panic"))
    });

    if let Some(nearby) = &mut nearby {
        // A network not heard again shows up in every later look.
        nearby.away.sort_by(f32::total_cmp);
        nearby.away.dedup();
    }
    let events = log.events(id);
    Ok(Recording {
        pings: pings?,
        internet: [cloudflare?, google?],
        windows_scans: events
            .iter()
            .filter(|(_, e)| *e == Event::ScanFinished)
            .map(|(at, _)| at.duration_since(start).as_secs_f32())
            .collect(),
        disconnected: events.iter().any(|(_, e)| *e == Event::Disconnected),
        nearby,
        list_error,
        signal: signals
            .iter()
            .sum::<i32>()
            .checked_div(signals.len() as i32),
        mhz,
        busy: (!loads.is_empty()).then(|| loads.iter().sum::<f32>() / loads.len() as f32),
        settings,
        traffic: traffic_before
            .zip(traffic(adapter))
            .map(|(before, after)| [0, 1].map(|way| after[way].saturating_sub(before[way]))),
        power_saving: power_saving(),
    })
}

/// Whether Windows reaches the internet through this adapter.
pub fn is_in_use(id: AdapterId) -> bool {
    // SAFETY: all-zero is a valid value for all three, and an IPv4 address is
    // filled in as such.
    unsafe {
        let mut to: SOCKADDR_INET = std::mem::zeroed();
        to.Ipv4.sin_family = AF_INET;
        to.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(INTERNET[0]);
        let mut route: MIB_IPFORWARD_ROW2 = std::mem::zeroed();
        let mut from: SOCKADDR_INET = std::mem::zeroed();
        let code = GetBestRoute2(null(), 0, null(), &to, 0, &mut route, &mut from);
        code == NO_ERROR && luid(id).is_ok_and(|a| a.Value == route.InterfaceLuid.Value)
    }
}

fn luid(id: AdapterId) -> Result<NET_LUID_LH, Error> {
    let mut luid = NET_LUID_LH { Value: 0 };
    // SAFETY: valid pointers to a GUID and an out-parameter.
    let code = unsafe { ConvertInterfaceGuidToLuid(&GUID::from_u128(id.0), &mut luid) };
    check("ConvertInterfaceGuidToLuid", code)?;
    Ok(luid)
}

/// How many bytes the adapter has received and sent so far.
fn traffic(adapter: NET_LUID_LH) -> Option<[u64; 2]> {
    // SAFETY: all-zero is a valid value, and the adapter to look up is set.
    unsafe {
        let mut row: MIB_IF_ROW2 = std::mem::zeroed();
        row.InterfaceLuid = adapter;
        (GetIfEntry2(&mut row) == NO_ERROR).then_some([row.InOctets, row.OutOctets])
    }
}

/// What the power plan lets the Wi-Fi card do at the moment.
fn power_saving() -> Option<PowerSaving> {
    // "Wireless Adapter Settings" and in it "Power Saving Mode".
    const GROUP: GUID = GUID::from_u128(0x19cbb8fa_5279_450e_9fac_8a3d5fedd0c1);
    const SETTING: GUID = GUID::from_u128(0x12bbebe6_58d6_4636_95bb_3217ef867c1a);

    // SAFETY: every pointer is valid for its call, and the plan's GUID is
    // freed once, as documented.
    unsafe {
        let mut status: SYSTEM_POWER_STATUS = std::mem::zeroed();
        let on_battery = GetSystemPowerStatus(&mut status) != 0 && status.ACLineStatus == 0;
        let mut plan = null_mut();
        if PowerGetActiveScheme(null_mut(), &mut plan) != NO_ERROR {
            return None;
        }
        let mut level = 0;
        let code = if on_battery {
            PowerReadDCValueIndex(null_mut(), plan, &GROUP, &SETTING, &mut level)
        } else {
            PowerReadACValueIndex(null_mut(), plan, &GROUP, &SETTING, &mut level)
        };
        LocalFree(plan.cast());
        (code == NO_ERROR).then_some(PowerSaving { level, on_battery })
    }
}

/// The adapter's own address and the one to ping, in the form Windows uses.
/// Giving both keeps the pings on Wi-Fi when a cable is plugged in as well.
#[derive(Clone, Copy)]
struct Route {
    from: u32,
    to: u32,
}

impl Route {
    fn through(luid: NET_LUID_LH) -> Result<Self, Error> {
        let flags = GAA_FLAG_INCLUDE_GATEWAYS
            | GAA_FLAG_SKIP_ANYCAST
            | GAA_FLAG_SKIP_MULTICAST
            | GAA_FLAG_SKIP_DNS_SERVER;
        let mut buffer = vec![0u64; 2048]; // 16 KB, as Microsoft suggests
        loop {
            let mut size = size_of_val(&buffer[..]) as u32;
            // SAFETY: the buffer is aligned and its real size is passed.
            let code = unsafe {
                let buffer = buffer.as_mut_ptr().cast();
                GetAdaptersAddresses(AF_INET.into(), flags, null(), buffer, &mut size)
            };
            if code != ERROR_BUFFER_OVERFLOW {
                check("GetAdaptersAddresses", code)?;
                break;
            }
            buffer.resize(size as usize / 8 + 1, 0);
        }

        // SAFETY: on success the buffer starts with a linked list whose
        // pointers all lead into the buffer. Only IPv4 was asked for.
        unsafe {
            let address = |a: &SOCKET_ADDRESS| {
                let address = a.lpSockaddr.cast::<SOCKADDR_IN>();
                (*address).sin_addr.S_un.S_addr
            };
            let mut next = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            while let Some(adapter) = next.as_ref() {
                let from = adapter.FirstUnicastAddress.as_ref();
                let to = adapter.FirstGatewayAddress.as_ref();
                if let (true, Some(from), Some(to)) = (adapter.Luid.Value == luid.Value, from, to) {
                    return Ok(Route {
                        from: address(&from.Address),
                        to: address(&to.Address),
                    });
                }
                next = adapter.Next;
            }
        }
        Err(Error {
            call: "Finding the router's address",
            code: ERROR_NOT_FOUND,
        })
    }
}

/// Sends pings at a steady pace, whether or not earlier ones have come back. A
/// game doesn't wait for that either.
struct Pinger {
    icmp: HANDLE,
    /// Wakes us up in time for the next ping.
    timer: HANDLE,
    route: Route,
    /// Pings still under way, oldest first. Windows writes to them, so each
    /// stays where it is until it is done.
    waiting: VecDeque<*mut Sent>,
}

struct Sent {
    at: f32,
    since: Instant,
    /// How long the reply took, in ms, or how long we waited in vain.
    took: f32,
    done: bool,
    reply: [u64; 64], // plenty for one reply and what Windows adds
}

impl Pinger {
    fn new(route: Route) -> Result<Self, Error> {
        // SAFETY: only null pointers are passed; both handles are closed on drop.
        unsafe {
            let failed = |call| Error {
                call,
                code: GetLastError(),
            };
            let icmp = IcmpCreateFile();
            if icmp == INVALID_HANDLE_VALUE {
                return Err(failed("IcmpCreateFile"));
            }
            let exact = CREATE_WAITABLE_TIMER_HIGH_RESOLUTION;
            let mut timer = CreateWaitableTimerExW(null(), null(), exact, TIMER_ALL_ACCESS);
            if timer.is_null() {
                // Windows 10 can do that only since version 1803.
                timer = CreateWaitableTimerExW(null(), null(), 0, TIMER_ALL_ACCESS);
            }
            if timer.is_null() {
                let error = failed("CreateWaitableTimerExW");
                IcmpCloseHandle(icmp);
                return Err(error);
            }
            Ok(Pinger {
                icmp,
                timer,
                route,
                waiting: VecDeque::new(),
            })
        }
    }

    fn send(&mut self, at: f32) {
        static DATA: [u8; 32] = [0; 32];
        let ping = Box::into_raw(Box::new(Sent {
            at,
            since: Instant::now(),
            took: 0.0,
            done: false,
            reply: [0; 64],
        }));
        // SAFETY: `ping` is freed only once it is done. Until then nobody else
        // writes to it, because `on_reply` only runs while this thread waits.
        unsafe {
            let result = IcmpSendEcho2Ex(
                self.icmp,
                null_mut(),
                Some(on_reply),
                ping.cast(),
                self.route.from,
                self.route.to,
                DATA.as_ptr().cast(),
                DATA.len() as u16,
                null(),
                (&raw mut (*ping).reply).cast(),
                size_of::<[u64; 64]>() as u32,
                TIMEOUT.as_millis() as u32,
            );
            // Otherwise it never left, for example because Wi-Fi is gone.
            let under_way = result == ERROR_IO_PENDING || GetLastError() == ERROR_IO_PENDING;
            (*ping).done = !under_way;
        }
        self.waiting.push_back(ping);
    }

    /// Lets replies come in for a while. Returns early if one does.
    fn wait(&self, time: Duration) {
        let due = -(time.as_nanos() as i64 / 100); // negative: from now on
                                                   // SAFETY: our own timer; no callback is passed.
        unsafe {
            SetWaitableTimer(self.timer, &due, 0, None, null(), 0);
            WaitForSingleObjectEx(self.timer, INFINITE, 1);
        }
    }

    /// Takes the oldest ping, once it is clear what became of it.
    fn oldest_done(&mut self) -> Option<Ping> {
        let oldest = *self.waiting.front()?;
        // SAFETY: made by `send` and freed only here, once Windows is done with
        // it. The reply is aligned, and zeroed if there was none.
        unsafe {
            if !(*oldest).done {
                return None;
            }
            self.waiting.pop_front();
            let mut ping = Box::from_raw(oldest);
            let reply = ping.reply.as_mut_ptr();
            let replies = IcmpParseReplies(reply.cast(), size_of::<[u64; 64]>() as u32);
            let status = (*reply.cast::<ICMP_ECHO_REPLY>()).Status;
            Some(Ping {
                at: ping.at,
                ms: (replies > 0 && status == IP_SUCCESS).then_some(ping.took),
            })
        }
    }
}

unsafe extern "system" fn on_reply(ping: *mut c_void, _: *mut IO_STATUS_BLOCK, _: u32) {
    let ping = ping.cast::<Sent>();
    // SAFETY: what `send` passed on, and it is not freed before this.
    unsafe {
        (*ping).took = (*ping).since.elapsed().as_secs_f32() * 1000.0;
        (*ping).done = true;
    }
}

impl Drop for Pinger {
    fn drop(&mut self) {
        // Pings that Windows never finished stay in memory, as it may still
        // write to them.
        // SAFETY: opened in `new` and closed only here.
        unsafe {
            IcmpCloseHandle(self.icmp);
            CloseHandle(self.timer);
        }
    }
}
