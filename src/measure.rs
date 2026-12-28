//! Takes the measurements for a lag check: pings the router and the internet
//! for one to five minutes, and notes what Windows and the Wi-Fi card do
//! meanwhile.

use std::collections::VecDeque;
use std::ffi::c_void;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::Relaxed};
use std::sync::mpsc::{self, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::core::{s, w, GUID};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::NetworkManagement::Ndis::{IfOperStatusUp, NET_LUID_LH};
use windows_sys::Win32::Networking::WinSock::{
    NetworkConnectivityLevelHintInternetAccess, AF_INET, NL_NETWORK_CONNECTIVITY_HINT, SOCKADDR_IN,
    SOCKADDR_INET, SOCKET_ADDRESS,
};
use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
use windows_sys::Win32::System::Power::*;
use windows_sys::Win32::System::Threading::*;
use windows_sys::Win32::System::IO::IO_STATUS_BLOCK;
use windows_sys::Win32::UI::WindowsAndMessaging::{DEVICE_NOTIFY_CALLBACK, PBT_APMSUSPEND};

use crate::driver::Driver;
use crate::engine::{AdapterId, Error, Radio, Tweak};
use crate::lag::{Ended, Ping, PowerSaving, Recording, Vpn};
use crate::wlan::{check, Client, Event, EventLog};

/// Nothing can be said before this. Windows scans once a minute, so this is
/// sure to include a whole scan.
pub const SHORTEST: Duration = Duration::from_secs(65);
/// Lag that comes and goes takes longer, but nobody wants to wait for more.
pub const LONGEST: Duration = Duration::from_secs(300);
const JUDGE_EVERY: Duration = Duration::from_secs(30);
/// About as often as a game talks to its server.
const PING_EVERY: Duration = Duration::from_millis(40);
/// Often enough to notice a freeze, without bothering someone else's server.
const PING_INTERNET_EVERY: Duration = Duration::from_millis(200);
/// Public servers that answer pings all over the world, Cloudflare's and
/// Google's. With two of them, trouble at one isn't mistaken for lag.
const INTERNET: [[u8; 4]; 2] = [[1, 1, 1, 1], [8, 8, 8, 8]];
const LOOK_EVERY: Duration = Duration::from_secs(5);
/// With this much time between two looks, the PC slept or Windows stopped this
/// program, even if nobody announced it.
const ASLEEP: Duration = Duration::from_secs(10);
const TIMEOUT: Duration = Duration::from_secs(1);

/// Two settings of a power plan, each with the group it is in: "Power Saving
/// Mode" under "Wireless Adapter Settings", and "Link State Power Management"
/// under "PCI Express".
const WIRELESS: [GUID; 2] = [
    GUID::from_u128(0x19cbb8fa_5279_450e_9fac_8a3d5fedd0c1),
    GUID::from_u128(0x12bbebe6_58d6_4636_95bb_3217ef867c1a),
];
const PCI_EXPRESS: [GUID; 2] = [
    GUID::from_u128(0x501a4d13_42af_4429_9fd1_a8218c268e20),
    GUID::from_u128(0xee12f906_d277_404b_b6da_e5fa1a576df5),
];

/// Pings the router and the internet, and looks around meanwhile. Takes
/// `LONGEST` at most. `on_start` hears how a VPN is involved. Ends sooner once `enough` says so, which is asked after
/// `SHORTEST` and then every now and then, or once `on_ping` returns false.
/// That gets every ping as it comes in, and what was pinged: 0 is the router, 1
/// and 2 are servers on the internet.
///
/// Also ends when something changes that the result depends on. The recording
/// then has only what came before that, however little it is.
pub fn run(
    id: AdapterId,
    on_start: impl FnOnce(Vpn),
    mut on_ping: impl FnMut(usize, Ping) -> bool,
    mut enough: impl FnMut(&Recording) -> bool,
) -> Result<Recording, Error> {
    let _awake = Awake::keep();
    let naps = Naps::watch();
    let adapter = luid(id)?;
    let (router, by_cable) = Route::through(adapter)?;
    // A game's packets go through the VPN, and some VPNs block whatever goes
    // around them. If there is a cable as well, the VPN may not use the Wi-Fi.
    let ways = INTERNET.map(|address| way_to(address).filter(|(way, _)| is_vpn(*way)));
    let vpn = match ways.iter().any(Option::is_some) {
        true if by_cable => Vpn::Around,
        true => Vpn::Through,
        false => Vpn::Off,
    };
    let ways = ways.map(|way| way.filter(|_| vpn == Vpn::Through));
    on_start(vpn);
    let to = |i: usize| Route {
        from: ways[i].map_or(router.from, |(_, from)| from),
        to: u32::from_ne_bytes(INTERNET[i]),
    };
    let [cloudflare, google] = [to(0), to(1)];
    let targets = [
        (router, PING_EVERY),
        (cloudflare, PING_INTERNET_EVERY),
        (google, PING_INTERNET_EVERY),
    ];
    let client = Client::open()?;
    let log = EventLog::open()?;
    let settings = || Tweak::ALL.map(|tweak| client.get(id, tweak).ok());
    // Complete at any time, so that it can be judged in between.
    let mut seen = Recording {
        settings: settings(),
        mhz: client.frequency(id).ok(),
        driver: Driver::of(id),
        vpn,
        ..Recording::default()
    };
    // A VPN that connects anew may give the PC another address.
    let through = vpn == Vpn::Through;
    let way = || way_to(INTERNET[0]).map(|(way, from)| (number(way), through.then_some(from)));
    let first_way = way().filter(|(way, _)| through || *way == number(adapter));
    let before = counters(adapter);
    let (start, clock) = (Instant::now(), SystemTime::now());

    let (mut signals, mut loads) = (Vec::new(), Vec::new());
    let mut access_point = None;
    let (mut arrived, mut looked) = (0.0, 0.0);
    // Adds what there is to see. Returns why the check is over, if it is.
    let mut look = |seen: &mut Recording| {
        let now = start.elapsed().as_secs_f32();
        let (signal, networks) = (client.signal(id), client.nearby(id));
        let (events, after) = (log.events(id), counters(adapter));
        let settings = settings();
        let other_way = first_way.is_some() && way().is_some_and(|way| Some(way) != first_way);

        // The result depends on these, so they have to stay the same. Sleep and
        // other connections come first: they make Windows drop the Wi-Fi.
        if naps.any() || now - looked > ASLEEP.as_secs_f32() {
            return Some(Ended::Asleep);
        }
        if other_way {
            return Some(Ended::OtherWay);
        }
        seen.disconnected = events.iter().any(|(_, e)| *e == Event::Disconnected);
        if seen.disconnected {
            return Some(Ended::Done);
        }
        let mut pairs = seen.settings.iter().zip(&settings);
        if pairs.any(|(then, now)| then.is_some() && now.is_some() && then != now) {
            return Some(Ended::Tweaked);
        }

        // Some drivers say 0 dBm when they don't know.
        signals.extend(signal.ok().filter(|dbm| *dbm < 0));
        seen.online = is_online();
        seen.signal = signals
            .iter()
            .sum::<i32>()
            .checked_div(signals.len() as i32);
        match networks {
            Ok(around) => {
                let nearby = seen.nearby.get_or_insert_default();
                nearby.uses_80211k |= around.router_uses_80211k;
                let here = (around.router, around.mhz);
                let before = access_point.replace(here);
                if before.is_some_and(|before| has_moved(before, here)) {
                    seen.moved.push(now);
                    arrived = now;
                }
                let since = |at: &SystemTime| at.duration_since(clock).ok();
                let heard = around.far.iter().filter_map(since);
                // Seen from a new channel, the old one may be far away. That the
                // card was there before is no scan.
                let heard = heard.map(|t| t.as_secs_f32()).filter(|t| *t >= arrived);
                nearby.away.extend(heard);
                // A network not heard again shows up in every later look.
                nearby.away.sort_by(f32::total_cmp);
                nearby.away.dedup();
                seen.mhz = Some(around.mhz);
                loads.extend(around.busy);
                seen.busy =
                    (!loads.is_empty()).then(|| loads.iter().sum::<f32>() / loads.len() as f32);
            }
            Err(e) => seen.list_error = Some(e.code),
        }
        let scans = events.iter().filter(|(_, e)| *e == Event::ScanFinished);
        seen.windows_scans = scans
            .map(|(at, _)| at.duration_since(start).as_secs_f32())
            .collect();
        if let (Some(before), Some(after)) = (&before, after) {
            let bytes = [
                after.InOctets.saturating_sub(before.InOctets),
                after.OutOctets.saturating_sub(before.OutOctets),
            ];
            seen.traffic.push((now, bytes));
            let speeds = [after.ReceiveLinkSpeed, after.TransmitLinkSpeed];
            seen.link_speed = Some(speeds).filter(|s| !s.contains(&u64::MAX)); // stands for unknown
            let fastest = seen.link_speed.map_or(0, |[down, up]| down.max(up));
            seen.mhz = seen.mhz.filter(|mhz| fits(*mhz, fastest));
        }
        seen.power_saving = stronger(seen.power_saving, power_saving(WIRELESS));
        seen.pci_express = stronger(seen.pci_express, power_saving(PCI_EXPRESS));
        looked = start.elapsed().as_secs_f32();
        None
    };

    let stop = AtomicBool::new(false);
    let ping_along = |target: usize, tell: &Sender<Result<(usize, Ping), Error>>| {
        let (route, every) = targets[target];
        let mut pinger = Pinger::new(route)?;
        let mut next = Duration::ZERO;
        loop {
            let now = start.elapsed();
            let wanted = now < LONGEST && !stop.load(Relaxed);
            if wanted && now >= next {
                pinger.send(now.as_secs_f32());
                next = (next + every).max(now);
            }
            if !wanted && pinger.waiting.is_empty() {
                return Ok(());
            }
            pinger.wait(if wanted { next - now } else { every });
            while let Some(ping) = pinger.oldest_done() {
                let _ = tell.send(Ok((target, ping))); // is heard until the end
            }
        }
    };

    // Looking around may take a moment, so the pings get their own threads.
    let (tell, heard) = mpsc::channel();
    let mut ended = thread::scope(|scope| {
        for target in 0..targets.len() {
            let (ping_along, tell) = (&ping_along, tell.clone());
            scope.spawn(move || {
                if let Err(e) = ping_along(target, &tell) {
                    let _ = tell.send(Err(e));
                }
            });
        }
        drop(tell); // so that the channel closes with the last thread

        let keep = |seen: &mut Recording, target: usize, ping| match target {
            0 => seen.pings.push(ping),
            n => seen.internet[n - 1].push(ping),
        };
        let (mut next_look, mut next_question) = (Duration::ZERO, SHORTEST);
        let ended = loop {
            let now = start.elapsed();
            if now >= next_look {
                next_look += LOOK_EVERY;
                if let Some(ended) = look(&mut seen) {
                    break Ok(ended);
                }
                // Right after a look, so that no scan is missing yet.
                if now >= next_question {
                    next_question += JUDGE_EVERY;
                    if enough(&seen) {
                        break Ok(Ended::Done);
                    }
                }
            }
            match heard.recv_timeout(next_look.saturating_sub(start.elapsed())) {
                Ok(Ok((target, ping))) => {
                    keep(&mut seen, target, ping);
                    if !on_ping(target, ping) {
                        break Ok(Ended::Early);
                    }
                }
                Ok(Err(e)) => break Err(e),
                Err(RecvTimeoutError::Timeout) => {}
                Err(RecvTimeoutError::Disconnected) => break Ok(Ended::Done), // time is up
            }
        };
        stop.store(true, Relaxed);
        // Whatever is still under way gets its second.
        for (target, ping) in heard.iter().flatten() {
            keep(&mut seen, target, ping);
        }
        ended
    })?;

    if ended.cut_short().is_none() {
        // For the last seconds, and a PC that slept until time was up.
        ended = look(&mut seen).unwrap_or(ended);
    }
    if ended.cut_short().is_some() {
        // At the last look, everything still was as it should be. A ping under
        // way then may have been caught by what came next.
        seen.cut(looked - TIMEOUT.as_secs_f32());
    }
    seen.ended = ended;
    Ok(seen)
}

/// Keeps the PC from falling asleep for as long as it exists. The screen may
/// still turn off, which doesn't bother the Wi-Fi.
struct Awake;

impl Awake {
    fn keep() -> Self {
        // SAFETY: only leaves a wish with Windows, on behalf of this thread.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS | ES_SYSTEM_REQUIRED) };
        Awake
    }
}

impl Drop for Awake {
    fn drop(&mut self) {
        // SAFETY: takes it back, on the same thread.
        unsafe { SetThreadExecutionState(ES_CONTINUOUS) };
    }
}

/// Whether an access point (its address and channel in MHz) is another one, or
/// changed its channel. A card may also hear one on the channel next to its own.
fn has_moved(before: ([u8; 6], u32), now: ([u8; 6], u32)) -> bool {
    before.0 != now.0 || before.1.abs_diff(now.1) > 30
}

/// How often the PC went to sleep since this program started.
static NAPS: AtomicU32 = AtomicU32::new(0);

/// Notices when the PC goes to sleep, as it does once the lid is closed. Even
/// after a short nap, the Wi-Fi may have to connect again, which is no lag.
struct Naps {
    before: u32,
    /// Null if Windows won't tell. Then only a long pause gives it away.
    registration: *mut c_void,
}

impl Naps {
    fn watch() -> Self {
        let mut naps = Naps {
            before: NAPS.load(Relaxed),
            registration: null_mut(),
        };
        let mut hear = DEVICE_NOTIFY_SUBSCRIBE_PARAMETERS {
            Callback: Some(count_naps),
            Context: null_mut(),
        };
        // SAFETY: Windows copies the parameters, and the function always exists.
        let error = unsafe {
            PowerRegisterSuspendResumeNotification(
                DEVICE_NOTIFY_CALLBACK,
                (&raw mut hear).cast(),
                &mut naps.registration,
            )
        };
        if error != ERROR_SUCCESS {
            naps.registration = null_mut();
        }
        naps
    }

    fn any(&self) -> bool {
        NAPS.load(Relaxed) != self.before
    }
}

impl Drop for Naps {
    fn drop(&mut self) {
        if !self.registration.is_null() {
            // SAFETY: registered in `watch`, and taken back only here.
            unsafe { PowerUnregisterSuspendResumeNotification(self.registration as HPOWERNOTIFY) };
        }
    }
}

/// Windows calls this on a thread of its own right before the PC falls asleep.
unsafe extern "system" fn count_naps(_: *const c_void, event: u32, _: *const c_void) -> u32 {
    if event == PBT_APMSUSPEND {
        NAPS.fetch_add(1, Relaxed);
    }
    ERROR_SUCCESS
}

/// Someone may plug in the PC or pull the plug during a check. What saved more
/// power is what could cause lag.
fn stronger(one: Option<PowerSaving>, other: Option<PowerSaving>) -> Option<PowerSaving> {
    [one, other].into_iter().flatten().max_by_key(|p| p.level)
}

/// Whether Windows reaches the internet through this adapter.
pub fn is_in_use(id: AdapterId) -> bool {
    let is_it = |way| luid(id).is_ok_and(|it| number(it) == number(way));
    way_to(INTERNET[0]).is_some_and(|(way, _)| is_it(way))
}

fn number(adapter: NET_LUID_LH) -> u64 {
    // SAFETY: a number and its parts, so either way of reading it is fine.
    unsafe { adapter.Value }
}

/// The adapter through which Windows reaches an address, and the PC's own
/// address there. `None` if it can't reach it.
fn way_to(address: [u8; 4]) -> Option<(NET_LUID_LH, u32)> {
    // SAFETY: all-zero is a valid value for all three, and IPv4 addresses are
    // filled in and read as such.
    unsafe {
        let mut to: SOCKADDR_INET = std::mem::zeroed();
        to.Ipv4.sin_family = AF_INET;
        to.Ipv4.sin_addr.S_un.S_addr = u32::from_ne_bytes(address);
        let mut route: MIB_IPFORWARD_ROW2 = std::mem::zeroed();
        let mut from: SOCKADDR_INET = std::mem::zeroed();
        let code = GetBestRoute2(null(), 0, null(), &to, 0, &mut route, &mut from);
        (code == NO_ERROR).then_some((route.InterfaceLuid, from.Ipv4.sin_addr.S_un.S_addr))
    }
}

/// Whether that adapter belongs to a VPN: it only exists in software.
fn is_vpn(adapter: NET_LUID_LH) -> bool {
    counters(adapter).is_some_and(|row| {
        let length = row.Description.iter().position(|c| *c == 0).unwrap_or(0);
        let name = String::from_utf16_lossy(&row.Description[..length]);
        // The first flag is HardwareInterface.
        let hardware = row.InterfaceAndOperStatusFlags._bitfield & 1 != 0;
        looks_like_vpn(hardware, &name)
    })
}

/// Whether a card can be that fast at this frequency. The number of a channel
/// alone can mean 2.4 as well as 6 GHz, see `Client::frequency`.
fn fits(mhz: u32, bits_per_second: u64) -> bool {
    mhz > 3000 || bits_per_second <= 700_000_000
}

/// The adapters of Hyper-V and of a network bridge are software too, but lead
/// straight to the network.
fn looks_like_vpn(hardware: bool, name: &str) -> bool {
    let direct = ["Hyper-V", "Microsoft Network Adapter Multiplexor"];
    !hardware && !direct.iter().any(|start| name.starts_with(start))
}

/// Whether Windows thinks that the internet works. Windows 10 can't be asked
/// before version 2004.
fn is_online() -> Option<bool> {
    type Ask = unsafe extern "system" fn(*mut NL_NETWORK_CONNECTIVITY_HINT) -> WIN32_ERROR;
    // SAFETY: the function has this signature wherever it exists, and all-zero
    // is a valid value for what it fills in.
    unsafe {
        let library = GetModuleHandleW(w!("iphlpapi.dll"));
        let ask = GetProcAddress(library, s!("GetNetworkConnectivityHint"))?;
        let ask = std::mem::transmute::<unsafe extern "system" fn() -> isize, Ask>(ask);
        let mut hint: NL_NETWORK_CONNECTIVITY_HINT = std::mem::zeroed();
        let known = ask(&mut hint) == NO_ERROR;
        known.then_some(hint.ConnectivityLevel == NetworkConnectivityLevelHintInternetAccess)
    }
}

fn luid(id: AdapterId) -> Result<NET_LUID_LH, Error> {
    let mut luid = NET_LUID_LH { Value: 0 };
    // SAFETY: valid pointers to a GUID and an out-parameter.
    let code = unsafe { ConvertInterfaceGuidToLuid(&GUID::from_u128(id.0), &mut luid) };
    check("ConvertInterfaceGuidToLuid", code)?;
    Ok(luid)
}

/// What Windows counts for the adapter, and how fast its link is.
fn counters(adapter: NET_LUID_LH) -> Option<MIB_IF_ROW2> {
    // SAFETY: all-zero is a valid value, and the adapter to look up is set.
    unsafe {
        let mut row: MIB_IF_ROW2 = std::mem::zeroed();
        row.InterfaceLuid = adapter;
        (GetIfEntry2(&mut row) == NO_ERROR).then_some(row)
    }
}

/// How much power the current plan saves there at the moment.
fn power_saving([group, setting]: [GUID; 2]) -> Option<PowerSaving> {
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
            PowerReadDCValueIndex(null_mut(), plan, &group, &setting, &mut level)
        } else {
            PowerReadACValueIndex(null_mut(), plan, &group, &setting, &mut level)
        };
        LocalFree(plan.cast());

        // On PCs with Modern Standby, the power options leave out most settings.
        let mut pc: SYSTEM_POWER_CAPABILITIES = std::mem::zeroed();
        let modern_standby = GetPwrCapabilities(&mut pc) != 0 && pc.AoAc != 0;
        let flags = PowerReadSettingAttributes(&group, &setting);
        let listed = flags & POWER_ATTRIBUTE_HIDE == 0
            && (!modern_standby || flags & POWER_ATTRIBUTE_SHOW_AOAC != 0);
        (code == NO_ERROR).then_some(PowerSaving {
            level,
            on_battery,
            listed,
        })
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
    /// From this adapter to its router, and whether a cable leads to one too.
    fn through(luid: NET_LUID_LH) -> Result<(Self, bool), Error> {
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
            let (mut route, mut by_cable) = (None, false);
            let mut next = buffer.as_ptr().cast::<IP_ADAPTER_ADDRESSES_LH>();
            while let Some(adapter) = next.as_ref() {
                next = adapter.Next;
                let from = adapter.FirstUnicastAddress.as_ref();
                let to = adapter.FirstGatewayAddress.as_ref();
                let (Some(from), Some(to)) = (from, to) else {
                    continue;
                };
                if adapter.Luid.Value == luid.Value {
                    route = Some(Route {
                        from: address(&from.Address),
                        to: address(&to.Address),
                    });
                } else if adapter.OperStatus == IfOperStatusUp {
                    by_cable |= !is_vpn(adapter.Luid);
                }
            }
            route.map(|route| (route, by_cable)).ok_or(Error {
                call: "Finding the router's address",
                code: ERROR_NOT_FOUND,
            })
        }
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
            if !(*oldest).done && (*oldest).since.elapsed() < 3 * TIMEOUT {
                return None;
            }
            self.waiting.pop_front();
            if !(*oldest).done {
                // Windows forgot about it, and the others must not wait for
                // it. It stays in memory, as Windows may still write to it.
                let at = (*oldest).at;
                return Some(Ping { at, ms: None });
            }
            let mut ping = Box::from_raw(oldest);
            let reply = ping.reply.as_mut_ptr();
            let replies = IcmpParseReplies(reply.cast(), size_of::<[u64; 64]>() as u32);
            let reply = &*reply.cast::<ICMP_ECHO_REPLY>();
            // On a busy PC, our time includes how long this thread had to wait
            // its turn. The one that Windows takes doesn't, but has no decimals.
            let ms = ping.took.min(reply.RoundTripTime as f32 + 1.0);
            Some(Ping {
                at: ping.at,
                ms: (replies > 0 && reply.Status == IP_SUCCESS).then_some(ms),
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

#[cfg(test)]
mod tests {
    use super::*;
    use windows_sys::Win32::UI::WindowsAndMessaging::PBT_APMRESUMEAUTOMATIC;

    #[test]
    fn notices_another_access_point() {
        let (one, other) = ([1; 6], [2; 6]);
        assert!(!has_moved((one, 5200), (one, 5200)));
        assert!(!has_moved((one, 2437), (one, 2442)), "heard next to it");
        assert!(has_moved((one, 5200), (other, 5200)));
        assert!(has_moved((one, 5200), (one, 5500)));
    }

    #[test]
    fn tells_a_vpn_from_other_adapters() {
        assert!(looks_like_vpn(false, "Cloudflare WARP Interface Tunnel"));
        assert!(looks_like_vpn(false, "TAP-Windows Adapter V9"));
        assert!(!looks_like_vpn(true, "Intel(R) Ethernet Connection"));
        assert!(!looks_like_vpn(false, "Hyper-V Virtual Ethernet Adapter"));
        let bridge = "Microsoft Network Adapter Multiplexor Driver";
        assert!(!looks_like_vpn(false, bridge));
    }

    #[test]
    fn notices_a_nap() {
        let naps = Naps::watch();
        assert!(!naps.registration.is_null(), "Windows doesn't tell");
        // SAFETY: doesn't use its pointers.
        let tell = |event| unsafe { count_naps(null(), event, null()) };
        tell(PBT_APMRESUMEAUTOMATIC);
        assert!(!naps.any());
        tell(PBT_APMSUSPEND);
        assert!(naps.any());
        assert!(!Naps::watch().any(), "that was before");
    }

    #[test]
    fn a_fast_card_is_not_on_the_slow_band() {
        assert!(fits(2412, 144_000_000));
        assert!(fits(2412, 574_000_000));
        assert!(!fits(2412, 1_201_000_000));
        assert!(fits(5200, 1_201_000_000));
    }

    #[test]
    fn remembers_what_saved_more_power() {
        let saving = |level, on_battery| {
            Some(PowerSaving {
                level,
                on_battery,
                listed: true,
            })
        };
        let (plugged_in, battery) = (saving(0, false), saving(2, true));
        assert_eq!(stronger(plugged_in, battery), battery);
        assert_eq!(stronger(battery, plugged_in), battery);
        assert_eq!(stronger(None, plugged_in), plugged_in);
        assert_eq!(stronger(None, None), None);
    }
}
