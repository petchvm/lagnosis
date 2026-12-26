//! The window and tray icon, in plain Win32: a tab each for the lag check, the
//! settings, the state of the Wi-Fi adapter and a few words about the app. The
//! close button only hides the window.

use std::cell::RefCell;
use std::path::PathBuf;
use std::ptr::{null, null_mut};
use std::sync::mpsc::{self, Receiver};
use std::thread;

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
use windows_sys::Win32::System::Threading::{CreateMutexW, GetCurrentProcess, OpenProcessToken};
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::*;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{EnableWindow, SetFocus};
use windows_sys::Win32::UI::Shell::*;
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use lagnosis::engine::{AdapterId, Choices, Engine, Error, Link, Report, Tweak};
use lagnosis::lag::{Ping, Recording, Verdict, SLOW, SLOW_INTERNET};
use lagnosis::measure;
use lagnosis::settings::{Settings, Store};
use lagnosis::wlan::Client;

use crate::icon::{self, Rgb};

const TITLE: PCWSTR = w!("Lagnosis");
const CLASS: PCWSTR = w!("Lagnosis.Main");
const PAGE_CLASS: PCWSTR = w!("Lagnosis.Page");

const GREEN: Rgb = [0x2e, 0x8b, 0x3d];
const ORANGE: Rgb = [0xd0, 0x5a, 0x1e];
const GREY: Rgb = [0x8a, 0x8a, 0x8a];

const WM_TRAY: u32 = WM_APP + 1;
const WM_WLAN: u32 = WM_APP + 2;
const WM_SHOW_YOURSELF: u32 = WM_APP + 3;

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

// Missing from windows-sys: the tray icon was chosen with the keyboard.
const NIN_KEYSELECT: u32 = NIN_SELECT + 1;

const ID_SAVE: i32 = IDOK; // so that Enter saves
const ID_ADAPTERS: i32 = 100;
const ID_CHECKBOX: i32 = 101;
const ID_CHECK: i32 = 102;
const ID_COPY: i32 = 103;
const ID_FIX: i32 = 104;

const MENU_OPEN: usize = 1;
const MENU_QUIT: usize = 2;

const PAGE_SETTINGS: usize = 1;

// Windows-sys keeps these in otherwise unneeded modules.
const CF_UNICODETEXT: u32 = 13;
const SS_ICON: u32 = 0x3;
const SS_OWNERDRAW: u32 = 0xd;
const SS_ETCHEDHORZ: u32 = 0x10;
const SS_NOPREFIX: u32 = 0x80;
const SS_CENTERIMAGE: u32 = 0x200;

// Sizes at 100% scaling.
const CLIENT: (i32, i32) = (320, 346);
const MARGIN: i32 = 6;

/// The ping, in ms, that fills the height of the lag check's graphs.
const GRAPH_TOP: f32 = 200.0;

const ABOUT: &str = concat!(
    "Lagnosis ",
    env!("CARGO_PKG_VERSION"),
    "\ngithub.com/petchvm/lagnosis\n\n\
     Finds out why your Wi-Fi lags, and what you can do about it.\n\n\
     Some lag comes from Windows itself: now and then it looks for other Wi-Fi \
     networks, and your game has to wait. The tweaks in Settings stop that \
     while this app runs.\n\n\
     Closing this window only hides the app next to the clock. To quit and \
     restore the Windows defaults, right-click its icon there."
);

const CHECK_TITLE: &str = "Find out what causes your lag";
const CHECK_INTRO: &str = "This pings your router and two public servers on the \
     internet for about a minute, looks for lag and names the likely cause.\n\n\
     Pause downloads first. Windows may ask to let the app use your location, \
     because the check looks at the list of nearby networks. It works without \
     that, but can tell you less.";
const COPY: &str = "&Copy result";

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
    tab: HWND,
    pages: [HWND; 4],
    controls: Controls,
    font: HFONT,
    bold: HFONT,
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
    listed: Vec<(AdapterId, String)>,
    selected: Option<AdapterId>,
    autoconfig_left_off: bool,

    /// Where a running lag check reports to. It stops once this is gone.
    check: Option<Receiver<Progress>>,
    /// The slowest ping in each second of the last lag check, in ms: to the
    /// router and to two servers on the internet.
    bars: [Vec<f32>; 3],
    /// The last lag check's result, for copying.
    result: Option<String>,
}

enum Progress {
    Ping(usize, Ping),
    Done(Result<Recording, Error>),
}

struct Controls {
    adapter_group: HWND,
    adapters: HWND,
    tweak_group: HWND,
    row_icons: [HWND; 3],
    row_texts: [HWND; 3],
    row_shield: HWND,
    line: HWND,
    status: HWND,
    startup_group: HWND,
    with_windows: HWND,
    minimized: HWND,
    choice_group: HWND,
    choices: [HWND; 3],
    choice_shield: HWND,
    save: HWND,
    graph_group: HWND,
    graphs: [HWND; 2],
    check: HWND,
    copy: HWND,
    fix: HWND,
    headline: HWND,
    details: HWND,
    about: HWND,
}

#[derive(Default)]
struct Icons {
    app_small: Icon,
    app_big: Icon,
    active: Icon,
    inactive: Icon,
}

/// An icon we created and must destroy.
struct Icon(HICON);

impl Default for Icon {
    fn default() -> Self {
        Icon(null_mut())
    }
}

impl Icon {
    fn new(size: i32, colour: Rgb) -> Self {
        let bits = icon::dib(size as usize, colour);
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
        if error == ERROR_ALREADY_EXISTS || (mutex.is_null() && error == ERROR_ACCESS_DENIED) {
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
        register_class(CLASS, Some(main_proc), COLOR_BTNFACE);
        register_class(PAGE_CLASS, Some(page_proc), COLOR_WINDOW);

        let app = App::new();
        let (window, minimized) = (app.window, app.settings.start_minimized);
        APP.with(|slot| *slot.borrow_mut() = Some(app));
        with_app(App::start);
        // Without a tray icon a hidden window could never be reached.
        if !minimized || with_app(|a| a.in_tray) != Some(true) {
            show(window);
        }

        let mut message: MSG = std::mem::zeroed();
        while GetMessageW(&mut message, null_mut(), 0, 0) > 0 {
            if IsDialogMessageW(window, &message) == 0 {
                TranslateMessage(&message);
                DispatchMessageW(&message);
            }
        }
        APP.with(|slot| slot.borrow_mut().take());
    }
}

unsafe fn register_class(name: PCWSTR, proc: WNDPROC, background: SYS_COLOR_INDEX) {
    let mut class: WNDCLASSW = std::mem::zeroed();
    class.lpfnWndProc = proc;
    class.hInstance = GetModuleHandleW(null());
    class.hCursor = LoadCursorW(null_mut(), IDC_ARROW);
    class.hbrBackground = GetSysColorBrush(background);
    class.lpszClassName = name;
    RegisterClassW(&class);
}

unsafe fn show(window: HWND) {
    ShowWindow(window, SW_SHOWNORMAL);
    SetForegroundWindow(window);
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
                ID_SAVE if event == BN_CLICKED => tell_if_unsaved(window, with_app(App::save)),
                ID_ADAPTERS if event == CBN_SELCHANGE => {
                    with_app(App::adapter_picked);
                }
                ID_CHECKBOX if event == BN_CLICKED => {
                    with_app(|a| a.update_save_button());
                }
                ID_CHECK if event == BN_CLICKED => {
                    with_app(App::start_or_stop_check);
                }
                ID_COPY if event == BN_CLICKED => {
                    with_app(App::copy_result);
                }
                ID_FIX if event == BN_CLICKED => tell_if_unsaved(window, with_app(App::fix)),
                _ => {}
            }
        }
        WM_DRAWITEM => {
            with_app(|a| a.draw_graph(&*(lparam as *const DRAWITEMSTRUCT)));
            return 1;
        }
        WM_TRAY => match lparam as u32 & 0xffff {
            NIN_SELECT | NIN_KEYSELECT => show(window),
            WM_CONTEXTMENU => tray_menu(
                window,
                (wparam & 0xffff) as i16 as i32,
                (wparam >> 16 & 0xffff) as i16 as i32,
            ),
            _ => {}
        },
        WM_SHOW_YOURSELF => show(window),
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
        WM_DPICHANGED => {
            let r = &*(lparam as *const RECT);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let flags = SWP_NOZORDER | SWP_NOACTIVATE;
            SetWindowPos(window, null_mut(), r.left, r.top, w, h, flags);
            with_app(App::lay_out);
        }
        WM_DESTROY => PostQuitMessage(0),
        _ if message == taskbar_created() => {
            // Explorer restarted and forgot every tray icon.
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

/// Hosts one tab's controls: passes their messages on and paints them white.
unsafe extern "system" fn page_proc(
    page: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_COMMAND | WM_DRAWITEM => SendMessageW(GetParent(page), message, wparam, lparam),
        WM_CTLCOLORSTATIC | WM_CTLCOLORBTN => {
            SetBkColor(wparam as HDC, GetSysColor(COLOR_WINDOW));
            SetTextColor(wparam as HDC, GetSysColor(COLOR_WINDOWTEXT));
            GetSysColorBrush(COLOR_WINDOW) as LRESULT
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
                WS_CHILD | WS_VISIBLE | style,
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

        let tab = child(
            window,
            w!("SysTabControl32"),
            "",
            WS_TABSTOP | WS_CLIPSIBLINGS,
            0,
        );
        let names = ["Lag check", "Settings", "Status", "About"];
        for (i, name) in names.iter().enumerate() {
            let mut text = wide(name);
            let mut item: TCITEMW = std::mem::zeroed();
            item.mask = TCIF_TEXT;
            item.pszText = text.as_mut_ptr();
            SendMessageW(tab, TCM_INSERTITEMW, i, &raw const item as LPARAM);
        }
        let pages = names.map(|_| {
            CreateWindowExW(
                WS_EX_CONTROLPARENT,
                PAGE_CLASS,
                null(),
                WS_CHILD | WS_CLIPSIBLINGS,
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

        let elevated = is_elevated();
        let [check, settings, status, about] = pages;
        let label = SS_NOPREFIX | SS_CENTERIMAGE;
        let picture = SS_ICON | SS_CENTERIMAGE;
        let group = |page, text| child(page, w!("BUTTON"), text, BS_GROUPBOX as u32, 0);
        let checkbox = |text| {
            let style = BS_AUTOCHECKBOX as u32 | WS_TABSTOP;
            child(settings, w!("BUTTON"), text, style, ID_CHECKBOX)
        };
        let text = |page, text, style| child(page, w!("STATIC"), text, style, 0);
        let controls = Controls {
            adapters: child(
                status,
                w!("COMBOBOX"),
                "",
                CBS_DROPDOWNLIST as u32 | WS_VSCROLL | WS_TABSTOP,
                ID_ADAPTERS,
            ),
            adapter_group: group(status, "Wi-Fi adapter"),
            row_icons: [(); 3].map(|()| text(status, "", picture)),
            row_texts: [(); 3].map(|()| text(status, "", label)),
            row_shield: text(status, "", picture),
            tweak_group: group(status, "Its settings in Windows"),
            line: text(status, "", SS_ETCHEDHORZ),
            status: text(status, "", SS_NOPREFIX),
            with_windows: checkbox("Start with &Windows"),
            minimized: checkbox("Start &minimized to tray"),
            startup_group: group(settings, "Startup"),
            choices: [
                checkbox(if elevated {
                    "Disable &autoconfig (not recommended)"
                } else {
                    "Disable &autoconfig (run as administrator)"
                }),
                checkbox("Disable &background scan"),
                checkbox("Enable &streaming mode"),
            ],
            choice_shield: text(settings, "", picture),
            choice_group: group(settings, "Tweaks"),
            save: child(
                settings,
                w!("BUTTON"),
                "Save",
                BS_DEFPUSHBUTTON as u32 | WS_TABSTOP,
                ID_SAVE,
            ),
            graphs: ["Wi-Fi", "Internet"].map(|name| text(check, name, SS_OWNERDRAW)),
            check: child(check, w!("BUTTON"), "&Start", WS_TABSTOP, ID_CHECK),
            copy: child(check, w!("BUTTON"), COPY, WS_TABSTOP | WS_DISABLED, ID_COPY),
            fix: child(check, w!("BUTTON"), "&Fix it", WS_TABSTOP, ID_FIX),
            graph_group: group(check, "Slowest reply each second, up to 200 ms"),
            headline: text(check, CHECK_TITLE, SS_NOPREFIX),
            details: text(check, CHECK_INTRO, SS_NOPREFIX),
            about: text(about, ABOUT, SS_NOPREFIX),
        };

        let store = Store::default();
        let exe = std::env::current_exe().unwrap_or_default();
        App {
            window,
            tab,
            pages,
            controls,
            font: null_mut(),
            bold: null_mut(),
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
            listed: Vec::new(),
            selected: None,
            check: None,
            bars: Default::default(),
            result: None,
        }
    }

    fn start(&mut self) {
        // SAFETY: all handles were created in `new` on this thread.
        unsafe {
            let dpi = GetDpiForWindow(self.window);
            let mut r = RECT {
                left: 0,
                top: 0,
                right: scale(CLIENT.0, dpi),
                bottom: scale(CLIENT.1, dpi),
            };
            let style = GetWindowLongW(self.window, GWL_STYLE) as u32;
            AdjustWindowRectExForDpi(&mut r, style, 0, 0, dpi);
            let (w, h) = (r.right - r.left, r.bottom - r.top);
            let mut monitor: MONITORINFO = std::mem::zeroed();
            monitor.cbSize = size_of::<MONITORINFO>() as u32;
            GetMonitorInfoW(
                MonitorFromWindow(self.window, MONITOR_DEFAULTTONEAREST),
                &mut monitor,
            );
            let work = monitor.rcWork;
            let x = (work.left + work.right - w) / 2;
            let y = (work.top + work.bottom - h) / 2;
            SetWindowPos(self.window, null_mut(), x, y, w, h, SWP_NOZORDER);
        }
        self.lay_out();
        self.fill_in_settings();
        self.show_buttons(false);
        self.show_selected_page();
        self.sync();
        // SAFETY: valid window owned by this thread.
        unsafe { SetTimer(self.window, TIMER_REGULAR, 30_000, None) };
    }

    /// Positions everything for the window's current scaling.
    fn lay_out(&mut self) {
        // SAFETY: all handles were created in `new` on this thread, and
        // replaced fonts and icons are released only once nothing uses them.
        unsafe {
            let dpi = GetDpiForWindow(self.window);
            let s = |n| scale(n, dpi);
            let place = |control, x, y, w, h| {
                MoveWindow(control, s(x), s(y), s(w), s(h), 1);
            };

            let old_fonts = [
                std::mem::replace(&mut self.font, message_font(dpi, false)),
                std::mem::replace(&mut self.bold, message_font(dpi, true)),
            ];
            let old_icons = std::mem::replace(
                &mut self.icons,
                Icons {
                    app_small: Icon::new(s(16), icon::BLUE),
                    app_big: Icon::new(s(32), icon::BLUE),
                    active: Icon::new(s(20), GREEN),
                    inactive: Icon::new(s(20), GREY),
                },
            );
            SendMessageW(self.tab, WM_SETFONT, self.font as WPARAM, 1);
            for page in self.pages {
                EnumChildWindows(page, Some(set_font), self.font as LPARAM);
            }
            set_font(self.controls.headline, self.bold as LPARAM);
            for (which, icon) in [
                (ICON_SMALL, &self.icons.app_small),
                (ICON_BIG, &self.icons.app_big),
            ] {
                SendMessageW(self.window, WM_SETICON, which as WPARAM, icon.0 as LPARAM);
            }

            let (w, h) = (CLIENT.0 - 2 * MARGIN, CLIENT.1 - 2 * MARGIN);
            place(self.tab, MARGIN, MARGIN, w, h);
            let mut inner = RECT {
                left: s(MARGIN),
                top: s(MARGIN),
                right: s(MARGIN) + s(w),
                bottom: s(MARGIN) + s(h),
            };
            SendMessageW(self.tab, TCM_ADJUSTRECT, 0, &raw mut inner as LPARAM);
            for page in self.pages {
                SetWindowPos(
                    page,
                    HWND_TOP,
                    inner.left,
                    inner.top,
                    inner.right - inner.left,
                    inner.bottom - inner.top,
                    SWP_NOACTIVATE,
                );
            }

            let c = &self.controls;
            let w = (inner.right - inner.left) * 96 / dpi as i32 - 16;
            place(c.adapter_group, 8, 4, w, 56);
            place(c.adapters, 18, 26, w - 20, 200);
            place(c.tweak_group, 8, 66, w, 110);
            for i in 0..3 {
                let y = 88 + 28 * i as i32;
                place(c.row_icons[i], 20, y, 20, 20);
                place(c.row_texts[i], 48, y, 150, 20);
            }
            place(c.row_shield, 202, 90, 16, 16);
            place(c.line, 8, 184, w, 2);
            place(c.status, 10, 190, w - 4, 34);

            place(c.startup_group, 8, 4, w, 70);
            place(c.with_windows, 20, 24, w - 24, 20);
            place(c.minimized, 20, 46, w - 24, 20);
            place(c.choice_group, 8, 80, w, 94);
            for (y, choice) in [100, 122, 144].into_iter().zip(c.choices) {
                place(choice, 20, y, w - 48, 20);
            }
            place(c.choice_shield, w - 18, 102, 16, 16);
            place(c.save, 8 + w - 84, 184, 84, 26);
            place(c.graph_group, 8, 4, w, 116);
            for (y, graph) in [24, 70].into_iter().zip(c.graphs) {
                place(graph, 18, y, w - 116, 40);
            }
            for (y, button) in [23, 54, 85].into_iter().zip([c.check, c.copy, c.fix]) {
                place(button, w - 88, y, 86, 26);
            }
            place(c.headline, 10, 128, w - 4, 18);
            place(c.details, 10, 148, w - 4, 154);
            place(c.about, 12, 10, w - 8, 280);
            // They could not draw themselves while we were busy moving them.
            for graph in c.graphs {
                InvalidateRect(graph, null(), 0);
            }

            let shield = LoadImageW(null_mut(), IDI_SHIELD, IMAGE_ICON, s(16), s(16), LR_SHARED);
            for control in [c.row_shield, c.choice_shield] {
                SendMessageW(control, STM_SETICON, shield as WPARAM, 0);
            }

            self.show_reports();
            self.update_tray();
            InvalidateRect(self.window, null(), 1);
            for font in old_fonts {
                DeleteObject(font);
            }
            drop(old_icons);
        }
    }

    fn show_selected_page(&mut self) {
        // SAFETY: handles from `new`.
        unsafe {
            let current = SendMessageW(self.tab, TCM_GETCURSEL, 0, 0) as usize;
            for (i, page) in self.pages.into_iter().enumerate() {
                ShowWindow(page, if i == current { SW_SHOWNA } else { SW_HIDE });
            }
        }
    }

    // --- Wi-Fi ---

    /// Applies the saved choices and shows where things stand.
    fn sync(&mut self) {
        if self.closing {
            return;
        }
        if let Err(e) = self.try_sync() {
            self.client = None; // reopened on the next run
            self.engine.session_lost();
            self.reports.clear();
            self.show_reports();
            set_text(
                self.controls.status,
                &format!(
                    "The Windows Wi-Fi service is not available (error {}).",
                    e.code
                ),
            );
        } else {
            self.show_reports();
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
                    self.engine.adopt_autoconfig(&client)?;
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
        if let Some(client) = self.client.take() {
            self.engine.release_all(&client);
            self.mark_autoconfig(self.engine.holds_autoconfig());
        }
        if std::mem::take(&mut self.in_tray) {
            // SAFETY: identifies the icon we added by window and number.
            unsafe { Shell_NotifyIconW(NIM_DELETE, &self.tray_data()) };
        }
    }

    // --- Status tab ---

    fn report(&self) -> Option<&Report> {
        self.reports
            .iter()
            .find(|r| Some(r.adapter.id) == self.selected)
    }

    fn adapter_picked(&mut self) {
        // SAFETY: handle from `new`.
        let i = unsafe { SendMessageW(self.controls.adapters, CB_GETCURSEL, 0, 0) };
        if let Some((id, _)) = self.listed.get(i as usize) {
            self.selected = Some(*id);
            self.show_reports();
        }
    }

    fn show_reports(&mut self) {
        let found: Vec<_> = self
            .reports
            .iter()
            .map(|r| (r.adapter.id, r.adapter.name.clone()))
            .collect();
        if self.report().is_none() {
            // Prefer the adapter that is actually in use.
            self.selected = self
                .reports
                .iter()
                .find(|r| r.adapter.link == Link::Connected)
                .or(self.reports.first())
                .map(|r| r.adapter.id);
        }
        if found != self.listed || found.is_empty() {
            self.listed = found;
            self.fill_in_adapters();
        }

        let report = self.report();
        for (i, tweak) in Tweak::ALL.into_iter().enumerate() {
            let value = report.and_then(|r| r.values[i]);
            let (icon, word) = match value {
                None => (&self.icons.inactive, "n/a"),
                Some(on) => (
                    if on == tweak.active_value() {
                        &self.icons.active
                    } else {
                        &self.icons.inactive
                    },
                    if on { "on" } else { "off" },
                ),
            };
            let name = match tweak {
                Tweak::Autoconfig => "Autoconfig",
                Tweak::BackgroundScan => "Background scan",
                Tweak::StreamingMode => "Streaming mode",
            };
            set_text(self.controls.row_texts[i], &format!("{name} [ {word} ]"));
            // SAFETY: the control and the icon are both alive.
            unsafe { SendMessageW(self.controls.row_icons[i], STM_SETICON, icon.0 as WPARAM, 0) };
        }
        set_text(self.controls.status, &self.status_line());
    }

    fn status_line(&self) -> String {
        let Some(report) = self.report() else {
            return "No Wi-Fi adapter found.".into();
        };
        let link = match report.adapter.link {
            Link::Connected => "Connected",
            Link::Connecting => "Connecting\u{2026}",
            Link::Disconnected => "Not connected. Tweaks apply once Wi-Fi connects.",
            Link::NotReady => "The adapter is turned off or not ready.",
        };
        if self.autoconfig_left_off && !self.elevated {
            "Autoconfig was left off. Run this app as administrator once to restore it.".into()
        } else if let Some(e) = report.refused {
            format!("{link}. Windows refused a change (error {}).", e.code)
        } else {
            link.into()
        }
    }

    fn fill_in_adapters(&self) {
        let list = self.controls.adapters;
        // SAFETY: the strings outlive each call; the control copies them.
        unsafe {
            SendMessageW(list, CB_RESETCONTENT, 0, 0);
            for (_, name) in &self.listed {
                SendMessageW(list, CB_ADDSTRING, 0, wide(name).as_ptr() as LPARAM);
            }
            let i = self
                .listed
                .iter()
                .position(|(id, _)| Some(*id) == self.selected);
            SendMessageW(list, CB_SETCURSEL, i.unwrap_or(usize::MAX), 0);
            EnableWindow(list, i32::from(!self.listed.is_empty()));
        }
    }

    // --- Settings tab ---

    fn fill_in_settings(&self) {
        let c = &self.controls;
        tick(c.with_windows, self.starts_with_windows);
        tick(c.minimized, self.settings.start_minimized);
        for (i, tweak) in Tweak::ALL.into_iter().enumerate() {
            tick(c.choices[i], self.settings.choices.wants(tweak));
        }
        // SAFETY: handle from `new`.
        unsafe { EnableWindow(c.choices[0], i32::from(self.elevated)) };
        self.update_save_button();
    }

    /// What the checkboxes currently say.
    fn ticked(&self) -> (Settings, bool) {
        let c = &self.controls;
        let settings = Settings {
            choices: Choices {
                disable_autoconfig: is_ticked(c.choices[0]),
                disable_background_scan: is_ticked(c.choices[1]),
                enable_streaming_mode: is_ticked(c.choices[2]),
            },
            start_minimized: is_ticked(c.minimized),
        };
        (settings, is_ticked(c.with_windows))
    }

    fn has_changes(&self) -> bool {
        self.ticked() != (self.settings, self.starts_with_windows)
    }

    fn update_save_button(&self) {
        // SAFETY: handle from `new`.
        unsafe { EnableWindow(self.controls.save, i32::from(self.has_changes())) };
    }

    fn save(&mut self) -> Result<(), Error> {
        // SAFETY: handle from `new`.
        let page = unsafe { SendMessageW(self.tab, TCM_GETCURSEL, 0, 0) } as usize;
        if page != PAGE_SETTINGS || !self.has_changes() {
            return Ok(()); // Enter was pressed with nothing to save
        }
        let (settings, with_windows) = self.ticked();
        self.store.save(&settings)?;
        self.settings = settings;
        self.store
            .set_starts_with_windows(&self.exe, with_windows)?;
        self.starts_with_windows = with_windows;
        // SAFETY: a disabled button must not keep the keyboard focus.
        unsafe { SetFocus(self.tab) };
        self.update_save_button();
        self.sync();
        Ok(())
    }

    // --- Lag check tab ---

    fn start_or_stop_check(&mut self) {
        self.bars = Default::default();
        self.result = None;
        self.show_buttons(false);
        if self.check.is_some() {
            return self.end_check(CHECK_TITLE, CHECK_INTRO);
        }
        let connected = self
            .report()
            .filter(|r| r.adapter.link == Link::Connected)
            .map(|r| r.adapter.id);
        let Some(id) = connected else {
            return self.end_check("Not connected", "Connect to Wi-Fi first, then check again.");
        };
        let (send, receive) = mpsc::channel();
        thread::spawn(move || {
            let result = measure::run(id, |target, ping| {
                send.send(Progress::Ping(target, ping)).is_ok()
            });
            let _ = send.send(Progress::Done(result)); // nobody listens after Stop
        });
        self.check = Some(receive);
        set_text(self.controls.check, "&Stop");
        // SAFETY: valid window owned by this thread.
        unsafe { SetTimer(self.window, TIMER_CHECK, 250, None) };
        self.follow_check();
    }

    /// Shows what the running check has seen so far, or its result.
    fn follow_check(&mut self) {
        let Some(check) = &self.check else { return };
        let mut result = None;
        for progress in check.try_iter() {
            match progress {
                Progress::Ping(target, ping) => {
                    let bars = &mut self.bars[target];
                    let second = ping.at as usize;
                    if bars.len() <= second {
                        bars.resize(second + 1, 0.0);
                    }
                    bars[second] = bars[second].max(ping.ms.unwrap_or(f32::INFINITY));
                }
                Progress::Done(r) => result = Some(r),
            }
        }
        match result {
            None => {
                let left = (measure::LENGTH.as_secs() as usize).saturating_sub(self.bars[0].len());
                self.show_check(
                    &format!("Checking\u{2026} {left} s left"),
                    "The taller a bar, the longer the reply took. You can hide this window \
                     meanwhile.",
                );
            }
            Some(Ok(recording)) => {
                let verdict = Verdict::of(&recording);
                let card = self.report().map_or("unknown", |r| &r.adapter.name);
                self.result = Some(verdict.report(card));
                self.end_check(verdict.headline(), &verdict.details());
                self.show_buttons(verdict.fixable());
            }
            Some(Err(e)) => self.end_check("The check could not run", &format!("{e}.")),
        }
    }

    fn end_check(&mut self, headline: &str, details: &str) {
        self.check = None;
        // SAFETY: valid window owned by this thread.
        unsafe { KillTimer(self.window, TIMER_CHECK) };
        set_text(self.controls.check, "&Start");
        self.show_check(headline, details);
    }

    fn show_check(&self, headline: &str, details: &str) {
        set_text(self.controls.headline, headline);
        set_text(self.controls.details, details);
        for graph in self.controls.graphs {
            // SAFETY: handle from `new`.
            unsafe { InvalidateRect(graph, null(), 0) };
        }
    }

    fn show_buttons(&self, fixable: bool) {
        // SAFETY: handles from `new`.
        unsafe {
            EnableWindow(self.controls.copy, i32::from(self.result.is_some()));
            ShowWindow(self.controls.fix, if fixable { SW_SHOWNA } else { SW_HIDE });
        }
    }

    fn copy_result(&mut self) {
        let Some(result) = &self.result else { return };
        let copied = copy_text(self.window, result);
        set_text(
            self.controls.copy,
            if copied { "Copied" } else { "Try again" },
        );
        // SAFETY: valid window owned by this thread.
        unsafe { SetTimer(self.window, TIMER_COPIED, 2000, None) };
    }

    /// Stops the scans that the result blames.
    fn fix(&mut self) -> Result<(), Error> {
        let mut settings = self.settings;
        settings.choices.disable_background_scan = true;
        self.store.save(&settings)?;
        self.settings = settings;
        // Any other tick that is not saved yet stays as it is.
        tick(self.controls.choices[Tweak::BackgroundScan as usize], true);
        self.update_save_button();
        // SAFETY: a hidden button must not keep the keyboard focus.
        unsafe { SetFocus(self.controls.check) };
        self.show_buttons(false);
        self.sync();

        let scan = self
            .report()
            .and_then(|r| r.values[Tweak::BackgroundScan as usize]);
        if scan == Some(false) {
            self.show_check(
                "Windows has stopped these scans",
                "Check again to see whether the lag is gone.\n\nThis works while the app runs. \
                 Closing the window only hides it next to the clock.\n\nTo have it after every \
                 restart too, tick \u{201c}Start with Windows\u{201d} in Settings and save.",
            );
        } else {
            self.show_check("That didn't work", "The Status tab shows why.");
        }
        Ok(())
    }

    /// One bar per second, orange if the lag in it would be noticeable.
    unsafe fn draw_graph(&self, item: &DRAWITEMSTRUCT) {
        let [router, one, other] = &self.bars;
        let (name, bars, slow) = if item.hwndItem == self.controls.graphs[0] {
            ("Wi-Fi", router.clone(), SLOW)
        } else {
            // What only one server shows has nothing to do with the connection.
            let both = one.iter().zip(other).map(|(a, b)| a.min(*b));
            ("Internet", both.collect(), SLOW_INTERNET)
        };

        let (dc, area) = (item.hDC, item.rcItem);
        FillRect(dc, &area, GetSysColorBrush(COLOR_BTNFACE));
        let brushes =
            [GREEN, ORANGE].map(|[r, g, b]| CreateSolidBrush(u32::from_le_bytes([r, g, b, 0])));
        let (width, height) = (area.right - area.left, area.bottom - area.top);
        let x =
            |second: usize| area.left + width * second as i32 / measure::LENGTH.as_secs() as i32;
        for (second, ms) in bars.iter().enumerate() {
            let tall = (ms / GRAPH_TOP * height as f32) as i32;
            let bar = RECT {
                left: x(second),
                top: area.bottom - tall.clamp(height / 25, height),
                right: x(second + 1),
                bottom: area.bottom,
            };
            FillRect(dc, &bar, brushes[usize::from(*ms > slow)]);
        }
        for brush in brushes {
            DeleteObject(brush);
        }

        let old_font = SelectObject(dc, self.font);
        SetBkMode(dc, TRANSPARENT as i32);
        SetTextColor(dc, GetSysColor(COLOR_WINDOWTEXT));
        let name = wide(name);
        let gap = height / 10;
        TextOutW(
            dc,
            area.left + gap,
            area.top,
            name.as_ptr(),
            name.len() as i32 - 1,
        );
        SelectObject(dc, old_font);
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
        data.hIcon = self.icons.app_small.0;
        let state = match self.report() {
            Some(r) if r.adapter.link == Link::Connected => {
                let active = Tweak::ALL
                    .into_iter()
                    .zip(r.values)
                    .filter(|&(t, v)| v == Some(t.active_value()))
                    .count();
                match active {
                    0 => "No tweaks active".to_owned(),
                    1 => "1 tweak active".to_owned(),
                    n => format!("{n} tweaks active"),
                }
            }
            _ => "Wi-Fi not connected".to_owned(),
        };
        let tip = wide(&format!("Lagnosis\n{state}"));
        data.szTip[..tip.len()].copy_from_slice(&tip);
        data
    }

    /// Also retries adding the icon, since at sign-in we may be up before the
    /// taskbar is.
    fn update_tray(&mut self) {
        let mut data = self.tray_data();
        // SAFETY: `data` is fully initialised and only read.
        unsafe {
            if self.in_tray {
                Shell_NotifyIconW(NIM_MODIFY, &data);
            } else if Shell_NotifyIconW(NIM_ADD, &data) != 0 {
                data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
                Shell_NotifyIconW(NIM_SETVERSION, &data);
                self.in_tray = true;
            }
        }
    }
}

fn scale(n: i32, dpi: u32) -> i32 {
    (n * dpi as i32 + 48) / 96
}

unsafe fn message_font(dpi: u32, bold: bool) -> HFONT {
    let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
    let size = size_of::<NONCLIENTMETRICSW>() as u32;
    metrics.cbSize = size;
    SystemParametersInfoForDpi(
        SPI_GETNONCLIENTMETRICS,
        size,
        (&raw mut metrics).cast(),
        0,
        dpi,
    );
    if bold {
        metrics.lfMessageFont.lfWeight = FW_SEMIBOLD as i32;
    }
    CreateFontIndirectW(&metrics.lfMessageFont)
}

unsafe extern "system" fn set_font(control: HWND, font: LPARAM) -> BOOL {
    SendMessageW(control, WM_SETFONT, font as WPARAM, 1);
    1
}

/// Leaves unchanged text alone, which avoids flicker.
fn set_text(control: HWND, text: &str) {
    let text = wide(text);
    let mut current = [0u16; 256];
    // SAFETY: the buffer's real length is passed, and `text` is NUL-terminated.
    unsafe {
        let len = GetWindowTextW(control, current.as_mut_ptr(), current.len() as i32) as usize;
        if current[..len] != text[..text.len() - 1] {
            SetWindowTextW(control, text.as_ptr());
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

fn tick(checkbox: HWND, on: bool) {
    let state = if on { BST_CHECKED } else { BST_UNCHECKED };
    // SAFETY: plain message to one of our own controls.
    unsafe { SendMessageW(checkbox, BM_SETCHECK, state as WPARAM, 0) };
}

fn is_ticked(checkbox: HWND) -> bool {
    // SAFETY: plain message to one of our own controls.
    unsafe { SendMessageW(checkbox, BM_GETCHECK, 0, 0) == BST_CHECKED as LRESULT }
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

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
