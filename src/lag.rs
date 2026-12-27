//! Works out what causes lag from about a minute of measurements.
//!
//! A Wi-Fi card can't hear its own channel while it looks for networks on
//! others, so a scan shows up as a burst of late replies. What else happened
//! during the bursts shows who started the scan.
//!
//! Everything else is judged by how many replies came late or not at all.
//! Pings to the internet have to cross the Wi-Fi first, so trouble there shows
//! both at the router and beyond it, and trouble with the internet only beyond
//! it. What only the router shows is no lag: some routers answer pings last.

use std::collections::HashSet;
use std::fmt;

use crate::engine::Tweak;

/// A reply from the router is late if it takes longer than this, in ms. On
/// healthy Wi-Fi it takes 2 to 5 ms.
pub const LATE: f32 = 25.0;
/// A reply from the internet is late if it takes this much longer than the
/// quick ones, or longer than `FAR` altogether. Microsoft sets these limits for
/// calls in Teams, next to losing no more than 1%.
const LATER: f32 = 30.0;
const FAR: f32 = 100.0;
/// Wi-Fi gets unreliable below this signal strength, in dBm.
const WEAK: i32 = -70;
/// On a channel that is busy for more of the time than this, even a strong
/// signal doesn't guarantee quick replies.
const CROWDED: f32 = 0.5;
/// The Windows error that stands for missing location access.
const ACCESS_DENIED: u32 = 5;
/// This many bytes received or sent in a check may cause lag by themselves.
/// That is about 5 Mbit/s down and 1 Mbit/s up.
const HEAVY: [u64; 2] = [40_000_000, 8_000_000];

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
    /// The last Windows error we got instead of that list.
    pub list_error: Option<u32>,
    /// Average signal strength in dBm.
    pub signal: Option<i32>,
    /// The middle of the card's channel.
    pub mhz: Option<u32>,
    /// How much of the time that channel is busy, up to 1, if the router says so.
    pub busy: Option<f32>,
    /// The adapter's settings in `Tweak::ALL` order, as in `engine::Report`.
    pub settings: [Option<bool>; 3],
    /// How many bytes this PC received and sent meanwhile.
    pub traffic: Option<[u64; 2]>,
    pub power_saving: Option<PowerSaving>,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ping {
    pub at: f32,
    /// `None` if no reply came.
    pub ms: Option<f32>,
}

impl Ping {
    fn is_quick(&self, late: f32) -> bool {
        self.ms.is_some_and(|ms| ms <= late)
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

/// How far Windows lets the Wi-Fi card save power at the moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerSaving {
    /// From 0, not at all, to 3.
    pub level: u32,
    pub on_battery: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cause {
    NoLag,
    /// The router answered, but nothing behind it.
    NoInternet,
    /// The router ignores pings, so Wi-Fi and internet look the same.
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
    /// This PC used the connection a lot during the check.
    OwnTraffic,
    WeakSignal,
    CrowdedChannel,
    PowerSaving,
    /// The 2.4 GHz band, without anything else to go on.
    SlowBand,
    /// The Wi-Fi does badly and nothing says why.
    Unclear,
    /// Lag that began behind the router.
    Internet,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Rating {
    Good,
    /// A fast game may notice.
    Fair,
    Poor,
}

/// How one part of the way did, without what another part is to blame for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Part {
    pub rating: Rating,
    /// The usual reply time, in ms.
    pub usual: f32,
    /// Which share of the replies came late, and which never did.
    pub late: f32,
    pub lost: f32,
}

impl Part {
    /// `lagged` tells of bursts of lag. A game notices those even if they are few.
    fn new(usual: f32, Trouble { late, lost }: Trouble, lagged: bool) -> Self {
        let rating = if late >= 0.05 || lost >= 0.02 {
            Rating::Poor
        } else if late >= 0.02 || lost >= 0.01 || lagged && late + lost > 0.0 {
            Rating::Fair
        } else {
            Rating::Good
        };
        Part {
            rating,
            usual,
            late,
            lost,
        }
    }

    fn trouble(&self) -> f32 {
        self.late + self.lost
    }

    /// "31% of the replies came late or got lost"
    fn in_words(&self, replies: &str) -> String {
        let what = match (self.late >= 0.005, self.lost >= 0.005) {
            (false, true) => "got lost",
            (true, false) => "came late",
            _ => "came late or got lost",
        };
        format!("{} of the {replies} {what}", percent(self.trouble()))
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (late, lost) = (percent(self.late), percent(self.lost));
        write!(f, "{:.0} ms, {late} late, {lost} lost", self.usual.max(1.0))
    }
}

fn percent(share: f32) -> String {
    let n = 100.0 * share;
    let text = match n {
        _ if n <= 0.0 => "0".into(),
        _ if n < 9.95 => format!("{:.1}", n.max(0.1)),
        _ => format!("{n:.0}"),
    };
    format!("{}%", text.strip_suffix(".0").unwrap_or(&text))
}

/// The replies to one series of pings, from quick to slow.
#[derive(Clone)]
struct Replies {
    ms: Vec<f32>,
    pings: usize,
}

impl Replies {
    fn to(pings: &[Ping]) -> Self {
        let mut ms: Vec<f32> = pings.iter().filter_map(|p| p.ms).collect();
        ms.sort_by(f32::total_cmp);
        Replies {
            ms,
            pings: pings.len(),
        }
    }

    /// The time in which this share of the replies came.
    fn within(&self, share: f32) -> f32 {
        let i = (share * self.ms.len() as f32) as usize;
        self.ms.get(i).copied().unwrap_or(0.0)
    }

    fn usual(&self) -> f32 {
        self.within(0.5)
    }

    /// What a reply takes when nothing gets in its way.
    fn quick(&self) -> f32 {
        self.within(0.1)
    }

    fn later_than(&self, limit: f32) -> usize {
        self.ms.len() - self.ms.partition_point(|ms| *ms <= limit)
    }

    fn lost(&self) -> usize {
        self.pings - self.ms.len()
    }

    fn share(&self, count: usize) -> f32 {
        count as f32 / self.pings.max(1) as f32
    }

    /// How much longer the way to this server is than the one to the router.
    fn beyond(&self, router: &Replies) -> f32 {
        (self.quick() - router.quick()).max(0.0)
    }
}

/// A server on the internet.
#[derive(Clone)]
struct Server<'a> {
    pings: &'a [Ping],
    replies: Replies,
}

impl<'a> Server<'a> {
    fn new(pings: &'a [Ping]) -> Self {
        Server {
            pings,
            replies: Replies::to(pings),
        }
    }
}

/// From how many ms on a reply from this server is late, given how far away it
/// is and how quickly the router answers.
fn late_from(server: &Replies, router: &Replies) -> f32 {
    server.quick() + LATER.min(FAR - server.beyond(router))
}

/// The replies from the router, or none at all if it ignored most pings.
fn from_router(pings: &[Ping]) -> Replies {
    let all = Replies::to(pings);
    if all.lost() <= all.pings / 2 {
        all
    } else {
        Replies::to(&[])
    }
}

/// The servers that answered, the nearest first.
fn servers(internet: [&[Ping]; 2]) -> Vec<Server<'_>> {
    let mut servers = internet.map(Server::new).to_vec();
    servers.retain(|s| !s.replies.ms.is_empty());
    servers.sort_by(|a, b| a.replies.usual().total_cmp(&b.replies.usual()));
    servers
}

/// One second in a graph.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// How long the slowest reply took, where 1 is the limit from which it
    /// counts as late. Infinite if one got lost.
    pub height: f32,
    /// False if it was late or lost for a reason that lies elsewhere. For the
    /// internet that is the Wi-Fi, and for the Wi-Fi a router that is too busy
    /// for pings.
    pub counts: bool,
}

/// A graph each for the Wi-Fi and the internet, from the pings to the router
/// and to two servers so far. Whoever doesn't answer has no graph.
pub fn graphs([router_pings, one, other]: [&[Ping]; 3]) -> [Vec<Bar>; 2] {
    let router = &from_router(router_pings);
    let servers = servers([one, other]);
    let [on_wifi, beyond] = judge(router, &servers);

    let seconds = |pings: &[Ping]| 0..pings.last().map_or(0, |p| p.at as usize + 1);
    let slowest = |pings: &[Ping], from: f32, to: f32| {
        let during = pings.iter().filter(|p| (from..to).contains(&p.at));
        during
            .map(|p| p.ms.unwrap_or(f32::INFINITY))
            .fold(0.0, f32::max)
    };
    // The Wi-Fi delays pings to the router and to servers at about the same
    // time, but not all of them.
    let around = |pings: &[Ping], second: usize| {
        let second = second as f32;
        slowest(pings, second - 0.2, second + 1.2)
    };

    // Whether the router showed more of this than the Wi-Fi is to blame for.
    let neglected = |ms: f32| {
        if ms == f32::INFINITY {
            on_wifi.lost < router.share(router.lost())
        } else {
            on_wifi.late < router.share(router.later_than(LATE))
        }
    };
    let wifi = seconds(router_pings).map(|second| {
        let ms = slowest(router_pings, second as f32, second as f32 + 1.0);
        let beyond_too = || {
            let late = |s: &Server| around(s.pings, second) > LATE + s.replies.beyond(router);
            servers.iter().all(late)
        };
        Bar {
            height: ms / LATE,
            counts: ms <= LATE || !neglected(ms) || beyond_too(),
        }
    });

    // What only one server shows has nothing to do with the connection.
    let trouble = |s: &Server| {
        let late = s.replies.later_than(late_from(&s.replies, router));
        s.replies.share(late + s.replies.lost())
    };
    let calmest = servers
        .iter()
        .min_by(|a, b| trouble(a).total_cmp(&trouble(b)));
    let internet = calmest.map(|server| {
        let limit = late_from(&server.replies, router);
        seconds(server.pings).map(move |second| {
            let ms = slowest(server.pings, second as f32, second as f32 + 1.0);
            let on_wifi = around(router_pings, second);
            let delay = if router.pings == 0 || neglected(on_wifi) {
                0.0
            } else {
                on_wifi - router.quick()
            };
            let its_own = delay < f32::INFINITY && ms - delay > limit;
            let any = if ms == f32::INFINITY {
                beyond.lost
            } else {
                beyond.late
            };
            Bar {
                height: ms / limit,
                counts: ms <= limit || its_own && any > 0.0,
            }
        })
    });
    let wifi = if router.pings == 0 {
        Vec::new()
    } else {
        wifi.collect()
    };
    [wifi, internet.into_iter().flatten().collect()]
}

/// How long the router and the nearest server usually take so far, in ms.
pub fn usual([router, one, other]: [&[Ping]; 3]) -> [Option<f32>; 2] {
    let router = Some(from_router(router)).filter(|r| !r.ms.is_empty());
    let nearest = servers([one, other]).into_iter().next();
    [
        router.map(|r| r.usual()),
        nearest.map(|s| s.replies.usual()),
    ]
}

/// Which share of the pings came back late, and which never did.
#[derive(Clone, Copy, Debug, Default)]
struct Trouble {
    late: f32,
    lost: f32,
}

/// Judges the Wi-Fi and the way behind the router.
fn judge(router: &Replies, servers: &[Server]) -> [Trouble; 2] {
    let wifi = if router.pings == 0 {
        Trouble::default()
    } else {
        judge_wifi(router, servers)
    };
    let internet = if servers.is_empty() {
        Trouble::default()
    } else {
        judge_internet(router, servers, wifi)
    };
    [wifi, internet]
}

fn judge_wifi(router: &Replies, servers: &[Server]) -> Trouble {
    let late = router.share(router.later_than(LATE));
    let lost = router.share(router.lost());
    if servers.is_empty() {
        return Trouble { late, lost }; // nothing to compare with
    }
    // Whatever the Wi-Fi delays is late at every server. Losses are few, so
    // there all pings count together.
    let late_beyond = lowest(servers, |s| s.share(s.later_than(LATE + s.beyond(router))));
    let lost_beyond = average(servers, |s| s.share(s.lost()));
    let confirm = |at_router: f32, beyond: f32| {
        if at_router < 0.01 || beyond >= at_router / 2.0 {
            at_router
        } else {
            beyond
        }
    };
    Trouble {
        late: confirm(late, late_beyond),
        lost: confirm(lost, lost_beyond),
    }
}

fn judge_internet(router: &Replies, servers: &[Server], on_wifi: Trouble) -> Trouble {
    // What only one server shows has nothing to do with the connection.
    let late = lowest(servers, |s| s.share(s.later_than(late_from(s, router))));
    let (fewest, average) = (
        lowest(servers, |s| s.share(s.lost())),
        average(servers, |s| s.share(s.lost())),
    );
    let lost = if fewest >= 0.3 * average {
        average
    } else {
        fewest
    };

    // Leaves out what the Wi-Fi did, and what may be chance after that.
    let without = |wifi: f32, share: f32, pings: usize| {
        let chance = 2.0 * (wifi * (1.0 - wifi) / pings as f32).sqrt();
        ((share - wifi - chance) / (1.0 - wifi)).max(0.0)
    };
    let pings: usize = servers.iter().map(|s| s.replies.pings).sum();
    Trouble {
        late: without(on_wifi.late, late, pings / servers.len()),
        lost: without(on_wifi.lost, lost, pings),
    }
}

fn lowest(servers: &[Server], of: impl Fn(&Replies) -> f32) -> f32 {
    servers.iter().map(|s| of(&s.replies)).fold(1.0, f32::min)
}

fn average(servers: &[Server], of: impl Fn(&Replies) -> f32) -> f32 {
    servers.iter().map(|s| of(&s.replies)).sum::<f32>() / servers.len() as f32
}

/// The result of a check.
#[derive(Clone, Debug)]
pub struct Verdict {
    pub cause: Cause,
    /// `None` if the router ignored the pings.
    pub wifi: Option<Part>,
    /// `None` if nothing on the internet answered.
    pub internet: Option<Part>,
    /// How many bursts of lag there were, and how many of them `cause` fits.
    pub bursts: usize,
    pub explained: usize,
    /// Seconds from one burst to the next, if they come regularly.
    pub every: Option<f32>,
    /// What changed since the check before, in words.
    change: Option<String>,
    /// What the checks before this one suggested, if they ended the same way.
    tried: Vec<&'static str>,
    /// Whether this check or one before it ran without any tweaks.
    without_tweaks: bool,
    seen: Recording,
}

impl Verdict {
    pub fn of(seen: Recording) -> Self {
        let router = from_router(&seen.pings);
        let answers = router.pings > 0;
        let servers = servers(seen.internet.each_ref().map(|pings| &pings[..]));

        // A router that ignores pings is no reason to give up: whatever slows
        // down the Wi-Fi also slows down the replies of the nearest server.
        let (pings, usual, late) = match servers.first() {
            Some(s) if !answers => (s.pings, s.replies.usual(), s.replies.quick() + LATE),
            _ => (&seen.pings[..], router.usual(), LATE),
        };
        // Where every reply takes long, scans only stand out by comparison.
        let mut bursts = find_bursts(pings, late.max(3.0 * usual));
        if bursts.is_empty() {
            bursts = find_bursts(pings, late);
        }
        bursts.retain(|b| !only_the_router(b, &router, &servers));
        let beyond = find_beyond(&servers, &router, if answers { pings } else { &[] });

        let [on_wifi, on_internet] = judge(&router, &servers);
        let wifi = answers.then(|| Part::new(router.usual(), on_wifi, !bursts.is_empty()));
        let internet = servers
            .first()
            .map(|nearest| Part::new(nearest.replies.usual(), on_internet, !beyond.is_empty()));
        let rating = |part: Option<Part>| part.map_or(Rating::Good, |part| part.rating);
        // The worse part comes first, and the Wi-Fi if both are bad: that one
        // slows down everything behind it as well.
        let blame_internet = rating(internet) > rating(wifi);
        let scan = blame_scans(&seen, &bursts).filter(|_| !answers || !blame_internet);

        let mut verdict = Verdict {
            cause: Cause::NoLag,
            wifi,
            internet,
            bursts: bursts.len(),
            explained: 0,
            every: interval(&bursts),
            change: None,
            tried: Vec::new(),
            without_tweaks: !any_active(&seen.settings),
            seen,
        };
        verdict.cause = if verdict.seen.disconnected {
            Cause::Disconnected
        } else if !answers && internet.is_none() {
            Cause::NoReplies
        } else if let Some((cause, explained)) = scan {
            verdict.explained = explained;
            cause
        } else if rating(wifi).max(rating(internet)) == Rating::Good {
            match internet {
                None if !verdict.seen.internet[0].is_empty() => Cause::NoInternet,
                _ => Cause::NoLag,
            }
        } else if verdict.uses_the_connection() {
            Cause::OwnTraffic
        } else if !answers {
            Cause::NoReplies
        } else if blame_internet {
            verdict.bursts = beyond.len();
            verdict.every = interval(&beyond);
            Cause::Internet
        } else {
            verdict.blame_wifi()
        };
        verdict
    }

    fn uses_the_connection(&self) -> bool {
        let traffic = self.seen.traffic.unwrap_or_default();
        traffic[0] >= HEAVY[0] || traffic[1] >= HEAVY[1]
    }

    /// The likeliest reason for bad Wi-Fi when it isn't a scan.
    fn blame_wifi(&self) -> Cause {
        let r = &self.seen;
        // With autoconfig off, Windows may stop updating that list. It then says
        // nothing about where the card was.
        let hidden = r.nearby.is_none() || active(&r.settings, Tweak::Autoconfig);
        if self.every.is_some() && hidden {
            Cause::CardOrRouter
        } else if self.every.is_some() {
            Cause::RouterOrDevice
        } else if r.signal.is_some_and(|dbm| dbm < WEAK) {
            Cause::WeakSignal
        } else if r.busy.is_some_and(|busy| busy >= CROWDED) {
            Cause::CrowdedChannel
        } else if r.power_saving.is_some_and(|p| p.level > 0) {
            Cause::PowerSaving
        } else if self.on_slow_band() {
            Cause::SlowBand
        } else {
            Cause::Unclear
        }
    }

    fn on_slow_band(&self) -> bool {
        self.seen.mhz.is_some_and(|mhz| mhz < 3000)
    }

    pub fn graphs(&self) -> [Vec<Bar>; 2] {
        let [one, other] = &self.seen.internet;
        graphs([&self.seen.pings, one, other])
    }

    /// Compares this check with the one before it.
    pub fn after(mut self, before: &Verdict) -> Self {
        // Whatever was worse then is what should have changed.
        let rating = |part: Option<Part>| part.map(|part| part.rating);
        let (name, then, now) = if rating(before.internet) > rating(before.wifi) {
            ("internet", before.internet, self.internet)
        } else {
            ("Wi-Fi", before.wifi, self.wifi)
        };
        let mut better = false;
        // Next to a connection that is gone, shares would only confuse.
        let gone = matches!(self.cause, Cause::NoInternet | Cause::Disconnected);
        if let (Some(then), Some(now), false) = (then, now, gone) {
            let (was, is) = (then.trouble(), now.trouble());
            better = then.rating > Rating::Good && is <= was / 2.0;
            let how = if better {
                "Better than before"
            } else if is + 0.01 < 0.8 * was {
                "A little better than before"
            } else if is > 1.25 * was + 0.01 {
                "Worse than before"
            } else {
                "Much the same as before"
            };
            self.change = if then.rating > Rating::Good {
                let (was, is) = (percent(was), percent(is));
                Some(format!(
                    "{how}: {was} late or lost on the {name} then, {is} now."
                ))
            } else if self.cause != Cause::NoLag && before.cause == Cause::NoLag {
                Some("The check before was fine, so this comes and goes.".into())
            } else {
                None
            };
        }
        if self.cause == before.cause && !better {
            self.tried = before.tried.clone();
            self.tried.push(before.next_step());
        }
        self.without_tweaks |= before.without_tweaks;
        self
    }

    /// Whether switching Windows' own scans off should help.
    pub fn fixable(&self) -> bool {
        self.cause == Cause::Windows
    }

    pub fn headline(&self) -> &'static str {
        let poor = |part: Option<Part>| part.is_some_and(|p| p.rating == Rating::Poor);
        match self.cause {
            Cause::NoLag => "Your connection is good",
            Cause::NoInternet => "The internet doesn't answer",
            Cause::NoReplies => "Your router doesn't answer",
            Cause::Disconnected => "Your Wi-Fi disconnected",
            Cause::Windows => "Windows is the problem",
            Cause::Program => "A program is the problem",
            Cause::Router => "Your router is the problem",
            Cause::Card => "Your Wi-Fi card is the problem",
            Cause::CardOrRouter => "Wi-Fi card or router is the problem",
            Cause::RouterOrDevice => "Something slows down your Wi-Fi",
            Cause::OwnTraffic if self.uploads() => "This PC is busy uploading",
            Cause::OwnTraffic => "This PC is busy downloading",
            Cause::Internet if poor(self.internet) => "Your internet is the problem",
            Cause::Internet => "Your internet could be better",
            _ if poor(self.wifi) => "Your Wi-Fi is the problem",
            _ => "Your Wi-Fi could be better",
        }
    }

    /// Why, in a sentence or two.
    pub fn why(&self) -> String {
        match &self.change {
            Some(change) if self.cause == Cause::NoLag => change.clone(),
            Some(change) => format!("{change} {}", self.reason()),
            None => self.reason(),
        }
    }

    fn reason(&self) -> String {
        // The comparison before it says how much came late.
        let compared = self
            .change
            .as_ref()
            .is_some_and(|change| change.contains('%'));
        let often = match (self.every, self.bursts) {
            (Some(seconds), _) => format!("every {seconds:.0} seconds"),
            (None, 1) => "once".into(),
            (None, 2) => "twice".into(),
            (None, n) => format!("{n} times"),
        };
        let in_bursts = |part: Part| self.bursts > 0 && part.trouble() < 0.02;
        let but = if self.explained < self.bursts {
            " Some of the lag has another cause."
        } else {
            ""
        };
        match self.cause {
            Cause::NoLag if self.router_neglects_pings() => {
                "Your router delays or ignores pings, but the internet behind it answered in time."
                    .into()
            }
            Cause::NoLag => "Nearly every reply came back in time.".into(),
            Cause::NoInternet => "Your router answers, but nothing behind it does.".into(),
            Cause::NoReplies => match self.internet {
                Some(internet) => format!(
                    "{}. Without the router's, this can't tell your Wi-Fi and your internet \
                     apart.",
                    internet.in_words("replies from the internet")
                ),
                None => "Nothing answered, and neither did the internet behind it.".into(),
            },
            Cause::Disconnected => "The connection dropped during the check.".into(),
            Cause::Windows => format!(
                "It looked for other networks {often}, and your Wi-Fi had to wait meanwhile.{but}"
            ),
            Cause::Program => {
                let usually = if active(&self.seen.settings, Tweak::BackgroundScan) {
                    "Windows' own searches are off"
                } else {
                    "Windows does that once a minute by itself"
                };
                format!("It made Windows look for other networks {often}. {usually}.{but}")
            }
            Cause::Router => format!(
                "Your Wi-Fi card looked for other networks {often}. Windows didn't ask for that, \
                 but your router can: it uses 802.11k.{but}"
            ),
            Cause::Card => format!(
                "It looked for other networks {often}, and neither Windows nor your router seems \
                 to have asked for that.{but}"
            ),
            Cause::CardOrRouter => {
                format!("The lag came {often}, and Windows wasn't looking for networks meanwhile.")
            }
            Cause::RouterOrDevice => format!(
                "The lag came {often}, and nothing on this PC was looking for networks meanwhile. \
                 It is your router or another device."
            ),
            Cause::OwnTraffic => {
                let [down, up] = self.seen.traffic.unwrap_or_default().map(|b| b / 1_000_000);
                let what = if self.uploads() {
                    format!("sent {up} MB")
                } else {
                    format!("received {down} MB")
                };
                format!("It {what} during the check. That alone can cause the lag.")
            }
            Cause::WeakSignal => format!(
                "Your PC barely hears the router ({} dBm), so replies come late or get lost.",
                self.seen.signal.unwrap_or(WEAK)
            ),
            Cause::CrowdedChannel => format!(
                "Its channel is busy {} of the time, so your PC often has to wait for its turn.",
                percent(self.seen.busy.unwrap_or(CROWDED))
            ),
            Cause::PowerSaving => {
                let when = match self.seen.power_saving {
                    Some(p) if p.on_battery => " on battery",
                    _ => "",
                };
                format!("Windows lets your Wi-Fi card save power{when}, which can delay replies.")
            }
            Cause::SlowBand => "It uses the 2.4 GHz band, which it shares with Bluetooth, \
                 microwaves and your neighbours."
                .into(),
            Cause::Unclear if compared => "Nothing else in this check explains it.".into(),
            Cause::Unclear => match self.wifi {
                Some(wifi) if !in_bursts(wifi) => format!(
                    "{}, and nothing else in this check explains it.",
                    wifi.in_words("replies")
                ),
                _ => format!("It lagged {often}, and nothing else in this check explains it."),
            },
            Cause::Internet => {
                let internet = self.internet.expect("it was judged");
                let router = self.wifi.map_or(0.0, |wifi| wifi.usual);
                let fine = match self.wifi {
                    Some(wifi) if wifi.rating == Rating::Good && compared => "Your Wi-Fi is fine",
                    Some(wifi) if wifi.rating == Rating::Good => "although your Wi-Fi is fine",
                    _ if compared => "Most of that didn't come from your Wi-Fi",
                    _ => "and most of that didn't come from your Wi-Fi",
                };
                if internet.usual - router >= FAR {
                    format!(
                        "Replies from the internet usually take {:.0} ms. Games feel slow from \
                         about {FAR:.0} ms.",
                        internet.usual
                    )
                } else if compared {
                    format!("{fine}.")
                } else if self.every.is_some() || in_bursts(internet) {
                    format!("The internet behind your router lagged {often}, {fine}.")
                } else {
                    format!(
                        "{}, {fine}.",
                        internet.in_words("replies from the internet")
                    )
                }
            }
        }
    }

    /// What to do about it. If a check ends like the one before, that didn't
    /// help, so the next idea follows.
    pub fn next_step(&self) -> &'static str {
        let steps = self.steps();
        let new = steps.iter().find(|step| !self.tried.contains(step));
        new.or(steps.last()).expect("there is always a step")
    }

    /// The most promising first.
    fn steps(&self) -> Vec<&'static str> {
        const DRIVER: &str = "Install the newest Wi-Fi driver from your PC's maker, then check \
             again.";
        const CLOSER: &str = "Move closer to the router, then check again.";
        const RESTART: &str = "Restart the router, then check again.";
        const LOCATION: &str = "Let desktop apps use your location in Windows Settings (Privacy \
             & security, Location), then check again. Windows hides what your card does otherwise.";
        const HIDING: &str = "Your tweaks are on. Turn them off in Settings, then check again. \
             With Stop autoconfig on, Windows can hide what your Wi-Fi card does.";
        const TWEAKS: &str = "Your tweaks are on. Turn them off in Settings, then check again. \
             That shows whether they help or hurt.";
        const FASTER_BAND: &str = "Switch to your router's 5 GHz network, then check again.";
        const PREFER_BAND: &str = "If both bands share one name, set Preferred Band to 5 GHz in \
             Device Manager, in the advanced settings of your Wi-Fi card.";
        const CHANNEL: &str = "Pick another Wi-Fi channel in the router's settings, then check \
             again.";

        let r = &self.seen;
        let hiding = active(&r.settings, Tweak::Autoconfig);
        // Autoconfig may be the only reason why the list is missing.
        let denied = r.nearby.is_none() && (!hiding || r.list_error == Some(ACCESS_DENIED));
        let these = |steps: &[(bool, &'static str)]| {
            let fitting = steps.iter().filter(|(fits, _)| *fits);
            fitting.map(|(_, step)| *step).collect()
        };
        match self.cause {
            Cause::NoLag => {
                let mut steps = vec!["If a game still lags, look at its server or at your PC."];
                if any_active(&r.settings) {
                    steps.push(
                        "To see whether you still need your tweaks, turn them off in Settings and \
                         check again.",
                    );
                }
                steps.push("If the lag comes and goes, check again while it is there.");
                steps
            }
            Cause::NoInternet => vec![
                "If websites don't open either, restart the router or ask your internet provider. \
                 If they do, something blocks this check.",
            ],
            Cause::NoReplies if self.internet.is_some() => vec![
                "Move closer to the router, then check again. If that helps, it is the Wi-Fi.",
                RESTART,
            ],
            Cause::NoReplies => vec!["If you use a VPN, turn it off, then check again.", RESTART],
            Cause::Disconnected => vec![
                "Check again once it is back.",
                "Restart the router and install the newest Wi-Fi driver, then check again.",
            ],
            Cause::Windows => {
                vec!["Press Fix it. Windows then stays on your network while Lagnosis runs."]
            }
            Cause::Program => vec![
                "Close the taskbar's Wi-Fi list, the Wi-Fi settings and any Wi-Fi tools, then \
                 check again.",
                if active(&r.settings, Tweak::BackgroundScan) {
                    "Restart your PC and check again before you open anything else."
                } else {
                    "Turn on Stop background scans in Settings, then check again."
                },
            ],
            Cause::Router => vec![
                "Turn that off for this PC in the router's app, then check again. TP-Link Deco \
                 calls it Mesh Technology.",
                DRIVER,
            ],
            Cause::Card => {
                let mut steps = vec![
                    DRIVER,
                    "Set Roaming Aggressiveness to the lowest value in Device Manager, in the \
                     advanced settings of your Wi-Fi card.",
                ];
                if r.signal.is_some_and(|dbm| dbm < WEAK) {
                    steps.insert(
                        0,
                        "Move closer to the router, then check again. Cards look around more when \
                         the signal is weak, and yours is.",
                    );
                }
                steps
            }
            Cause::CardOrRouter => these(&[
                (hiding, HIDING),
                (denied, LOCATION),
                (
                    true,
                    "Turn off mesh or roaming for this PC in the router's app, then check again.",
                ),
                (true, DRIVER),
            ]),
            Cause::RouterOrDevice => vec![
                "Restart the router and update its software, then check again.",
                "Look for a device in your network that downloads or uploads at that pace.",
            ],
            Cause::OwnTraffic => vec![
                "Pause downloads, uploads and cloud backups on this PC, then check again.",
                "Look in Task Manager for the program that uses the network.",
            ],
            Cause::WeakSignal => vec![
                CLOSER,
                "Put the router out in the open, or closer to your PC, then check again.",
                "Use a cable, or add a second access point near your PC.",
            ],
            Cause::CrowdedChannel | Cause::SlowBand if self.on_slow_band() => {
                vec![FASTER_BAND, PREFER_BAND, CHANNEL]
            }
            Cause::CrowdedChannel | Cause::SlowBand => vec![CHANNEL, CLOSER],
            Cause::PowerSaving if r.power_saving.is_some_and(|p| p.on_battery) => {
                vec!["Plug in the charger, then check again.", DRIVER]
            }
            Cause::PowerSaving => vec![
                "Set Wireless Adapter Settings to Maximum Performance in the power plan, then \
                 check again.",
                DRIVER,
            ],
            Cause::Unclear => {
                let slight = self.wifi.is_some_and(|wifi| wifi.rating < Rating::Poor);
                these(&[
                    (
                        slight,
                        "Check again while a game lags. A hiccup now and then is normal on Wi-Fi.",
                    ),
                    (hiding, HIDING),
                    (!hiding && !self.without_tweaks, TWEAKS),
                    (denied && !slight, LOCATION),
                    (
                        true,
                        "Pause downloads on your other devices, then check again.",
                    ),
                    (
                        true,
                        "Restart the router and install the newest Wi-Fi driver, then check again.",
                    ),
                ])
            }
            Cause::Internet => vec![
                "Pause downloads, uploads and cloud backups on all your devices, then check again.",
                RESTART,
                "Press Copy result and send it to your internet provider.",
            ],
        }
    }

    fn uploads(&self) -> bool {
        self.seen.traffic.is_some_and(|[_, up]| up >= HEAVY[1])
    }

    /// Whether the router's replies show trouble that isn't lag.
    fn router_neglects_pings(&self) -> bool {
        let router = from_router(&self.seen.pings);
        let late = router.share(router.later_than(LATE) + router.lost());
        self.wifi.is_none_or(|wifi| late - wifi.trouble() >= 0.02)
    }

    /// The result as text, with everything someone who helps may want to know.
    pub fn report(&self, card: &str) -> String {
        let r = &self.seen;
        let rated = |name: &str, part: Option<Part>| match part {
            Some(part) => format!("{name}: {:?}, {part}", part.rating),
            None => format!("{name}: no answer"),
        };
        let pinged = |name: &str, replies: &Replies, limit: f32| {
            let Some(slowest) = replies.ms.last() else {
                return format!("{name}: {} pings, no reply", replies.pings);
            };
            format!(
                "{name}: {} pings, quick {:.0} ms, usual {:.0} ms, slowest {slowest:.0} ms, {} \
                 late (over {limit:.0} ms), {} over {FAR:.0} ms, {} lost",
                replies.pings,
                replies.quick(),
                replies.usual(),
                replies.later_than(limit),
                replies.later_than(FAR),
                replies.lost()
            )
        };
        let router = from_router(&r.pings);
        let server = |name: &str, pings: &[Ping]| {
            let replies = Replies::to(pings);
            pinged(name, &replies, late_from(&replies, &router))
        };
        let say = |value: Option<bool>, yes: &str, no: &str| {
            value
                .map_or("unknown", |value| if value { yes } else { no })
                .to_owned()
        };
        let known = |value: Option<String>| value.unwrap_or("unknown".into());
        let megabytes = |bytes: u64| format!("{:.1} MB", bytes as f32 / 1e6);
        let steps: Vec<_> = self
            .steps()
            .iter()
            .map(|step| format!("- {step}"))
            .collect();
        [
            format!("Lagnosis {}", env!("CARGO_PKG_VERSION")),
            format!(
                "{}\n{}\n{}\n",
                self.headline(),
                self.why(),
                steps.join("\n")
            ),
            rated("Wi-Fi", self.wifi),
            rated("Internet", self.internet) + "\n",
            format!("Wi-Fi card: {card}"),
            pinged("Router", &Replies::to(&r.pings), LATE),
            server("1.1.1.1", &r.internet[0]),
            server("8.8.8.8", &r.internet[1]),
            format!("Bursts of lag: {}", self.bursts),
            format!("Scans through Windows: {}", r.windows_scans.len()),
            format!(
                "Nearby networks: {}",
                match (&r.nearby, r.list_error) {
                    (Some(_), _) => "visible".into(),
                    (None, Some(code)) => format!("hidden, Windows error {code}"),
                    (None, None) => "unknown".into(),
                }
            ),
            format!(
                "Signal: {}",
                known(r.signal.map(|dbm| format!("{dbm} dBm")))
            ),
            format!("Channel: {}", known(r.mhz.map(|mhz| format!("{mhz} MHz")))),
            format!("Channel busy: {}", known(r.busy.map(percent))),
            format!(
                "Router uses 802.11k: {}",
                say(r.nearby.as_ref().map(|n| n.uses_80211k), "yes", "no")
            ),
            format!(
                "Wi-Fi power saving: {}",
                known(r.power_saving.map(|p| {
                    let source = if p.on_battery {
                        "on battery"
                    } else {
                        "plugged in"
                    };
                    format!("{} of 3, {source}", p.level)
                }))
            ),
            format!(
                "This PC's own traffic: {}",
                known(r.traffic.map(|[down, up]| {
                    format!("{} down, {} up", megabytes(down), megabytes(up))
                }))
            ),
            format!("Active tweaks: {}", tweaks(&r.settings)),
        ]
        .join("\n")
    }
}

fn active(settings: &[Option<bool>; 3], tweak: Tweak) -> bool {
    settings[tweak as usize] == Some(tweak.active_value())
}

fn any_active(settings: &[Option<bool>; 3]) -> bool {
    Tweak::ALL.into_iter().any(|tweak| active(settings, tweak))
}

/// The active tweaks by their names in Settings, and which ones are unknown.
fn tweaks(settings: &[Option<bool>; 3]) -> String {
    let those = |state: Option<bool>| {
        let names: Vec<_> = Tweak::ALL
            .into_iter()
            .filter(|&t| settings[t as usize].map(|on| on == t.active_value()) == state)
            .map(Tweak::name)
            .collect();
        names.join(", ")
    };
    let (on, off, unknown) = (those(Some(true)), those(Some(false)), those(None));
    let on = match (on.is_empty(), off.is_empty()) {
        (true, true) => return "unknown".into(),
        (true, false) => "none".into(),
        _ => on,
    };
    if unknown.is_empty() {
        on
    } else {
        format!("{on} (unknown: {unknown})")
    }
}

/// Start and end of a stretch of lag.
type Burst = (f32, f32);

/// Hiccups shorter than this, all in all, happen on any network.
const SHORT: f32 = 0.3;

fn at_once(a: &Burst, b: &Burst) -> bool {
    a.0 < b.1 + 0.5 && b.0 < a.1 + 0.5
}

/// Stretches of late replies, and for how long there was nothing but waiting.
fn find_hiccups(pings: &[Ping], late: f32) -> Vec<(Burst, f32)> {
    /// Late replies closer together than this belong to the same stretch.
    const GAP: f32 = 2.0;

    // A lost reply only says that something went wrong at that very moment.
    let mut gaps: Vec<f32> = pings.windows(2).map(|p| p[1].at - p[0].at).collect();
    gaps.sort_by(f32::total_cmp);
    let moment = gaps.get(gaps.len() / 2).copied().unwrap_or(0.0);

    let mut found: Vec<(Burst, f32)> = Vec::new();
    for p in pings.iter().filter(|p| !p.is_quick(late)) {
        let end = p.at + p.ms.map_or(moment, |ms| ms / 1000.0);
        match found.last_mut() {
            Some((burst, total)) if p.at - burst.1 < GAP => {
                *total += (end - burst.1.max(p.at)).max(0.0); // they overlap
                burst.1 = burst.1.max(end);
            }
            _ => found.push(((p.at, end), end - p.at)),
        }
    }
    found
}

fn find_bursts(pings: &[Ping], late: f32) -> Vec<Burst> {
    /// Short hiccups are normal, but not this many at a steady pace.
    const MANY: usize = 8;

    let mut found = find_hiccups(pings, late);
    let all: Vec<Burst> = found.iter().map(|(burst, _)| *burst).collect();
    if all.len() >= MANY && interval(&all).is_some() {
        return all;
    }
    found.retain(|(_, total)| *total >= SHORT);
    found.into_iter().map(|(burst, _)| burst).collect()
}

/// Whether the internet kept answering on time during a burst. Then the router
/// was just too busy for pings, and games don't notice that.
fn only_the_router(burst: &Burst, router: &Replies, servers: &[Server]) -> bool {
    const ENOUGH: usize = 5;

    let (mut late, mut all) = (0, 0);
    for server in servers {
        let limit = LATE + server.replies.beyond(router);
        let pings = server.pings.iter();
        for ping in pings.filter(|p| (burst.0..burst.1).contains(&p.at)) {
            all += 1;
            late += usize::from(!ping.is_quick(limit));
        }
    }
    // During a scan about half of them are late.
    all >= ENOUGH && late * 5 <= all
}

/// Bursts of lag that began behind the router: every server shows them, while
/// the router answered in time.
fn find_beyond(servers: &[Server], router: &Replies, router_pings: &[Ping]) -> Vec<Burst> {
    /// Short hiccups that both servers show are rare. This many are lag.
    const MANY: usize = 3;

    let wifi = find_hiccups(router_pings, LATE);
    let mut hiccups = servers.iter().map(|server| {
        let on_wifi = |p: &Ping| wifi.iter().any(|(w, _)| at_once(w, &(p.at, p.at)));
        let own: Vec<Ping> = server
            .pings
            .iter()
            .filter(|p| !on_wifi(p))
            .copied()
            .collect();
        find_hiccups(&own, late_from(&server.replies, router))
    });
    let mut found = hiccups.next().unwrap_or_default();
    if let Some(others) = hiccups.next() {
        found.retain_mut(|(burst, total)| {
            let same = others.iter().find(|(other, _)| at_once(burst, other));
            *total = same.map_or(0.0, |(_, other)| total.min(*other));
            same.is_some()
        });
    }
    if found.len() < MANY {
        found.retain(|(_, total)| *total >= SHORT);
    }
    found.into_iter().map(|(burst, _)| burst).collect()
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

/// Who scanned, if scans fit most of the lag, and how many bursts they fit.
fn blame_scans(r: &Recording, bursts: &[Burst]) -> Option<(Cause, usize)> {
    // A card with two radios may hear other channels all the time without
    // leaving its own. Then it proves nothing that it did so during a burst.
    let away = r.nearby.as_ref().map_or(&[][..], |n| &n.away);
    let inside = away
        .iter()
        .filter(|t| bursts.iter().any(|b| is_during(**t, b)));
    let telling = inside.count() * 2 > away.len();

    // Seconds of lag and number of bursts.
    let (mut windows, mut card, mut rest) = ((0.0, 0), (0.0, 0), (0.0, 0));
    for burst in bursts {
        let who = if explain(&r.windows_scans, burst) {
            &mut windows
        } else if telling && explain(away, burst) {
            &mut card
        } else {
            &mut rest
        };
        who.0 += burst.1 - burst.0;
        who.1 += 1;
    }

    // A tie goes to Windows: that is solved with one tick, and the next check
    // shows what is left.
    if windows.1 > 0 && windows.0 >= f32::max(card.0, rest.0) {
        // By itself Windows scans once a minute, or not at all with our tweak.
        if r.windows_scans.len() > 2 || active(&r.settings, Tweak::BackgroundScan) {
            Some((Cause::Program, windows.1))
        } else {
            Some((Cause::Windows, windows.1))
        }
    } else if card.1 > 0 && card.0 >= rest.0 {
        match &r.nearby {
            Some(n) if n.uses_80211k => Some((Cause::Router, card.1)),
            _ => Some((Cause::Card, card.1)),
        }
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEFAULTS: [Option<bool>; 3] = [Some(true), Some(true), Some(false)];
    const SCAN_OFF: [Option<bool>; 3] = [Some(true), Some(false), Some(false)];

    /// How long a scan at one of `scans` holds up a packet, in ms. Modelled on
    /// a real one: for 5 s the card came back for a moment every 125 ms.
    fn held_up(scans: &[f32], at: f32) -> f32 {
        let scan = scans.iter().find(|s| (**s..**s + 5.0).contains(&at));
        scan.map_or(0.0, |s| (112.0 - (at - s) * 1000.0 % 125.0).max(0.0))
    }

    /// 65 seconds of pings, one every so many seconds: `ms(time)`.
    fn pings(every: f32, ms: impl Fn(f32) -> Option<f32>) -> Vec<Ping> {
        let times = (0..(65.0 / every) as usize).map(|i| every * i as f32);
        times.map(|at| Ping { at, ms: ms(at) }).collect()
    }

    fn to_router(ms: impl Fn(f32) -> Option<f32>) -> Vec<Ping> {
        pings(0.04, ms)
    }

    /// What a near and a farther server answer: `ms(usual, time)`.
    fn to_internet(ms: impl Fn(f32, f32) -> Option<f32>) -> [Vec<Ping>; 2] {
        [20.0, 45.0].map(|usual| pings(0.2, |at| ms(usual, at)))
    }

    /// A healthy connection, apart from a scan at each of `scans`.
    fn recording(scans: &[f32]) -> Recording {
        Recording {
            pings: to_router(|at| Some(2.0 + held_up(scans, at))),
            internet: to_internet(|usual, at| Some(usual + held_up(scans, at))),
            nearby: Some(Nearby::default()),
            signal: Some(-60),
            mhz: Some(5200),
            settings: DEFAULTS,
            power_saving: Some(PowerSaving {
                level: 0,
                on_battery: false,
            }),
            ..Default::default()
        }
    }

    /// Wi-Fi that holds up every fifth packet by 60 ms.
    fn bad_wifi() -> Recording {
        let wait = |at: f32| if (at + 0.01) % 1.0 < 0.2 { 60.0 } else { 0.0 };
        Recording {
            pings: to_router(|at| Some(2.0 + wait(at))),
            internet: to_internet(|usual, at| Some(usual + wait(at))),
            ..recording(&[])
        }
    }

    /// Networks on other channels, heard during each of `scans`.
    fn heard_during(scans: &[f32]) -> Vec<f32> {
        let heard = scans.iter().flat_map(|s| [s + 0.4, s + 2.0, s + 4.7]);
        heard.collect()
    }

    fn cause(r: &Recording) -> Cause {
        Verdict::of(r.clone()).cause
    }

    fn ratings(v: &Verdict) -> [Rating; 2] {
        [v.wifi, v.internet].map(|part| part.expect("there were replies").rating)
    }

    #[test]
    fn healthy_connection() {
        let mut r = recording(&[]);
        // Two slow replies in a minute, as measured on a healthy network.
        r.pings[500].ms = Some(49.0);
        r.pings[800].ms = Some(118.0);
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.bursts), (Cause::NoLag, 0));
        assert_eq!(ratings(&v), [Rating::Good, Rating::Good]);
        assert_eq!(v.wifi.unwrap().to_string(), "2 ms, 0.1% late, 0% lost");
        assert_eq!(v.internet.unwrap().to_string(), "20 ms, 0% late, 0% lost");
        assert_eq!(v.headline(), "Your connection is good");
        assert_eq!(v.why(), "Nearly every reply came back in time.");
    }

    #[test]
    fn short_hiccups_are_only_lag_at_a_steady_pace() {
        // Nothing gets through for 0.12 s, starting at each of `times`.
        let hiccups = |times: &[f32]| {
            let wait = |at: f32| {
                let during = times.iter().find(|t| (**t..**t + 0.12).contains(&at));
                during.map_or(0.0, |t| 1000.0 * (t + 0.12 - at))
            };
            Verdict::of(Recording {
                pings: to_router(|at| Some(2.0 + wait(at))),
                internet: to_internet(|usual, at| Some(usual + wait(at))),
                ..recording(&[])
            })
        };
        let v = hiccups(&[4.0, 9.0, 14.0, 19.0, 24.0, 29.0, 34.0, 39.0, 44.0, 49.0]);
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 10));
        assert!((v.every.unwrap() - 5.0).abs() < 0.1);
        assert_eq!(ratings(&v), [Rating::Fair, Rating::Good]);

        let v = hiccups(&[4.0, 7.0, 16.0, 19.0, 21.5, 33.0, 36.0, 39.0, 47.0, 60.0]);
        assert_eq!((v.cause, v.bursts), (Cause::NoLag, 0));
    }

    /// The problem this check was made for: a TP-Link Deco mesh kept a Realtek
    /// card scanning, and no Windows setting had any effect.
    #[test]
    fn mesh_that_keeps_the_card_scanning() {
        let scans = [3.0, 18.0, 33.0, 48.0];
        let mut r = recording(&scans);
        r.nearby = Some(Nearby {
            away: heard_during(&scans),
            uses_80211k: true,
        });
        r.windows_scans = vec![23.1]; // Windows' own, once a minute
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Router, 4, 3));
        assert!((v.every.unwrap() - 15.0).abs() < 0.2, "{:?}", v.every);
        assert!(v.why().contains("every 15 seconds"));
        assert!(v.next_step().contains("Mesh Technology"));

        r.nearby.as_mut().unwrap().uses_80211k = false;
        assert_eq!(cause(&r), Cause::Card);
        assert!(Verdict::of(r.clone()).next_step().contains("driver"));
        r.signal = Some(-78);
        assert!(Verdict::of(r.clone()).next_step().contains("Move closer"));
        r.nearby = None;
        assert_eq!(cause(&r), Cause::CardOrRouter);
        assert!(Verdict::of(r).next_step().contains("location"));
    }

    #[test]
    fn windows_scans() {
        let mut r = recording(&[30.0]);
        r.nearby.as_mut().unwrap().away = heard_during(&[30.0]);
        r.windows_scans = vec![35.2];
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.explained), (Cause::Windows, 1));
        assert!(v.fixable() && v.next_step().contains("Fix it"));

        // Recognised without location access too, and next to short hiccups.
        r.nearby = None;
        for i in [100, 110, 500, 510, 1300, 1310] {
            r.pings[i].ms = Some(400.0);
        }
        let hiccup = |p: &&mut Ping| [4.0, 20.0, 52.0].iter().any(|t| (t - p.at).abs() < 0.5);
        for pings in &mut r.internet {
            let during = pings.iter_mut().filter(hiccup);
            during.for_each(|p| p.ms = Some(400.0));
        }
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Windows, 4, 1));
        assert!(v.why().ends_with("Some of the lag has another cause."));
    }

    #[test]
    fn a_program_asks_windows_to_scan() {
        // Measured with a program that asked every 12 seconds.
        let mut r = recording(&[5.0, 17.0, 29.0, 41.0]);
        r.windows_scans = vec![9.8, 22.1, 34.0, 46.2];
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.explained), (Cause::Program, 4));
        let again = Verdict::of(r).after(&v);
        assert!(again.next_step().contains("Stop background scans"));

        // With that tweak on, a single scan is enough to tell.
        let mut r = recording(&[30.0]);
        r.windows_scans = vec![35.2];
        r.settings = SCAN_OFF;
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::Program);
        let again = Verdict::of(r).after(&v);
        assert!(!again.next_step().contains("Stop background scans"));
    }

    #[test]
    fn harmless_scans_are_not_blamed() {
        let mut r = recording(&[]);
        r.windows_scans = vec![20.1];
        assert_eq!(cause(&r), Cause::NoLag);

        let mut r = recording(&[5.0, 25.0, 45.0]);
        r.windows_scans = vec![20.1]; // nowhere near the lag
        assert_eq!(cause(&r), Cause::RouterOrDevice);

        // A card with two radios hears other channels all the time.
        r.nearby.as_mut().unwrap().away = (0..65).map(|s| s as f32).collect();
        assert_eq!(cause(&r), Cause::RouterOrDevice);
    }

    #[test]
    fn one_scan_does_not_explain_a_minute_of_lag() {
        let mut r = recording(&[]);
        r.pings = to_router(|_| Some(60.0));
        r.internet = to_internet(|usual, _| Some(usual + 58.0));
        r.windows_scans = vec![20.1];
        r.nearby.as_mut().unwrap().away = vec![19.0, 19.5, 20.0];
        assert_eq!(cause(&r), Cause::Unclear);

        // A program that never stops scanning does.
        r.windows_scans = (1..13).map(|i| 5.0 * i as f32).collect();
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Program, 1, 1));
    }

    #[test]
    fn a_burst_cut_off_by_the_start_does_not_hide_the_rhythm() {
        // The first began 3 s before the check did.
        let v = Verdict::of(recording(&[-3.0, 14.0, 31.0, 48.0]));
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 4));
        assert!((v.every.unwrap() - 17.0).abs() < 0.2);
    }

    #[test]
    fn scans_stand_out_where_every_reply_takes_long() {
        let scans = [5.0, 20.0, 35.0, 50.0];
        let mut r = recording(&scans);
        r.pings = to_router(|at| Some(30.0 + held_up(&scans, at)));
        r.internet = to_internet(|usual, at| Some(usual + 28.0 + held_up(&scans, at)));
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 4));
        assert_eq!(ratings(&v)[0], Rating::Poor);
    }

    #[test]
    fn whatever_else_slows_down_the_wifi() {
        let mut r = bad_wifi();
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::Unclear);
        assert_eq!(ratings(&v), [Rating::Poor, Rating::Good]);
        assert!(v.why().starts_with("20% of the replies came late"));

        r.mhz = Some(2437);
        assert_eq!(cause(&r), Cause::SlowBand);
        r.power_saving = Some(PowerSaving {
            level: 2,
            on_battery: true,
        });
        assert_eq!(cause(&r), Cause::PowerSaving);
        assert!(Verdict::of(r.clone()).next_step().contains("charger"));
        r.busy = Some(0.4);
        assert_eq!(cause(&r), Cause::PowerSaving);
        r.busy = Some(0.85);
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::CrowdedChannel);
        assert!(v.why().contains("busy 85% of the time"));
        assert!(v.next_step().contains("5 GHz"));
        r.signal = Some(-78);
        assert_eq!(cause(&r), Cause::WeakSignal);
        r.traffic = Some([3_000_000, 9_000_000]);
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::OwnTraffic);
        assert_eq!(v.headline(), "This PC is busy uploading");
        assert!(v.why().contains("sent 9 MB"));

        // None of that matters to a connection without lag.
        let healthy = recording(&[]);
        (r.pings, r.internet) = (healthy.pings, healthy.internet);
        assert_eq!(cause(&r), Cause::NoLag);
    }

    /// A result from someone whose games lagged all the time: no freeze, but
    /// every fourth reply over 25 ms, and none from the internet over 100.
    #[test]
    fn wifi_that_is_a_little_slow_all_the_time() {
        let wait = |at: f32| ((at * 25.0).round() * 11.0) % 34.0;
        let mut r = recording(&[]);
        r.pings = to_router(|at| Some(1.0 + wait(at)));
        r.internet = to_internet(|usual, at| Some(usual + 10.0 + wait(at)));
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::Unclear);
        assert_eq!(v.headline(), "Your Wi-Fi is the problem");
        assert_eq!(ratings(&v), [Rating::Poor, Rating::Good]);
        assert!((0.2..0.3).contains(&v.wifi.unwrap().late));
    }

    #[test]
    fn one_lost_ping_is_not_lag_but_a_freeze_is() {
        let mut r = recording(&[]);
        r.pings[700].ms = None;
        assert_eq!(cause(&r), Cause::NoLag);

        let freeze = |at: f32| (28.0..28.8).contains(&at).then_some(1000.0 * (28.8 - at));
        r.pings = to_router(|at| Some(2.0 + freeze(at).unwrap_or(0.0)));
        r.internet = to_internet(|usual, at| Some(usual + freeze(at).unwrap_or(0.0)));
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.bursts), (Cause::Unclear, 1));
        assert_eq!(v.headline(), "Your Wi-Fi could be better");
        assert!(v.why().starts_with("It lagged once"));

        r.pings = to_router(|at| freeze(at).is_none().then_some(2.0));
        r.internet = to_internet(|usual, at| freeze(at).is_none().then_some(usual));
        assert_eq!(Verdict::of(r).bursts, 1);
    }

    /// Routers answer pings when they find the time. Measured on a healthy
    /// network: one skipped three pings within four seconds.
    #[test]
    fn a_router_too_busy_for_pings_is_not_lag() {
        let skipped = |at: f32| [40.12, 42.12, 44.0].iter().any(|t| (t - at).abs() < 0.01);
        let mut r = recording(&[]);
        r.pings = to_router(|at| (!skipped(at)).then_some(2.0));
        assert_eq!(r.pings.iter().filter(|p| p.ms.is_none()).count(), 3);
        assert_eq!(cause(&r), Cause::NoLag);

        // Even if that happens all the time.
        let odd = |at: f32, n: i32| (at * 25.0).round() as i32 % 10 == n;
        r.pings = to_router(|at| (!odd(at, 3)).then_some(if odd(at, 7) { 70.0 } else { 2.0 }));
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, ratings(&v)), (Cause::NoLag, [Rating::Good; 2]));
        assert!(v.why().contains("delays or ignores pings"));

        // Without the internet's replies nothing speaks for the router.
        r.internet = to_internet(|_, _| None);
        assert_eq!(cause(&r), Cause::Unclear);
    }

    #[test]
    fn a_router_that_ignores_pings() {
        let silent = |r: Recording| Recording {
            pings: to_router(|_| None),
            ..r
        };
        let v = Verdict::of(silent(recording(&[])));
        assert_eq!((v.cause, v.wifi), (Cause::NoLag, None));
        assert!(v.why().contains("delays or ignores pings"));

        let mut r = silent(recording(&[30.0]));
        r.windows_scans = vec![35.2];
        assert_eq!(cause(&r), Cause::Windows);

        let v = Verdict::of(silent(bad_wifi()));
        assert_eq!((v.cause, v.bursts), (Cause::NoReplies, 1));
        assert!(v
            .why()
            .starts_with("20% of the replies from the internet came late."));
    }

    #[test]
    fn someone_fills_the_internet_connection() {
        let busy = |at: f32| at > 9.0 && (at - 10.0) % 20.0 < 3.0 && at % 20.0 >= 10.0;
        let mut r = recording(&[]);
        r.internet = to_internet(|usual, at| Some(if busy(at) { 640.0 } else { usual }));
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.bursts), (Cause::Internet, 3));
        assert_eq!(ratings(&v), [Rating::Good, Rating::Poor]);
        assert_eq!(v.headline(), "Your internet is the problem");
        assert!(v
            .why()
            .contains("lagged every 20 seconds, although your Wi-Fi is fine"));
        assert!(v.next_step().contains("Pause downloads"));

        // The same as a complete interruption.
        r.internet = to_internet(|usual, at| (!busy(at)).then_some(usual));
        assert_eq!(cause(&r), Cause::Internet);

        // This PC may do that by itself.
        r.traffic = Some([90_000_000, 2_000_000]);
        assert_eq!(cause(&r), Cause::OwnTraffic);
    }

    #[test]
    fn internet_that_is_always_poor() {
        let mut r = recording(&[]);
        r.internet = to_internet(|usual, _| Some(usual + 120.0));
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.internet.unwrap().late), (Cause::Internet, 1.0));
        assert!(v.why().contains("usually take 140 ms"));

        // Every 25th reply lost, never at both servers at the same time.
        let lost = |usual: f32, at: f32| (at * 5.0).round() as i32 % 25 == usual as i32 / 4;
        r.internet = to_internet(|usual, at| (!lost(usual, at)).then_some(usual));
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, ratings(&v)[1]), (Cause::Internet, Rating::Poor));
        assert!(v
            .why()
            .starts_with("4% of the replies from the internet got lost"));

        // Every 60th is still too many, but not so bad.
        let lost = |usual: f32, at: f32| (at * 5.0).round() as i32 % 60 == usual as i32;
        r.internet = to_internet(|usual, at| (!lost(usual, at)).then_some(usual));
        let v = Verdict::of(r);
        assert_eq!((v.cause, ratings(&v)[1]), (Cause::Internet, Rating::Fair));
        assert_eq!(v.headline(), "Your internet could be better");
        assert!(v
            .why()
            .starts_with("1.7% of the replies from the internet got lost"));
    }

    #[test]
    fn trouble_at_one_server_is_not_lag() {
        // One of them ignores every fifth ping and freezes for a while.
        let odd = |usual: f32, at: f32| {
            let skips = (at * 5.0).round() as i32 % 5 == 0;
            usual > 30.0 && (skips || (20.0..25.0).contains(&at))
        };
        let mut r = recording(&[]);
        r.internet = to_internet(|usual, at| (!odd(usual, at)).then_some(usual));
        assert_eq!(cause(&r), Cause::NoLag);

        // It may even ignore all of them.
        r.internet[1].iter_mut().for_each(|p| p.ms = None);
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.internet.unwrap().usual), (Cause::NoLag, 20.0));
    }

    #[test]
    fn the_worse_part_comes_first() {
        // The Wi-Fi's lag also shows on the internet, which is fine by itself.
        let v = Verdict::of(bad_wifi());
        assert_eq!(ratings(&v), [Rating::Poor, Rating::Good]);

        // If both are bad, the Wi-Fi slows down more than the internet.
        let mut r = bad_wifi();
        for pings in &mut r.internet {
            let every_tenth = pings.iter_mut().step_by(10);
            every_tenth.for_each(|p| p.ms = None);
        }
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, ratings(&v)), (Cause::Unclear, [Rating::Poor; 2]));

        // One hiccup on the Wi-Fi is nothing against that.
        r.pings = recording(&[]).pings;
        r.pings[700..710].iter_mut().for_each(|p| p.ms = None);
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::Internet);
    }

    #[test]
    fn graphs_show_who_is_to_blame() {
        // The Wi-Fi freezes at 10 s and the internet at 20 s. At 30 s only one
        // of the servers does.
        let frozen = |at: f32, from: f32| (from..from + 0.9).contains(&at);
        let mut r = recording(&[]);
        r.pings = to_router(|at| Some(if frozen(at, 10.0) { 100.0 } else { 2.0 }));
        r.internet = to_internet(|usual, at| {
            let near = usual < 30.0;
            let late = frozen(at, 10.0) || frozen(at, 20.0) || near && frozen(at, 30.0);
            Some(if late { usual + 98.0 } else { usual })
        });
        r.pings[1000].ms = None; // at 40 s
        let [wifi, internet] = Verdict::of(r.clone()).graphs();
        assert_eq!((wifi.len(), internet.len()), (65, 65));
        let late = |bars: &[Bar]| -> Vec<usize> {
            let seconds = (0..bars.len()).filter(|i| bars[*i].height > 1.0);
            seconds.collect()
        };
        let counting = |bars: &[Bar]| bars.iter().filter(|b| b.height > 1.0 && b.counts).count();
        assert_eq!((late(&wifi), late(&internet)), (vec![10, 40], vec![10, 20]));
        assert_eq!((wifi[10].height, wifi[40].height), (4.0, f32::INFINITY));
        assert_eq!(wifi[0].height, 2.0 / 25.0);
        assert!(!internet[10].counts && internet[20].counts);
        assert!(wifi[10].counts && wifi[40].counts);

        // Lost replies too are the Wi-Fi's fault if it lost some meanwhile.
        let [one, other] = &mut r.internet;
        for pings in [&mut r.pings, one, other] {
            let during = pings.iter_mut().filter(|p| frozen(p.at, 10.0));
            during.for_each(|p| p.ms = None);
        }
        for i in [100, 150, 200, 250, 300] {
            r.internet.iter_mut().for_each(|pings| pings[i].ms = None);
        }
        let v = Verdict::of(r.clone());
        let [_, internet] = v.graphs();
        let lost = [internet[10], internet[50]];
        assert_eq!(lost.map(|bar| bar.height), [f32::INFINITY; 2]);
        assert_eq!(lost.map(|bar| bar.counts), [false, true]);
        assert!(v.internet.unwrap().lost > 0.0);

        // Without the router's replies, nothing excuses the internet.
        r.pings = to_router(|_| None);
        let [one, other] = &r.internet;
        assert_eq!(usual([&r.pings, other, one]), [None, Some(20.0)]);
        assert_eq!(
            usual([&to_router(|_| Some(3.0)), &[], &[]]),
            [Some(3.0), None]
        );
        let [wifi, internet] = Verdict::of(r).graphs();
        assert!(wifi.is_empty() && internet[10].counts);
        assert_eq!(graphs([&[], &[], &[]]), [vec![], vec![]]);

        // Wi-Fi that loses a ping here and there loses some to the internet too,
        // each time another one. Then the numbers and the graph agree.
        let is_in =
            |seconds: &[i32], at: f32| seconds.iter().any(|s| (*s as f32 - at).abs() < 0.01);
        let lost = [
            1, 4, 9, 10, 14, 16, 25, 26, 29, 30, 35, 39, 49, 51, 56, 61, 64,
        ];
        let mut r = recording(&[]);
        r.pings = to_router(|at| (!is_in(&lost, at)).then_some(2.0));
        r.internet = to_internet(|usual, at| {
            let lost = if usual < 30.0 {
                [6, 33, 42]
            } else {
                [20, 45, 54]
            };
            (!is_in(&lost, at)).then_some(usual)
        });
        let v = Verdict::of(r.clone());
        let [wifi, internet] = v.graphs();
        assert_eq!((v.cause, v.internet.unwrap().lost), (Cause::Unclear, 0.0));
        assert_eq!((late(&wifi).len(), counting(&wifi)), (17, 17));
        assert_eq!((late(&internet).len(), counting(&internet)), (3, 0));

        // If only the router does, it is too busy for pings.
        r.internet = to_internet(|usual, _| Some(usual));
        let v = Verdict::of(r.clone());
        let [wifi, _] = v.graphs();
        assert_eq!((v.cause, v.wifi.unwrap().lost), (Cause::NoLag, 0.0));
        assert_eq!((late(&wifi).len(), counting(&wifi)), (17, 0));
        assert!(!v.why().contains("router"));
        r.pings = to_router(|at| (at.fract() > 0.01).then_some(2.0));
        assert!(Verdict::of(r)
            .why()
            .starts_with("Your router delays or ignores pings"));
    }

    #[test]
    fn nothing_to_go_on() {
        let mut r = recording(&[]);
        r.internet = to_internet(|_, _| None);
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.internet), (Cause::NoInternet, None));
        assert!(v.why().contains("Your router answers"));
        assert!(v.report("Some card").contains("\nInternet: no answer\n"));

        r.pings = to_router(|_| None);
        assert_eq!(cause(&r), Cause::NoReplies);
        assert_eq!(cause(&Recording::default()), Cause::NoReplies);
        r.disconnected = true;
        assert_eq!(cause(&r), Cause::Disconnected);
    }

    #[test]
    fn compares_with_the_check_before() {
        let [good, bad] = [recording(&[]), bad_wifi()].map(Verdict::of);
        let after = |now: &Verdict, before: &Verdict| now.clone().after(before);

        let v = after(&good, &bad);
        let better = "Better than before: 20% late or lost on the Wi-Fi then, 0% now.";
        assert_eq!(v.why(), better);
        assert!(!after(&good, &good).why().contains("before"));
        assert!(after(&bad, &good)
            .why()
            .starts_with("The check before was fine"));

        // What didn't help leads to the next idea, down to the last one.
        let second = after(&bad, &bad);
        assert!(second
            .why()
            .starts_with("Much the same as before: 20% late"));
        assert!(second
            .why()
            .ends_with("20% now. Nothing else in this check explains it."));
        assert_ne!(second.next_step(), bad.next_step());
        let third = after(&bad, &second);
        assert_eq!(after(&bad, &third).next_step(), third.next_step());

        // It is about the part that was at fault.
        let mut r = recording(&[]);
        r.internet = to_internet(|usual, _| Some(usual + 120.0));
        let slow = Verdict::of(r);
        let v = after(&good, &slow);
        assert_eq!(
            v.why(),
            "Better than before: 100% late or lost on the internet then, 0% now."
        );
        assert!(after(&bad, &slow).why().starts_with("Better than before"));
        r = recording(&[]);
        r.internet = to_internet(|_, _| None);
        assert!(!after(&Verdict::of(r), &bad).why().contains("before"));

        // Tweaks may have become unnecessary.
        let mut r = recording(&[]);
        r.settings = SCAN_OFF;
        let tweaked = Verdict::of(r);
        assert!(after(&tweaked, &tweaked)
            .next_step()
            .contains("your tweaks"));
        assert!(!after(&good, &good).next_step().contains("your tweaks"));
    }

    #[test]
    fn report_for_someone_who_helps() {
        let mut r = recording(&[30.0]);
        r.windows_scans = vec![35.2];
        r.busy = Some(0.42);
        r.traffic = Some([1_240_000, 310_000]);
        let text = Verdict::of(r).report("Some card");
        for part in [
            concat!("Lagnosis ", env!("CARGO_PKG_VERSION"), "\nWindows is the problem\n"),
            "\n- Press Fix it.",
            "\nWi-Fi: Poor, 2 ms, 5.5% late, 0% lost\nInternet: Good, 20 ms, ",
            "\nWi-Fi card: Some card\nRouter: 1625 pings, quick 2 ms, usual 2 ms, slowest 114 ms, ",
            " late (over 25 ms), ",
            "\n1.1.1.1: 325 pings, quick 20 ms, usual 20 ms, ",
            " late (over 50 ms), ",
            "\nScans through Windows: 1\nNearby networks: visible\nSignal: -60 dBm\nChannel: 5200 MHz\n",
            "\nChannel busy: 42%\nRouter uses 802.11k: no\nWi-Fi power saving: 0 of 3, plugged in\n",
            "\nThis PC's own traffic: 1.2 MB down, 0.3 MB up\n",
            "\nBursts of lag: 1\n",
            "\nActive tweaks: none",
        ] {
            assert!(text.contains(part), "no {part:?} in:\n{text}");
        }
        let text = Verdict::of(Recording::default()).report("Some card");
        for part in [
            "\nRouter: 0 pings, no reply\n",
            "\nNearby networks: unknown\n",
            "\nSignal: unknown\nChannel: unknown\nChannel busy: unknown\n",
            "\nActive tweaks: unknown",
        ] {
            assert!(text.contains(part), "no {part:?} in:\n{text}");
        }
    }

    /// Someone checked with two tweaks on, thought they were off, and was only
    /// told to allow location access.
    #[test]
    fn unexplained_lag_with_tweaks_on() {
        const AUTOCONFIG_OFF: [Option<bool>; 3] = [Some(false), Some(false), Some(false)];
        let check = |settings, list_error: Option<u32>| {
            let mut r = bad_wifi();
            r.settings = settings;
            if list_error.is_some() {
                (r.nearby, r.list_error) = (None, list_error);
            }
            Verdict::of(r)
        };
        let all = |v: &Verdict| v.steps().join("\n");

        let first = check(AUTOCONFIG_OFF, Some(ACCESS_DENIED));
        assert_eq!(first.cause, Cause::Unclear);
        assert!(first.next_step().contains("With Stop autoconfig on"));
        assert!(all(&first).contains("location"));
        let text = first.report("Some card");
        assert!(text.contains("\nNearby networks: hidden, Windows error 5\n"));
        // Any other error may come from autoconfig, so location access may be fine.
        assert!(!all(&check(AUTOCONFIG_OFF, Some(1168))).contains("location"));

        // One thing after the other, without skipping any.
        let second = check(DEFAULTS, Some(ACCESS_DENIED)).after(&first);
        assert!(second.next_step().contains("location"));
        let third = check(DEFAULTS, None).after(&second);
        assert!(third.next_step().contains("other devices"));
        assert!(!all(&third).contains("tweaks"));

        // If they stay on, the other ideas follow.
        let again = check(AUTOCONFIG_OFF, Some(ACCESS_DENIED)).after(&first);
        assert!(again.next_step().contains("location"));

        // The other tweaks hide nothing, so they only matter until there was a
        // check without them.
        let tweaked = check(SCAN_OFF, None);
        assert!(tweaked.next_step().contains("help or hurt"));
        assert!(!all(&tweaked).contains("location"));
        let plain = check(DEFAULTS, None);
        assert!(!all(&plain).contains("tweaks"));
        let compared = check(SCAN_OFF, None).after(&plain);
        assert!(!all(&check(SCAN_OFF, None).after(&compared)).contains("tweaks"));
    }

    /// "Fix it" turns a tweak on. The next check must not say to turn it off.
    #[test]
    fn fix_it_stays_on() {
        let mut r = recording(&[30.0]);
        r.nearby.as_mut().unwrap().away = heard_during(&[30.0]);
        r.windows_scans = vec![35.2];
        let before = Verdict::of(r);
        assert!(before.fixable());
        let mut r = bad_wifi();
        r.settings = SCAN_OFF;
        let v = Verdict::of(r).after(&before);
        assert_eq!(v.cause, Cause::Unclear);
        assert!(!v.steps().join("\n").contains("tweaks"));
    }

    /// With autoconfig off, a card that scans may go unnoticed.
    #[test]
    fn regular_lag_with_autoconfig_off() {
        let mut r = recording(&[3.0, 18.0, 33.0, 48.0]);
        assert_eq!(cause(&r), Cause::RouterOrDevice);
        r.settings[Tweak::Autoconfig as usize] = Some(false);
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::CardOrRouter);
        assert!(v.next_step().contains("With Stop autoconfig on"));
        assert!(!v.steps().join("\n").contains("location"));
    }

    /// Windows comes with background scan on. The text used to say just that,
    /// which read as if a tweak were on.
    #[test]
    fn report_names_only_the_tweaks_that_are_on() {
        for (settings, expected) in [
            ([Some(true), Some(true), Some(false)], "none"),
            (
                [Some(true), Some(false), Some(false)],
                "Stop background scans",
            ),
            (
                [Some(true), Some(false), Some(true)],
                "Stop background scans, Streaming mode",
            ),
            ([Some(false), Some(true), Some(false)], "Stop autoconfig"),
            (
                [Some(true), Some(true), None],
                "none (unknown: Streaming mode)",
            ),
            ([None; 3], "unknown"),
        ] {
            let mut r = recording(&[]);
            r.settings = settings;
            let text = Verdict::of(r).report("Some card");
            assert_eq!(
                text.lines().last(),
                Some(&*format!("Active tweaks: {expected}"))
            );
        }
    }

    /// 25 ms are the limit for the router. A server is further away, so there
    /// replies over 25 ms may be perfectly normal.
    #[test]
    fn report_counts_late_replies_like_the_rating() {
        let mut r = recording(&[]);
        for pings in &mut r.internet {
            for ping in pings.iter_mut() {
                ping.ms = ping.ms.map(|ms| ms + 15.0);
            }
        }
        let v = Verdict::of(r);
        assert_eq!(ratings(&v), [Rating::Good, Rating::Good]);
        let text = v.report("Some card");
        assert_eq!(text.matches(" 0 late (over ").count(), 3, "{text}");
    }

    #[test]
    fn shares_are_easy_to_read() {
        let shares = [0.0, 0.0002, 0.0022, 0.01, 0.0994, 0.0996, 0.314, 1.0];
        let words = ["0%", "0.1%", "0.2%", "1%", "9.9%", "10%", "31%", "100%"];
        assert_eq!(shares.map(percent), words);
    }
}
