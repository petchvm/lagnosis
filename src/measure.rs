//! Takes the measurements for a lag check: pings the router and the internet
//! for about a minute, and notes what Windows and the Wi-Fi card do meanwhile.

use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, RecvTimeoutError};
use std::thread;
use std::time::{Duration, Instant, SystemTime};

use windows_sys::core::GUID;
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::NetworkManagement::IpHelper::*;
use windows_sys::Win32::NetworkManagement::Ndis::NET_LUID_LH;
use windows_sys::Win32::Networking::WinSock::{AF_INET, SOCKADDR_IN, SOCKET_ADDRESS};

use crate::engine::{AdapterId, Error, Radio, Tweak};
use crate::lag::{Nearby, Ping, Recording};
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
const TIMEOUT_MS: u32 = 1000;

/// Measures for `LENGTH`, or until `on_ping` returns false. That is called on
/// other threads with every ping as it comes in, and with what was pinged: 0
/// is the router, 1 and 2 are servers on the internet.
pub fn run(
    id: AdapterId,
    on_ping: impl Fn(usize, Ping) -> bool + Sync,
) -> Result<Recording, Error> {
    let router = Route::through(id)?;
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
    let (start, clock) = (Instant::now(), SystemTime::now());

    let mut signals = Vec::new();
    let mut nearby: Option<Nearby> = None;
    let mut look = || {
        signals.extend(client.signal(id));
        if let Ok(seen) = client.nearby(id) {
            let nearby = nearby.get_or_insert_default();
            nearby.uses_80211k |= seen.router_uses_80211k;
            let heard = seen.far.iter().filter_map(|t| t.duration_since(clock).ok());
            nearby.away.extend(heard.map(|t| t.as_secs_f32()));
        }
    };

    let ping_along = |target: usize| {
        let (route, every) = targets[target];
        let pinger = Pinger::new(route)?;
        let mut pings = Vec::new();
        while start.elapsed() < LENGTH {
            let at = start.elapsed();
            let ping = Ping {
                at: at.as_secs_f32(),
                ms: pinger.ping(),
            };
            pings.push(ping);
            if !on_ping(target, ping) {
                break;
            }
            thread::sleep((at + every).saturating_sub(start.elapsed()));
        }
        Ok(pings)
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
        signal: signals
            .iter()
            .sum::<i32>()
            .checked_div(signals.len() as i32),
        settings,
    })
}

/// The adapter's own address and the one to ping, in the form Windows uses.
/// Giving both keeps the pings on Wi-Fi when a cable is plugged in as well.
#[derive(Clone, Copy)]
struct Route {
    from: u32,
    to: u32,
}

impl Route {
    fn through(id: AdapterId) -> Result<Self, Error> {
        let mut luid = NET_LUID_LH { Value: 0 };
        // SAFETY: valid pointers to a GUID and an out-parameter.
        let code = unsafe { ConvertInterfaceGuidToLuid(&GUID::from_u128(id.0), &mut luid) };
        check("ConvertInterfaceGuidToLuid", code)?;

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

struct Pinger {
    icmp: HANDLE,
    route: Route,
}

impl Pinger {
    fn new(route: Route) -> Result<Self, Error> {
        // SAFETY: takes no arguments; the handle is closed on drop.
        let icmp = unsafe { IcmpCreateFile() };
        if icmp == INVALID_HANDLE_VALUE {
            return Err(Error {
                call: "IcmpCreateFile",
                // SAFETY: always safe to call.
                code: unsafe { GetLastError() },
            });
        }
        Ok(Pinger { icmp, route })
    }

    /// Milliseconds until the reply came, or `None` if none did.
    fn ping(&self) -> Option<f32> {
        let data = [0u8; 32];
        let mut reply = [0u64; 64]; // plenty for one reply and what Windows adds
        let sent = Instant::now();
        // SAFETY: with no event or callback the call returns only once it is
        // done with the buffers, whose real sizes are passed.
        let replies = unsafe {
            IcmpSendEcho2Ex(
                self.icmp,
                null_mut(),
                None,
                null(),
                self.route.from,
                self.route.to,
                data.as_ptr().cast(),
                data.len() as u16,
                null(),
                reply.as_mut_ptr().cast(),
                size_of_val(&reply) as u32,
                TIMEOUT_MS,
            )
        };
        let ms = sent.elapsed().as_secs_f32() * 1000.0;
        // SAFETY: the buffer is aligned, and zeroed if there was no reply.
        let status = unsafe { (*reply.as_ptr().cast::<ICMP_ECHO_REPLY>()).Status };
        (replies > 0 && status == IP_SUCCESS).then_some(ms)
    }
}

impl Drop for Pinger {
    fn drop(&mut self) {
        // SAFETY: opened in `new` and closed only here.
        unsafe { IcmpCloseHandle(self.icmp) };
    }
}
