//! The window and tray icon, in plain Win32: a page each for the lag check, the
//! settings and a few words about the app. The close button only hides the
//! window.

use std::cell::RefCell;
use std::mem::take;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
use std::sync::mpsc::{self, Receiver};
use std::sync::Arc;
use std::thread;
use std::time::{Duration, Instant};

use windows_sys::core::{w, PCWSTR};
use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::Security::{
    GetTokenInformation, TokenElevation, TOKEN_ELEVATION, TOKEN_QUERY,
};
use windows_sys::Win32::System::DataExchange::{
    CloseClipboard, EmptyClipboard, OpenClipboard, SetClipboardData,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::Memory::{GlobalAlloc, GlobalLock, GlobalUnlock, GMEM_MOVEABLE};
use windows_sys::Win32::System::SystemInformation::GetSystemDirectoryW;
use windows_sys::Win32::System::Threading::{
    CreateMutexW, GetCurrentProcess, OpenProcess, OpenProcessToken, WaitForSingleObject,
    PROCESS_SYNCHRONIZE,
};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use lagnosis::engine::{Adapter, Choices, Engine, Error, Link, Report, Tweak};
use lagnosis::lag::{merged, Bar, Cause, Page, Ping, Rating, Recording, Verdict, Vpn, BARS};
use lagnosis::measure;
use lagnosis::settings::{Settings, Store, Theme};
use lagnosis::wlan::Client;

use crate::icon;
use crate::paint::{self, text_of, wide, Emblem, Font, Kind, Look, Row, Style, Tone};
use crate::theme::Palette;

const TITLE: PCWSTR = w!("Lagnosis");
const CLASS: PCWSTR = w!("Lagnosis.Main");
const PAGE_CLASS: PCWSTR = w!("Lagnosis.Page");

/// Less time than this between two clicks is no second decision.
const TOO_SOON: Duration = Duration::from_millis(700);

const WM_TRAY: u32 = WM_APP + 1;
const WM_WLAN: u32 = WM_APP + 2;
const WM_SHOW_YOURSELF: u32 = WM_APP + 3;
const WM_MAKE_WAY: u32 = WM_APP + 4;

/// Catches anything the notifications miss, such as the Wi-Fi service
/// restarting.
const TIMER_REGULAR: usize = 1;
/// Lets a burst of notifications settle into one run.
const TIMER_SETTLE: usize = 2;
/// A second look once a new connection is fully up.
const TIMER_FOLLOW_UP: usize = 3;
/// Shows how far a running lag check has got.
const TIMER_CHECK: usize = 4;
/// Changes "Copied" back into the button's name.
const TIMER_COPIED: usize = 5;
/// Moves the symbol while a check runs.
const TIMER_PULSE: usize = 6;

// Missing from windows-sys: the tray icon was chosen with the keyboard.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

/// The page for the lag check comes first.
const CHECK_PAGE: WPARAM = 0;

/// Any switch or theme. What it says applies at once.
const ID_OPTION: i32 = 101;
const ID_CHECK: i32 = 102;
const ID_COPY: i32 = 103;
const ID_FIX: i32 = 104;
const ID_LINK: i32 = 105;
const ID_QUIT: i32 = 106;
/// Opens the page of Windows that the next step is about.
const ID_OPEN: i32 = 107;
/// Pictures.
const ID_ICON: i32 = 111;
const ID_EMBLEM: i32 = 112;
const ID_PROGRESS: i32 = 113;
const ID_ROW: i32 = 114;
const ID_LEGEND: i32 = 115;
/// Texts. Which `Style` they have comes on top.
const ID_TEXT: i32 = 120;

const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;

// Windows-sys keeps these in otherwise unneeded modules.
const CF_UNICODETEXT: u32 = 13;
const SS_OWNERDRAW: u32 = 0xd;
const SS_NOPREFIX: u32 = 0x80;

// Sizes at 100% scaling.
const WIDTH: i32 = 357;
const MARGIN: i32 = 16;
const CLIENT: (i32, i32) = (WIDTH + 2 * MARGIN, 560);
const TABS: i32 = 36;
/// Where the pages begin. The tabs lie right above.
const TOP: i32 = 4 + TABS;
const BUTTON: i32 = 34;
/// The symbol: alone on a page, and next to a text.
const BIG: i32 = 84;
const SMALL: i32 = 52;

const LINK: &str = "github.com/petchvm/lagnosis";
const ABOUT: &str = concat!(
    "Lagnosis ",
    env!("CARGO_PKG_VERSION"),
    "\n",
    env!("CARGO_PKG_DESCRIPTION"),
    "."
);
const ABOUT_NOTES: &str =
    "Closing the window only hides it. Lagnosis stays next to the clock, and \
     your tweaks stay on until you quit.";
const CREDIT: &str = "Gruvbox colours by morhetz, base16 version by Dawid Kurek.";

const INTRO: &str = "Why does your Wi-Fi lag?\n\
     A few minutes of pings show whether it is your Wi-Fi, your internet or this PC.";
const NOTES: &str = "Pause downloads first. They cause lag themselves.\n\
     Windows may ask for your location. The check looks at nearby networks. Without them it \
     can tell you less.";
const COPY: &str = "C&opy result";
const FIX: &str = "&Fix it";
const QUIT: &str = "&Quit Lagnosis";

const THEMES: [(Theme, &str); 5] = [
    (Theme::MatchWindows, "Match\nWindows"),
    (Theme::Light, "Light"),
    (Theme::Dark, "Dark"),
    (Theme::GruvboxLight, "Gruvbox\nlight"),
    (Theme::GruvboxDark, "Gruvbox\ndark"),
];

/// The tweaks, and what there is to say about them.
const TWEAKS: [(Tweak, &str, &str); 3] = [
    (
        Tweak::BackgroundScan,
        "Stop &background scans",
        "Windows no longer looks for other networks.",
    ),
    (
        Tweak::StreamingMode,
        "&Streaming mode",
        "Worth adding if some lag remains.",
    ),
    (
        Tweak::Autoconfig,
        "Stop &autoconfig",
        "Windows lists no networks at all. Best left off.",
    ),
];
const NEEDS_ADMINISTRATOR: &str = "Needs administrator rights.";
const WAITING: &str = "Waits until Wi-Fi is connected.";
const NOT_SUPPORTED: &str = "Your Wi-Fi card doesn't support this.";
const REFUSED: &str = "Windows refused this.";
const SOMEONE_ELSE: &str = "Another program has turned this on.";

/// The symbol with both halves in step.
const IN_STEP: Emblem = Emblem {
    lag: 0.0,
    tone: Tone::Quick,
};

thread_local! {
    static APP: RefCell<Option<App>> = const { RefCell::new(None) };
}

/// Runs `f` unless the app is already busy further up the stack, which happens
/// when a Win32 call made by `f` sends a message straight back to us.
fn with_app<T>(f: impl FnOnce(&mut App) -> T) -> Option<T> {
    APP.with(|app| app.try_borrow_mut().ok()?.as_mut().map(f))
}

struct App {
    window: HWND,
    tabs: HWND,
    pages: [HWND; 3],
    controls: Controls,
    icons: Icons,
    in_tray: bool,
    /// Set by `shut_down`: a refresh still queued must not undo the clean-up.
    closing: bool,

    store: Store,
    settings: Settings,
    exe: PathBuf,
    starts_with_windows: bool,

    elevated: bool,
    engine: Engine,
    client: Option<Client>,
    reports: Vec<Report>,
    autoconfig_left_off: bool,

    /// How much bigger than usual everything is, because text is, or how much
    /// smaller, because the screen is.
    zoom: f32,
    view: View,
    emblem: Emblem,
    graphs: Graphs,
    /// A running lag check. It stops once this is gone.
    check: Option<Check>,
    /// The last one that finished, and the adapter it was about.
    last: Option<(Adapter, Verdict)>,
    /// How a check ended that nobody has seen yet.
    news: Option<News>,
    /// When the last one ended.
    ended: Option<Instant>,
    /// The last control that had the keyboard focus.
    focus: HWND,
}

struct News {
    headline: String,
    /// Whether a notification has said so.
    told: bool,
}

/// What the page for the lag check shows.
#[derive(Clone, Copy, PartialEq)]
enum View {
    /// What the check is about.
    Start,
    /// Why it can't run.
    Message,
    /// A running check with its graphs.
    Running,
    Result,
    /// What came of "Fix it", above the graphs from before.
    Fixed,
}

impl View {
    fn is_after_a_check(self) -> bool {
        matches!(self, View::Result | View::Fixed)
    }

    fn has_graphs(self) -> bool {
        self == View::Running || self.is_after_a_check()
    }
}

struct Check {
    adapter: Adapter,
    since: Instant,
    progress: Receiver<Progress>,
    /// Only the pings so far.
    seen: Recording,
    /// Whether that is enough for a result.
    has_result: bool,
    /// Set when someone doesn't want to wait for more.
    stopped: Arc<AtomicBool>,
}

impl Check {
    /// How many seconds have passed.
    fn passed(&self) -> f32 {
        self.seen.pings.last().map_or(0.0, |ping| ping.at)
    }

    /// What there is to say while it runs.
    fn story(&self, so_far: &Verdict) -> String {
        const HINT: &str = "You can hide this window and use your PC, just not for downloads.";

        if self.stopped.load(Relaxed) {
            return "One moment\nThe last replies are coming in.".into();
        }
        if !self.has_result {
            return format!("Checking\nThis takes 1 to 5 minutes. {HINT}");
        }
        let left = match (measure::LONGEST.as_secs_f32() - self.passed()) / 60.0 {
            minutes if minutes > 1.0 => format!("{} minutes", minutes.ceil()),
            _ => "a minute".into(),
        };
        format!("{}\nUp to {left} left. {HINT}", so_far.so_far())
    }
}

enum Progress {
    Vpn(Vpn),
    Ping(usize, Ping),
    HasResult,
    Done(Result<Box<Recording>, Error>),
}

struct Controls {
    icon: HWND,
    welcome: HWND,
    notes: HWND,
    emblem: HWND,
    story: HWND,
    progress: HWND,
    open: HWND,
    next: HWND,
    rows: [HWND; 2],
    legend: HWND,
    fix: HWND,
    check: HWND,
    copy: HWND,

    titles: [HWND; 3],
    themes: [HWND; 5],
    tweaks: [HWND; 3],
    with_windows: HWND,
    minimized: HWND,
    status: HWND,

    about_icon: HWND,
    about: HWND,
    link: HWND,
    quit: HWND,
    about_notes: HWND,
    credit: HWND,
}

#[derive(Default)]
struct Icons {
    small: Icon,
    big: Icon,
}

/// An icon we created and must destroy.
struct Icon(HICON);

impl Default for Icon {
    fn default() -> Self {
        Icon(null_mut())
    }
}

impl Icon {
    fn new(size: i32) -> Self {
        let bits = icon::dib(size as usize);
        // SAFETY: `bits` is a complete icon image of the stated length.
        Icon(unsafe {
            CreateIconFromResourceEx(bits.as_ptr(), bits.len() as u32, 1, 0x30000, size, size, 0)
        })
    }
}

impl Drop for Icon {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: created by us and destroyed only here.
            unsafe { DestroyIcon(self.0) };
        }
    }
}

pub fn run() {
    // SAFETY: ordinary single-threaded Win32 start-up; every string is a
    // NUL-terminated literal and every structure is fully initialised.
    unsafe {
        let mutex = CreateMutexW(null(), 0, w!("Local\\Lagnosis"));
        let error = GetLastError();
        // Access denied: the running copy is elevated and this one is not.
        let running =
            error == ERROR_ALREADY_EXISTS || (mutex.is_null() && error == ERROR_ACCESS_DENIED);
        if running && !(is_elevated() && take_over()) {
            let other = FindWindowW(CLASS, null());
            let mut process = 0;
            GetWindowThreadProcessId(other, &mut process);
            AllowSetForegroundWindow(process);
            PostMessageW(other, WM_SHOW_YOURSELF, 0, 0);
            return;
        }

        InitCommonControlsEx(&INITCOMMONCONTROLSEX {
            dwSize: size_of::<INITCOMMONCONTROLSEX>() as u32,
            dwICC: ICC_TAB_CLASSES | ICC_STANDARD_CLASSES,
        });
        register_class(CLASS, Some(main_proc));
        register_class(PAGE_CLASS, Some(page_proc));

        let app = App::new();
        let (window, minimized) = (app.window, app.settings.start_minimized);
        APP.with(|slot| *slot.borrow_mut() = Some(app));
        with_app(App::start);
        // Without a tray icon a hidden window could never be reached.
        if !minimized || running || with_app(|a| a.in_tray) != Some(true) {
            show(window);
        }

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            keep_focus(window);
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        APP.with(|slot| slot.borrow_mut().take());
    }
}

/// Moves the keyboard focus to a control if none has it, or one that is hidden
/// or greyed out. Without one, neither Tab nor the shortcuts do anything.
unsafe fn keep_focus(window: HWND) {
    let usable = |control: HWND| {
        // The tabs are the only control outside the pages.
        let page = GetParent(control) == window
            && GetWindowLongPtrW(control, GWL_STYLE) as u32 & WS_TABSTOP == 0;
        IsChild(window, control) != 0 // not for one that is gone
            && !page
            && IsWindowVisible(control) != 0
            && IsWindowEnabled(control) != 0
    };
    let shown = IsWindowVisible(window) != 0 && IsIconic(window) == 0;
    if GetActiveWindow() != window || !shown {
        return;
    }
    let focus = GetFocus();
    if usable(focus) {
        with_app(|a| a.focus = focus);
        return;
    }
    // Where it was before someone switched to another window.
    let found = with_app(|a| if usable(a.focus) { a.focus } else { a.tabs });
    if let Some(control) = found {
        SetFocus(control);
    }
}

/// Asks the running copy to quit if it isn't elevated, because it can't do
/// everything that this one can. Returns whether it did.
unsafe fn take_over() -> bool {
    let other = FindWindowW(CLASS, null());
    let mut process = 0;
    GetWindowThreadProcessId(other, &mut process);
    let process = OpenProcess(PROCESS_SYNCHRONIZE, 0, process);
    if process.is_null() {
        return false;
    }
    let mut agreed = 0;
    let patience = SMTO_ABORTIFHUNG;
    SendMessageTimeoutW(other, WM_MAKE_WAY, 0, 0, patience, 2000, &mut agreed);
    let gone = agreed == 1 && WaitForSingleObject(process, 5000) == WAIT_OBJECT_0;
    CloseHandle(process);
    gone
}

unsafe fn register_class(name: PCWSTR, proc: WNDPROC) {
    let mut class: WNDCLASSW = std::mem::zeroed();
    class.lpfnWndProc = proc;
    class.hInstance = GetModuleHandleW(null());
    class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    class.lpszClassName = name;
    RegisterClassW(&class);
}

unsafe fn show(window: HWND) {
    // Before the window comes to the front, because that ends the news.
    with_app(|app| {
        if app.news.is_some() {
            app.turn_to_check();
        }
    });
    ShowWindow(window, SW_SHOWNORMAL);
    with_app(App::refit);
    SetForegroundWindow(window);
    with_app(App::forget_news);
}

unsafe extern "system" fn main_proc(
    window: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_WLAN => {
            SetTimer(window, TIMER_SETTLE, 300, None);
            SetTimer(window, TIMER_FOLLOW_UP, 3000, None);
        }
        WM_POWERBROADCAST => {
            if wparam as u32 == PBT_APMRESUMEAUTOMATIC {
                SetTimer(window, TIMER_FOLLOW_UP, 3000, None);
            }
            return 1;
        }
        WM_TIMER if wparam == TIMER_CHECK => {
            with_app(App::follow_check);
        }
        WM_TIMER if wparam == TIMER_PULSE => {
            with_app(App::pulse);
        }
        WM_TIMER if wparam == TIMER_COPIED => {
            KillTimer(window, wparam);
            with_app(|a| set_text(a.controls.copy, COPY));
        }
        WM_TIMER => {
            if wparam != TIMER_REGULAR {
                KillTimer(window, wparam);
            }
            with_app(App::sync);
        }
        WM_NOTIFY => {
            if (*(lparam as *const NMHDR)).code == TCN_SELCHANGE {
                with_app(App::show_selected_page);
            }
        }
        WM_COMMAND => {
            let (id, event) = ((wparam & 0xffff) as i32, (wparam >> 16) as u32);
            match id {
                _ if event != BN_CLICKED => {}
                ID_OPTION => tell_if_unsaved(window, with_app(App::save)),
                ID_CHECK => {
                    with_app(App::start_or_stop_check);
                }
                ID_COPY => {
                    with_app(App::copy_result);
                }
                ID_FIX => tell_if_unsaved(window, with_app(App::fix)),
                ID_OPEN => {
                    if let Some(page) = with_app(|a| a.page()).flatten() {
                        open(window, page);
                    }
                }
                ID_LINK => {
                    let page = wide(&format!("https://{LINK}"));
                    let (verb, none) = (w!("open"), null());
                    ShellExecuteW(window, verb, page.as_ptr(), none, none, SW_SHOWNORMAL);
                }
                ID_QUIT => quit(window),
                _ => {}
            }
        }
        WM_ERASEBKGND => {
            erase(window, wparam as HDC);
            return 1;
        }
        WM_SETTINGCHANGE | WM_SYSCOLORCHANGE | WM_THEMECHANGED => {
            with_app(|a| {
                a.dress(false);
                a.refit();
            });
            return DefWindowProcW(window, message, wparam, lparam);
        }
        WM_ACTIVATE => {
            if wparam as u32 & 0xffff == WA_INACTIVE {
                return DefWindowProcW(window, message, wparam, lparam);
            }
            // The tray icon's menu activates the window even while it is hidden.
            if IsWindowVisible(window) != 0 {
                with_app(App::forget_news);
            }
            with_app(App::look_up_startup);
            // Windows gives the keyboard focus to the window itself.
            let result = DefWindowProcW(window, message, wparam, lparam);
            keep_focus(window);
            return result;
        }
        WM_TRAY => match lparam as u32 & 0xffff {
            NIN_SELECT | NIN_KEYSELECT => show(window),
            NIN_BALLOONUSERCLICK => {
                with_app(App::turn_to_check); // whether that is news or not
                show(window);
            }
            WM_CONTEXTMENU => tray_menu(
                window,
                (wparam & 0xffff) as i16 as i32,
                (wparam >> 16 & 0xffff) as i16 as i32,
            ),
            _ => {}
        },
        WM_SHOW_YOURSELF => show(window),
        WM_MAKE_WAY => {
            let agreed = with_app(|a| !a.elevated) == Some(true);
            if agreed {
                PostMessageW(window, WM_COMMAND, ID_QUIT as WPARAM, 0); // answers first
            }
            return agreed.into();
        }
        WM_CLOSE => {
            if with_app(|a| a.in_tray) == Some(true) {
                ShowWindow(window, SW_HIDE);
            } else {
                quit(window);
            }
        }
        WM_ENDSESSION => {
            if wparam != 0 {
                with_app(App::shut_down);
            }
        }
        WM_DISPLAYCHANGE | WM_EXITSIZEMOVE => {
            with_app(App::refit);
            return DefWindowProcW(window, message, wparam, lparam);
        }
        WM_DPICHANGED => {
            let suggested = *(lparam as *const RECT);
            with_app(|a| {
                let monitor = MonitorFromRect(&suggested, MONITOR_DEFAULTTONEAREST);
                let (_, (w, h)) = a.fit(monitor);
                let flags = SWP_NOZORDER | SWP_NOACTIVATE;
                SetWindowPos(
                    window,
                    null_mut(),
                    suggested.left,
                    suggested.top,
                    w,
                    h,
                    flags,
                );
                a.lay_out();
            });
        }
        WM_DESTROY => PostQuitMessage(0),
        _ if message == taskbar_created() => {
            // Explorer restarted and forgot every tray icon. Windows also says
            // so after a change of scaling, but then our icon is still there.
            with_app(|a| {
                a.in_tray = false;
                a.update_tray();
            });
        }
        _ => return DefWindowProcW(window, message, wparam, lparam),
    }
    0
}

unsafe fn tell_if_unsaved(window: HWND, outcome: Option<Result<(), Error>>) {
    if let Some(Err(e)) = outcome {
        let text = wide(&format!("Your settings could not be saved.\n\n{e}"));
        MessageBoxW(window, text.as_ptr(), TITLE, MB_ICONERROR);
    }
}

unsafe fn open(window: HWND, page: Page) {
    let mut folder = [0; MAX_PATH as usize];
    GetSystemDirectoryW(folder.as_mut_ptr(), MAX_PATH);
    let (file, details) = match page {
        Page::Location => ("ms-settings:privacy-location".into(), null()),
        // The advanced settings of the current power plan. With the full path,
        // no other file of that name can get in between.
        Page::PowerOptions => {
            let length = folder.iter().position(|&c| c == 0).unwrap_or(0);
            let folder = String::from_utf16_lossy(&folder[..length]);
            (format!(r"{folder}\control.exe"), w!("powercfg.cpl,,3"))
        }
    };
    let (verb, file) = (w!("open"), wide(&file));
    ShellExecuteW(
        window,
        verb,
        file.as_ptr(),
        details,
        folder.as_ptr(),
        SW_SHOWNORMAL,
    );
}

unsafe fn erase(window: HWND, dc: HDC) {
    let mut area: RECT = std::mem::zeroed();
    GetClientRect(window, &mut area);
    paint::fill(dc, &area, Look::get().palette.back);
}

/// Hosts one page's controls: passes their messages on and paints them.
unsafe extern "system" fn page_proc(
    page: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND => SendMessageW(GetParent(page), message, wparam, lparam),
        WM_ERASEBKGND => {
            erase(page, wparam as HDC);
            1
        }
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetDCBrushColor(wparam as HDC, Look::get().palette.back);
            GetStockObject(DC_BRUSH) as LRESULT
        }
        WM_NOTIFY if (*(lparam as *const NMHDR)).code == NM_CUSTOMDRAW => {
            paint::button(&*(lparam as *const NMCUSTOMDRAW))
        }
        WM_DRAWITEM => {
            let item = &*(lparam as *const DRAWITEMSTRUCT);
            let (dc, area, id) = (item.hDC, &item.rcItem, item.CtlID as i32);
            match Style::ALL.get((id - ID_TEXT) as usize) {
                Some(style) => style.paint(dc, area, &text_of(item.hwndItem)),
                None if id == ID_ICON => paint::app_icon(dc, area),
                None if id == ID_LEGEND => paint::legend(dc, area, &text_of(item.hwndItem)),
                None => {
                    with_app(|a| a.draw(item));
                }
            }
            1
        }
        WM_SETCURSOR if GetDlgCtrlID(wparam as HWND) == ID_LINK => {
            SetCursor(LoadCursorW(null_mut(), IDC_HAND));
            1
        }
        _ => DefWindowProcW(page, message, wparam, lparam),
    }
}

fn taskbar_created() -> u32 {
    thread_local!(static ID: u32 =
        // SAFETY: registers or looks up a system-wide message name.
        unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    ID.with(|id| *id)
}

unsafe fn tray_menu(window: HWND, x: i32, y: i32) {
    let menu = CreatePopupMenu();
    AppendMenuW(menu, MF_STRING, MENU_OPEN, w!("&Open"));
    AppendMenuW(menu, MF_SEPARATOR, 0, null());
    AppendMenuW(menu, MF_STRING, MENU_QUIT, w!("&Quit"));
    SetMenuDefaultItem(menu, MENU_OPEN as u32, 0);
    SetForegroundWindow(window); // or the menu won't close on an outside click
    let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
    let picked = TrackPopupMenuEx(menu, flags, x, y, window, null());
    DestroyMenu(menu);
    match picked as usize {
        MENU_OPEN => show(window),
        MENU_QUIT => quit(window),
        _ => {}
    }
}

unsafe fn quit(window: HWND) {
    with_app(App::shut_down);
    DestroyWindow(window);
}

impl App {
    unsafe fn new() -> Self {
        let instance = GetModuleHandleW(null());
        let window = CreateWindowExW(
            0,
            CLASS,
            TITLE,
            WS_CAPTION | WS_SYSMENU | WS_CLIPCHILDREN,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            CLIENT.0,
            CLIENT.1,
            null_mut(),
            null_mut(),
            instance,
            null(),
        );
        // Let a non-elevated Explorer or second copy reach us when elevated.
        for message in [WM_SHOW_YOURSELF, taskbar_created()] {
            ChangeWindowMessageFilterEx(window, message, MSGFLT_ALLOW, null_mut());
        }

        let child = |parent: HWND, class: PCWSTR, text: &str, style: u32, id: i32| {
            CreateWindowExW(
                0,
                class,
                wide(text).as_ptr(),
                WS_CHILD | style,
                0,
                0,
                0,
                0,
                parent,
                id as usize as HMENU,
                instance,
                null(),
            )
        };

        let style = WS_VISIBLE | WS_TABSTOP | TCS_FIXEDWIDTH;
        let tabs = child(window, w!("SysTabControl32"), "", style, 0);
        paint::paint_tabs(tabs);
        let names = ["Check", "Settings", "About"];
        for (i, name) in names.iter().enumerate() {
            let mut text = wide(name);
            let mut item: TCITEMW = std::mem::zeroed();
            item.mask = TCIF_TEXT;
            item.pszText = text.as_mut_ptr();
            SendMessageW(tabs, TCM_INSERTITEMW, i, &raw const item as LPARAM);
        }
        let pages = names.map(|_| {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                PAGE_CLASS,
                null(),
                WS_CHILD | WS_CLIPSIBLINGS | WS_CLIPCHILDREN,
                0,
                0,
                0,
                0,
                window,
                null_mut(),
                instance,
                null(),
            )
        });

        let [check, settings, about] = pages;
        // Lies below the buttons on it.
        let owner_drawn = WS_VISIBLE | WS_CLIPSIBLINGS | SS_NOPREFIX | SS_OWNERDRAW;
        let drawn = |page, text, id| {
            let control = child(page, w!("STATIC"), text, owner_drawn, id);
            paint::keep_calm(control);
            control
        };
        let picture = |page, id| drawn(page, "", id);
        let text = |page, text, style: Style| drawn(page, text, ID_TEXT + style as i32);
        let button = |page, text, id| child(page, w!("BUTTON"), text, WS_TABSTOP, id);
        let option = |text: &str, style: i32| {
            let style = style as u32 | WS_VISIBLE | WS_TABSTOP;
            child(settings, w!("BUTTON"), text, style, ID_OPTION)
        };
        // Each of these begins a group, within which the arrow keys work.
        let switch = |text: &str| option(text, BS_AUTOCHECKBOX | WS_GROUP as i32);
        // In the order in which the Tab key and screen readers visit them.
        let controls = Controls {
            icon: picture(check, ID_ICON),
            emblem: picture(check, ID_EMBLEM),
            welcome: text(check, "", Style::Welcome),
            story: text(check, "", Style::Story),
            progress: picture(check, ID_PROGRESS),
            open: button(check, "", ID_OPEN),
            next: text(check, "", Style::Next),
            rows: [ID_ROW; 2].map(|id| picture(check, id)),
            legend: picture(check, ID_LEGEND),
            fix: button(check, FIX, ID_FIX),
            check: button(check, "", ID_CHECK),
            copy: button(check, COPY, ID_COPY),
            notes: text(check, NOTES, Style::Notes),

            titles: ["Theme", "Tweaks\nonly while Lagnosis runs", "Startup"]
                .map(|title| text(settings, title, Style::Title)),
            themes: THEMES.map(|(theme, name)| {
                let first = if theme == Theme::ALL[0] {
                    WS_GROUP as i32
                } else {
                    0
                };
                let button = option(name, BS_AUTORADIOBUTTON | first);
                paint::set_number(button, theme as isize);
                button
            }),
            tweaks: TWEAKS.map(|(_, name, about)| switch(&format!("{name}\n{about}"))),
            with_windows: switch("Start with &Windows"),
            minimized: switch("Start &hidden next to the clock"),
            status: text(settings, "", Style::Status),

            about_icon: picture(about, ID_ICON),
            about: text(about, ABOUT, Style::Welcome),
            link: button(about, LINK, ID_LINK),
            quit: button(about, QUIT, ID_QUIT),
            about_notes: text(about, ABOUT_NOTES, Style::Notes),
            credit: text(about, CREDIT, Style::Credit),
        };
        for (button, kind) in [
            (controls.fix, Kind::Main),
            (controls.open, Kind::OnNext),
            (controls.link, Kind::Link),
            (controls.quit, Kind::OnCard),
        ] {
            paint::set_number(button, kind as isize);
        }
        for button in [controls.link, controls.quit] {
            ShowWindow(button, SW_SHOWNA);
        }

        let store = Store::default();
        let exe = std::env::current_exe().unwrap_or_default();
        let elevated = is_elevated();
        App {
            window,
            tabs,
            pages,
            controls,
            icons: Icons::default(),
            in_tray: false,
            closing: false,
            settings: store.load(),
            starts_with_windows: store.starts_with_windows(&exe),
            autoconfig_left_off: store.autoconfig_left_off(),
            store,
            exe,
            elevated,
            engine: Engine::new(elevated),
            client: None,
            reports: Vec::new(),
            zoom: 1.0,
            view: View::Start,
            emblem: IN_STEP,
            graphs: Graphs::default(),
            check: None,
            last: None,
            news: None,
            ended: None,
            focus: null_mut(),
        }
    }

    fn start(&mut self) {
        // SAFETY: all handles were created in `new` on this thread.
        unsafe {
            let (work, (w, h)) = self.fit(MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST));
            let x = (work.left + work.right - w) / 2;
            let y = (work.top + work.bottom - h) / 2;
            SetWindowPos(self.window, null_mut(), x, y, w, h, SWP_NOZORDER);
            // Shortcuts and focus only show once someone presses Alt or Tab,
            // unless Windows is set to always show them.
            let mut always = 0;
            SystemParametersInfoW(SPI_GETKEYBOARDCUES, 0, (&raw mut always).cast(), 0);
            if always == 0 {
                let hide = UIS_SET | (UISF_HIDEACCEL | UISF_HIDEFOCUS) << 16;
                SendMessageW(self.window, WM_CHANGEUISTATE, hide as WPARAM, 0);
            }
        }
        self.dress(true);
        self.lay_out();
        self.fill_in_settings();
        self.show(View::Start, INTRO, "");
        self.show_selected_page();
        self.sync();
        // SAFETY: valid window owned by this thread.
        unsafe { SetTimer(self.window, TIMER_REGULAR, 30_000, None) };
    }

    /// Zooms so that the window suits the size of Windows' texts and fits the
    /// monitor. Returns the monitor's free area and how big the window has to be.
    fn fit(&mut self, monitor: HMONITOR) -> (RECT, (i32, i32)) {
        // SAFETY: all handles were created in `new` on this thread, and the
        // size of the structure is passed along with it.
        unsafe {
            let mut about: MONITORINFO = std::mem::zeroed();
            about.cbSize = size_of::<MONITORINFO>() as u32;
            GetMonitorInfoW(monitor, &mut about);
            let work = about.rcWork;

            let dpi = GetDpiForWindow(self.window);
            let mut frame: RECT = std::mem::zeroed();
            let style = GetWindowLongW(self.window, GWL_STYLE) as u32;
            AdjustWindowRectExForDpi(&mut frame, style, 0, 0, dpi);
            let (frame_w, frame_h) = (frame.right - frame.left, frame.bottom - frame.top);

            let room = (work.bottom - work.top - frame_h) as f32;
            let fits = room / (CLIENT.1 as f32 * dpi as f32 / 96.0);
            self.zoom = paint::text_size().min(fits).max(0.7);
            let mut look = Look::get();
            look.dpi = self.dpi();
            let size = (
                look.scale(CLIENT.0) + frame_w,
                look.scale(CLIENT.1) + frame_h,
            );
            (work, size)
        }
    }

    /// Fits the window again if its monitor or the size of Windows' texts is
    /// another one now.
    fn refit(&mut self) {
        // SAFETY: valid window owned by this thread, and valid out-pointers.
        unsafe {
            if IsIconic(self.window) != 0 {
                return;
            }
            let gone = MonitorFromWindow(self.window, MONITOR_DEFAULTTONULL).is_null();
            let (work, (w, h)) = self.fit(MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST));
            let mut now: RECT = std::mem::zeroed();
            GetWindowRect(self.window, &mut now);
            if !gone && (now.right - now.left, now.bottom - now.top) == (w, h) {
                return;
            }
            let x = now.left.min(work.right - w).max(work.left);
            let y = now.top.min(work.bottom - h).max(work.top);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(self.window, null_mut(), x, y, w, h, flags);
            self.lay_out();
        }
    }

    /// The scaling of what the window shows.
    fn dpi(&self) -> u32 {
        // SAFETY: valid window owned by this thread.
        (unsafe { GetDpiForWindow(self.window) } as f32 * self.zoom).round() as u32
    }

    /// Puts on the colours that the settings and Windows ask for.
    fn dress(&self, always: bool) {
        let mut look = Look::get();
        let palette = Palette::of(self.settings.theme);
        if always || palette != look.palette {
            look.palette = palette;
            look.set();
            palette.dress(self.window);
            let everything = RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN;
            // SAFETY: valid window owned by this thread.
            unsafe { RedrawWindow(self.window, null(), null_mut(), everything) };
        }
    }

    /// Positions everything for the window's current scaling.
    fn lay_out(&mut self) {
        let old = Look::get();
        let mut look = old;
        look.dpi = self.dpi();
        look.load_fonts();
        look.set();
        let s = |n| look.scale(n);
        // SAFETY: only looks up a size.
        let size = |which| unsafe { GetSystemMetricsForDpi(which, GetDpiForWindow(self.window)) };
        let new_icons = Icons {
            small: Icon::new(size(SM_CXSMICON)),
            big: Icon::new(size(SM_CXICON)),
        };
        let old_icons = std::mem::replace(&mut self.icons, new_icons);

        let c = &self.controls;
        // SAFETY: all handles were created in `new` on this thread, and
        // replaced fonts and icons are released only once nothing uses them.
        unsafe {
            for (which, icon) in [(ICON_SMALL, &self.icons.small), (ICON_BIG, &self.icons.big)] {
                SendMessageW(self.window, WM_SETICON, which as WPARAM, icon.0 as LPARAM);
            }
            let place = |control, x, y, w, h| {
                MoveWindow(control, s(x), s(y), s(w), s(h), 1);
            };

            // What the control itself keeps free around its tabs.
            let tab = ((s(WIDTH) - 4) / 3, s(TABS) - 4);
            let sizes = (tab.1 << 16 | tab.0) as LPARAM;
            SendMessageW(self.tabs, TCM_SETITEMSIZE, 0, sizes);
            place(self.tabs, MARGIN, TOP - TABS, WIDTH, TABS);
            for page in self.pages {
                place(page, 0, TOP, CLIENT.0, CLIENT.1 - TOP);
            }

            let mut y = 14;
            let [theme, tweaks, startup] = c.titles;
            place(theme, MARGIN, y, WIDTH, 18);
            y += 24 - paint::RING;
            let (preview, height) = (70, 85);
            let between = WIDTH + 2 * paint::RING - preview;
            for (i, button) in c.themes.into_iter().enumerate() {
                let x = MARGIN - paint::RING + between * i as i32 / (c.themes.len() as i32 - 1);
                place(button, x, y, preview, height);
            }
            y += height + 10;
            for (title, switches, height) in [
                (tweaks, &c.tweaks[..], 52),
                (startup, &[c.with_windows, c.minimized], 40),
            ] {
                place(title, MARGIN, y, WIDTH, 18);
                y += 24;
                for switch in switches {
                    place(*switch, MARGIN, y, WIDTH, height);
                    y += height + 4;
                }
                y += 11;
            }
            place(c.status, MARGIN, y - 2, WIDTH, 34);
        }
        self.lay_out_check();
        self.lay_out_about();
        self.update_tray();
        // Windows may have moved parts of the old picture along.
        let everything = RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN;
        // SAFETY: valid window owned by this thread.
        unsafe { RedrawWindow(self.window, null(), null_mut(), everything) };
        old.delete_fonts();
        drop(old_icons);
    }

    /// Positions what the lag check has to say, depending on how much that is.
    fn lay_out_check(&self) {
        let look = Look::get();
        let s = |n| look.scale(n);
        let c = &self.controls;
        let (left, width, bottom) = (s(MARGIN), s(WIDTH), s(CLIENT.1 - TOP - MARGIN));
        let result = self.view.is_after_a_check();
        let fixable =
            self.view == View::Result && self.last.as_ref().is_some_and(|(_, v)| v.fixable());
        let opens = self.page().is_some();
        // SAFETY: handles from `new`.
        unsafe {
            let show = |control, on| {
                ShowWindow(control, if on { SW_SHOWNA } else { SW_HIDE });
            };
            let place = |control, x, y, w, h| {
                MoveWindow(control, x, y, w, h, 1);
            };
            let wide = |button| paint::text_width(&text_of(button), Font::Bold);

            show(c.icon, self.view == View::Start);
            show(c.emblem, self.view != View::Start);
            show(c.notes, self.view == View::Start);
            show(c.progress, self.view == View::Running);
            show(c.next, result && GetWindowTextLengthW(c.next) > 0);
            show(c.open, opens);
            show(c.fix, fixable);
            show(c.check, true);
            show(c.copy, result);
            let main = !fixable && self.view != View::Running;
            let kind = if main { Kind::Main } else { Kind::Normal };
            paint::set_number(c.check, kind as isize);

            let with_graphs = result || self.view == View::Running;
            show(c.welcome, !with_graphs);
            for control in [c.story, c.rows[0], c.rows[1], c.legend] {
                show(control, with_graphs);
            }
            if !with_graphs {
                let centred = |control, y, w, h| place(control, (s(CLIENT.0) - w) / 2, y, w, h);
                centred(c.icon, s(44), s(BIG), s(BIG));
                centred(c.emblem, s(44), s(BIG), s(BIG));
                let (y, room) = (s(44 + BIG + 18), s(300));
                let height = Style::Welcome.height(&text_of(c.welcome), room);
                centred(c.welcome, y, room, height);
                centred(c.check, y + height + s(20), wide(c.check) + s(68), s(40));
                let height = Style::Notes.height(NOTES, width);
                place(c.notes, left, bottom - height, width, height);
                return;
            }

            let mut y = s(MARGIN);
            place(c.emblem, left, y, s(SMALL), s(SMALL));
            let (x, room) = (left + s(SMALL + 14), width - s(SMALL + 14));
            let height = Style::Story.height(&text_of(c.story), room);
            place(c.story, x, y, room, height);
            y += height.max(s(SMALL)) + s(14);
            if !result {
                place(c.progress, left, y, width, s(4));
                y += s(14);
            } else if GetWindowTextLengthW(c.next) > 0 {
                let mut height = Style::Next.height(&text_of(c.next), width);
                if opens {
                    let x = left + s(paint::PADDING);
                    place(c.open, x, y + height, wide(c.open) + s(28), s(30));
                    height += s(30 + 12);
                }
                place(c.next, left, y, width, height);
                y += height + s(10);
            }
            // The more text there is, the less room the graphs get.
            let buttons = bottom - s(BUTTON);
            let room = buttons - y - s(10 + 8 + 16 + 14);
            let row = (room / 2).min(s(paint::ROW + 84));
            for control in [c.rows[0], c.rows[1], c.legend] {
                show(control, row >= s(36)); // or they would cover the buttons
            }
            for control in c.rows {
                place(control, left, y, width, row);
                y += row + s(10);
            }
            place(c.legend, left, y - s(2), width, s(16));

            let mut x = left;
            for (button, shown) in [(c.fix, fixable), (c.check, true), (c.copy, result)] {
                if shown {
                    let width = wide(button) + s(36);
                    place(button, x, buttons, width, s(BUTTON));
                    x += width + s(8);
                }
            }
        }
    }

    fn lay_out_about(&self) {
        let look = Look::get();
        let s = |n| look.scale(n);
        let c = &self.controls;
        let (left, width) = (s(MARGIN), s(WIDTH));
        // SAFETY: handles from `new`.
        unsafe {
            let place = |control, x, y, w, h| {
                MoveWindow(control, x, y, w, h, 1);
            };
            let centred = |control, y, w, h| place(control, (s(CLIENT.0) - w) / 2, y, w, h);
            centred(c.about_icon, s(44), s(BIG), s(BIG));
            let y = s(44 + BIG + 18);
            let height = Style::Welcome.height(ABOUT, width);
            centred(c.about, y, width, height);
            let wide = paint::text_width(LINK, Font::Normal) + s(8);
            centred(c.link, y + height + s(2), wide, s(24));

            let mut bottom = s(CLIENT.1 - TOP - MARGIN) - s(14);
            place(c.credit, left, bottom, width, s(14));
            bottom -= s(10);
            let height = Style::Notes.height(ABOUT_NOTES, width) + s(10 + BUTTON);
            place(c.about_notes, left, bottom - height, width, height);
            let wide = paint::text_width(QUIT, Font::Bold) + s(36);
            let (x, y) = (left + s(paint::PADDING), bottom - s(12 + BUTTON));
            place(c.quit, x, y, wide, s(BUTTON));
        }
    }

    fn show_selected_page(&mut self) {
        // SAFETY: handles from `new`.
        unsafe {
            let current = SendMessageW(self.tabs, TCM_GETCURSEL, 0, 0) as usize;
            for (i, page) in self.pages.into_iter().enumerate() {
                ShowWindow(page, if i == current { SW_SHOWNA } else { SW_HIDE });
            }
            InvalidateRect(self.tabs, null(), 0);
        }
    }

    /// Turns to the page with the result, whichever one was open.
    fn turn_to_check(&mut self) {
        // SAFETY: handle from `new`. The control doesn't notify us of this.
        unsafe { SendMessageW(self.tabs, TCM_SETCURSEL, CHECK_PAGE, 0) };
        self.show_selected_page();
    }

    // --- Wi-Fi ---

    /// Applies the saved choices and shows where things stand.
    fn sync(&mut self) {
        if self.closing {
            return;
        }
        let status = match self.try_sync() {
            Ok(()) => self.status_line(),
            Err(e) => {
                self.client = None; // reopened on the next run
                self.engine.session_lost();
                self.reports.clear();
                let code = e.code;
                format!("The Windows Wi-Fi service is not available (error {code}).")
            }
        };
        set_text(self.controls.status, &status);
        for ((tweak, name, _), switch) in TWEAKS.into_iter().zip(self.controls.tweaks) {
            set_text(switch, &format!("{name}\n{}", self.about_tweak(tweak)));
        }
        self.update_tray();
    }

    fn try_sync(&mut self) -> Result<(), Error> {
        let client = match self.client.take() {
            Some(client) => client,
            None => {
                let client = Client::open()?;
                client.notify(self.window as isize, WM_WLAN)?;
                if self.autoconfig_left_off {
                    self.engine.adopt_autoconfig();
                }
                client
            }
        };
        let choices = self.settings.choices;
        if choices.disable_autoconfig {
            self.mark_autoconfig(true); // before the fact, in case we crash
        }
        let result = self.engine.apply(&client, &choices);
        self.client = Some(client);
        self.reports = result?;
        self.mark_autoconfig(self.engine.holds_autoconfig());
        Ok(())
    }

    /// Only an elevated run can change autoconfig, so only it may say whether
    /// there is something left to repair.
    fn mark_autoconfig(&mut self, off: bool) {
        if self.elevated
            && off != self.autoconfig_left_off
            && self.store.set_autoconfig_left_off(off).is_ok()
        {
            self.autoconfig_left_off = off;
        }
    }

    fn shut_down(&mut self) {
        self.closing = true;
        self.check = None; // its threads end with the program at the latest
        if let Some(client) = self.client.take() {
            self.engine.release_all(&client);
            self.mark_autoconfig(self.engine.holds_autoconfig());
        }
        if take(&mut self.in_tray) {
            // SAFETY: identifies the icon we added by window and number.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &self.tray_data()) };
        }
    }

    /// The adapter to look at: the one that is connected. If several are, the
    /// one that Windows uses for the internet.
    fn report(&self) -> Option<&Report> {
        let connected = || {
            let reports = self.reports.iter();
            reports.filter(|r| r.adapter.link == Link::Connected)
        };
        if connected().count() > 1 {
            let in_use = connected().find(|r| measure::is_in_use(r.adapter.id));
            return in_use.or(connected().next());
        }
        connected().next().or(self.reports.first())
    }

    // --- Settings ---

    /// Someone may have changed this in Task Manager.
    fn look_up_startup(&mut self) {
        let starts = self.store.starts_with_windows(&self.exe);
        if starts != self.starts_with_windows {
            self.starts_with_windows = starts;
            self.fill_in_settings();
        }
    }

    fn fill_in_settings(&self) {
        let c = &self.controls;
        for ((theme, _), button) in THEMES.into_iter().zip(c.themes) {
            tick(button, theme == self.settings.theme);
        }
        tick(c.with_windows, self.starts_with_windows);
        tick(c.minimized, self.settings.start_minimized);
        for ((tweak, ..), switch) in TWEAKS.into_iter().zip(c.tweaks) {
            tick(switch, self.settings.choices.wants(tweak));
            let allowed = tweak != Tweak::Autoconfig || self.elevated;
            // SAFETY: handle from `new`.
            unsafe { EnableWindow(switch, i32::from(allowed)) };
        }
    }

    /// What the switches and themes currently say.
    fn ticked(&self) -> (Settings, bool) {
        let c = &self.controls;
        let wants = |tweak| {
            let mut tweaks = TWEAKS.into_iter().zip(c.tweaks);
            tweaks.any(|((t, ..), switch)| t == tweak && is_ticked(switch))
        };
        let mut themes = THEMES.into_iter().zip(c.themes);
        let theme = themes.find(|(_, button)| is_ticked(*button));
        let settings = Settings {
            choices: Choices {
                disable_autoconfig: wants(Tweak::Autoconfig),
                disable_background_scan: wants(Tweak::BackgroundScan),
                enable_streaming_mode: wants(Tweak::StreamingMode),
            },
            start_minimized: is_ticked(c.minimized),
            theme: theme.map_or(self.settings.theme, |((theme, _), _)| theme),
        };
        (settings, is_ticked(c.with_windows))
    }

    /// Something was switched or picked. That applies at once.
    fn save(&mut self) -> Result<(), Error> {
        let (settings, with_windows) = self.ticked();
        let mut result = Ok(());
        if settings != self.settings {
            result = self.store.save(&settings);
            if result.is_ok() {
                self.settings = settings;
            }
        }
        if with_windows != self.starts_with_windows {
            let saved = self.store.set_starts_with_windows(&self.exe, with_windows);
            if saved.is_ok() {
                self.starts_with_windows = with_windows;
            }
            result = result.and(saved);
        }
        self.fill_in_settings(); // takes back what could not be saved
        self.dress(false);
        self.sync();
        result
    }

    /// What a tweak does, or why it currently doesn't.
    fn about_tweak(&self, tweak: Tweak) -> &'static str {
        let (_, _, about) = TWEAKS[TWEAKS.iter().position(|(t, ..)| *t == tweak).unwrap_or(0)];
        let wanted = self.settings.choices.wants(tweak);
        let Some(report) = self.report() else {
            return about;
        };
        match report.values[tweak as usize] {
            _ if tweak == Tweak::Autoconfig && !self.elevated => NEEDS_ADMINISTRATOR,
            _ if report.adapter.link != Link::Connected && wanted => WAITING,
            _ if report.adapter.link != Link::Connected => about,
            None => NOT_SUPPORTED,
            Some(value) if (value == tweak.active_value()) == wanted => about,
            Some(_) if wanted => REFUSED,
            Some(_) => SOMEONE_ELSE,
        }
    }

    /// How many tweaks are in effect, if Wi-Fi is connected.
    fn active_tweaks(&self) -> Option<usize> {
        let report = self
            .report()
            .filter(|r| r.adapter.link == Link::Connected)?;
        let values = Tweak::ALL.into_iter().zip(report.values);
        Some(
            values
                .filter(|(tweak, value)| *value == Some(tweak.active_value()))
                .count(),
        )
    }

    fn status_line(&self) -> String {
        let Some(report) = self.report() else {
            return "No Wi-Fi card found.".into();
        };
        if self.autoconfig_left_off && !self.elevated {
            return "Autoconfig was left off. Run Lagnosis as administrator once to restore it."
                .into();
        }
        match (report.adapter.link, report.refused) {
            (Link::NotReady, _) => "Your Wi-Fi card is turned off or not ready.".into(),
            (Link::Disconnected, _) => "Not connected. Tweaks apply once Wi-Fi connects.".into(),
            (Link::Connecting, _) => "Connecting\u{2026}".into(),
            (Link::Connected, Some(e)) => format!("Windows refused a change (error {}).", e.code),
            (Link::Connected, None) => {
                let tweaks = tweaks_active(self.active_tweaks().unwrap_or(0));
                format!("{tweaks} on {}.", report.adapter.name)
            }
        }
    }

    // --- Lag check ---

    fn start_or_stop_check(&mut self) {
        if self.check.is_some() {
            self.follow_check(); // it may have come to an end just now
            let Some(check) = &self.check else { return };
            if check.since.elapsed() < TOO_SOON {
                return; // the second half of a double click that started it
            }
            if check.has_result {
                // It follows within a second, with the last replies.
                check.stopped.store(true, Relaxed);
                return self.follow_check();
            }
            self.end_check();
            return self.show_last();
        }
        if self.has_just_ended() {
            return;
        }
        let connected = self.report().map(|r| r.adapter.clone());
        let Some(adapter) = connected.filter(|a| a.link == Link::Connected) else {
            let story = "You are not connected\nConnect to your Wi-Fi first, then try again.";
            return self.show(View::Message, story, "");
        };
        let (id, (send, receive)) = (adapter.id, mpsc::channel());
        let stopped = Arc::new(AtomicBool::new(false));
        let stop = stopped.clone();
        thread::spawn(move || {
            // If nobody listens any more, the check ends as well.
            let on_ping = |target, ping| {
                let heard = send.send(Progress::Ping(target, ping)).is_ok();
                heard && !stop.load(Relaxed)
            };
            let enough = |seen: &Recording| {
                let certain = Verdict::of(seen.clone()).is_certain();
                if certain {
                    stop.store(true, Relaxed); // the last replies are all that is missing
                }
                send.send(Progress::HasResult).is_err() || certain
            };
            let on_start = |vpn| {
                let _ = send.send(Progress::Vpn(vpn));
            };
            let result = measure::run(id, on_start, on_ping, enough);
            let _ = send.send(Progress::Done(result.map(Box::new)));
        });
        self.check = Some(Check {
            adapter,
            since: Instant::now(),
            progress: receive,
            seen: Recording::default(),
            has_result: false,
            stopped,
        });
        self.forget_news();
        self.update_tray();
        self.emblem = IN_STEP;
        // SAFETY: valid window owned by this thread.
        unsafe {
            SetTimer(self.window, TIMER_CHECK, 250, None);
            let mut animate = 1;
            SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut animate).cast(), 0);
            if animate != 0 {
                SetTimer(self.window, TIMER_PULSE, 40, None);
            }
        }
        self.follow_check();
    }

    /// Then a click was still meant for the button to stop it, which was in the
    /// place of the one that is there now.
    fn has_just_ended(&self) -> bool {
        self.ended.is_some_and(|at| at.elapsed() < TOO_SOON)
    }

    /// Shows what the running check has seen so far, or its result.
    fn follow_check(&mut self) {
        let Some(check) = &mut self.check else { return };
        let mut result = None;
        for progress in check.progress.try_iter() {
            match progress {
                Progress::Ping(0, ping) => check.seen.pings.push(ping),
                Progress::Ping(server, ping) => check.seen.internet[server - 1].push(ping),
                Progress::Vpn(vpn) => check.seen.vpn = vpn,
                Progress::HasResult => check.has_result = true,
                Progress::Done(r) => result = Some(r),
            }
        }
        let Some(result) = result else {
            return self.show_running();
        };
        let adapter = check.adapter.clone();
        self.end_check();
        let story = match result {
            Ok(mut recording) => match recording.cut_short() {
                Some(reason) => format!("The check was cut short\n{reason} Please check again."),
                None => {
                    let choices = self.settings.choices;
                    recording.foreign = Tweak::ALL.map(|tweak| !choices.wants(tweak));
                    let mut verdict = Verdict::of(*recording);
                    if let Some((before, last)) = &self.last {
                        if before.id == adapter.id {
                            verdict = verdict.after(last);
                        }
                    }
                    let headline = verdict.headline();
                    self.last = Some((adapter, verdict));
                    self.show_last();
                    return self.announce(headline);
                }
            },
            Err(e) => format!("The check could not run\n{e}."),
        };
        self.show(View::Message, &story, "");
        self.announce(story.lines().next().unwrap_or_default());
    }

    /// Shows what the running check has seen, if anyone can see that.
    fn show_running(&mut self) {
        // SAFETY: only looks at our window.
        let hidden = unsafe { IsWindowVisible(self.window) == 0 || IsIconic(self.window) != 0 };
        let Some(check) = &self.check else { return };
        if hidden && self.view == View::Running {
            return;
        }
        // The same rules as for the result, so that the two agree.
        let so_far = Verdict::of(check.seen.clone());
        let story = check.story(&so_far);
        self.graphs = Graphs::running(&so_far);
        self.show(View::Running, &story, "");
    }

    /// Tells someone who has turned to something else how the check ended.
    fn announce(&mut self, headline: &str) {
        // SAFETY: only looks at our window and at which one is in front.
        let (shown, front) = unsafe { (IsWindowVisible(self.window), GetForegroundWindow()) };
        if shown == 0 || front != self.window {
            self.news = Some(News {
                headline: headline.into(),
                told: false,
            });
        }
        self.update_tray();
    }

    /// Someone looks at the window, or wants a new result.
    fn forget_news(&mut self) {
        let Some(news) = self.news.take() else { return };
        if news.told && self.in_tray {
            // An empty text takes back a notification that is still there.
            let mut data = self.tray_data();
            data.uFlags |= NIF_INFO;
            // SAFETY: `data` is fully initialised and only read.
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) };
        }
        self.update_tray();
    }

    fn end_check(&mut self) {
        self.check = None;
        self.ended = Some(Instant::now());
        // SAFETY: valid window owned by this thread.
        unsafe {
            KillTimer(self.window, TIMER_CHECK);
            KillTimer(self.window, TIMER_PULSE);
        }
        self.update_tray();
    }

    /// Lets the symbol follow the replies: its right half is as late as the
    /// slowest one within this second.
    fn pulse(&mut self) {
        let newest = self.graphs.rows.iter().filter_map(|row| row.bars.last());
        let counting = newest.filter(|bar| bar.counts);
        let slowest = counting.max_by(|a, b| a.height.total_cmp(&b.height));
        let (lag, tone) = slowest.map_or((0.0, Tone::Quick), |bar| {
            (bar.height.min(1.0), Tone::of(bar))
        });
        let way = lag - self.emblem.lag;
        if way.abs() > 0.01 || tone != self.emblem.tone {
            self.emblem = Emblem {
                lag: self.emblem.lag + 0.3 * way,
                tone,
            };
            // SAFETY: handle from `new`.
            unsafe { InvalidateRect(self.controls.emblem, null(), 0) };
        }
    }

    /// Shows the last result, or what the check is about if there is none.
    fn show_last(&mut self) {
        let Some((_, v)) = &self.last else {
            return self.show(View::Start, INTRO, "");
        };
        let (mut story, next) = (format!("{}\n{}", v.headline(), v.why()), v.next_step());
        if let Some(reason) = v.cut_short() {
            story += &format!(" {reason} This is about the time before.");
        }
        self.graphs = Graphs::result(v);
        self.show(View::Result, &story, next);
    }

    /// The page of Windows for the next step on screen.
    fn page(&self) -> Option<Page> {
        let last = self.last.as_ref().filter(|_| self.view == View::Result);
        last.and_then(|(_, verdict)| verdict.page())
    }

    /// Shows a headline with a text below it, and maybe what to do next.
    fn show(&mut self, view: View, story: &str, next: &str) {
        self.view = view;
        if !view.has_graphs() {
            self.graphs = Graphs::default();
        }
        self.emblem = match (view, &self.last) {
            (View::Running, _) => self.emblem, // moves by itself
            (_, Some((_, v))) if view.is_after_a_check() => sign_of(v),
            _ => Emblem {
                lag: 1.0,
                tone: Tone::Faint,
            },
        };
        let c = &self.controls;
        let with_graphs = view.has_graphs();
        set_text(if with_graphs { c.story } else { c.welcome }, story);
        let next = if next.is_empty() {
            String::new()
        } else {
            format!("Next step\n{next}")
        };
        set_text(c.next, &next);
        let open = match self.page() {
            Some(Page::Location) => "Open &location settings",
            Some(Page::PowerOptions) => "Open &power options",
            None => "",
        };
        set_text(c.open, open);
        set_text(c.legend, &self.graphs.legend());
        let check = match view {
            View::Start => "&Start check",
            View::Message => "&Try again",
            View::Running => "&Stop",
            View::Result | View::Fixed => "&Check again",
        };
        set_text(c.check, check);
        for (row, control) in self.graphs.rows.iter().zip(c.rows) {
            let rating = row
                .rating
                .map(|rating| format!("{rating:?}"))
                .unwrap_or_default();
            let mut text = vec![row.name, &rating, &row.numbers];
            text.retain(|part| !part.is_empty());
            set_text(control, &text.join(", "));
        }
        for control in [c.emblem, c.progress, c.rows[0], c.rows[1]] {
            // SAFETY: handle from `new`.
            unsafe { InvalidateRect(control, null(), 0) };
        }
        self.lay_out_check();
    }

    /// Paints what only the app knows about.
    unsafe fn draw(&self, item: &DRAWITEMSTRUCT) {
        let (dc, area) = (item.hDC, &item.rcItem);
        match item.CtlID as i32 {
            ID_EMBLEM => paint::emblem(dc, area, self.emblem),
            ID_PROGRESS => {
                let passed = self.check.as_ref().map_or(0.0, Check::passed);
                paint::progress(dc, area, passed / measure::LONGEST.as_secs_f32());
            }
            _ => {
                let which = usize::from(item.hwndItem == self.controls.rows[1]);
                paint::row(dc, area, &self.graphs.rows[which]);
            }
        }
    }

    fn copy_result(&mut self) {
        let Some((adapter, verdict)) = &self.last else {
            return;
        };
        let copied = copy_text(self.window, &verdict.report(&adapter.name));
        let answer = if copied { "Copied" } else { "Try again" };
        set_text(self.controls.copy, answer);
        // SAFETY: valid window owned by this thread.
        unsafe { SetTimer(self.window, TIMER_COPIED, 2000, None) };
    }

    /// Stops the scans that the result blames.
    fn fix(&mut self) -> Result<(), Error> {
        if self.has_just_ended() {
            return Ok(());
        }
        let mut settings = self.settings;
        settings.choices.disable_background_scan = true;
        self.store.save(&settings)?;
        self.settings = settings;
        self.fill_in_settings();
        // SAFETY: a hidden button must not keep the keyboard focus.
        unsafe { SetFocus(self.controls.check) };
        self.sync();

        let values = self
            .report()
            .map(|r| r.values[Tweak::BackgroundScan as usize]);
        if values == Some(Some(Tweak::BackgroundScan.active_value())) {
            let restart = if self.starts_with_windows {
                ""
            } else {
                " To have that after every restart too, turn on Start with Windows in Settings."
            };
            let story =
                format!("Those scans are off now\nThey stay off while Lagnosis runs.{restart}");
            let next = "Check again to see whether the lag is gone.";
            self.show(View::Fixed, &story, next);
            self.emblem = IN_STEP;
        } else {
            let story = "That didn't work\nThe Settings page shows why.";
            self.show(View::Fixed, story, "");
        }
        Ok(())
    }

    // --- Tray ---

    fn tray_data(&self) -> NOTIFYICONDATAW {
        // SAFETY: all-zero is a valid value for this structure.
        let mut data: NOTIFYICONDATAW = unsafe { std::mem::zeroed() };
        data.cbSize = size_of::<NOTIFYICONDATAW>() as u32;
        data.hWnd = self.window;
        data.uID = 1;
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
        data.uCallbackMessage = WM_TRAY;
        data.hIcon = self.icons.small.0;
        let state = match (&self.check, &self.news, self.active_tweaks()) {
            (Some(_), ..) => "Checking".into(),
            (_, Some(news), _) => news.headline.clone(),
            (.., Some(active)) => tweaks_active(active),
            (.., None) => "Wi-Fi not connected".into(),
        };
        fill_in(&mut data.szTip, &format!("Lagnosis\n{state}"));
        data
    }

    /// Also retries adding the icon, since at sign-in we may be up before the
    /// taskbar is.
    fn update_tray(&mut self) {
        let mut data = self.tray_data();
        let news = self.news.as_mut().filter(|n| !n.told && may_interrupt());
        if let Some(news) = &news {
            data.uFlags |= NIF_INFO;
            data.dwInfoFlags = NIIF_NONE | NIIF_NOSOUND;
            fill_in(&mut data.szInfoTitle, &news.headline);
            fill_in(&mut data.szInfo, "Click to see more.");
        }
        let how = if self.in_tray { NIM_MODIFY } else { NIM_ADD };
        // SAFETY: `data` is fully initialised and only read.
        let mut done = unsafe { Shell_NotifyIconW(how, &data) } != 0;
        if !done && !self.in_tray {
            // The taskbar may still have it, see `TaskbarCreated`.
            // SAFETY: as above.
            done = unsafe { Shell_NotifyIconW(NIM_MODIFY, &data) } != 0;
        }
        if let Some(news) = news {
            news.told = done; // or the next update tries again
        }
        if done && !self.in_tray {
            data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
            // SAFETY: as above.
            unsafe { Shell_NotifyIconW(NIM_SETVERSION, &data) };
            self.in_tray = true;
        }
    }
}

/// Copies a text into a field that Windows gave a fixed size. What doesn't fit
/// is left out.
fn fill_in(field: &mut [u16], text: &str) {
    field.fill(0);
    let room = field.len() - 1; // a zero ends the text
    for (to, from) in field[..room].iter_mut().zip(text.encode_utf16()) {
        *to = from;
    }
}

/// Not while a game or a film fills the screen, nor while the PC is locked:
/// nobody would see the notification, and it doesn't come back.
fn may_interrupt() -> bool {
    let mut state = QUNS_ACCEPTS_NOTIFICATIONS;
    // SAFETY: valid out-pointer.
    unsafe { SHQueryUserNotificationState(&mut state) };
    state >= QUNS_ACCEPTS_NOTIFICATIONS
}

fn tweaks_active(number: usize) -> String {
    match number {
        0 => "No tweaks active".into(),
        1 => "1 tweak active".into(),
        n => format!("{n} tweaks active"),
    }
}

/// How the symbol sums up a result.
fn sign_of(v: &Verdict) -> Emblem {
    let ratings = [v.wifi, v.internet]
        .into_iter()
        .flatten()
        .map(|part| part.rating);
    let tone = match (v.cause, ratings.max()) {
        (Cause::NoLag, _) => {
            return Emblem {
                tone: Tone::Good,
                ..IN_STEP
            }
        }
        (Cause::Disconnected | Cause::NoInternet, _) | (_, None) => Tone::Faint,
        (_, Some(Rating::Poor)) => Tone::Bad,
        _ => Tone::Late,
    };
    Emblem { lag: 1.0, tone }
}

/// How the Wi-Fi and the internet did, with a graph each.
#[derive(Default)]
struct Graphs {
    rows: [Row; 2],
    /// How long each bar stands for.
    seconds: usize,
}

impl Graphs {
    /// The last minute of a check that still runs.
    fn running(so_far: &Verdict) -> Self {
        let parts = [so_far.wifi, so_far.internet];
        let bars = so_far.graphs();
        let first = bars.iter().map(Vec::len).max().unwrap_or(0);
        let first = first.saturating_sub(BARS);
        Graphs {
            seconds: 1,
            rows: rows(
                so_far.through_vpn(),
                parts.map(|part| (None, part.map_or(String::new(), |p| p.so_far()))),
                bars.map(|bars| bars.into_iter().skip(first).collect()),
                BARS,
            ),
        }
    }

    /// The whole check.
    fn result(verdict: &Verdict) -> Self {
        let (seconds, bars) = merged(verdict.graphs());
        let room = bars.iter().map(Vec::len).max().unwrap_or(0);
        let about = [verdict.wifi, verdict.internet].map(|part| match part {
            Some(part) => (Some(part.rating), part.to_string()),
            None => (None, "no answer".into()),
        });
        Graphs {
            seconds,
            rows: rows(verdict.through_vpn(), about, bars, room),
        }
    }

    /// Names the colours, in the order that `paint::legend` expects.
    fn legend(&self) -> String {
        let length = match self.seconds {
            1 => "a second".into(),
            n => format!("{n} seconds"),
        };
        format!("in time, late, lost, doesn't count, each bar is {length}")
    }
}

fn rows(
    vpn: bool,
    about: [(Option<Rating>, String); 2],
    bars: [Vec<Bar>; 2],
    room: usize,
) -> [Row; 2] {
    let ([wifi, internet], [on_wifi, beyond]) = (about, bars);
    // Next to these numbers there is no room for a longer name.
    let behind = if vpn { "VPN" } else { "Internet" };
    [("Wi-Fi", wifi, on_wifi), (behind, internet, beyond)].map(|(name, (rating, numbers), bars)| {
        Row {
            name,
            rating,
            numbers,
            bars,
            room,
        }
    })
}

/// Leaves unchanged text alone, which avoids flicker.
fn set_text(control: HWND, text: &str) {
    // SAFETY: one of our own controls, and the text is NUL-terminated.
    unsafe {
        if text_of(control) != text {
            SetWindowTextW(control, wide(text).as_ptr());
        }
    }
}

/// Fails while another program is using the clipboard.
fn copy_text(window: HWND, text: &str) -> bool {
    let text = wide(&text.replace('\n', "\r\n"));
    // SAFETY: the memory has room for all of the text. It is ours until the
    // clipboard has taken it.
    unsafe {
        let memory = GlobalAlloc(GMEM_MOVEABLE, size_of_val(&text[..]));
        let target = GlobalLock(memory);
        if target.is_null() {
            return false;
        }
        std::ptr::copy_nonoverlapping(text.as_ptr(), target.cast(), text.len());
        GlobalUnlock(memory);
        let mut copied = false;
        if OpenClipboard(window) != 0 {
            EmptyClipboard();
            copied = !SetClipboardData(CF_UNICODETEXT, memory).is_null();
            CloseClipboard();
        }
        if !copied {
            GlobalFree(memory);
        }
        copied
    }
}

fn tick(option: HWND, on: bool) {
    let state = if on { BST_CHECKED } else { BST_UNCHECKED };
    // SAFETY: plain message to one of our own controls.
    unsafe { SendMessageW(option, BM_SETCHECK, state as WPARAM, 0) };
}

fn is_ticked(option: HWND) -> bool {
    // SAFETY: plain message to one of our own controls.
    unsafe { SendMessageW(option, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT }
}

fn is_elevated() -> bool {
    // SAFETY: the token is closed after use and the size matches the structure.
    unsafe {
        let mut token = null_mut();
        if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
            return false;
        }
        let mut elevation = TOKEN_ELEVATION { TokenIsElevated: 0 };
        let size = size_of::<TOKEN_ELEVATION>() as u32;
        let mut written = 0;
        let ok = GetTokenInformation(
            token,
            TokenElevation,
            (&raw mut elevation).cast(),
            size,
            &mut written,
        );
        CloseHandle(token);
        ok != 0 && elevation.TokenIsElevated != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switches_have_room_for_their_text() {
        let mut look = Look::get();
        look.load_fonts();
        look.set();
        let others = [
            NEEDS_ADMINISTRATOR,
            WAITING,
            NOT_SUPPORTED,
            REFUSED,
            SOMEONE_ELSE,
        ];
        let texts = TWEAKS.into_iter().map(|(_, _, about)| about);
        for text in texts.chain(others) {
            let width = paint::text_width(text, Font::Small);
            assert!(width <= WIDTH - 2 * 14 - 36 - 12, "{text}: {width}");
        }
        look.delete_fonts();
    }

    #[test]
    fn long_texts_are_cut_off() {
        let mut field = [7; 6];
        fill_in(&mut field, "abc");
        assert_eq!(field, [97, 98, 99, 0, 0, 0]);
        fill_in(&mut field, "abcdefgh");
        assert_eq!(field, [97, 98, 99, 100, 101, 0]);
    }

    #[test]
    fn tweaks_have_the_same_name_everywhere() {
        for (tweak, label, _) in TWEAKS {
            assert_eq!(label.replace('&', ""), tweak.name());
        }
    }
}
