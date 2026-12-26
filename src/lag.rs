//! Works out what causes lag from about a minute of measurements.
//!
//! A Wi-Fi card can't hear its own channel while it looks for networks on
//! others, so a scan shows up as a burst of slow pings. What else happened
//! during the bursts shows who started the scan. If the router answers quickly
//! but servers on the internet don't, the lag comes from beyond the Wi-Fi.

use std::collections::HashSet;

use crate::engine::Tweak;

/// Replies from the router slower than this, in ms, are noticeable in a game.
pub const SLOW: f32 = 25.0;
/// The same for replies from the internet, which always take longer.
pub const SLOW_INTERNET: f32 = 100.0;
/// Games jump and freeze once this share of the replies gets lost.
const LOSSY: f32 = 0.03;
/// Wi-Fi gets unreliable below this signal strength, in dBm.
const WEAK: i32 = -70;

/// What a check saw. Times are in seconds since it began.
#[derive(Clone, Debug, Default)]
pub struct Recording {
    /// To the router.
    pub pings: Vec<Ping>,
    /// To two servers on the internet.
    pub internet: [Vec<Ping>; 2],
    /// When Windows finished a scan, for itself or for a program.
    pub windows_scans: Vec<f32>,
    pub disconnected: bool,
    /// `None` if Windows kept the list of nearby networks from us.
    pub nearby: Option<Nearby>,
    /// Average signal strength in dBm.
    pub signal: Option<i32>,
    /// The adapter's settings in `Tweak::ALL` order, as in `engine::Report`.
    pub settings: [Option<bool>; 3],
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ping {
    pub at: f32,
    /// `None` if no reply came.
    pub ms: Option<f32>,
}

impl Ping {
    fn is_quick(&self, slow: f32) -> bool {
        self.ms.is_some_and(|ms| ms <= slow)
    }
}

/// What the list of nearby networks gave away.
#[derive(Clone, Debug, Default)]
pub struct Nearby {
    /// When the card heard networks far from its own channel, which means it
    /// had left that channel.
    pub away: Vec<f32>,
    /// The router announces 802.11k, which lets it ask a card to scan.
    pub uses_80211k: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    NoLag,
    /// The router answered, but nothing behind it.
    NoInternet,
    NoReplies,
    Disconnected,
    /// Windows scanned for itself.
    Windows,
    /// Windows scanned because a program asked for it.
    Program,
    /// The card scanned, and the router is able to ask for that.
    Router,
    /// The card scanned and nobody seems to have asked.
    Card,
    /// Regular lag, but we could not see whether the card scanned.
    CardOrRouter,
    /// Regular lag while the card stayed on its channel.
    RouterOrDevice,
    /// Lag that began behind the router.
    Internet,
    WeakSignal,
    Unclear,
}

/// What a series of pings adds up to.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Stats {
    pub pings: usize,
    /// How many got a slow reply, and how many none at all.
    pub slow: usize,
    pub lost: usize,
    /// The median and the slowest reply, in ms.
    pub typical: f32,
    pub worst: f32,
}

impl Stats {
    fn of(pings: &[Ping], slow: f32) -> Self {
        let mut replies: Vec<f32> = pings.iter().filter_map(|p| p.ms).collect();
        replies.sort_by(f32::total_cmp);
        Stats {
            pings: pings.len(),
            slow: replies.iter().filter(|ms| **ms > slow).count(),
            lost: pings.len() - replies.len(),
            typical: replies.get(replies.len() / 2).copied().unwrap_or(0.0),
            worst: replies.last().copied().unwrap_or(0.0),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Verdict {
    pub cause: Cause,
    /// How many bursts of lag there were, and how many of them `cause` fits.
    pub bursts: usize,
    pub explained: usize,
    /// Seconds from one burst to the next, if they come regularly.
    pub every: Option<f32>,
    /// Replies from the router.
    pub wifi: Stats,
    /// Replies from the nearer server on the internet, if any came.
    pub internet: Option<Stats>,
    pub signal: Option<i32>,
    pub settings: [Option<bool>; 3],
    pub windows_scans: usize,
    pub uses_80211k: Option<bool>,
}

impl Verdict {
    pub fn of(r: &Recording) -> Self {
        let wifi = Stats::of(&r.pings, SLOW);
        // Where every reply takes long, scans only stand out by comparison.
        let mut bursts = find_bursts(&r.pings, SLOW.max(3.0 * wifi.typical));
        if bursts.is_empty() {
            bursts = find_bursts(&r.pings, SLOW);
        }
        bursts.retain(|b| !only_the_router(b, &r.internet));
        let mut every = interval(&bursts);
        let mut count = bursts.len();
        let beyond = look_beyond(&r.internet, &bursts);

        let replies = wifi.pings - wifi.lost;
        let (cause, explained) = if r.disconnected {
            (Cause::Disconnected, 0)
        } else if replies == 0 || replies * 2 < wifi.pings {
            (Cause::NoReplies, 0)
        } else if let Some(b) = beyond.as_ref().filter(|b| b.outweighs(bursts.len())) {
            every = interval(&b.bursts);
            count += b.bursts.len();
            (Cause::Internet, b.bursts.len())
        } else if bursts.is_empty() && beyond.is_none() && !r.internet[0].is_empty() {
            (Cause::NoInternet, 0)
        } else if bursts.is_empty() {
            (Cause::NoLag, 0)
        } else {
            blame(r, &bursts, every.is_some())
        };
        Verdict {
            cause,
            bursts: count,
            explained,
            every,
            wifi,
            internet: beyond.map(|b| b.stats),
            signal: r.signal,
            settings: r.settings,
            windows_scans: r.windows_scans.len(),
            uses_80211k: r.nearby.as_ref().map(|n| n.uses_80211k),
        }
    }

    /// Whether switching Windows' own scans off should help.
    pub fn fixable(&self) -> bool {
        self.cause == Cause::Windows
    }

    /// The result as text, with everything someone who helps may want to know.
    pub fn report(&self, card: &str) -> String {
        let line = |name: &str, s: &Stats, limit: f32| {
            format!(
                "{name}: {} pings, usually {:.0} ms, slowest {:.0} ms, {} over {limit:.0} ms, \
                 {} lost",
                s.pings, s.typical, s.worst, s.slow, s.lost
            )
        };
        let say = |value: Option<bool>, yes, no| match value {
            Some(true) => yes,
            Some(false) => no,
            None => "unknown",
        };
        let [autoconfig, scan, streaming] = self.settings.map(|on| say(on, "on", "off"));
        let signal = self.signal.map(|dbm| format!("{dbm} dBm"));
        [
            format!("Lagnosis {}", env!("CARGO_PKG_VERSION")),
            format!("{}\n\n{}\n", self.headline(), self.details()),
            format!("Wi-Fi card: {card}"),
            line("Router", &self.wifi, SLOW),
            match &self.internet {
                Some(stats) => line("Internet", stats, SLOW_INTERNET),
                None => "Internet: no answer".into(),
            },
            format!("Signal: {}", signal.as_deref().unwrap_or("unknown")),
            format!("Scans through Windows: {}", self.windows_scans),
            format!(
                "Router uses 802.11k: {}",
                say(self.uses_80211k, "yes", "no")
            ),
            format!("Autoconfig {autoconfig}, background scan {scan}, streaming mode {streaming}"),
        ]
        .join("\n")
    }

    pub fn headline(&self) -> &'static str {
        match self.cause {
            Cause::NoLag => "No lag found",
            Cause::NoInternet => "The internet doesn't answer",
            Cause::NoReplies => "Your router doesn't answer",
            Cause::Disconnected => "Your Wi-Fi disconnected",
            Cause::Windows => "Likely cause: Windows",
            Cause::Program => "Likely cause: a program",
            Cause::Router => "Likely cause: your router",
            Cause::Card => "Likely cause: your Wi-Fi card",
            Cause::CardOrRouter => "Likely cause: Wi-Fi card or router",
            Cause::RouterOrDevice => "Likely cause: router or another device",
            Cause::Internet => "Likely cause: your internet connection",
            Cause::WeakSignal => "Likely cause: weak signal",
            Cause::Unclear => "Lag without a pattern",
        }
    }

    /// What was seen and what to do about it.
    pub fn details(&self) -> String {
        let (typical, worst) = (self.wifi.typical.max(1.0), self.wifi.worst.max(1.0));
        let times = match self.cause {
            Cause::Internet => self.explained,
            _ => self.bursts,
        };
        let often = match (self.every, times) {
            (Some(seconds), _) => format!("every {seconds:.0} seconds"),
            (None, 1) => "once".into(),
            (None, 2) => "twice".into(),
            (None, n) => format!("{n} times"),
        };
        let mostly = if self.explained < self.bursts {
            "mostly "
        } else {
            ""
        };
        match self.cause {
            Cause::NoLag => {
                let mut text = match self.internet {
                    Some(i) => format!(
                        "Your router usually answered in {typical:.0} ms, and the internet in \
                         {:.0} ms.",
                        i.typical.max(1.0)
                    ),
                    None => format!("Your router usually answered in {typical:.0} ms."),
                };
                if self.wifi.slow + self.wifi.lost > 0 {
                    text += " A few slow replies are normal.";
                }
                text += "\n\nIf a game lags later, check again while it does. If this still finds \
                         nothing, it is probably the game's server, or the game is too heavy for \
                         your PC.";
                if Tweak::ALL.into_iter().any(|t| active(&self.settings, t)) {
                    text += " Your tweaks were on: to see whether you need them, turn them off \
                             in Settings and check again.";
                }
                text
            }
            Cause::NoInternet => format!(
                "Your Wi-Fi is fine: the router usually answered in {typical:.0} ms. But nothing \
                 came back from the internet.\n\nIf websites don't open either, your internet is \
                 down. Restart the router, or ask your internet provider.\n\nIf they do open, \
                 something blocks this check, and only your Wi-Fi was tested."
            ),
            Cause::NoReplies => {
                "It ignored most pings, so lag can't be measured this way. If you use a VPN, \
                 turn it off and check again."
                    .into()
            }
            Cause::Disconnected => "The connection dropped during the check, so there is no \
                 result.\n\nCheck again once it is back. If it keeps dropping, restart the \
                 router and update the Wi-Fi driver."
                .into(),
            Cause::Windows => format!(
                "Lag came {often}, {mostly}while Windows scanned for other networks.\n\nPress \
                 \u{201c}Fix it\u{201d} to stop these scans while this app runs, then check again."
            ),
            Cause::Program => {
                let (why, more) = if active(&self.settings, Tweak::BackgroundScan) {
                    ("Its own background scan is off", "")
                } else {
                    (
                        "By itself it does that once a minute",
                        " If some lag remains, tick \u{201c}Disable background scan\u{201d} in \
                         Settings.",
                    )
                };
                format!(
                    "Lag came {often}, {mostly}while Windows scanned for networks. {why}, so a \
                     program must have asked for this.\n\nClose the taskbar's Wi-Fi list, the \
                     Wi-Fi settings and any Wi-Fi tools, then check again.{more}"
                )
            }
            Cause::Router => format!(
                "Your Wi-Fi card left its channel {often} to look for other networks. Windows \
                 didn't ask for that, but your router may have: it uses 802.11k, which allows \
                 it.\n\nTurn that off for this PC in the router's app and check again. TP-Link \
                 Deco calls it Mesh Technology. If it doesn't help, update the Wi-Fi driver."
            ),
            Cause::Card => {
                let advice = match self.signal {
                    Some(dbm) if dbm < WEAK => format!(
                        "Cards do that when the signal is weak, and yours is ({dbm} dBm). Move \
                         closer to the router, then check again."
                    ),
                    _ => "Install the newest Wi-Fi driver from your PC's maker, then check again."
                        .into(),
                };
                format!(
                    "Your Wi-Fi card left its channel {often} to look for other networks. \
                     Windows didn't ask for that, and your router doesn't use the feature that \
                     would let it ask (802.11k).\n\n{advice}"
                )
            }
            Cause::CardOrRouter => format!(
                "Lag came {often} while Windows wasn't scanning.\n\nTo see which of the two it \
                 is, let desktop apps use your location in Windows Settings (Privacy & security \
                 > Location) and check again. Without that, Windows hides what the card does."
            ),
            Cause::RouterOrDevice => format!(
                "Lag came {often}. Windows wasn't scanning, and your Wi-Fi card stayed on its \
                 channel.\n\nRestart the router and update its software. If that doesn't help, \
                 look for a device that uploads or downloads at that pace."
            ),
            Cause::Internet => {
                let i = self.internet.unwrap_or_default();
                let wifi = if self.explained < self.bursts {
                    "Most of the lag didn't come from your Wi-Fi."
                } else {
                    "Your Wi-Fi is fine."
                };
                let seen = if self.explained > 0 {
                    let slow = format!(
                        "took up to {:.0} ms instead of {:.0} ms",
                        i.worst,
                        i.typical.max(1.0)
                    );
                    let replies = match (i.lost > 0, i.worst > SLOW_INTERNET) {
                        (true, true) => format!("got lost or {slow}"),
                        (true, false) => "got lost".into(),
                        _ => slow,
                    };
                    format!("The internet behind your router lagged {often}: replies {replies}.")
                } else if i.typical >= SLOW_INTERNET {
                    format!(
                        "But replies from the internet usually took {:.0} ms, and games feel slow \
                         from about {SLOW_INTERNET:.0} ms.",
                        i.typical
                    )
                } else {
                    format!(
                        "But {:.0}% of the replies from the internet got lost, which makes games \
                         jump and freeze.",
                        100.0 * i.lost as f32 / i.pings.max(1) as f32
                    )
                };
                format!(
                    "{wifi} {seen}\n\nPause downloads, uploads and cloud backups on all your \
                     devices, then check again. If that doesn't help, restart the router. If it \
                     keeps happening, send this result to your internet provider."
                )
            }
            Cause::WeakSignal => format!(
                "Replies took up to {worst:.0} ms without a regular pattern, and your signal is \
                 weak ({} dBm).\n\nMove closer to the router, or move the router into the open.",
                self.signal.unwrap_or(WEAK)
            ),
            Cause::Unclear => format!(
                "Replies took up to {worst:.0} ms without a regular pattern, so scans are \
                 probably not the cause.\n\nOften it is another device using the connection, or \
                 interference. Pause downloads, try the router's 5 GHz network, and check again."
            ),
        }
    }
}

fn active(settings: &[Option<bool>; 3], tweak: Tweak) -> bool {
    settings[tweak as usize] == Some(tweak.active_value())
}

/// Start and end of a stretch of lag.
type Burst = (f32, f32);

/// Hiccups shorter than this, all in all, happen on any network.
const SHORT: f32 = 0.3;

/// Stretches of slow replies, and how long those took all in all.
fn find_hiccups(pings: &[Ping], slow: f32) -> Vec<(Burst, f32)> {
    /// Slow pings closer together than this belong to the same stretch.
    const GAP: f32 = 2.0;
    /// What a missing reply counts for: one alone may just be a lost packet.
    const LOST: f32 = 0.25;

    let mut found: Vec<(Burst, f32)> = Vec::new();
    for p in pings.iter().filter(|p| !p.is_quick(slow)) {
        let wait = p.ms.map_or(LOST, |ms| ms / 1000.0);
        match found.last_mut() {
            Some(((_, end), total)) if p.at - *end < GAP => {
                *end = p.at + wait;
                *total += wait;
            }
            _ => found.push(((p.at, p.at + wait), wait)),
        }
    }
    found
}

fn find_bursts(pings: &[Ping], slow: f32) -> Vec<Burst> {
    /// Short hiccups are normal, but not this many in a minute.
    const MANY: usize = 8;

    let mut found = find_hiccups(pings, slow);
    let is_long = |&(_, total): &(Burst, f32)| total >= SHORT;
    if found.len() < MANY || found.iter().any(is_long) {
        found.retain(is_long);
    }
    found.into_iter().map(|(burst, _)| burst).collect()
}

/// Whether the internet kept answering on time during a burst. Then the router
/// was just too busy for pings, and games don't notice that.
fn only_the_router(burst: &Burst, servers: &[Vec<Ping>; 2]) -> bool {
    const ENOUGH: usize = 5;

    let (mut late, mut all) = (0, 0);
    for pings in servers {
        let slow = Stats::of(pings, SLOW_INTERNET).typical + SLOW;
        let during = pings.iter().filter(|p| (burst.0..burst.1).contains(&p.at));
        for ping in during {
            all += 1;
            late += usize::from(!ping.is_quick(slow));
        }
    }
    // During a scan more than half of them are late.
    all >= ENOUGH && late * 5 <= all
}

/// How the connection behind the router did.
struct Beyond {
    stats: Stats,
    /// Lag that the Wi-Fi has nothing to do with.
    bursts: Vec<Burst>,
    lossy: bool,
}

impl Beyond {
    /// Whether this explains more than the lag on the Wi-Fi does.
    fn outweighs(&self, wifi_bursts: usize) -> bool {
        let poor = self.lossy || self.stats.typical >= SLOW_INTERNET;
        self.bursts.len() > wifi_bursts || (wifi_bursts == 0 && poor)
    }
}

/// `None` if no server on the internet answered at all.
fn look_beyond(servers: &[Vec<Ping>; 2], wifi: &[Burst]) -> Option<Beyond> {
    /// Short hiccups that both servers show are rare. This many are lag.
    const MANY: usize = 3;
    let at_once = |a: &Burst, b: &Burst| a.0 < b.1 + 0.5 && b.0 < a.1 + 0.5;
    let wifi_lags = |p: &Ping| wifi.iter().any(|w| at_once(w, &(p.at, p.at)));

    let mut seen: Vec<_> = servers
        .iter()
        .map(|pings| (Stats::of(pings, SLOW_INTERNET), pings))
        .filter(|(stats, _)| stats.lost < stats.pings)
        .map(|(stats, pings)| {
            let slow = SLOW_INTERNET.max(2.0 * stats.typical);
            // Lag on the Wi-Fi slows these replies down as well.
            let own: Vec<Ping> = pings.iter().filter(|p| !wifi_lags(p)).copied().collect();
            (stats, find_hiccups(&own, slow))
        })
        .collect();
    let lossy = seen
        .iter()
        .all(|(s, _)| s.lost as f32 >= LOSSY * s.pings as f32);
    // The nearer server says more about the connection.
    seen.sort_by(|(a, _), (b, _)| a.typical.total_cmp(&b.typical));
    let mut seen = seen.into_iter();
    let (stats, mut hiccups) = seen.next()?;

    // If only one of them stumbles, that is the server and not the connection.
    if let Some((_, others)) = seen.next() {
        hiccups.retain_mut(|(burst, total)| {
            let same = others.iter().find(|(other, _)| at_once(burst, other));
            *total = same.map_or(0.0, |(_, other)| total.min(*other));
            same.is_some()
        });
    }
    if hiccups.len() < MANY {
        hiccups.retain(|(_, total)| *total >= SHORT);
    }
    Some(Beyond {
        stats,
        bursts: hiccups.into_iter().map(|(burst, _)| burst).collect(),
        lossy,
    })
}

/// Seconds from one burst to the next, if they come regularly.
fn interval(bursts: &[Burst]) -> Option<f32> {
    // One already under way when the check began has no known start.
    let starts: Vec<f32> = bursts.iter().map(|b| b.0).filter(|s| *s > 0.5).collect();
    let mut gaps: Vec<f32> = starts.windows(2).map(|s| s[1] - s[0]).collect();
    if gaps.len() < 2 {
        return None;
    }
    gaps.sort_by(f32::total_cmp);
    let typical = gaps[gaps.len() / 2];
    let tolerance = (0.1 * typical).max(1.0);
    let odd = gaps.iter().filter(|g| (*g - typical).abs() > tolerance);
    (odd.count() <= gaps.len() / 4).then_some(typical)
}

/// Whether a scan at `time` can have to do with this burst. Windows reports
/// one when it is over, so usually just as the lag ends.
fn is_during(time: f32, burst: &Burst) -> bool {
    (burst.0 - 1.0..burst.1 + 2.0).contains(&time)
}

/// Whether scans at these times explain a burst. One takes a few seconds, so
/// lag that goes on for longer takes several.
fn explain(times: &[f32], burst: &Burst) -> bool {
    const LONGEST_SCAN: f32 = 10.0;
    let during = times.iter().filter(|t| is_during(**t, burst));
    let scans: HashSet<i32> = during.map(|t| (t / 5.0) as i32).collect();
    scans.len() as f32 * LONGEST_SCAN >= burst.1 - burst.0
}

/// The likeliest cause, and how many of the bursts it fits.
fn blame(r: &Recording, bursts: &[Burst], regular: bool) -> (Cause, usize) {
    let by_windows = |b: &Burst| explain(&r.windows_scans, b);

    // A card with two radios may hear other channels all the time without
    // leaving its own. Then it proves nothing that it did so during a burst.
    let away = r.nearby.as_ref().map_or(&[][..], |n| &n.away);
    let inside = away
        .iter()
        .filter(|t| bursts.iter().any(|b| is_during(**t, b)));
    let telling = inside.count() * 2 > away.len();
    let by_card = |b: &Burst| telling && !by_windows(b) && explain(away, b);

    let windows = bursts.iter().filter(|b| by_windows(b)).count();
    let card = bursts.iter().filter(|b| by_card(b)).count();
    let rest = bursts.len() - windows - card;

    // A tie goes to Windows: that is solved with one tick, and the next check
    // shows what is left.
    if windows > 0 && windows >= card.max(rest) {
        // By itself Windows scans once a minute, or not at all with our tweak.
        if r.windows_scans.len() > 2 || active(&r.settings, Tweak::BackgroundScan) {
            (Cause::Program, windows)
        } else {
            (Cause::Windows, windows)
        }
    } else if card > 0 && card >= rest {
        match &r.nearby {
            Some(n) if n.uses_80211k => (Cause::Router, card),
            _ => (Cause::Card, card),
        }
    } else if regular && r.nearby.is_none() {
        (Cause::CardOrRouter, rest)
    } else if regular {
        (Cause::RouterOrDevice, rest)
    } else if r.signal.is_some_and(|dbm| dbm < WEAK) {
        (Cause::WeakSignal, rest)
    } else {
        (Cause::Unclear, rest)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULTS: [Option<bool>; 3] = [Some(true), Some(true), Some(false)];
    const SCAN_OFF: [Option<bool>; 3] = [Some(true), Some(false), Some(false)];

    /// 65 seconds of pings with a scan at each of `scans`. Modelled on a real
    /// one that took 5.5 s: about 110 ms away for each of 37 channels, with a
    /// quick reply in between.
    fn recording(scans: &[f32]) -> Recording {
        let (mut pings, mut at) = (Vec::new(), 0.0);
        while at < 65.0 {
            let away = scans.iter().any(|s| (*s..s + 5.5).contains(&at));
            let after_slow = pings.last().is_some_and(|p: &Ping| p.ms > Some(100.0));
            let ms = if away && !after_slow { 110.0 } else { 2.0 };
            pings.push(Ping { at, ms: Some(ms) });
            at += f32::max(0.04, ms / 1000.0);
        }
        Recording {
            pings,
            nearby: Some(Nearby::default()),
            signal: Some(-60),
            settings: DEFAULTS,
            ..Default::default()
        }
    }

    /// Networks on other channels, heard during each of `scans`.
    fn heard_during(scans: &[f32]) -> Vec<f32> {
        scans
            .iter()
            .flat_map(|s| [s + 0.4, s + 2.0, s + 4.9])
            .collect()
    }

    /// What two servers on the internet answer: `ms(server, time)`.
    fn internet(ms: impl Fn(usize, f32) -> Option<f32>) -> [Vec<Ping>; 2] {
        [0, 1].map(|server| {
            let times = (0..325).map(|i| 0.2 * i as f32);
            times
                .map(|at| Ping {
                    at,
                    ms: ms(server, at),
                })
                .collect()
        })
    }

    /// Usual replies from a near and a farther server.
    const NEAR: [Option<f32>; 2] = [Some(20.0), Some(45.0)];

    fn cause(r: &Recording) -> Cause {
        Verdict::of(r).cause
    }

    #[test]
    fn steady_wifi_has_no_lag() {
        let mut r = recording(&[]);
        // Two slow replies in a minute, as measured on a healthy network.
        r.pings[500].ms = Some(49.0);
        r.pings[800].ms = Some(118.0);
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::NoLag, 0));
        assert_eq!((v.wifi.typical, v.wifi.worst, v.wifi.slow), (2.0, 118.0, 2));
        assert!(v.details().contains("A few slow replies are normal"));
    }

    #[test]
    fn short_spikes_every_few_seconds_are_lag() {
        let mut r = recording(&[]);
        for i in (100..r.pings.len()).step_by(125) {
            r.pings[i].ms = Some(120.0);
        }
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 13));
        assert!((v.every.unwrap() - 5.0).abs() < 0.1);
    }

    /// The problem this check was made for: a TP-Link Deco mesh kept a Realtek
    /// card scanning, and no Windows setting had any effect.
    #[test]
    fn mesh_that_keeps_the_card_scanning() {
        let scans = [3.0, 18.0, 33.0, 48.0, 63.0];
        let mut r = recording(&scans);
        r.nearby = Some(Nearby {
            away: heard_during(&scans),
            uses_80211k: true,
        });
        r.windows_scans = vec![20.1]; // Windows' own, once a minute
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Router, 5, 4));
        assert!((v.every.unwrap() - 15.0).abs() < 0.2, "{:?}", v.every);
        assert!(v.details().contains("every 15 seconds"));

        r.nearby.as_mut().unwrap().uses_80211k = false;
        assert_eq!(cause(&r), Cause::Card);
        assert!(Verdict::of(&r).details().contains("driver"));
        r.signal = Some(-78);
        assert!(Verdict::of(&r).details().contains("Move closer"));
        r.nearby = None;
        assert_eq!(cause(&r), Cause::CardOrRouter);
    }

    #[test]
    fn windows_scans() {
        let mut r = recording(&[30.0]);
        r.nearby.as_mut().unwrap().away = heard_during(&[30.0]);
        r.windows_scans = vec![35.8];
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.explained), (Cause::Windows, 1));
        assert!(v.fixable() && v.details().contains("Fix it"));

        // Recognised without location access too.
        r.nearby = None;
        assert_eq!(cause(&r), Cause::Windows);
    }

    #[test]
    fn a_program_asks_windows_to_scan() {
        // Measured with a program that asked every 12 seconds.
        let mut r = recording(&[5.0, 17.0, 29.0, 41.0]);
        r.windows_scans = vec![9.8, 22.1, 34.0, 46.2];
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.explained), (Cause::Program, 4));
        assert!(v.details().contains("Disable background scan"));

        // With that tweak on, a single scan is enough to tell.
        let mut r = recording(&[30.0]);
        r.windows_scans = vec![35.8];
        r.settings = SCAN_OFF;
        let v = Verdict::of(&r);
        assert_eq!(v.cause, Cause::Program);
        assert!(!v.details().contains("Disable background scan"));
    }

    #[test]
    fn asks_for_a_second_check_without_the_tweaks() {
        let mut r = recording(&[]);
        assert!(!Verdict::of(&r).details().contains("tweaks"));
        r.settings = SCAN_OFF;
        assert!(Verdict::of(&r).details().contains("tweaks"));
    }

    #[test]
    fn harmless_windows_scans_are_not_blamed() {
        let mut r = recording(&[]);
        r.windows_scans = vec![20.1];
        assert_eq!(cause(&r), Cause::NoLag);

        let mut r = recording(&[5.0, 25.0, 45.0]);
        r.windows_scans = vec![20.1]; // nowhere near the lag
        assert_eq!(cause(&r), Cause::RouterOrDevice);
    }

    #[test]
    fn one_scan_does_not_explain_a_minute_of_lag() {
        let mut r = recording(&[]);
        r.pings.iter_mut().for_each(|p| p.ms = Some(60.0));
        r.windows_scans = vec![20.1];
        r.nearby.as_mut().unwrap().away = vec![19.0, 19.5, 20.0];
        assert_eq!(cause(&r), Cause::Unclear);

        // A program that never stops scanning does.
        r.windows_scans = (1..13).map(|i| 5.0 * i as f32).collect();
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Program, 1, 1));
    }

    #[test]
    fn regular_lag_while_the_card_stays_put() {
        let v = Verdict::of(&recording(&[5.0, 25.0, 45.0]));
        assert_eq!(v.cause, Cause::RouterOrDevice);
        assert!((v.every.unwrap() - 20.0).abs() < 0.2);
    }

    #[test]
    fn two_radios_prove_nothing() {
        let mut r = recording(&[5.0, 25.0, 45.0]);
        r.nearby.as_mut().unwrap().away = (0..65).map(|s| s as f32).collect();
        assert_eq!(cause(&r), Cause::RouterOrDevice);
    }

    #[test]
    fn irregular_lag() {
        let mut r = recording(&[4.0, 11.0, 38.0, 47.0]);
        assert_eq!(cause(&r), Cause::Unclear);
        r.signal = Some(-78);
        assert_eq!(cause(&r), Cause::WeakSignal);
    }

    #[test]
    fn slow_all_the_time_is_lag_too() {
        let mut r = recording(&[]);
        r.pings.iter_mut().for_each(|p| p.ms = Some(60.0));
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::Unclear, 1));

        // Scans still stand out.
        let mut r = recording(&[5.0, 20.0, 35.0, 50.0]);
        r.pings
            .iter_mut()
            .for_each(|p| p.ms = p.ms.map(|ms| ms + 28.0));
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 4));
    }

    #[test]
    fn one_lost_ping_is_not_lag_but_a_freeze_is() {
        let mut r = recording(&[]);
        r.pings[700].ms = None;
        assert_eq!(cause(&r), Cause::NoLag);
        r.pings[700].ms = Some(800.0);
        assert_eq!(Verdict::of(&r).bursts, 1);
        r.pings[700].ms = None;
        r.pings[701].ms = None;
        assert_eq!(Verdict::of(&r).bursts, 1);
    }

    #[test]
    fn a_burst_cut_off_by_the_start_does_not_hide_the_rhythm() {
        // The first began 3 s before the check did.
        let v = Verdict::of(&recording(&[-3.0, 14.0, 31.0, 48.0]));
        assert_eq!(v.bursts, 4);
        assert!((v.every.unwrap() - 17.0).abs() < 0.2);
    }

    #[test]
    fn someone_fills_the_internet_connection() {
        let mut r = recording(&[]);
        let busy = |at: f32| {
            [10.0, 30.0, 50.0]
                .iter()
                .any(|t| (*t..t + 3.0).contains(&at))
        };
        r.internet = internet(|server, at| if busy(at) { Some(640.0) } else { NEAR[server] });
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Internet, 3, 3));
        assert!((v.every.unwrap() - 20.0).abs() < 0.3);
        let text = v.details();
        assert!(text.contains("Your Wi-Fi is fine"));
        assert!(text.contains("every 20 seconds: replies took up to 640 ms instead of 20 ms"));

        // The same as a complete interruption.
        r.internet = internet(|server, at| NEAR[server].filter(|_| !busy(at)));
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::Internet, 3));
        assert!(v.details().contains("replies got lost."));
    }

    #[test]
    fn trouble_at_one_server_is_not_lag() {
        // One of them ignores every fifth ping and freezes for a while.
        let odd = |server: usize, at: f32| {
            server == 1 && ((at * 5.0).round() as i32 % 5 == 0 || (20.0..25.0).contains(&at))
        };
        let mut r = recording(&[]);
        r.internet = internet(|server, at| NEAR[server].filter(|_| !odd(server, at)));
        assert_eq!(cause(&r), Cause::NoLag);

        // Without the other one it says nothing about the connection either.
        r.internet[1].iter_mut().for_each(|p| p.ms = None);
        assert_eq!(cause(&r), Cause::NoLag);
        assert_eq!(Verdict::of(&r).internet.unwrap().typical, 20.0);
    }

    #[test]
    fn a_reply_lost_now_and_then_is_normal() {
        let mut r = recording(&[]);
        let lost = |server: usize, at: f32| {
            let times: [&[f32]; 2] = [&[7.0, 31.0], &[7.2, 48.0]];
            times[server].iter().any(|t| (t - at).abs() < 0.05)
        };
        r.internet = internet(|server, at| NEAR[server].filter(|_| !lost(server, at)));
        assert_eq!(r.internet[0].iter().filter(|p| p.ms.is_none()).count(), 2);
        assert_eq!(cause(&r), Cause::NoLag);
    }

    /// Measured on a healthy network: the router skipped three pings within
    /// four seconds, while the internet kept answering through it.
    #[test]
    fn router_too_busy_for_pings_is_not_lag() {
        let mut r = recording(&[]);
        let near = |p: &Ping| [40.1, 42.1, 44.0].iter().any(|t| (t - p.at).abs() < 0.021);
        let skipped = r.pings.iter_mut().filter(|p| near(p));
        assert!(skipped.map(|p| p.ms = None).count() >= 3);
        assert_eq!(Verdict::of(&r).bursts, 1, "nothing to compare with");
        r.internet = internet(|server, _| NEAR[server]);
        assert_eq!(cause(&r), Cause::NoLag);

        // If the internet stops as well, the Wi-Fi did.
        r.internet = internet(|server, at| NEAR[server].filter(|_| !(40.0..45.0).contains(&at)));
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::Unclear, 1));
    }

    #[test]
    fn short_freezes_of_the_internet_add_up() {
        let mut r = recording(&[]);
        let freeze = |at: f32| {
            [9.0, 26.0, 40.0, 58.0]
                .iter()
                .any(|t| (t - at).abs() < 0.05)
        };
        r.internet = internet(|server, at| NEAR[server].filter(|_| !freeze(at)));
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::Internet, 4));
        assert!(v.details().contains("lagged 4 times"));
    }

    #[test]
    fn internet_that_is_always_poor() {
        let mut r = recording(&[]);
        r.internet = internet(|server, _| NEAR[server].map(|ms| ms + 120.0));
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::Internet, 0));
        assert!(v.details().contains("usually took 140 ms"));

        // Every 25th reply lost, never at both servers at the same time.
        let lost = |server: usize, at: f32| (at * 5.0).round() as usize % 25 == 12 * server;
        r.internet = internet(|server, at| NEAR[server].filter(|_| !lost(server, at)));
        let v = Verdict::of(&r);
        assert_eq!(v.cause, Cause::Internet);
        assert!(v.details().contains("4% of the replies"), "{}", v.details());
    }

    #[test]
    fn lag_on_the_wifi_is_not_blamed_on_the_internet() {
        let scans = [3.0, 18.0, 33.0, 48.0];
        let mut r = recording(&scans);
        r.nearby = Some(Nearby {
            away: heard_during(&scans),
            uses_80211k: true,
        });
        let away = |at: f32| scans.iter().any(|s| (*s..s + 5.5).contains(&at));
        let answer = |server: usize, at: f32| {
            let wait = if away(at) { 110.0 } else { 0.0 };
            NEAR[server].map(|ms| ms + wait)
        };
        r.internet = internet(answer);
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts), (Cause::Router, 4));

        // Unless the internet lags more often by itself.
        let busy = |at: f32| {
            [10.0, 15.0, 25.0, 30.0, 40.0, 45.0, 56.0, 61.0]
                .iter()
                .any(|t| (*t..t + 0.7).contains(&at))
        };
        r.internet = internet(|server, at| {
            if busy(at) {
                Some(700.0)
            } else {
                answer(server, at)
            }
        });
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Internet, 12, 8));
        assert!(v.details().contains("Most of the lag"));
    }

    #[test]
    fn internet_that_does_not_answer() {
        let mut r = recording(&[]);
        r.internet = internet(|_, _| None);
        let v = Verdict::of(&r);
        assert_eq!((v.cause, v.internet), (Cause::NoInternet, None));
        assert!(v.details().contains("Your Wi-Fi is fine"));
        assert!(v.report("Some card").contains("Internet: no answer"));
    }

    #[test]
    fn report_for_someone_who_helps() {
        let mut r = recording(&[30.0]);
        r.windows_scans = vec![35.8];
        r.internet = internet(|server, at| {
            let wait = if (30.0..35.5).contains(&at) {
                60.0
            } else {
                0.0
            };
            NEAR[server].map(|ms| ms + wait)
        });
        let text = Verdict::of(&r).report("Some card");
        for part in [
            concat!(
                "Lagnosis ",
                env!("CARGO_PKG_VERSION"),
                "\nLikely cause: Windows\n"
            ),
            "Fix it",
            "Wi-Fi card: Some card\nRouter: ",
            "Internet: 325 pings, usually 20 ms, slowest 80 ms, 0 over 100 ms, 0 lost\n",
            "Signal: -60 dBm\nScans through Windows: 1\nRouter uses 802.11k: no\n",
            "Autoconfig on, background scan on, streaming mode off",
        ] {
            assert!(text.contains(part), "no {part:?} in:\n{text}");
        }
    }

    #[test]
    fn nothing_to_go_on() {
        let mut r = recording(&[]);
        r.pings.iter_mut().for_each(|p| p.ms = None);
        assert_eq!(cause(&r), Cause::NoReplies);
        assert_eq!(cause(&Recording::default()), Cause::NoReplies);
        r.disconnected = true;
        assert_eq!(cause(&r), Cause::Disconnected);
    }
}
