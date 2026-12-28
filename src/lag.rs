//! Works out what causes lag from one to five minutes of measurements.
//!
//! A Wi-Fi card can't hear its own channel while it looks for networks on
//! others, so a scan shows up as a burst of late replies. What else happened
//! during the bursts shows who started the scan.
//!
//! Everything else is judged by how many replies came late or not at all.
//! Pings to the internet have to cross the Wi-Fi first, so trouble there shows
//! both at the router and beyond it, and trouble with the internet only beyond
//! it. What only the router shows is no lag: some routers answer pings last.

use std::fmt;

use crate::driver::Driver;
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
/// This many bytes received or sent in a second may cause lag by themselves.
/// That is about 5 Mbit/s down and 1 Mbit/s up.
const HEAVY: [f32; 2] = [600_000.0, 125_000.0];
/// Freezes a minute: up to one is normal on Wi-Fi, more than three are a problem.
const NORMAL: f32 = 1.0;
const MANY: f32 = 3.0;
/// Before so many minutes only bad news is certain. Lag often comes in phases.
const CALM: f32 = 3.0;
/// The longest check, in minutes.
const LONGEST: f32 = 5.0;
/// A check of this many minutes can stand on its own.
const ENOUGH: f32 = 0.75;
/// A graph has no more bars than this.
pub const BARS: usize = 60;

const COMES_AND_GOES: &str = "If the lag comes and goes, check again while it is there.";
/// The steps that lead to a `Page`.
const LOCATION_FOR_CARD: &str = "Turn on location access for desktop apps, just for the next \
     check. Then Lagnosis can see if your card looks for other networks.";
const LOCATION_FOR_CHANNEL: &str = "Turn on location access for desktop apps, just for the next \
     check. Then Lagnosis can see if your channel is crowded.";
const WIRELESS: &str = "Set Power Saving Mode to Maximum Performance in the power options, under \
     Wireless Adapter Settings, then check again.";
const PCI_EXPRESS: &str = "Set Link State Power Management to Off in the power options, under PCI \
     Express, then check again. It can slow down Wi-Fi cards.";

/// What a check saw. Times are in seconds since it began.
#[derive(Clone, Debug, Default)]
pub struct Recording {
    /// To the router.
    pub pings: Vec<Ping>,
    /// To two servers on the internet.
    pub internet: [Vec<Ping>; 2],
    /// When Windows finished a scan, for itself or for a program.
    pub windows_scans: Vec<f32>,
    /// Whether the Wi-Fi disconnected.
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
    /// How many bytes this PC had received and sent by then, from the start of
    /// the check to its end.
    pub traffic: Vec<(f32, [u64; 2])>,
    /// When the card changed to another access point or channel.
    pub moved: Vec<f32>,
    /// How fast the card and the router can talk, in bits per second down and up.
    pub link_speed: Option<[u64; 2]>,
    /// What the power plan lets the Wi-Fi card do.
    pub power_saving: Option<PowerSaving>,
    /// What it lets PCI Express do, which connects most of these cards.
    pub pci_express: Option<PowerSaving>,
    pub driver: Option<Driver>,
    pub vpn: Vpn,
    /// Which of `settings` weren't chosen in this app, in the same order.
    pub foreign: [bool; 3],
    /// Whether Windows thinks that the internet works.
    pub online: Option<bool>,
    pub ended: Ended,
}

impl Recording {
    /// Forgets everything from this time on.
    pub fn cut(&mut self, end: f32) {
        let [one, other] = &mut self.internet;
        for pings in [&mut self.pings, one, other] {
            pings.retain(|ping| ping.at < end);
        }
        let away = self.nearby.iter_mut().map(|nearby| &mut nearby.away);
        for times in away.chain([&mut self.windows_scans, &mut self.moved]) {
            times.retain(|at| *at < end);
        }
        self.traffic.retain(|(at, _)| *at < end);
    }

    /// What got in the way, if there is too little left to judge.
    pub fn cut_short(&self) -> Option<&'static str> {
        self.ended
            .cut_short()
            .filter(|_| minutes(&self.pings) < ENOUGH)
    }

    /// Whether we made this change to Windows.
    fn is_ours(&self, tweak: Tweak) -> bool {
        active(&self.settings, tweak) && !self.foreign[tweak as usize]
    }

    /// Some VPNs and proxies answer pings right on this PC, which says nothing
    /// about the internet. No reply is that quick if it crosses the Wi-Fi.
    fn drop_made_up_replies(&mut self) {
        if self.vpn != Vpn::Through {
            return;
        }
        for pings in &mut self.internet {
            let replies = Replies::to(pings);
            if !replies.ms.is_empty() && replies.within(0.9) <= 1.0 {
                pings.iter_mut().for_each(|ping| ping.ms = None);
                self.vpn = Vpn::Answers;
            }
        }
        if self.internet.iter().flatten().any(|ping| ping.ms.is_some()) {
            self.vpn = Vpn::Through; // one server is enough
        }
    }
}

/// What a VPN had to do with the pings to the internet.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Vpn {
    #[default]
    Off,
    /// It was on, but they went out over the Wi-Fi directly.
    Around,
    Through,
    /// They went through it, but it answered them itself.
    Answers,
}

/// Why a check was over.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Ended {
    /// It was long enough, or the Wi-Fi was gone.
    #[default]
    Done,
    /// Someone pressed Stop.
    Early,
    Asleep,
    /// Windows switched to a cable or a VPN.
    OtherWay,
    /// A tweak was turned on or off.
    Tweaked,
}

impl Ended {
    /// What got in the way, if anything did.
    pub fn cut_short(self) -> Option<&'static str> {
        match self {
            Ended::Done | Ended::Early => None,
            Ended::Asleep => Some("Your PC went to sleep."),
            Ended::OtherWay => Some("Your PC switched to another connection."),
            Ended::Tweaked => Some("One of the tweaks was switched."),
        }
    }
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

/// The pings that were sent from one time up to another. They are in order.
fn sent(pings: &[Ping], from: f32, to: f32) -> &[Ping] {
    let before = |time: f32| pings.partition_point(|p| p.at < time);
    &pings[before(from)..before(to).max(before(from))]
}

/// Seconds from one ping to the next.
fn pace(pings: &[Ping]) -> f32 {
    let mut gaps: Vec<f32> = pings.windows(2).map(|p| p[1].at - p[0].at).collect();
    gaps.sort_by(f32::total_cmp);
    gaps.get(gaps.len() / 2).copied().unwrap_or(0.0)
}

/// For how many minutes there were pings. If the PC slept in between, that
/// doesn't count.
fn minutes(pings: &[Ping]) -> f32 {
    (pings.len() as f32 * pace(pings) / 60.0).max(0.1)
}

/// To the nearest half minute, for limits and texts.
fn rounded(minutes: f32) -> f32 {
    ((2.0 * minutes).round() / 2.0).max(1.0)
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

/// How far Windows lets something save power at the moment.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PowerSaving {
    /// From 0, not at all, to 3 for a Wi-Fi card and to 2 for PCI Express.
    pub level: u32,
    pub on_battery: bool,
    /// Whether the power options show this setting. On some PCs they don't.
    pub listed: bool,
}

/// A page of Windows on which a next step can be done.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Location,
    PowerOptions,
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
    /// How often it froze, and in how many minutes.
    pub freezes: usize,
    pub minutes: f32,
    /// What came late or got lost between the freezes.
    between: Trouble,
    /// How far off `late` and `lost` may be, just because freezes don't come
    /// evenly.
    error: f32,
    /// Whether the freezes keep a pace. That is no chance, however few they are.
    steady: bool,
    /// Whether they are just hiccups, only too many. A game hardly notices.
    short: bool,
}

/// Whether there was lag for most of the time. Then it makes no sense to count
/// how often it came.
fn is_endless(bursts: &[Burst], minutes: f32) -> bool {
    bursts.iter().map(Burst::length).sum::<f32>() > 0.75 * 60.0 * minutes
}

impl Part {
    /// `pings` are the ones that `trouble` is about. The bursts were looked for
    /// in all of the `minutes`.
    fn new(
        usual: f32,
        trouble: Trouble,
        (bursts, minutes): (&[Burst], f32),
        pings: &[Ping],
        late: f32,
    ) -> Self {
        let Trouble { late: slow, lost } = trouble;
        // An odd freeze is normal, so what came late then weighs less.
        let odd = |p: &Ping| {
            bursts
                .iter()
                .any(|b| b.contains(p.at) && b.length() <= LONGEST_SCAN)
        };
        let share = |fits: &dyn Fn(&Ping) -> bool| {
            let count = pings.iter().filter(|p| fits(p) && !odd(p)).count();
            count as f32 / pings.len().max(1) as f32
        };
        let counts = slow + lost > 0.0 && !is_endless(bursts, minutes);
        let mut part = Part {
            rating: Rating::Good,
            usual,
            late: slow,
            lost,
            // Lag that only shows at the other end is none.
            freezes: if counts { bursts.len() } else { 0 },
            minutes,
            between: Trouble {
                late: slow.min(share(&|p| p.ms.is_some() && !p.is_quick(late))),
                lost: lost.min(share(&|p| p.ms.is_none())),
            },
            error: standard_error(pings, late),
            steady: counts && interval(bursts, minutes).is_some(),
            short: 2 * bursts.iter().filter(|b| b.waited < SHORT).count() > bursts.len(),
        };
        part.rating = part.by_share(0.0).max(part.by_freezes(part.freezes as f32));
        part
    }

    fn by_freezes(&self, freezes: f32) -> Rating {
        match freezes / rounded(self.minutes) {
            often if often > MANY && !self.short => Rating::Poor,
            often if often > NORMAL || self.steady => Rating::Fair,
            _ => Rating::Good,
        }
    }

    /// `off` says by how many times `error` the shares are off.
    fn by_share(&self, off: f32) -> Rating {
        let real = |share: f32| {
            if share > 0.0 {
                share + off * self.error
            } else {
                0.0
            }
        };
        if real(self.late) >= 0.05 || real(self.lost) >= 0.02 {
            Rating::Poor
        } else if real(self.between.late) >= 0.02
            || real(self.between.lost) >= 0.01
            || real(self.late) >= 0.04
            || real(self.lost) >= 0.015
        {
            Rating::Fair
        } else {
            Rating::Good
        }
    }

    /// The rating if the freezes and shares were a bit higher (1.0) or lower
    /// (-1.0) than that, as they may be in the next check: two freezes, and what
    /// the shares stay within in four of five checks.
    fn at_most(&self, luck: f32) -> Rating {
        self.by_share(1.28 * luck)
            .max(self.by_freezes(self.freezes as f32 + 2.0 * luck))
    }

    /// Whether freezes made the rating, rather than a share of the replies.
    fn froze(&self) -> bool {
        self.by_freezes(self.freezes as f32) > self.by_share(0.0)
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

impl Part {
    /// The same in short, for as long as the check goes on.
    pub fn so_far(&self) -> String {
        let ms = format!("{:.0} ms", self.usual.max(1.0));
        match self.freezes {
            0 => ms,
            n => format!("{ms}, {}", freezes(n)),
        }
    }
}

impl fmt::Display for Part {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (late, lost) = (percent(self.late), percent(self.lost));
        write!(f, "{:.0} ms, {late} late, {lost} lost", self.usual.max(1.0))?;
        match self.freezes {
            0 => Ok(()),
            n => write!(f, ", {}", freezes(n)),
        }
    }
}

fn freezes(count: usize) -> String {
    match count {
        1 => "1 freeze".into(),
        n => format!("{n} freezes"),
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

/// The replies from the router, or none at all if it ignores pings: it never
/// answered, or it lost most of them while the internet kept answering.
fn from_router(pings: &[Ping], servers: &[Server]) -> Replies {
    let all = Replies::to(pings);
    let lost = |replies: &Replies| replies.share(replies.lost());
    let ignores =
        lost(&all) > 0.5 && !servers.is_empty() && average(servers, lost) < lost(&all) / 2.0;
    if all.ms.is_empty() || ignores {
        Replies::to(&[])
    } else {
        all
    }
}

/// The servers that answered, the nearest first.
fn servers(internet: [&[Ping]; 2]) -> Vec<Server<'_>> {
    let mut servers = internet.map(Server::new).to_vec();
    servers.retain(|s| !s.replies.ms.is_empty());
    servers.sort_by(|a, b| a.replies.usual().total_cmp(&b.replies.usual()));
    servers
}

/// One second in a graph, or a few of them.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bar {
    /// How long the slowest reply took, where 1 is the limit from which it
    /// counts as late. Infinite if one got lost.
    pub height: f32,
    /// False if it was late or lost for a reason that lies elsewhere. For the
    /// internet that is the Wi-Fi, and for the Wi-Fi a router that is too busy
    /// for pings. Also false for a hiccup that is too short to matter.
    pub counts: bool,
}

/// Merges the bars of both graphs until they fit, each for the same number of
/// seconds. That comes with them.
pub fn merged(graphs: [Vec<Bar>; 2]) -> (usize, [Vec<Bar>; 2]) {
    let length = graphs.iter().map(Vec::len).max().unwrap_or(0);
    let seconds = length.div_ceil(BARS).max(1);
    let merge = |some: &[Bar]| {
        let slowest = |counts: bool| {
            let those = some.iter().filter(|b| b.counts == counts);
            those.map(|b| b.height).fold(0.0, f32::max)
        };
        // What counts and was late comes first, then what doesn't count.
        let (real, excused) = (slowest(true), slowest(false));
        let counts = real > 1.0 || excused == 0.0;
        Bar {
            height: if counts { real } else { excused },
            counts,
        }
    };
    let few = graphs.map(|bars| bars.chunks(seconds).map(merge).collect());
    (seconds, few)
}

/// A graph each for the Wi-Fi and the internet, from the pings to the router
/// and to two servers. Whoever doesn't answer has no graph. `freezes` are the
/// ones that began behind the router.
fn graphs([router_pings, one, other]: [&[Ping]; 3], freezes: &[Burst]) -> [Vec<Bar>; 2] {
    let servers = servers([one, other]);
    let router = &from_router(router_pings, &servers);
    let [on_wifi, beyond] = judge(router, &servers, freezes);

    let seconds = |pings: &[Ping]| 0..pings.last().map_or(0, |p| p.at as usize + 1);
    let slowest = |pings: &[Ping], from: f32, to: f32| {
        let ms = sent(pings, from, to)
            .iter()
            .map(|p| p.ms.unwrap_or(f32::INFINITY));
        ms.fold(0.0, f32::max)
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

/// Which share of the pings came back late, and which never did.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
struct Trouble {
    late: f32,
    lost: f32,
}

/// Judges the Wi-Fi and the way behind the router.
fn judge(router: &Replies, servers: &[Server], beyond: &[Burst]) -> [Trouble; 2] {
    let wifi = if router.pings == 0 {
        Trouble::default()
    } else {
        // Lag that began behind the router says nothing about the Wi-Fi.
        let others: Vec<Vec<Ping>> = servers
            .iter()
            .map(|s| apart_from(s.pings, &times_of(beyond)))
            .collect();
        let others: Vec<Server> = others
            .iter()
            .map(|pings| Server {
                pings,
                replies: Replies::to(pings),
            })
            .collect();
        judge_wifi(router, &others)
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
    // It takes a few late replies to compare them.
    let pings = lowest_count(servers);
    let confirm = |at_router: f32, beyond: f32| {
        if at_router * pings < 3.0 || beyond >= at_router / 2.0 {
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

/// How many pings each server got.
fn lowest_count(servers: &[Server]) -> f32 {
    servers.iter().map(|s| s.replies.pings).min().unwrap_or(0) as f32
}

fn lowest(servers: &[Server], of: impl Fn(&Replies) -> f32) -> f32 {
    servers.iter().map(|s| of(&s.replies)).fold(1.0, f32::min)
}

fn average(servers: &[Server], of: impl Fn(&Replies) -> f32) -> f32 {
    servers.iter().map(|s| of(&s.replies)).sum::<f32>() / servers.len() as f32
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Way {
    Better,
    Worse,
}

/// How the part that was bad in one of two checks did in both.
struct Change {
    /// `None` if the difference is no larger than the usual ups and downs.
    way: Option<Way>,
    /// Whether there is little between the two.
    close: bool,
    /// "9 freezes in 5 minutes then, 2 now."
    words: String,
}

impl Change {
    fn between(before: &Verdict, now: &Verdict) -> Option<Self> {
        // Whatever was worse then is what should have changed. If nothing was,
        // it is about what is worse now.
        let bad = if before.cause == Cause::NoLag {
            now
        } else {
            before
        };
        let rating = |part: Option<Part>| part.map(|part| part.rating);
        let internet = rating(bad.internet) > rating(bad.wifi);
        let (name, then, is) = if internet {
            ("internet", before.internet?, now.internet?)
        } else {
            ("Wi-Fi", before.wifi?, now.wifi?)
        };
        // Where it is slow all the time, there are no freezes to count.
        let slower = is.freezes < then.freezes && is.trouble() > then.trouble();
        let froze = if before.cause == Cause::NoLag {
            is
        } else {
            then
        }
        .froze()
            && !slower;

        // Twice or half as much, and by no less than this, is more than chance.
        let compare = |then: f32, is: f32, least: f32| {
            let real = (then - is).abs() >= least;
            let way = match () {
                _ if real && 2.0 * is <= then => Some(Way::Better),
                _ if real && is >= 2.0 * then => Some(Way::Worse),
                _ => None,
            };
            (way, then.max(is) <= 1.5 * then.min(is))
        };
        let ((way, close), words) = if froze {
            let often = |p: Part| p.freezes as f32 / rounded(p.minutes);
            let on = if internet { " on the internet" } else { "" };
            let long = |p: Part| format!(" in {}", in_minutes(p.minutes));
            let (long_then, mut long_now) = (long(then), long(is));
            if long_then == long_now {
                long_now.clear();
            }
            let count = match is.freezes {
                0 => "none".into(),
                n => n.to_string(),
            };
            let words = format!(
                "{}{on}{long_then} then, {count}{long_now} now.",
                freezes(then.freezes)
            );
            (compare(often(then), often(is), 1.0), words)
        } else {
            let (then, is) = (then.trouble(), is.trouble());
            let words = format!(
                "{} late or lost on the {name} then, {} now.",
                percent(then),
                percent(is)
            );
            (compare(then, is, 0.01), words)
        };
        Some(Change { way, close, words })
    }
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
    /// How often `cause` looked for other networks, and how often that came
    /// with lag.
    scans: [usize; 2],
    /// Some lag came with such a search, but that may be chance.
    hint: bool,
    /// What this PC did too much of: 0 is receiving and 1 is sending.
    busy: Option<usize>,
    /// The bursts on the Wi-Fi and behind the router.
    lag: [Vec<Burst>; 2],
    /// What changed since the check before, in words.
    change: Option<String>,
    /// Whether that has the numbers in it.
    compared: bool,
    /// What the checks before this one suggested, if they ended the same way.
    tried: Vec<&'static str>,
    /// Whether this check or one before it ran without any tweaks.
    without_tweaks: bool,
    /// How long the part was that this is about.
    minutes: f32,
    /// When this PC used the connection a lot, if that part is left out.
    left_out: Vec<[f32; 2]>,
    seen: Recording,
}

impl Verdict {
    pub fn of(mut seen: Recording) -> Self {
        seen.drop_made_up_replies();
        let all = Self::judge(&seen);
        let busy = busy_times(&seen);
        let lags = !matches!(
            all.cause,
            Cause::NoLag | Cause::Disconnected | Cause::NoInternet
        );
        // A download causes lag, but says little about the connection. What came
        // meanwhile only counts if there is nothing else to go by.
        let calm = without(&seen, &busy);
        if busy.is_empty() || !lags || minutes(&calm.pings) < ENOUGH {
            return all;
        }
        Verdict {
            left_out: busy,
            seen,
            ..Self::judge(&calm)
        }
    }

    fn judge(seen: &Recording) -> Self {
        let servers = servers(seen.internet.each_ref().map(|pings| &pings[..]));
        let router = from_router(&seen.pings, &servers);
        let answers = router.pings > 0;

        // A router that ignores pings is no reason to give up: whatever slows
        // down the Wi-Fi also slows down the replies of the nearest server.
        let (pings, late) = match servers.first() {
            Some(s) if !answers => (s.pings, s.replies.quick() + LATE),
            _ => (&seen.pings[..], LATE),
        };
        let mut bursts = find_bursts(pings, limits(pings, late));
        if bursts.is_empty() {
            bursts = find_bursts(pings, |_| late);
        }
        let bursts = without_the_router(bursts, &router, &servers);

        // What the Wi-Fi did is not the internet's.
        let mut on_wifi = Vec::new();
        if answers {
            on_wifi = times_of(&bursts);
            on_wifi.extend(moments(&seen.pings));
        }
        let mut beyond = find_beyond(&servers, &router, &on_wifi);
        let mut trouble = judge(&router, &servers, &beyond);
        if trouble[0].late + trouble[0].lost >= 0.05 {
            // Where the Wi-Fi is that bad, both servers lag at the same time by
            // chance, so only the calm stretches tell about the internet.
            on_wifi = times_of(&find_hiccups(&seen.pings, |_| LATE));
            beyond = find_beyond(&servers, &router, &on_wifi);
            trouble = judge(&router, &servers, &beyond);
        }
        let mut wifi = answers.then(|| {
            let found = (&bursts[..], minutes(&seen.pings));
            Part::new(router.usual(), trouble[0], found, &seen.pings, LATE)
        });
        let mut internet = servers.first().map(|s| {
            let found = (&beyond[..], minutes(s.pings));
            let (own, late) = (
                apart_from(s.pings, &on_wifi),
                late_from(&s.replies, &router),
            );
            Part::new(s.replies.usual(), trouble[1], found, &own, late)
        });
        let rating = |part: Option<Part>| part.map_or(Rating::Good, |part| part.rating);

        // Whoever keeps causing lag is worth naming, even if a check without
        // that would call it normal.
        let scan = blame_scans(seen, &bursts, minutes(pings))
            .filter(|s| s.often || rating(wifi.or(internet)) > Rating::Good);
        if let (Some(part), Some(_)) = (wifi.as_mut().or(internet.as_mut()), &scan) {
            part.rating = part.rating.max(Rating::Fair);
        }
        // The worse part comes first, and the Wi-Fi if both are bad: that one
        // slows down everything behind it as well.
        let blame_internet = rating(internet) > rating(wifi);
        let scan = scan.filter(|_| !answers || !blame_internet);
        let busy = match servers.first() {
            Some(s) if blame_internet => own_traffic(seen, s.pings, late_from(&s.replies, &router)),
            _ => own_traffic(seen, pings, late),
        };

        let mut verdict = Verdict {
            cause: Cause::NoLag,
            wifi,
            internet,
            bursts: bursts.len(),
            explained: 0,
            every: interval(&bursts, minutes(pings)),
            scans: [0; 2],
            hint: scan.is_none() && fits_a_scan(seen, &bursts),
            busy,
            lag: [bursts, beyond],
            change: None,
            compared: false,
            tried: Vec::new(),
            without_tweaks: !Tweak::ALL.into_iter().any(|t| seen.is_ours(t)),
            minutes: minutes(&seen.pings),
            left_out: Vec::new(),
            seen: seen.clone(),
        };
        verdict.cause = if verdict.seen.disconnected {
            Cause::Disconnected
        } else if !answers && internet.is_none() {
            Cause::NoReplies
        } else if let Some(scan) = scan {
            (verdict.explained, verdict.scans) = (scan.explained, scan.scans);
            scan.cause
        } else if rating(wifi).max(rating(internet)) == Rating::Good {
            match internet {
                None if !verdict.seen.internet[0].is_empty() => Cause::NoInternet,
                _ => Cause::NoLag,
            }
        } else if busy.is_some() {
            Cause::OwnTraffic
        } else if !answers {
            Cause::NoReplies
        } else if blame_internet {
            verdict.bursts = verdict.lag[1].len();
            verdict.every = interval(&verdict.lag[1], verdict.minutes);
            Cause::Internet
        } else {
            verdict.blame_wifi()
        };
        verdict
    }

    /// Whether a longer check would hardly say anything else.
    pub fn is_certain(&self) -> bool {
        let gone = match self.cause {
            Cause::NoInternet | Cause::Disconnected => true,
            Cause::NoReplies => self.internet.is_none(),
            _ => false,
        };
        // Someone may stop using the connection soon.
        let whole = minutes(&self.seen.pings);
        let busy = self.cause == Cause::OwnTraffic && whole < 1.9;
        // Lag that seems to come with scans needs three of them to tell.
        let open = self.hint && (self.minutes < 3.2 || self.every.is_some());
        // The rating that counts, and whether it is the internet's.
        let sum = |luck: f32| {
            let rate = |part: Option<Part>| part.map_or(Rating::Good, |p| p.at_most(luck));
            let (wifi, internet) = (rate(self.wifi), rate(self.internet));
            (wifi.max(internet), internet > wifi)
        };
        let early = self.minutes < CALM - 0.1 && sum(0.0).0 < Rating::Poor;
        gone || self.names_a_scan() || !busy && !open && !early && sum(-1.0) == sum(1.0)
    }

    /// Whether someone looks for other networks again and again.
    fn names_a_scan(&self) -> bool {
        matches!(
            self.cause,
            Cause::Windows | Cause::Program | Cause::Router | Cause::Card
        )
    }

    /// Whether there is no trace of a scan that does harm, and that is certain.
    fn is_calm(&self) -> bool {
        !self.is_cut_short() && !(self.hint && self.longest() >= LONG)
    }

    /// Whether it ended before anything was certain.
    fn is_cut_short(&self) -> bool {
        self.seen.ended != Ended::Done && !self.is_certain()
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

    /// A graph each for the Wi-Fi and the internet, with a bar for every second.
    /// What is late there only counts as far as it does in the ratings.
    pub fn graphs(&self) -> [Vec<Bar>; 2] {
        let [one, other] = &self.seen.internet;
        let mut graphs = graphs([&self.seen.pings, one, other], &self.lag[1]);
        for (i, part) in [self.wifi, self.internet].into_iter().enumerate() {
            let bad = part.is_some_and(|p| p.by_share(0.0) > Rating::Good);
            let bursts = self.freezes_of(i);
            for (second, bar) in graphs[i].iter_mut().enumerate() {
                let (from, to) = (second as f32, second as f32 + 1.0);
                let froze = bursts.iter().any(|b| b.from < to && from < b.to);
                let left_out = self.left_out.iter().any(|b| b[0] < to && from < b[1]);
                // Whatever froze behind the router did so on every server.
                bar.counts |= i == 1 && froze;
                bar.counts &= bar.height <= 1.0 || !left_out && (bad || froze);
            }
        }
        graphs
    }

    /// The freezes on the Wi-Fi (0) or behind the router (1). Without replies
    /// from the router they can't be told apart.
    fn freezes_of(&self, part: usize) -> &[Burst] {
        &self.lag[if self.wifi.is_none() { 1 } else { part }]
    }

    /// What there is to say while the check goes on.
    pub fn so_far(&self) -> String {
        let parts = [self.wifi, self.internet];
        match parts.iter().flatten().map(|p| p.freezes).sum() {
            _ if parts == [None; 2] => "No answer so far".into(),
            0 if parts.iter().flatten().any(|p| p.rating > Rating::Good) => {
                "Some lag so far".into()
            }
            0 => "Good so far".into(),
            n => format!("{} so far", freezes(n)),
        }
    }

    /// What got in the way of this check, if anything did.
    pub fn cut_short(&self) -> Option<&'static str> {
        self.seen.ended.cut_short()
    }

    /// Compares this check with the one before it.
    pub fn after(mut self, before: &Verdict) -> Self {
        let silent = |v: &Verdict| {
            matches!(
                v.cause,
                Cause::NoInternet | Cause::NoReplies | Cause::Disconnected
            )
        };
        let good = |v: &Verdict| v.cause == Cause::NoLag;
        let steady = |v: &Verdict| {
            v.names_a_scan() || matches!(v.cause, Cause::CardOrRouter | Cause::RouterOrDevice)
        };
        let mut better = false;
        if !silent(&self) && !silent(before) {
            let change = Change::between(before, &self);
            let is = |way: Way| change.as_ref().is_some_and(|c| c.way == Some(way));
            let numbers = |how: &str| {
                let numbers = change.as_ref().map_or("", |c| &c.words);
                Some((format!("{how} than before: {numbers}"), true))
            };
            let close = change.as_ref().is_some_and(|c| c.close);
            let froze = self.wifi.or(self.internet).is_some_and(|p| p.freezes > 0);
            let gone = is(Way::Better) || !froze;
            let (text, compared) = match (good(before), good(&self)) {
                (true, true) => None,
                (true, false) => is(Way::Worse).then(|| {
                    let text = "The check before was fine, so this comes and goes.";
                    (text.into(), false)
                }),
                (false, true) if steady(before) && self.is_calm() && gone => {
                    better = true;
                    Some(("Better than before, that lag is gone.".into(), false))
                }
                // A short check may just have been lucky.
                _ if is(Way::Better) && !self.is_cut_short() => {
                    better = true;
                    numbers("Better")
                }
                _ if is(Way::Worse) => numbers("Worse"),
                (false, false) if steady(&self) && self.cause == before.cause => {
                    Some(("Much the same as before.".into(), false))
                }
                (false, false) if close => {
                    let numbers = change.as_ref().map_or("", |c| &c.words);
                    Some((format!("Much the same as before: {numbers}"), true))
                }
                // The headline changed, but the numbers hardly did.
                _ => None,
            }
            .unzip();
            (self.change, self.compared) = (text, compared == Some(true));
        }
        if self.cause == before.cause && !better {
            self.tried = before.tried.clone();
            self.tried.push(before.next_step());
        }
        self.without_tweaks |= before.without_tweaks;
        self
    }

    /// Whether the pings to the internet went through a VPN.
    pub fn through_vpn(&self) -> bool {
        matches!(self.seen.vpn, Vpn::Through | Vpn::Answers)
    }

    /// Whether switching Windows' own scans off should help.
    pub fn fixable(&self) -> bool {
        self.cause == Cause::Windows
    }

    pub fn headline(&self) -> &'static str {
        let poor = |part: Option<Part>| part.is_some_and(|p| p.rating == Rating::Poor);
        match self.cause {
            Cause::NoLag => "Your connection is good",
            Cause::NoInternet | Cause::NoReplies if self.is_blocked() => {
                "Something blocks this check"
            }
            Cause::NoInternet => "The internet doesn't answer",
            Cause::NoReplies => "Your router doesn't answer",
            Cause::Disconnected => "Your Wi-Fi disconnected",
            Cause::Windows => "Windows is the problem",
            Cause::Program => "A program is the problem",
            Cause::Router => "Your router is the problem",
            Cause::Card => "The Wi-Fi card is the problem",
            Cause::CardOrRouter => "It's your Wi-Fi card or router",
            Cause::RouterOrDevice => "Something slows your Wi-Fi",
            Cause::OwnTraffic if self.busy == Some(1) => "This PC is busy uploading",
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
            Some(change) if self.compared && self.cause == Cause::NoLag => change.clone(),
            Some(change) => format!("{change} {}", self.reason()),
            None => self.reason(),
        }
    }

    /// "every 15 seconds" or "22 times in 5 minutes"
    fn often(&self, count: usize) -> String {
        match self.every {
            Some(seconds) => every(seconds),
            None => self.counted(count),
        }
    }

    fn counted(&self, count: usize) -> String {
        format!("{} in {}", times(count), in_minutes(self.minutes))
    }

    /// The longest of the freezes that count, in seconds.
    fn longest(&self) -> f32 {
        let parts = self.lag.iter().zip([self.wifi, self.internet]);
        let counted = parts.filter(|(_, part)| part.is_some_and(|p| p.freezes > 0));
        let lengths = counted.flat_map(|(bursts, _)| bursts).map(Burst::length);
        lengths.fold(0.0, f32::max)
    }

    fn reason(&self) -> String {
        // The comparison before it says how much came late.
        let compared = self.compared;
        let [scans, harmful] = self.scans;
        let often = match self.every {
            Some(seconds) => every(seconds),
            None => self.counted(scans),
        };
        let waited = if harmful < scans {
            format!("{harmful} times your Wi-Fi had to wait")
        } else {
            "your Wi-Fi had to wait each time".into()
        };
        // Only worth a word if it would be a problem by itself.
        let rest = (self.bursts - self.explained) as f32;
        let but = if self.every.is_none() && rest > NORMAL * self.minutes {
            " Some of the lag has another cause."
        } else {
            ""
        };
        match self.cause {
            Cause::NoLag => self.good_news(),
            Cause::NoInternet if self.seen.vpn == Vpn::Answers => {
                "Your Wi-Fi is fine, but your VPN answers the pings to the internet itself, so \
                 this can't check what lies behind it."
                    .into()
            }
            Cause::NoInternet if self.is_blocked() => {
                "Your Wi-Fi is fine and the internet works, but its replies to the pings don't \
                 get through."
                    .into()
            }
            Cause::NoInternet if self.seen.online == Some(true) => {
                "Your router answers, but nothing behind it does. Windows says the internet works, \
                 so something may block the pings."
                    .into()
            }
            Cause::NoInternet => "Your router answers, but nothing behind it does.".into(),
            Cause::NoReplies => match self.internet {
                Some(internet) => {
                    let what = if internet.froze() {
                        format!("The internet froze {}", self.counted(internet.freezes))
                    } else {
                        internet.in_words("replies from the internet")
                    };
                    format!(
                        "{what}. Without the router's replies, this can't tell your Wi-Fi and \
                         your internet apart."
                    )
                }
                None if self.is_blocked() => {
                    "The internet works, but not even the router's replies to the pings get \
                     through."
                        .into()
                }
                None => "Nothing answered, and neither did the internet behind it.".into(),
            },
            Cause::Disconnected => "The connection dropped during the check.".into(),
            Cause::Windows => {
                format!("It looked for other networks {often}, and {waited}.{but}")
            }
            Cause::Program => {
                let usually = if active(&self.seen.settings, Tweak::BackgroundScan) {
                    "Windows' own searches are off"
                } else {
                    "Windows does that once a minute by itself"
                };
                format!(
                    "It made Windows look for other networks {}. {usually}.{but}",
                    self.counted(scans)
                )
            }
            Cause::Router => format!(
                "Your Wi-Fi card looked for other networks {often}. Windows didn't ask for that, \
                 but your router can: it uses 802.11k.{but}"
            ),
            Cause::Card => format!(
                "It looked for other networks {often}, and neither Windows nor your router seems \
                 to have asked for that.{but}"
            ),
            Cause::CardOrRouter => format!(
                "The lag came {}, and not because Windows looked for networks.",
                self.often(self.bursts)
            ),
            Cause::RouterOrDevice if self.hint => format!(
                "The lag came {}. This PC looked for networks too, but that may be chance. It is \
                 more likely your router or another device.",
                self.often(self.bursts)
            ),
            Cause::RouterOrDevice => format!(
                "The lag came {}, and not because this PC looked for networks. It is your router \
                 or another device.",
                self.often(self.bursts)
            ),
            Cause::OwnTraffic => {
                let [down, up] = self.traffic().unwrap_or_default().map(|b| b / 1_000_000);
                let what = if self.busy == Some(1) {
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
            Cause::Unclear if compared => "The cause is unclear.".into(),
            Cause::Unclear => match self.wifi {
                Some(wifi) if wifi.froze() => format!(
                    "Your Wi-Fi froze {}. Up to once a minute is normal. The cause is unclear.",
                    self.counted(wifi.freezes)
                ),
                Some(wifi) => format!("{}. The cause is unclear.", wifi.in_words("replies")),
                None => "The cause is unclear.".into(),
            },
            Cause::Internet => {
                let internet = self.internet.expect("it was judged");
                let router = self.wifi.map_or(0.0, |wifi| wifi.usual);
                let fine = self.wifi.is_none_or(|wifi| wifi.rating == Rating::Good);
                let fine = match (fine, compared) {
                    (true, true) => "Your Wi-Fi is fine",
                    (true, false) => "although your Wi-Fi is fine",
                    (false, true) => "Most of that didn't come from your Wi-Fi",
                    (false, false) => "and most of that didn't come from your Wi-Fi",
                };
                if internet.usual - router >= FAR {
                    format!(
                        "Replies from the internet usually take {:.0} ms. Games feel slow from \
                         about {FAR:.0} ms.",
                        internet.usual
                    )
                } else if compared {
                    format!("{fine}.")
                } else if internet.froze() {
                    let often = self.often(internet.freezes);
                    format!("The internet behind your router froze {often}, {fine}.")
                } else {
                    format!(
                        "{}, {fine}.",
                        internet.in_words("replies from the internet")
                    )
                }
            }
        }
    }

    /// What there is to say if everything is fine. The odd freeze is no
    /// problem, but no secret either.
    fn good_news(&self) -> String {
        let mut text = String::new();
        let count = |part: Option<Part>| part.map_or(0, |p| p.freezes);
        if self.router_neglects_pings() {
            text += "Your router delays or ignores pings, ";
            text += match count(self.internet) {
                0 => "but the internet behind it answered in time.",
                _ => "which is no lag by itself.",
            };
        }
        if !self.left_out.is_empty() {
            text += " Replies came late while this PC used the connection a lot, which is normal.";
        }
        let what = match (count(self.wifi), count(self.internet)) {
            (0, 0) if text.is_empty() => return "Nearly every reply came back in time.".into(),
            (0, 0) => return text.trim_start().into(),
            (n, 0) => format!("Your Wi-Fi froze {}", self.counted(n)),
            (0, n) if self.wifi.is_none() => format!("Your connection froze {}", self.counted(n)),
            (0, n) => format!("The internet behind your router froze {}", self.counted(n)),
            (wifi, n) => {
                let wifi = self.counted(wifi);
                format!(
                    "Your Wi-Fi froze {wifi}, and the internet behind it {}",
                    times(n)
                )
            }
        };
        let several = count(self.wifi) + count(self.internet) > 1;
        text += &match self.longest() {
            long if long < LONG => format!(" {what}. Up to once a minute is normal."),
            long if several => {
                format!(" {what}, for up to {long:.0} seconds. That is too rare to tell why.")
            }
            long => format!(" {what}, for {long:.0} seconds. That is too rare to tell why."),
        };
        text.trim_start().into()
    }

    /// What to do about it. If a check ends like the one before, that didn't
    /// help, so the next idea follows.
    pub fn next_step(&self) -> &'static str {
        let steps = self.steps();
        let new = steps.iter().find(|step| !self.tried.contains(step));
        new.or(steps.last()).expect("there is always a step")
    }

    /// Where to do that, if Windows has a page for it.
    pub fn page(&self) -> Option<Page> {
        match self.next_step() {
            LOCATION_FOR_CARD | LOCATION_FOR_CHANNEL => Some(Page::Location),
            WIRELESS | PCI_EXPRESS => Some(Page::PowerOptions),
            _ => None,
        }
    }

    /// The most promising first.
    fn steps(&self) -> Vec<&'static str> {
        const AGAIN: &str = "Check again and let it finish. This one was stopped early, so it may \
             have missed something.";

        let mut steps = self.steps_after_all();
        if self.is_cut_short() && matches!(self.cause, Cause::NoLag | Cause::Unclear) {
            steps.insert(0, AGAIN);
        }
        steps
    }

    fn steps_after_all(&self) -> Vec<&'static str> {
        const DRIVER: &str = "Install the newest Wi-Fi driver from your PC's maker, then check \
             again.";
        const CLOSER: &str = "Move closer to the router, then check again.";
        const RESTART: &str = "Restart the router, then check again.";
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
        let vpn = r.vpn != Vpn::Off;
        let hiding = active(&r.settings, Tweak::Autoconfig);
        // Autoconfig may be the only reason why the list is missing.
        let denied = r.nearby.is_none() && (!hiding || r.list_error == Some(ACCESS_DENIED));
        let can_be_off = |p: PowerSaving| p.level > 0 && p.listed;
        let pci_express = r.driver.as_ref().is_some_and(Driver::is_on_pci_express)
            && r.pci_express.is_some_and(can_be_off);
        let these = |steps: &[(bool, &'static str)]| {
            let fitting = steps.iter().filter(|(fits, _)| *fits);
            fitting.map(|(_, step)| *step).collect()
        };
        match self.cause {
            Cause::NoLag => {
                let mut steps = vec!["If a game still lags, look at its server or at your PC."];
                if !self.left_out.is_empty() {
                    steps.insert(
                        0,
                        "Pause downloads, uploads and cloud backups on this PC while you play.",
                    );
                }
                if self.longest() >= LONG {
                    let scan = r.windows_scans.iter().any(|t| {
                        let long = |b: &&Burst| b.length() >= LONG;
                        self.lag[0].iter().filter(long).any(|b| is_during(*t, b))
                    });
                    let first = if scan && !active(&r.settings, Tweak::BackgroundScan) {
                        "If a game lags for a few seconds now and then, turn on Stop background \
                         scans in Settings."
                    } else {
                        COMES_AND_GOES
                    };
                    steps.insert(0, first);
                }
                if Tweak::ALL.into_iter().any(|t| r.is_ours(t)) {
                    steps.push(
                        "To see whether you still need your tweaks, turn them off in Settings and \
                         check again.",
                    );
                }
                if !steps.contains(&COMES_AND_GOES) {
                    steps.push(COMES_AND_GOES);
                }
                steps
            }
            Cause::NoInternet => these(&[
                (vpn, "Turn off your VPN, then check again."),
                (
                    !vpn && self.is_blocked(),
                    "A firewall or the router may block pings. If a VPN is still on, turn it off, \
                     then check again.",
                ),
                (
                    !self.is_blocked(),
                    "If websites don't open either, sign in if this Wi-Fi asks for it, restart the \
                     router or ask your internet provider. If they do, something blocks this \
                     check.",
                ),
            ]),
            Cause::NoReplies if self.internet.is_some() => these(&[
                (
                    vpn,
                    "Turn off your VPN, then check again. It may block the router's replies.",
                ),
                (
                    true,
                    "Move closer to the router, then check again. If that helps, it is the Wi-Fi.",
                ),
                (true, RESTART),
            ]),
            Cause::NoReplies => these(&[
                (
                    vpn && self.is_blocked(),
                    "Turn off your VPN, then check again.",
                ),
                (
                    !vpn && self.is_blocked(),
                    "A firewall may block pings. If a VPN is still on, turn it off, then check \
                     again.",
                ),
                (
                    !self.is_blocked(),
                    "If you use a VPN, turn it off, then check again.",
                ),
                (!self.is_blocked(), RESTART),
            ]),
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
                (r.is_ours(Tweak::Autoconfig), HIDING),
                (denied, LOCATION_FOR_CARD),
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
            Cause::PowerSaving => these(&[
                (r.power_saving.is_some_and(can_be_off), WIRELESS),
                (true, DRIVER),
            ]),
            Cause::Unclear => {
                let slight = self.wifi.is_some_and(|wifi| wifi.rating < Rating::Poor);
                these(&[
                    (
                        slight,
                        "If your games run fine, leave it at that. If not, check again while one \
                         lags.",
                    ),
                    (r.is_ours(Tweak::Autoconfig), HIDING),
                    (
                        !r.is_ours(Tweak::Autoconfig) && !self.without_tweaks,
                        TWEAKS,
                    ),
                    (denied && !slight, LOCATION_FOR_CHANNEL),
                    (
                        true,
                        "Pause downloads on your other devices, then check again.",
                    ),
                    (pci_express, PCI_EXPRESS),
                    (
                        true,
                        "Restart the router and install the newest Wi-Fi driver, then check again.",
                    ),
                ])
            }
            Cause::Internet => these(&[
                (
                    self.through_vpn(),
                    "Turn off your VPN, then check again. That shows whether it causes the lag.",
                ),
                (
                    true,
                    "Pause downloads, uploads and cloud backups on all your devices, then check \
                     again.",
                ),
                (true, RESTART),
                (
                    true,
                    "Press Copy result and send it to your internet provider.",
                ),
            ]),
        }
    }

    /// Whether the internet ignored every ping although it works. Windows may
    /// take a while to notice that it doesn't, so it takes some traffic as well.
    fn is_blocked(&self) -> bool {
        if self.seen.vpn == Vpn::Answers && self.cause == Cause::NoInternet {
            return true;
        }
        const SOME: u64 = 1_000_000; // the pings alone make up a tenth in a minute
        let received = self.traffic().map_or(0, |[down, _]| down);
        self.internet.is_none() && self.seen.online == Some(true) && received >= SOME
    }

    /// How much this PC received and sent during the check.
    fn traffic(&self) -> Option<[u64; 2]> {
        self.seen.traffic.last().map(|(_, bytes)| *bytes)
    }

    /// Whether the router's replies show trouble that isn't lag.
    fn router_neglects_pings(&self) -> bool {
        let judged = without(&self.seen, &self.left_out);
        let [one, other] = &judged.internet;
        let router = from_router(&judged.pings, &servers([one, other]));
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
        let router = from_router(&r.pings, &servers([&r.internet[0], &r.internet[1]]));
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
        let saving = |plan: Option<PowerSaving>, most: u32| {
            known(plan.map(|p| {
                let source = if p.on_battery {
                    "on battery"
                } else {
                    "plugged in"
                };
                format!("{} of {most}, {source}", p.level)
            }))
        };
        let length = r.pings.last().map_or(0.0, |p| p.at);
        let driver = r.driver.as_ref();
        let changes = |d: &Driver| match &d.changes[..] {
            [] => "none".into(),
            changes => changes.join(", "),
        };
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
            rated("Internet", self.internet),
            format!("Checked for {}{}", clock(length.round()), self.ending()),
            self.freezes(),
            String::new(),
            format!("Wi-Fi card: {card}"),
            format!(
                "Driver: {}",
                known(driver.map(|d| format!("{} from {}, {}", d.version, d.date, d.device)))
            ),
            format!(
                "Card settings not at default: {}",
                known(driver.map(changes))
            ),
            pinged("Router", &Replies::to(&r.pings), LATE),
            server("1.1.1.1", &r.internet[0]),
            server("8.8.8.8", &r.internet[1]),
            format!(
                "VPN: {}",
                match r.vpn {
                    Vpn::Off => "not in use",
                    Vpn::Around => "in use, but the pings to the internet went around it",
                    Vpn::Through => "in use, also for the pings to the internet",
                    Vpn::Answers => "in use, and it answers the pings to the internet itself",
                }
            ),
            format!("Scans through Windows: {}", self.scans_in_words()),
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
            format!(
                "Link speed: {}",
                known(r.link_speed.map(|speeds| {
                    let [down, up] = speeds.map(|bits| bits / 1_000_000);
                    format!("{down} Mbit/s down, {up} Mbit/s up")
                }))
            ),
            format!("Channel: {}", known(r.mhz.map(|mhz| format!("{mhz} MHz")))),
            format!("Channel busy: {}", known(r.busy.map(percent))),
            format!(
                "Router uses 802.11k: {}",
                say(r.nearby.as_ref().map(|n| n.uses_80211k), "yes", "no")
            ),
            format!("Wi-Fi power saving: {}", saving(r.power_saving, 3)),
            format!("PCI Express power saving: {}", saving(r.pci_express, 2)),
            format!(
                "This PC's own traffic: {}{}",
                known(self.traffic().map(|[down, up]| {
                    format!("{} down, {} up", megabytes(down), megabytes(up))
                })),
                self.left_out()
            ),
            format!("Active tweaks: {}", tweaks(&r.settings)),
        ]
        .join("\n")
    }

    /// How the check ended, if there is more to say than that it did.
    fn ending(&self) -> &'static str {
        match self.seen.ended {
            Ended::Asleep => ", until the PC went to sleep",
            Ended::OtherWay => ", until the PC switched to another connection",
            Ended::Tweaked => ", until a tweak was switched",
            _ if self.is_cut_short() => ", stopped early",
            _ => "",
        }
    }

    fn scans_in_words(&self) -> String {
        let scans = &self.seen.windows_scans;
        let during = |t: &&f32| self.lag[0].iter().any(|b| is_during(**t, b));
        match (scans.len(), scans.iter().filter(during).count()) {
            (0, _) => "0".into(),
            (all, 0) => format!("{all}, none during a freeze"),
            (1, _) => "1, during a freeze".into(),
            (all, hits) if all == hits => format!("{all}, all during a freeze"),
            (all, hits) => format!("{all}, {hits} during a freeze"),
        }
    }

    /// Every freeze with its time and length, and what happened meanwhile.
    fn freezes(&self) -> String {
        let r = &self.seen;
        let servers = servers([&r.internet[0], &r.internet[1]]);
        let router = from_router(&r.pings, &servers);
        let on_wifi = |b: &Burst| {
            let during = |times: &[f32]| times.iter().any(|t| is_during(*t, b));
            if during(&r.moved) {
                ", card changed access point or channel"
            } else if during(&r.windows_scans) {
                ", Windows scanned"
            } else if r.nearby.as_ref().is_some_and(|n| during(&n.away)) {
                ", card on other channels"
            } else {
                ""
            }
        };
        let list = |name: &str, part: Option<Part>, i: usize, pings: &[Ping], late: f32| {
            /// The others come without details, or the text gets too long.
            const LINES: usize = 20;

            let bursts = self.freezes_of(i);
            if is_endless(bursts, minutes(pings)) {
                return format!("{name}: it was slow nearly all the time");
            }
            let bursts = match part {
                Some(part) if part.freezes > 0 => bursts,
                _ => &[],
            };
            let mut text = format!("{name}: {}", bursts.len());
            for b in bursts.iter().take(LINES) {
                let long = b.length().max(SHORT);
                text += &format!("\n- {} for {long:.1} s", clock(b.from));
                let those = sent(pings, b.from, b.to);
                let bad = those.iter().filter(|p| !p.is_quick(late)).count();
                let share = bad as f32 / those.len().max(1) as f32;
                if those.len() > 5 && share < 0.8 {
                    text += &format!(", {} late or lost", percent(share));
                }
                text += if i == 0 { on_wifi(b) } else { "" };
            }
            let short = |b: &Burst| format!("{} ({:.1} s)", clock(b.from), b.length().max(SHORT));
            let others: Vec<String> = bursts.iter().skip(LINES).map(short).collect();
            if !others.is_empty() {
                text += &format!("\n- also at {}", others.join(", "));
            }
            text
        };
        let nearest = servers.first();
        let Some(wifi) = self.wifi else {
            let pings = nearest.map_or(&[][..], |s| s.pings);
            let late = nearest.map_or(0.0, |s| s.replies.quick() + LATE);
            return list("Freezes", self.internet, 0, pings, late);
        };
        let mut text = list("Freezes on the Wi-Fi", Some(wifi), 0, &r.pings, LATE);
        if let Some(s) = nearest {
            let late = late_from(&s.replies, &router);
            text += "\n";
            text += &list("Freezes behind the router", self.internet, 1, s.pings, late);
        }
        text
    }

    /// How long lag didn't count, because this PC used the connection a lot.
    fn left_out(&self) -> String {
        let seconds: f32 = self.left_out.iter().map(|t| t[1] - t[0]).sum();
        match seconds {
            0.0 => String::new(),
            _ => format!(", {} of it not judged because of that", clock(seconds)),
        }
    }
}

/// "2:05"
fn clock(seconds: f32) -> String {
    let seconds = seconds.max(0.0) as u32;
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

fn times(count: usize) -> String {
    match count {
        1 => "once".into(),
        2 => "twice".into(),
        n => format!("{n} times"),
    }
}

/// "every 15 seconds"
fn every(seconds: f32) -> String {
    match seconds.round() as u32 {
        57..=63 => "once a minute".into(),
        n => format!("every {n} seconds"),
    }
}

/// "3 minutes" or "2.5 minutes"
fn in_minutes(minutes: f32) -> String {
    match rounded(minutes) {
        1.0 => "a minute".into(),
        1.5 => "90 seconds".into(),
        n => format!("{n} minutes"),
    }
}

fn active(settings: &[Option<bool>; 3], tweak: Tweak) -> bool {
    settings[tweak as usize] == Some(tweak.active_value())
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

/// A stretch of lag.
#[derive(Clone, Copy, Debug)]
struct Burst {
    from: f32,
    to: f32,
    /// For how many seconds there was nothing but waiting.
    waited: f32,
}

impl Burst {
    fn length(&self) -> f32 {
        self.to - self.from
    }

    fn contains(&self, time: f32) -> bool {
        (self.from..=self.to).contains(&time)
    }

    fn is_at(&self, from: f32, to: f32) -> bool {
        self.from < to + 0.5 && from < self.to + 0.5
    }
}

/// Hiccups shorter than this, all in all, happen on any network.
const SHORT: f32 = 0.3;
/// From this many seconds on a freeze is worth telling how long it was.
const LONG: f32 = 2.0;
/// A scan of all channels takes a few seconds, and no longer than this.
const LONGEST_SCAN: f32 = 10.0;

/// How far off the share of late and lost replies may be. Freezes make them
/// come in heaps, so this compares stretches of five seconds.
fn standard_error(pings: &[Ping], late: f32) -> f32 {
    let stretch = |a: &Ping, b: &Ping| (a.at / 5.0) as i32 == (b.at / 5.0) as i32;
    let shares: Vec<(f32, f32)> = pings
        .chunk_by(stretch)
        .map(|those| {
            let bad = those.iter().filter(|p| !p.is_quick(late)).count();
            (bad as f32, those.len() as f32)
        })
        .collect();
    let (bad, all) = shares
        .iter()
        .fold((0.0, 0.0), |sum, s| (sum.0 + s.0, sum.1 + s.1));
    let (mean, n) = (bad / f32::max(all, 1.0), shares.len() as f32);
    if n < 2.0 {
        return 0.0;
    }
    let off: f32 = shares
        .iter()
        .map(|(bad, all)| (bad - mean * all).powi(2))
        .sum();
    (off * n / (n - 1.0)).sqrt() / all
}

/// From how many ms on a reply stands out. Where every one takes long, scans
/// only show by comparison. That may change during a check, so it is looked at
/// minute by minute.
fn limits(pings: &[Ping], late: f32) -> impl Fn(f32) -> f32 {
    let end = pings.last().map_or(0.0, |p| p.at);
    let parts = (end / 60.0).round().max(1.0);
    let part = (end / parts).max(1.0);
    let limits: Vec<f32> = (0..parts as usize)
        .map(|i| sent(pings, part * i as f32, part * (i + 1) as f32))
        .map(|pings| late.max(3.0 * Replies::to(pings).quick()))
        .collect();
    move |at| limits[((at / part) as usize).min(limits.len() - 1)]
}

/// Stretches of late or lost replies.
fn find_hiccups(pings: &[Ping], late: impl Fn(f32) -> f32) -> Vec<Burst> {
    /// Late replies closer together than this belong to the same stretch.
    const GAP: f32 = 2.0;

    // A lost reply only says that something went wrong at that very moment.
    let moment = pace(pings);
    let mut found: Vec<Burst> = Vec::new();
    for p in pings.iter().filter(|p| !p.is_quick(late(p.at))) {
        let to = p.at + p.ms.map_or(moment, |ms| ms / 1000.0);
        match found.last_mut() {
            Some(burst) if p.at - burst.to < GAP => {
                burst.waited += (to - burst.to.max(p.at)).max(0.0); // they overlap
                burst.to = burst.to.max(to);
            }
            _ => found.push(Burst {
                from: p.at,
                to,
                waited: to - p.at,
            }),
        }
    }
    found
}

/// What a game notices: a second in which nothing got through for `SHORT`
/// seconds. Single slow replies before and after that don't belong to it.
fn find_freezes(pings: &[Ping], late: impl Fn(f32) -> f32) -> Vec<Burst> {
    let moment = pace(pings);
    let mut until = 0.0;
    let mut waits: Vec<(f32, f32)> = Vec::new();
    for p in pings.iter().filter(|p| !p.is_quick(late(p.at))) {
        let to = p.at + p.ms.map_or(moment, |ms| ms / 1000.0);
        waits.push((p.at, (to - p.at.max(until)).max(0.0)));
        until = f32::max(until, to);
    }
    let before = |time: f32| waits.partition_point(|w| w.0 < time);
    let around = |at: f32| &waits[before(at - 0.5)..before(at + 0.5)];
    let is_in = |at: f32| around(at).iter().map(|w| w.1).sum::<f32>() >= SHORT;
    let mut those = pings.to_vec();
    those.retain(|p| p.is_quick(late(p.at)) || is_in(p.at));
    find_hiccups(&those, late)
}

fn find_bursts(pings: &[Ping], late: impl Fn(f32) -> f32) -> Vec<Burst> {
    /// Short hiccups are normal, but not this many at a steady pace, with at
    /// least so many a minute.
    const MANY: usize = 8;
    const A_MINUTE: f32 = 6.0;

    let (all, minutes) = (find_hiccups(pings, &late), minutes(pings));
    let often = all.len() >= MANY && all.len() as f32 >= A_MINUTE * minutes;
    if often && interval(&all, minutes).is_some() {
        return all;
    }
    if pace(pings) > 0.1 {
        // With so few pings a second alone says little.
        return all.into_iter().filter(|b| b.waited >= SHORT).collect();
    }
    find_freezes(pings, late)
}

/// Leaves out the bursts during which the internet kept answering on time. Then
/// the router was just too busy for pings, and games don't notice that.
fn without_the_router(mut bursts: Vec<Burst>, router: &Replies, servers: &[Server]) -> Vec<Burst> {
    const ENOUGH: usize = 5;

    let count = |burst: &Burst| {
        let mut sum = (0, 0);
        for server in servers {
            let limit = LATE + server.replies.beyond(router);
            // One sent at its very end is back in time anyway.
            let pings = sent(server.pings, burst.from, burst.to - 0.05);
            sum.0 += pings.iter().filter(|p| !p.is_quick(limit)).count();
            sum.1 += pings.len();
        }
        sum
    };
    // During a scan about half of them are late.
    let in_time =
        |(late, all): (usize, usize)| all >= ENOUGH && late * 5 <= all || all >= 2 && late == 0;
    // Few pings fit into a short burst, so all of those are judged together.
    let short = |burst: &Burst| count(burst).1 < ENOUGH;
    let those = bursts.iter().filter(|b| short(b)).map(count);
    let together = in_time(those.fold((0, 0), |a, b| (a.0 + b.0, a.1 + b.1)));
    bursts.retain(|b| {
        !if short(b) {
            together
        } else {
            in_time(count(b))
        }
    });
    bursts
}

/// When every single reply of the router came late or got lost. Some routers
/// are now and then too busy for pings, so the time in between may be calm.
fn moments(pings: &[Ping]) -> Vec<[f32; 2]> {
    /// A server's ping sent this close by went through the same.
    const NEAR: f32 = 0.15;

    let moment = pace(pings);
    let bad = pings.iter().filter(|p| !p.is_quick(LATE));
    bad.map(|p| {
        let to = p.at + p.ms.map_or(moment, |ms| ms / 1000.0);
        [p.at - NEAR, to + NEAR]
    })
    .collect()
}

/// When these were, and shortly before and after that.
fn times_of(bursts: &[Burst]) -> Vec<[f32; 2]> {
    let around = |b: &Burst| [b.from - 0.5, b.to + 0.5];
    bursts.iter().map(around).collect()
}

/// The pings that were sent at other times.
fn apart_from(pings: &[Ping], times: &[[f32; 2]]) -> Vec<Ping> {
    let mut times = times.to_vec();
    times.sort_by(|a, b| a[0].total_cmp(&b[0]));
    times.dedup_by(|next, last| {
        let same = next[0] <= last[1];
        if same {
            last[1] = last[1].max(next[1]);
        }
        same
    });
    let apart = |p: &&Ping| {
        let before = times.partition_point(|t| t[0] <= p.at);
        before == 0 || times[before - 1][1] <= p.at
    };
    pings.iter().filter(apart).copied().collect()
}

/// Bursts of lag that began behind the router: every server shows them, while
/// the router answered in time.
fn find_beyond(servers: &[Server], router: &Replies, on_wifi: &[[f32; 2]]) -> Vec<Burst> {
    let mut hiccups = servers.iter().map(|server| {
        let own = apart_from(server.pings, on_wifi);
        find_hiccups(&own, |_| late_from(&server.replies, router))
    });
    let mut found = hiccups.next().unwrap_or_default();
    if let Some(others) = hiccups.next() {
        found.retain_mut(|burst| {
            let same = others
                .iter()
                .find(|other| burst.is_at(other.from, other.to));
            burst.waited = same.map_or(0.0, |other| burst.waited.min(other.waited));
            same.is_some()
        });
    }
    found.retain(|burst| burst.waited >= SHORT);
    found
}

/// Seconds from one burst to the next, if they come regularly for at least half
/// of the check.
fn interval(bursts: &[Burst], minutes: f32) -> Option<f32> {
    // One already under way when the check began has no known start.
    let starts: Vec<f32> = bursts.iter().map(|b| b.from).filter(|s| *s > 0.5).collect();
    if starts.len() < 4 {
        return None; // too few to tell from chance
    }
    let mut gaps: Vec<f32> = starts.windows(2).map(|s| s[1] - s[0]).collect();
    gaps.sort_by(f32::total_cmp);
    let typical = gaps[gaps.len() / 2];
    let tolerance = (0.1 * typical).max(1.0);
    // Others may come in between, so this looks for one that comes on time.
    let last = starts[starts.len() - 1] - typical + tolerance;
    let due = starts.iter().filter(|s| **s <= last);
    let on_time = |s: &&f32| {
        starts
            .iter()
            .any(|t| (t - **s - typical).abs() <= tolerance)
    };
    let (due, met) = (due.clone().count(), due.filter(on_time).count());
    let lasts = starts.len() as f32 * typical >= 30.0 * minutes;
    (lasts && due >= 3 && 4 * met >= 3 * due).then_some(typical)
}

/// Whether a scan at `time` can have to do with this burst. Windows reports
/// one when it is over, so usually just as the lag ends.
fn is_during(time: f32, burst: &Burst) -> bool {
    (burst.from - 1.0..burst.to + 2.0).contains(&time)
}

/// Whether these scans explain a burst. One takes a few seconds, so lag that
/// goes on for longer takes several.
fn explain(scans: &[f32], burst: &Burst) -> bool {
    let during = scans.iter().filter(|t| is_during(**t, burst)).count();
    during as f32 * LONGEST_SCAN >= burst.length()
}

/// When the card began to look around by itself: the first time it heard other
/// channels in a while. What it heard during a scan by Windows is no news.
fn own_scans(r: &Recording) -> Vec<f32> {
    /// The card hears several networks in a scan.
    const SCAN: f32 = 6.0;

    let by_windows = |t: &f32| {
        r.windows_scans
            .iter()
            .any(|end| (end - SCAN - 1.0..end + 1.0).contains(t))
    };
    let mut scans: Vec<f32> = Vec::new();
    let away = r.nearby.as_ref().map_or(&[][..], |n| &n.away);
    for t in away.iter().copied().filter(|t| !by_windows(t)) {
        if scans.last().is_none_or(|last| t - last > SCAN) {
            scans.push(t);
        }
    }
    scans
}

fn fits_a_scan(r: &Recording, bursts: &[Burst]) -> bool {
    let own = own_scans(r);
    bursts
        .iter()
        .any(|b| explain(&r.windows_scans, b) || explain(&own, b))
}

/// How likely it is that so many out of so many hit by chance, if each does
/// with this probability.
fn by_chance(hits: usize, all: usize, each: f32) -> f32 {
    let each = f64::from(each.clamp(0.0, 1.0));
    let ways = |k: usize| (0..k).fold(1.0, |n, i| n * (all - i) as f64 / (i + 1) as f64);
    let exactly = |k: usize| ways(k) * each.powi(k as i32) * (1.0 - each).powi((all - k) as i32);
    (hits..=all).map(exactly).sum::<f64>() as f32
}

/// Someone who looks for other networks when it lags.
struct Suspect {
    cause: Cause,
    /// How many bursts that fits, and how many seconds of lag.
    explained: usize,
    seconds: f32,
    /// How often they looked, and how often that came with lag.
    scans: [usize; 2],
    /// Not just now and then.
    often: bool,
}

/// Who looks for other networks, if most of the lag comes with that, again and
/// again, and it is no coincidence.
fn blame_scans(r: &Recording, bursts: &[Burst], minutes: f32) -> Option<Suspect> {
    const CHANCE: f32 = 0.01;

    let steady = interval(bursts, minutes).is_some();
    let lag: f32 = bursts.iter().map(Burst::length).sum();
    // At how much of the time a scan would fit some burst anyway.
    let (mut near, mut until) = (0.0, 0.0);
    for b in bursts {
        near += (b.to + 2.0 - f32::max(b.from - 1.0, until)).max(0.0);
        until = b.to + 2.0;
    }
    let near = near / (60.0 * minutes);
    // And at how much of the time a burst would fit one of these scans.
    let long = lag / bursts.len().max(1) as f32;
    let near_scans = |scans: &[f32]| {
        let (mut near, mut until) = (0.0, 0.0);
        for t in scans {
            near += (t + 1.0 - f32::max(t - 2.0 - long, until)).max(0.0);
            until = t + 1.0;
        }
        near / (60.0 * minutes)
    };

    let suspect = |cause: Cause, scans: &[f32]| {
        let harmful = |t: &&f32| bursts.iter().any(|b| is_during(**t, b));
        let harmful = scans.iter().filter(harmful).count();
        let fitting: Vec<&Burst> = bursts.iter().filter(|b| explain(scans, b)).collect();
        let explained = fitting.len();
        let seconds: f32 = fitting.iter().map(|b| b.length()).sum();
        let most_lag = |part: usize, of: usize| {
            of * explained >= part * bursts.len() || of as f32 * seconds >= part as f32 * lag
        };
        // A steady pace has one cause. Windows tells about each of its scans,
        // but a card doesn't, so there a third of the lag will do.
        let by_windows = matches!(cause, Cause::Windows | Cause::Program);
        let most_lag = match (steady, by_windows) {
            (true, true) => most_lag(2, 3),
            (true, false) => most_lag(1, 2) || 3 * explained >= bursts.len(),
            (false, _) => most_lag(1, 2),
        };
        // A card with two radios hears other channels all the time.
        let keeps_pace = steady && 3 * explained >= 2 * bursts.len() && 2 * harmful >= scans.len();
        // Lag that never ends says nothing by itself, but Windows doesn't scan
        // one time after the other.
        let nonstop = |b: &&Burst| scans.iter().filter(|t| is_during(**t, b)).count() >= 4;
        let proven = by_chance(harmful, scans.len(), near) < CHANCE
            || by_chance(explained, bursts.len(), near_scans(scans)) < CHANCE
            || keeps_pace
            || cause == Cause::Program && fitting.iter().any(nonstop);
        // Three times is no coincidence. Rarer scans don't come that often in
        // the longest check.
        let need = if minutes < LONGEST - 0.1 { 3 } else { 2 };
        (harmful >= need && most_lag && proven).then_some(Suspect {
            cause,
            explained,
            seconds,
            scans: [scans.len(), harmful],
            often: harmful as f32 >= 0.6 * minutes,
        })
    };
    // By itself Windows scans once a minute, or not at all with our tweak.
    let too_many = r.windows_scans.len() as f32 > minutes + 1.5;
    let windows = if too_many || active(&r.settings, Tweak::BackgroundScan) {
        Cause::Program
    } else {
        Cause::Windows
    };
    let card = match &r.nearby {
        Some(n) if n.uses_80211k => Cause::Router,
        _ => Cause::Card,
    };
    let (windows, card) = (
        suspect(windows, &r.windows_scans),
        suspect(card, &own_scans(r)),
    );
    // A tie goes to Windows: that is solved with one tick, and the next check
    // shows what is left.
    match (windows, card) {
        (Some(w), Some(c)) if c.seconds > w.seconds => Some(c),
        (windows, card) => windows.or(card),
    }
}

/// When this PC used the connection a lot.
fn busy_times(r: &Recording) -> Vec<[f32; 2]> {
    let mut busy: Vec<[f32; 2]> = Vec::new();
    for look in r.traffic.windows(2) {
        let [(from, before), (to, after)] = [look[0], look[1]];
        let much =
            |way: usize| after[way].saturating_sub(before[way]) as f32 >= HEAVY[way] * (to - from);
        if much(0) || much(1) {
            busy.push([from, to]);
        }
    }
    busy
}

/// What a check saw apart from these times.
fn without(r: &Recording, times: &[[f32; 2]]) -> Recording {
    let kept = |at: f32| !times.iter().any(|t| (t[0]..t[1]).contains(&at));
    let mut r = r.clone();
    r.pings.retain(|p| kept(p.at));
    for pings in &mut r.internet {
        pings.retain(|p| kept(p.at));
    }
    r.windows_scans.retain(|t| kept(*t));
    if let Some(nearby) = &mut r.nearby {
        nearby.away.retain(|t| kept(*t));
    }
    r
}

/// Whether this PC used the connection a lot just when the lag came: 0 stands
/// for receiving and 1 for sending.
fn own_traffic(r: &Recording, pings: &[Ping], late: f32) -> Option<usize> {
    // A download sends a little as well, so the busier way comes first.
    let total = r.traffic.last().map_or([0; 2], |look| look.1);
    let load = |way: usize| total[way] as f32 / HEAVY[way];
    let ways = if load(1) > load(0) { [1, 0] } else { [0, 1] };
    ways.into_iter().find(|&way| {
        // Bad and all replies while it did, and otherwise.
        let mut sums = [(0, 0); 2];
        for look in r.traffic.windows(2) {
            let [(from, before), (to, after)] = [look[0], look[1]];
            let bytes = after[way].saturating_sub(before[way]) as f32;
            let those = sent(pings, from, to);
            let sum = &mut sums[usize::from(bytes >= HEAVY[way] * (to - from))];
            sum.0 += those.iter().filter(|p| !p.is_quick(late)).count();
            sum.1 += those.len();
        }
        let [calm, busy] = sums;
        // Most of the lag came then, and more than otherwise.
        busy.0 > calm.0 && busy.0 * calm.1 >= 2 * calm.0 * busy.1
    })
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

    /// So many seconds of pings, one every so many seconds: `ms(time)`.
    fn pings(seconds: f32, every: f32, ms: impl Fn(f32) -> Option<f32>) -> Vec<Ping> {
        let times = (0..(seconds / every).round() as usize).map(|i| every * i as f32);
        times.map(|at| Ping { at, ms: ms(at) }).collect()
    }

    fn to_router(ms: impl Fn(f32) -> Option<f32>) -> Vec<Ping> {
        pings(65.0, 0.04, ms)
    }

    /// What a near and a farther server answer: `ms(usual, time)`.
    fn to_internet(ms: impl Fn(f32, f32) -> Option<f32>) -> [Vec<Ping>; 2] {
        [20.0, 45.0].map(|usual| pings(65.0, 0.2, |at| ms(usual, at)))
    }

    /// Plugged in, with a setting that the power options show.
    fn saving(level: u32) -> Option<PowerSaving> {
        Some(PowerSaving {
            level,
            on_battery: false,
            listed: true,
        })
    }

    fn driver(device: &str) -> Option<Driver> {
        Some(Driver {
            version: "1.2.3".into(),
            date: "2025-03-07".into(),
            device: device.into(),
            changes: Vec::new(),
        })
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
            power_saving: saving(0),
            pci_express: saving(0),
            driver: driver(r"PCI\VEN_14C3&DEV_0616"),
            ..Default::default()
        }
    }

    /// So many seconds in which the Wi-Fi holds up packets: `wait(time)`.
    fn long(seconds: f32, wait: impl Fn(f32) -> f32) -> Recording {
        let every = |every: f32, usual: f32| pings(seconds, every, |at| Some(usual + wait(at)));
        Recording {
            pings: every(0.04, 2.0),
            internet: [every(0.2, 20.0), every(0.2, 45.0)],
            ..recording(&[])
        }
    }

    /// Nothing gets through for so many seconds, from each of `times` on.
    fn frozen(times: &[f32], seconds: f32) -> impl Fn(f32) -> f32 + '_ {
        move |at| {
            let during = times.iter().find(|t| (**t..**t + seconds).contains(&at));
            during.map_or(0.0, |t| 1000.0 * (t + seconds - at))
        }
    }

    /// Holds up this share of the packets by 60 ms, one here and one there.
    fn now_and_then(share: f32) -> impl Fn(f32) -> f32 {
        move |at| {
            let n = (at * 25.0).round() * 179.0 % 997.0;
            if n < share * 997.0 {
                60.0
            } else {
                0.0
            }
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
        assert_eq!(v.so_far(), "Good so far");

        // One minute without a freeze doesn't prove much, but three do.
        assert!(!v.is_certain());
        assert!(Verdict::of(long(180.0, |_| 0.0)).is_certain());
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
        let scans = [3.0, 18.0, 33.0, 48.0, 63.0, 78.0, 93.0, 108.0];
        let mut r = long(125.0, |at| held_up(&scans, at));
        r.nearby = Some(Nearby {
            away: heard_during(&scans),
            uses_80211k: true,
        });
        r.windows_scans = vec![23.1, 83.1]; // Windows' own, once a minute
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Router, 8, 6));
        assert!(v.is_certain());
        assert!((v.every.unwrap() - 15.0).abs() < 0.2, "{:?}", v.every);
        assert!(v.why().contains("every 15 seconds"));
        assert!(v.next_step().contains("Mesh Technology"));

        r.nearby.as_mut().unwrap().uses_80211k = false;
        assert_eq!(cause(&r), Cause::Card);
        assert!(Verdict::of(r.clone()).next_step().contains("driver"));
        r.signal = Some(-78);
        assert!(Verdict::of(r.clone()).next_step().contains("Move closer"));
        r.nearby = None;
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::CardOrRouter);
        assert_eq!(v.next_step(), LOCATION_FOR_CARD);
        assert_eq!(v.page(), Some(Page::Location));
    }

    #[test]
    fn windows_scans() {
        let scans = [30.0, 90.0, 150.0];
        let mut r = long(180.0, |at| held_up(&scans, at));
        r.nearby.as_mut().unwrap().away = heard_during(&scans);
        r.windows_scans = vec![35.2, 95.1, 155.2];
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.explained), (Cause::Windows, 3));
        assert!(v.fixable() && v.next_step().contains("Fix it"));
        assert_eq!(
            v.why(),
            "It looked for other networks 3 times in 3 minutes, and your Wi-Fi had to wait each \
             time."
        );

        // Recognised without location access too, and next to other freezes.
        let scans = [30.0, 90.0, 150.0, 210.0];
        let freeze = frozen(&[4.0, 20.0, 52.0, 71.0, 120.0, 133.0, 171.0, 188.0], 0.4);
        let mut r = long(240.0, |at| held_up(&scans, at) + freeze(at));
        r.windows_scans = vec![35.2, 95.1, 155.2, 215.1];
        r.nearby = None;
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.bursts, v.explained), (Cause::Windows, 12, 4));
        assert!(v.why().ends_with("Some of the lag has another cause."));
    }

    /// Freezes come at random too, and one of them may meet a scan.
    #[test]
    fn one_hit_proves_nothing() {
        let mut r = long(65.0, |at| held_up(&[30.0], at));
        r.windows_scans = vec![35.2];
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::Unclear);
        assert!(!v.is_certain());

        // One of five scans did harm, and so do two of six.
        for times in [&[90.0][..], &[90.0, 210.0]] {
            let mut r = long(300.0, frozen(times, 1.0));
            r.windows_scans = vec![31.0, 91.1, 151.0, 211.1, 271.0];
            assert_eq!(cause(&r), Cause::NoLag);
        }
    }

    /// What Windows does once a minute is five times in five minutes, but still
    /// no program.
    #[test]
    fn windows_scans_for_five_minutes() {
        let scans = [20.0, 80.0, 140.0, 200.0, 260.0];
        let ends: Vec<f32> = scans.iter().map(|s| s + 1.1).collect();
        for harmful in [&scans[..], &scans[1..]] {
            let mut r = long(300.0, frozen(harmful, 1.0));
            r.windows_scans = ends.clone();
            let v = Verdict::of(r);
            assert_eq!((v.cause, v.explained), (Cause::Windows, harmful.len()));
            // Whoever is to blame, the connection can't be good.
            assert_eq!(ratings(&v), [Rating::Fair, Rating::Good]);
        }

        // Nor does a program do so by scanning now and then without harm.
        let mut r = long(300.0, |_| 0.0);
        r.windows_scans = (0..20).map(|i| 7.0 + 15.0 * i as f32).collect();
        assert_eq!(cause(&r), Cause::NoLag);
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

        // With that tweak on, once a minute is enough to tell.
        let scans = [30.0, 90.0, 150.0];
        let mut r = long(180.0, |at| held_up(&scans, at));
        r.windows_scans = vec![35.2, 95.1, 155.2];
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

        let scans = [5.0, 25.0, 45.0, 65.0];
        let mut r = long(85.0, |at| held_up(&scans, at));
        r.windows_scans = vec![20.1, 80.1]; // nowhere near the lag
        assert_eq!(cause(&r), Cause::RouterOrDevice);

        // A card with two radios hears other channels all the time.
        r.nearby.as_mut().unwrap().away = (0..85).map(|s| s as f32).collect();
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

        // So it does in a longer check, with a freeze on top of that.
        let scans: Vec<f32> = (0..36).map(|i| 5.0 * i as f32).collect();
        let freeze = frozen(&[100.0], 0.6);
        let mut r = long(180.0, |at| held_up(&scans, at) + freeze(at));
        r.windows_scans = scans[1..].iter().map(|s| s + 0.1).collect();
        let v = Verdict::of(r);
        assert_eq!((v.cause, v.bursts), (Cause::Program, 1));
        assert_eq!(ratings(&v)[0], Rating::Poor);
    }

    #[test]
    fn a_burst_cut_off_by_the_start_does_not_hide_the_rhythm() {
        // The first began 3 s before the check did.
        let scans = [-3.0, 14.0, 31.0, 48.0, 65.0];
        let v = Verdict::of(long(82.0, |at| held_up(&scans, at)));
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 5));
        assert!((v.every.unwrap() - 17.0).abs() < 0.2);
    }

    #[test]
    fn a_pace_has_to_last() {
        // Others in between don't hide it.
        let mut times: Vec<f32> = (0..20).map(|i| 6.0 + 15.0 * i as f32).collect();
        times.extend([13.0, 58.5, 103.0, 147.0, 208.5, 262.0]);
        let v = Verdict::of(long(300.0, frozen(&times, 0.5)));
        assert_eq!((v.cause, v.bursts), (Cause::RouterOrDevice, 25));
        assert!(v.why().starts_with("The lag came every 15 seconds,"));

        // The same for just over a minute, and then no more.
        let times = [12.0, 27.0, 42.0, 57.0, 72.0];
        let v = Verdict::of(long(300.0, frozen(&times, 0.5)));
        assert_eq!((v.cause, v.every), (Cause::NoLag, None));

        // Once a minute is no more than others have, but it is no chance.
        let times = [12.0, 72.0, 132.0, 192.0, 252.0];
        let v = Verdict::of(long(300.0, frozen(&times, 0.5)));
        assert_eq!((v.cause, v.every), (Cause::RouterOrDevice, Some(60.0)));
        assert_eq!(v.headline(), "Something slows your Wi-Fi");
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
            listed: false,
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
        r.traffic = vec![(0.0, [0; 2]), (65.0, [3_000_000, 9_000_000])];
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::OwnTraffic);
        assert_eq!(v.headline(), "This PC is busy uploading");
        assert!(v.why().contains("sent 9 MB"));

        // None of that matters to a connection without lag.
        let healthy = recording(&[]);
        (r.pings, r.internet) = (healthy.pings, healthy.internet);
        assert_eq!(cause(&r), Cause::NoLag);
    }

    /// No step may send anyone to a setting that isn't there.
    #[test]
    fn steps_that_lead_to_the_power_options() {
        let hidden = |level| saving(level).map(|p| PowerSaving { listed: false, ..p });
        let mut r = bad_wifi();
        r.power_saving = saving(2);
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::PowerSaving);
        assert!(v.next_step().contains("Maximum Performance"));
        assert_eq!(v.page(), Some(Page::PowerOptions));
        r.power_saving = hidden(2);
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::PowerSaving);
        assert!(v.next_step().contains("newest Wi-Fi driver"));
        assert_eq!(v.page(), None);

        // This one is only a guess, so an easier one comes first.
        let mut r = bad_wifi();
        r.pci_express = saving(1);
        let first = Verdict::of(r.clone());
        assert_eq!(first.cause, Cause::Unclear);
        assert!(first.next_step().contains("other devices"));
        assert_eq!(first.page(), None);
        let second = Verdict::of(r.clone()).after(&first);
        assert_eq!(second.next_step(), PCI_EXPRESS);
        assert_eq!(second.page(), Some(Page::PowerOptions));
        for (pci_express, device) in [
            (saving(0), r"PCI\VEN_14C3&DEV_0616"),
            (hidden(1), r"PCI\VEN_14C3&DEV_0616"),
            (saving(1), r"USB\VID_0BDA&PID_B832"),
            (None, r"PCI\VEN_14C3&DEV_0616"),
        ] {
            (r.pci_express, r.driver) = (pci_express, driver(device));
            assert!(!Verdict::of(r.clone()).steps().contains(&PCI_EXPRESS));
        }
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
        assert_eq!(Verdict::of(r.clone()).bursts, 0);

        let freeze = |at: f32| (28.0..28.8).contains(&at);
        r.pings = to_router(|at| (!freeze(at)).then_some(2.0));
        r.internet = to_internet(|usual, at| (!freeze(at)).then_some(usual));
        assert_eq!(Verdict::of(r).bursts, 1);
    }

    /// Wi-Fi freezes now and then. Only more than that is a problem.
    #[test]
    fn some_freezes_are_normal() {
        let times = [
            7.0, 41.0, 69.0, 141.0, 197.0, 238.0, 260.0, 281.0, 17.0, 88.0, 106.0, 127.0, 150.0,
            170.0, 221.0, 55.0,
        ];
        let v = Verdict::of(long(300.0, frozen(&times[..5], 0.5)));
        assert_eq!((v.cause, v.bursts), (Cause::NoLag, 5));
        let normal = "Your Wi-Fi froze 5 times in 5 minutes. Up to once a minute is normal.";
        assert_eq!(
            (v.why(), v.so_far()),
            (normal.into(), "5 freezes so far".into())
        );
        // The same goes for one in the first minute.
        let v = Verdict::of(long(60.0, frozen(&[20.0], 0.4)));
        assert_eq!(
            (v.cause, v.so_far()),
            (Cause::NoLag, "1 freeze so far".into())
        );

        let v = Verdict::of(long(300.0, frozen(&times[..8], 0.5)));
        assert_eq!(
            (v.cause, v.headline()),
            (Cause::Unclear, "Your Wi-Fi could be better")
        );
        assert!(v
            .why()
            .starts_with("Your Wi-Fi froze 8 times in 5 minutes."));

        let v = Verdict::of(long(300.0, frozen(&times, 0.5)));
        assert_eq!(v.headline(), "Your Wi-Fi is the problem");
        assert!(v.wifi.unwrap().late < 0.05);

        // A share that slow replies in between made up doesn't hide in them.
        let (freeze, odd) = (frozen(&times[..3], 0.5), now_and_then(0.025));
        let v = Verdict::of(long(300.0, |at| odd(at) + freeze(at)));
        assert_eq!(ratings(&v)[0], Rating::Fair);
        assert!(v.why().contains("% of the replies came late"));
    }

    /// Two of six scans on a healthy laptop: 5 s, late half of the time.
    #[test]
    fn few_long_freezes_are_normal_up_to_a_point() {
        let good = Verdict::of(long(300.0, |at| held_up(&[50.0, 230.0], at)));
        assert_eq!((good.cause, good.bursts), (Cause::NoLag, 2));
        assert!((0.02..0.04).contains(&good.wifi.unwrap().late));
        assert_eq!(
            good.why(),
            "Your Wi-Fi froze twice in 5 minutes, for up to 5 seconds. That is too rare to tell \
             why."
        );
        assert_eq!(good.next_step(), COMES_AND_GOES);
        assert!(!good.report("").contains("ignores pings"));

        // If Windows scanned just then, there is something to try.
        let mut r = long(300.0, |at| held_up(&[50.0], at));
        r.windows_scans = vec![55.1, 115.1, 175.1, 235.1];
        let v = Verdict::of(r.clone());
        assert!(v
            .why()
            .starts_with("Your Wi-Fi froze once in 5 minutes, for 5 seconds."));
        assert!(v.next_step().contains("turn on Stop background scans"));
        r.settings = SCAN_OFF;
        assert_eq!(Verdict::of(r).next_step(), COMES_AND_GOES);

        let many = [20.0, 95.0, 150.0, 230.0];
        let fair = Verdict::of(long(300.0, |at| held_up(&many, at)));
        assert_eq!(ratings(&fair)[0], Rating::Fair);
    }

    /// The same share of lag says more after five minutes than after one.
    #[test]
    fn checks_until_the_result_is_certain() {
        let ends = |wait: &dyn Fn(f32) -> f32| {
            let looks = (2..=10).map(|i| 30.0 * i as f32);
            let certain = |s: &f32| Verdict::of(long(*s, wait)).is_certain();
            looks.clone().find(certain).unwrap_or(300.0)
        };
        assert_eq!(ends(&|_| 0.0), 180.0);
        assert_eq!(
            ends(&|at| if (at + 0.01) % 1.0 < 0.2 { 60.0 } else { 0.0 }),
            60.0
        );
        // With one freeze a minute, the next check may have more than that.
        let odd = [11.0, 85.0, 130.0, 211.0, 250.0];
        assert_eq!(ends(&frozen(&odd, 0.5)), 300.0);
    }

    /// If the PC slept, that time says nothing about the connection.
    #[test]
    fn a_gap_is_no_lag() {
        let mut r = long(300.0, frozen(&[20.0, 50.0, 80.0, 90.0], 0.5));
        let [one, other] = &mut r.internet;
        for pings in [&mut r.pings, one, other] {
            pings.retain(|p| !(100.0..240.0).contains(&p.at));
        }
        let v = Verdict::of(r);
        assert_eq!((v.bursts, v.cause), (4, Cause::Unclear));
        assert!(v
            .why()
            .starts_with("Your Wi-Fi froze 4 times in 2.5 minutes."));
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

        // A few of the internet's pings fit into such a moment, if any.
        let times: Vec<f32> = (0..16).map(|i| 7.05 + 19.0 * i as f32).collect();
        let mut long = long(300.0, |_| 0.0);
        let busy = frozen(&times, 0.36);
        long.pings = pings(300.0, 0.04, |at| Some(2.0 + busy(at)));
        let v = Verdict::of(long);
        assert_eq!((v.cause, v.bursts), (Cause::NoLag, 0));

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

        let scans = [30.0, 90.0, 150.0];
        let mut r = silent(long(180.0, |at| held_up(&scans, at)));
        r.windows_scans = vec![35.2, 95.1, 155.2];
        assert_eq!(cause(&r), Cause::Windows);

        // One that stops answering together with everything else doesn't.
        let mut r = recording(&[]);
        r.pings = to_router(|at| (at < 30.0).then_some(2.0));
        r.internet = to_internet(|usual, at| (at < 30.0).then_some(usual));
        assert_eq!(ratings(&Verdict::of(r)), [Rating::Poor, Rating::Good]);

        let v = Verdict::of(silent(bad_wifi()));
        assert_eq!(v.cause, Cause::NoReplies);
        assert!(v
            .why()
            .starts_with("20% of the replies from the internet came late."));
    }

    #[test]
    fn someone_fills_the_internet_connection() {
        let busy = |at: f32| at > 9.0 && (at - 10.0) % 20.0 < 3.0 && at % 20.0 >= 10.0;
        let to_internet = |ms: &dyn Fn(f32, f32) -> Option<f32>| {
            [20.0, 45.0].map(|usual| pings(85.0, 0.2, |at| ms(usual, at)))
        };
        let mut r = long(85.0, |_| 0.0);
        r.internet = to_internet(&|usual, at| Some(if busy(at) { 640.0 } else { usual }));
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.bursts), (Cause::Internet, 4));
        assert_eq!(ratings(&v), [Rating::Good, Rating::Poor]);
        assert_eq!(v.headline(), "Your internet is the problem");
        assert!(v.why().contains("came late, although your Wi-Fi is fine"));
        assert!(v.next_step().contains("Pause downloads"));

        // The same as a complete interruption.
        r.internet = to_internet(&|usual, at| (!busy(at)).then_some(usual));
        assert_eq!(cause(&r), Cause::Internet);

        // This PC may do that by itself, if it uses the connection just then.
        let looks = |busy: &dyn Fn(f32) -> bool| {
            let mut bytes = 0;
            let look = (0..18).map(|i| {
                let at = 5.0 * i as f32;
                bytes += if busy(at - 3.0) { 9_000_000 } else { 100_000 };
                (at, [bytes, bytes / 50])
            });
            look.collect::<Vec<_>>()
        };
        r.traffic = looks(&busy);
        let v = Verdict::of(r.clone());
        assert_eq!(v.cause, Cause::NoLag);
        assert!(v.why().contains("while this PC used the connection a lot"));
        assert!(v.next_step().starts_with("Pause downloads"));
        // There is nothing else to go by if it never stops.
        r.traffic = looks(&|_| true);
        assert_eq!(cause(&r), Cause::OwnTraffic);
        r.traffic = looks(&|at| !busy(at) && (20.0..26.0).contains(&at));
        assert_eq!(cause(&r), Cause::Internet);
    }

    /// A voice call sends 9 MB in five minutes and disturbs nobody.
    #[test]
    fn little_traffic_adds_up() {
        let times = [10.0, 40.0, 75.0, 120.0, 180.0, 233.0, 280.0];
        let mut r = long(300.0, frozen(&times, 0.5));
        r.traffic = (0..=60)
            .map(|i| (5.0 * i as f32, [i * 100_000, i * 150_000]))
            .collect();
        assert_eq!(cause(&r), Cause::Unclear);
    }

    /// Open question 6: three short hiccups in five minutes are none.
    #[test]
    fn short_hiccups_behind_the_router() {
        let check = |count: usize| {
            let times = (0..count).map(|i| i as f32 * 280.0 / count as f32 + 3.0);
            let times: Vec<f32> = times.map(|t| t + (t * 13.0) % 5.0).collect();
            let late = |at: f32| times.iter().any(|t| (t - at).abs() < 0.11);
            let mut r = long(300.0, |_| 0.0);
            for pings in &mut r.internet {
                let those = pings.iter_mut().filter(|p| late(p.at));
                those.for_each(|p| p.ms = p.ms.map(|ms| ms + 46.0));
            }
            ratings(&Verdict::of(r))[1]
        };
        assert_eq!([3, 6, 12, 16, 40].map(check), {
            use Rating::*;
            [Good, Good, Good, Good, Fair]
        });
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
        assert!(
            wifi[10].counts && !wifi[40].counts,
            "one lost ping is nothing"
        );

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
        assert_eq!(
            lost.map(|bar| bar.counts),
            [false; 2],
            "that few are nothing"
        );
        assert!(v.internet.unwrap().lost > 0.0);

        // Without the router's replies, nothing excuses the internet.
        r.pings = to_router(|_| None);
        let [wifi, internet] = Verdict::of(r).graphs();
        assert!(wifi.is_empty() && internet[10].counts);
        assert_eq!(graphs([&[], &[], &[]], &[]), [vec![], vec![]]);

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
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::Disconnected);
        assert_eq!(v.next_step(), "Check again once it is back.");
    }

    #[test]
    fn something_blocks_the_pings() {
        // What 0.5.0 took for a dead connection.
        let mut r = recording(&[]);
        r.internet = to_internet(|_, _| None);
        r.traffic = vec![(65.0, [5_900_000, 8_600_000])];
        r.online = Some(true);
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, v.is_certain()), (Cause::NoInternet, true));
        assert_eq!(v.headline(), "Something blocks this check");
        assert!(v.why().contains("the internet works"));
        assert!(v.next_step().starts_with("A firewall or the router"));
        r.vpn = Vpn::Around;
        let v = Verdict::of(r.clone());
        assert_eq!(v.steps(), ["Turn off your VPN, then check again."]);
        assert!(v.report("").contains("went around it\n"));
        r.vpn = Vpn::Through;
        let v = Verdict::of(r.clone());
        assert_eq!(v.steps(), ["Turn off your VPN, then check again."]);
        assert!(v.report("").contains("\nVPN: in use"));

        // Windows may not have noticed yet that the internet is gone.
        r.traffic = vec![(65.0, [200_000, 200_000])];
        let v = Verdict::of(r.clone());
        assert_eq!(v.headline(), "The internet doesn't answer");
        assert!(v.why().ends_with("so something may block the pings."));
        assert_eq!(v.next_step(), "Turn off your VPN, then check again.");
        r.traffic = vec![(65.0, [5_900_000, 8_600_000])];
        (r.vpn, r.online) = (Vpn::Off, None);
        let v = Verdict::of(r);
        assert_eq!(v.headline(), "The internet doesn't answer");
        assert!(v.next_step().starts_with("If websites don't open"));
        assert!(v.report("").contains("\nVPN: not in use\n"));
        assert!(v.why().ends_with("nothing behind it does."));

        // Some VPNs also cut off the router.
        let mut r = long(300.0, frozen(&[11.0, 47.0, 83.0, 126.0, 158.0, 201.0], 0.6));
        for ping in &mut r.pings {
            ping.ms = None;
        }
        r.vpn = Vpn::Through;
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::NoReplies);
        assert!(v.next_step().starts_with("Turn off your VPN"));
    }

    #[test]
    fn a_vpn_that_answers_pings_itself() {
        let bad = frozen(&[11.0, 47.0, 83.0, 126.0, 158.0, 201.0, 230.0], 1.2);
        let mut r = long(300.0, bad);
        for ping in r.internet.iter_mut().flatten() {
            ping.ms = Some(0.6);
        }
        r.vpn = Vpn::Through;
        let v = Verdict::of(r.clone());
        assert!(v.wifi.unwrap().rating > Rating::Good, "{}", v.report(""));
        assert_eq!(v.internet, None);

        let mut r = long(300.0, |_| 0.0);
        for ping in r.internet.iter_mut().flatten() {
            ping.ms = Some(0.6);
        }
        r.vpn = Vpn::Through;
        let v = Verdict::of(r.clone());
        assert_eq!(v.headline(), "Something blocks this check");
        assert!(v.why().contains("answers the pings to the internet itself"));
        assert_eq!(v.steps(), ["Turn off your VPN, then check again."]);

        // The real thing takes longer than the way to the router.
        r = long(300.0, |_| 0.0);
        r.vpn = Vpn::Through;
        assert_eq!(cause(&r), Cause::NoLag);
    }

    #[test]
    fn not_even_the_router_gets_through() {
        let mut r = long(65.0, |_| 0.0);
        let all = r.internet.iter_mut().flatten().chain(&mut r.pings);
        all.for_each(|ping| ping.ms = None);
        let v = Verdict::of(r.clone());
        assert_eq!(v.headline(), "Your router doesn't answer");
        r.traffic = vec![(65.0, [5_900_000, 8_600_000])];
        r.online = Some(true);
        let v = Verdict::of(r.clone());
        assert_eq!(v.headline(), "Something blocks this check");
        assert_eq!(v.steps().len(), 1, "a restart wouldn't help");
        r.vpn = Vpn::Through;
        let v = Verdict::of(r.clone());
        assert_eq!(v.steps(), ["Turn off your VPN, then check again."]);

        // A dead router, while the VPN answers the pings to the internet.
        r.online = Some(false);
        for ping in r.internet.iter_mut().flatten() {
            ping.ms = Some(0.5);
        }
        let first = Verdict::of(r.clone());
        assert_eq!(first.headline(), "Your router doesn't answer");
        assert!(first.next_step().contains("VPN"));
        r.internet = to_internet(|_, _| None);
        r.vpn = Vpn::Off;
        let second = Verdict::of(r).after(&first);
        assert!(second.next_step().starts_with("Restart the router"));
    }

    #[test]
    fn only_our_own_tweaks_can_be_turned_off() {
        let mut r = long(300.0, |_| 0.0);
        r.settings = [Some(true), Some(true), Some(true)];
        let about_tweaks = |r: &Recording| {
            let steps = Verdict::of(r.clone()).steps();
            steps.iter().any(|step| step.contains("your tweaks"))
        };
        assert!(about_tweaks(&r));
        r.foreign = [false, false, true];
        assert!(!about_tweaks(&r));
    }

    #[test]
    fn lag_behind_a_vpn() {
        let mut r = long(300.0, frozen(&[11.0, 47.0, 83.0, 126.0, 158.0, 201.0], 0.6));
        r.pings = long(300.0, |_| 0.0).pings;
        r.vpn = Vpn::Through;
        let first = Verdict::of(r.clone());
        assert_eq!(first.cause, Cause::Internet);
        assert!(first.next_step().starts_with("Turn off your VPN"));
        // Still there without it.
        r.vpn = Vpn::Off;
        let second = Verdict::of(r).after(&first);
        assert!(second.next_step().starts_with("Pause downloads"));
    }

    #[test]
    fn compares_with_the_check_before() {
        let [good, bad] = [long(180.0, |_| 0.0), bad_wifi()].map(Verdict::of);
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
        assert!(second.why().ends_with("20% now. The cause is unclear."));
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

        // The usual ups and downs are no change.
        let [then, now] = [0.025, 0.017].map(|share| Verdict::of(long(180.0, now_and_then(share))));
        assert_eq!((then.cause, now.cause), (Cause::Unclear, Cause::NoLag));
        assert_eq!(after(&now, &then).why(), now.why());
        assert_eq!(after(&then, &now).why(), then.why());

        // Tweaks may have become unnecessary.
        let mut r = recording(&[]);
        r.settings = SCAN_OFF;
        let tweaked = Verdict::of(r);
        assert!(after(&tweaked, &tweaked)
            .next_step()
            .contains("your tweaks"));
        assert!(!after(&good, &good).next_step().contains("your tweaks"));
    }

    /// Open question 5: where freezes made the rating, the share says little.
    #[test]
    fn compares_freezes_with_the_check_before() {
        let times = [
            4.0, 17.0, 31.0, 38.0, 52.0, 71.0, 80.0, 99.0, 118.0, 131.0, 150.0, 166.0,
        ];
        let check =
            |seconds: f32, count: usize| Verdict::of(long(seconds, frozen(&times[..count], 0.4)));
        let many = check(180.0, 12);
        let why = |now: Verdict| now.after(&many).why();
        assert_eq!(
            why(check(300.0, 0)),
            "Better than before: 12 freezes in 3 minutes then, none in 5 minutes now."
        );
        assert_eq!(
            why(check(120.0, 7)).split('.').next(),
            Some("Much the same as before: 12 freezes in 3 minutes then, 7 in 2 minutes now")
        );
        assert!(many.clone().after(&check(180.0, 1)).why().starts_with(
            "The check before was fine, so this comes and goes. Your Wi-Fi froze 12 times in 3 minutes."
        ));

        // Fix it stopped three scans of a second each. That was 1.7% late.
        let scans = [20.0, 80.0, 140.0];
        let mut r = long(180.0, frozen(&scans, 1.0));
        r.windows_scans = scans.iter().map(|s| s + 1.1).collect();
        let before = Verdict::of(r);
        assert_eq!(before.cause, Cause::Windows);
        let mut r = long(180.0, |_| 0.0);
        r.settings = SCAN_OFF;
        let v = Verdict::of(r.clone()).after(&before);
        assert_eq!(
            v.why(),
            "Better than before, that lag is gone. Nearly every reply came back in time."
        );
        // Nor is it gone if it still freezes that often, for whatever reason.
        let mut other = long(180.0, frozen(&[12.0, 77.0, 131.0], 1.0));
        other.settings = SCAN_OFF;
        let v = Verdict::of(other).after(&before);
        assert_eq!(v.cause, Cause::NoLag);
        assert!(v.why().starts_with("Your Wi-Fi froze 3 times"));
        // Not so fast if someone stopped it early.
        r.cut(65.0);
        r.ended = Ended::Early;
        let v = Verdict::of(r).after(&before);
        assert!(!v.why().contains("gone"), "{}", v.why());
        assert!(v.next_step().starts_with("Check again and let it finish."));
        let mut lucky = check(65.0, 0);
        lucky.seen.ended = Ended::Early;
        assert!(why(lucky).starts_with("Nearly every reply"));
        // The same culprit needs no numbers.
        let again = before.clone().after(&before);
        assert_eq!(
            again.why(),
            format!("Much the same as before. {}", before.why())
        );
    }

    #[test]
    fn freezes_behind_a_lazy_router() {
        // The router is slow to answer now and then, and that is all it is.
        let times = [11.0, 47.0, 83.0, 126.0, 158.0, 201.0, 229.0, 274.0];
        for share in [0.0, 0.01, 0.015] {
            let mut r = long(300.0, frozen(&times, 0.6));
            r.pings = long(300.0, now_and_then(share)).pings;
            let v = Verdict::of(r);
            assert_eq!((v.cause, ratings(&v)[0]), (Cause::Internet, Rating::Good));
            assert!(v.report("").contains("\nFreezes behind the router: 8\n"));
            let [_, internet] = v.graphs();
            assert!(
                times.iter().all(|t| internet[*t as usize].counts),
                "{share}"
            );
        }
        // Three in three minutes are normal, no matter how lazy it is.
        let mut r = long(185.0, frozen(&times[..3], 1.0));
        r.pings = long(185.0, now_and_then(0.01)).pings;
        let v = Verdict::of(r);
        assert_eq!(v.cause, Cause::NoLag);
        assert!(v
            .why()
            .starts_with("The internet behind your router froze 3 times"));
    }

    #[test]
    fn one_list_of_freezes_if_the_router_is_silent() {
        // The nearest server freezes five times, the other only twice.
        let mut r = long(300.0, frozen(&[20.0, 70.0, 111.0, 205.0, 280.0], 1.0));
        r.internet[1] = long(300.0, frozen(&[70.0, 205.0], 1.0)).internet[1].clone();
        for ping in &mut r.pings {
            ping.ms = None;
        }
        let v = Verdict::of(r);
        assert_eq!(
            v.why(),
            "Your router delays or ignores pings, which is no lag by itself. Your connection froze \
             twice in 5 minutes. Up to once a minute is normal."
        );
        assert!(v.report("").contains("\nFreezes: 2\n- 1:10 for "));
    }

    #[test]
    fn report_for_someone_who_helps() {
        let scans = [30.0, 90.0, 150.0];
        let mut r = long(180.0, |at| held_up(&scans, at));
        r.windows_scans = vec![35.2, 95.1, 155.2];
        r.busy = Some(0.42);
        r.traffic = vec![(0.0, [0; 2]), (180.0, [1_240_000, 310_000])];
        r.link_speed = Some([1_201_000_000, 960_700_000]);
        r.pci_express = saving(1);
        let changes = ["Power Saving = Disabled", "Preferred Band = 5 GHz"];
        r.driver.as_mut().unwrap().changes = changes.map(String::from).to_vec();
        let text = Verdict::of(r).report("Some card");
        for part in [
            concat!("Lagnosis ", env!("CARGO_PKG_VERSION"), "\nWindows is the problem\n"),
            "\n- Press Fix it.",
            "\nWi-Fi: Poor, 2 ms, 6% late, 0% lost, 3 freezes\nInternet: Good, 20 ms, ",
            "\nChecked for 3:00\nFreezes on the Wi-Fi: 3\n- 0:30 for 5.0 s, 72% late or lost, \
             Windows scanned\n- 1:30 for ",
            "\nFreezes behind the router: 0\n",
            "\nWi-Fi card: Some card\nDriver: 1.2.3 from 2025-03-07, PCI\\VEN_14C3&DEV_0616\n",
            "\nCard settings not at default: Power Saving = Disabled, Preferred Band = 5 GHz\n",
            "\nRouter: 4500 pings, quick 2 ms, usual 2 ms, slowest 114 ms, ",
            " late (over 25 ms), ",
            "\n1.1.1.1: 900 pings, quick 20 ms, usual 20 ms, ",
            " late (over 50 ms), ",
            "\nScans through Windows: 3, all during a freeze\nNearby networks: visible\nSignal: -60 dBm\n",
            "\nLink speed: 1201 Mbit/s down, 960 Mbit/s up\nChannel: 5200 MHz\n",
            "\nChannel busy: 42%\nRouter uses 802.11k: no\nWi-Fi power saving: 0 of 3, plugged in\n",
            "\nPCI Express power saving: 1 of 2, plugged in\n",
            "\nThis PC's own traffic: 1.2 MB down, 0.3 MB up\n",
            "\nActive tweaks: none",
        ] {
            assert!(text.contains(part), "no {part:?} in:\n{text}");
        }
        let text = Verdict::of(recording(&[])).report("Some card");
        assert!(text.contains("\nCard settings not at default: none\n"));
        // Only the first ones come with details.
        let times: Vec<f32> = (0..40)
            .map(|i| 3.0 + 7.0 * (i as f32 + (i % 3) as f32 / 4.0))
            .collect();
        let mut r = long(300.0, frozen(&times, 0.4));
        r.ended = Ended::Asleep;
        let text = Verdict::of(r).report("Some card");
        assert_eq!(text.matches(" for 0.4 s\n").count(), 20);
        assert!(text.contains("\nFreezes on the Wi-Fi: 40\n"), "{text}");
        let others = text
            .lines()
            .find(|line| line.starts_with("- also at 2:26 (0.4 s), "));
        assert_eq!(others.map(|line| line.matches(" s)").count()), Some(20));
        assert!(text.contains("\nChecked for 5:00, until the PC went to sleep\n"));
        let text = Verdict::of(Recording::default()).report("Some card");
        for part in [
            "\nDriver: unknown\nCard settings not at default: unknown\nRouter: 0 pings, no reply\n",
            "\nNearby networks: unknown\nSignal: unknown\nLink speed: unknown\n",
            "\nChannel: unknown\nChannel busy: unknown\n",
            "\nWi-Fi power saving: unknown\nPCI Express power saving: unknown\n",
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
        assert_eq!(first.page(), None);
        assert!(all(&first).contains("location"));
        let text = first.report("Some card");
        assert!(text.contains("\nNearby networks: hidden, Windows error 5\n"));
        // Any other error may come from autoconfig, so location access may be fine.
        assert!(!all(&check(AUTOCONFIG_OFF, Some(1168))).contains("location"));

        // One thing after the other, without skipping any.
        let second = check(DEFAULTS, Some(ACCESS_DENIED)).after(&first);
        assert_eq!(second.next_step(), LOCATION_FOR_CHANNEL);
        assert_eq!(second.page(), Some(Page::Location));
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
        let scans = [30.0, 90.0, 150.0];
        let mut r = long(180.0, |at| held_up(&scans, at));
        r.windows_scans = vec![35.2, 95.1, 155.2];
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
    fn a_download_is_left_out() {
        // For the second of three minutes this PC downloads, which slows it down.
        let busy = |at: f32| (60.0..120.0).contains(&at);
        let mut r = long(180.0, |at| if busy(at) { 60.0 } else { 0.0 });
        let mut bytes = 0;
        r.traffic = (0..=36)
            .map(|i| 5.0 * i as f32)
            .map(|at| {
                bytes += if busy(at - 2.5) { 40_000_000 } else { 100_000 };
                (at, [bytes, bytes / 50])
            })
            .collect();
        let v = Verdict::of(r.clone());
        assert_eq!((v.cause, ratings(&v)[0]), (Cause::NoLag, Rating::Good));
        assert!(v.why().starts_with("Replies came late while this PC used"));
        let [wifi, _] = v.graphs();
        assert!(wifi[90].height > 1.0 && !wifi[90].counts);
        assert!(v
            .report("")
            .contains("1:00 of it not judged because of that"));

        // Lag in the other two minutes still counts.
        r.pings = bad_wifi().pings;
        r.pings
            .extend(long(180.0, |_| 0.0).pings.split_off(r.pings.len()));
        let v = Verdict::of(r);
        assert_eq!(ratings(&v)[0], Rating::Good, "the internet didn't show it");
    }

    #[test]
    fn at_most_so_many_bars() {
        let bar = |height, counts| Bar { height, counts };
        let mut bars = vec![bar(0.1, true); 300];
        bars[7] = bar(3.0, true);
        bars[8] = bar(f32::INFINITY, false);
        bars[12] = bar(2.0, false);
        let one = |bars: &[Bar]| merged([bars.to_vec(), Vec::new()]);
        let (seconds, [few, none]) = one(&bars);
        assert_eq!((seconds, few.len(), none.len()), (5, BARS, 0));
        assert_eq!(
            few[..4],
            [
                bar(0.1, true),
                bar(3.0, true),
                bar(2.0, false),
                bar(0.1, true)
            ]
        );
        assert_eq!(one(&bars[..60]), (1, [bars[..60].to_vec(), Vec::new()]));
        // Both have the same scale, even if one is a second longer.
        let (seconds, both) = merged([bars[..180].to_vec(), bars[..181].to_vec()]);
        assert_eq!((seconds, both.map(|b| b.len())), (4, [45, 46]));
    }

    #[test]
    fn forgets_what_came_after() {
        let mut r = long(100.0, |_| 0.0);
        r.nearby.as_mut().unwrap().away = vec![10.0, 90.0];
        (r.windows_scans, r.moved) = (vec![20.0, 80.0], vec![70.0]);
        r.traffic = vec![(0.0, [0; 2]), (60.0, [5; 2]), (65.0, [9; 2])];
        r.cut(65.0);
        assert_eq!(r.pings.len(), 1625);
        assert!(r.internet.iter().all(|pings| pings.len() == 325));
        assert_eq!(
            (r.nearby.unwrap().away, r.windows_scans),
            (vec![10.0], vec![20.0])
        );
        assert_eq!((r.moved.len(), r.traffic.len()), (0, 2));

        // Too little is left if the PC slept right away.
        let mut r = long(100.0, |_| 0.0);
        r.ended = Ended::Asleep;
        assert_eq!(r.cut_short(), None);
        assert!(Verdict::of(r.clone()).cut_short().is_some());
        r.cut(30.0);
        assert_eq!(r.cut_short(), Some("Your PC went to sleep."));
        r.ended = Ended::Early;
        assert_eq!(r.cut_short(), None);
    }

    #[test]
    fn shares_are_easy_to_read() {
        let shares = [0.0, 0.0002, 0.0022, 0.01, 0.0994, 0.0996, 0.314, 1.0];
        let words = ["0%", "0.1%", "0.2%", "1%", "9.9%", "10%", "31%", "100%"];
        assert_eq!(shares.map(percent), words);
    }
}
