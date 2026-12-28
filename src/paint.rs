//! Paints the window's controls in the colours of its theme. They are still
//! ordinary Windows controls, so the keyboard and screen readers work as usual.

use std::cell::Cell;
use std::ptr::{null, null_mut};

use windows_sys::Win32::Foundation::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Controls::*;
use windows_sys::Win32::UI::HiDpi::SystemParametersInfoForDpi;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::*;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use lagnosis::lag::{Bar, Rating};
use lagnosis::settings::Theme;

use crate::icon::{self, covered, outside, Symbol};
use crate::theme::{mix, Palette, DARK, LIGHT};

/// How much of a graph's height a reply takes that is just late. One that takes
/// four times as long reaches the top.
const LATE_AT: f32 = 0.4;

// Sizes at 100% scaling.
/// From the edge of a card with a graph or a text to what is in it.
pub const PADDING: i32 = 16;
/// What a card with a graph needs besides the graph.
pub const ROW: i32 = 46;
/// The switch in a card.
const SWITCH: (i32, i32) = (36, 20);
/// Around the preview of a theme, for the ring that marks the chosen one.
pub const RING: i32 = 3;

#[derive(Clone, Copy)]
pub enum Font {
    Normal,
    Bold,
    Small,
    SmallBold,
    Tiny,
    TinyBold,
    Headline,
}

impl Font {
    /// Size, weight and height of a line at 100% scaling, in the same order.
    const ALL: [(i32, u32, i32); 7] = [
        (13, FW_NORMAL, 18),
        (13, FW_SEMIBOLD, 18),
        (12, FW_NORMAL, 17),
        (12, FW_SEMIBOLD, 17),
        (11, FW_NORMAL, 14),
        (11, FW_SEMIBOLD, 14),
        (20, FW_SEMIBOLD, 26),
    ];
}

/// Colours, fonts and scaling. Kept apart from the app, because Windows may
/// want something painted while the app is busy.
#[derive(Clone, Copy)]
pub struct Look {
    pub palette: Palette,
    /// 96 stands for 100%.
    pub dpi: u32,
    fonts: [HFONT; Font::ALL.len()],
}

thread_local! {
    static LOOK: Cell<Look> = const { Cell::new(Look {
        palette: LIGHT,
        dpi: 96,
        fonts: [null_mut(); Font::ALL.len()],
    }) };
}

impl Look {
    pub fn get() -> Self {
        LOOK.get()
    }

    pub fn set(self) {
        LOOK.set(self);
    }

    /// From pixels at 100% scaling to real ones.
    pub fn scale(&self, n: i32) -> i32 {
        (n * self.dpi as i32 + 48) / 96
    }

    /// Creates the fonts for this scaling. The caller has to delete the old ones.
    pub fn load_fonts(&mut self) {
        self.fonts = Font::ALL.map(|(size, weight, _)| {
            let mut font = message_font();
            font.lfHeight = -self.scale(size);
            font.lfWeight = weight as i32;
            // SAFETY: `font` is complete, and Windows copies it.
            unsafe { CreateFontIndirectW(&font) }
        });
    }

    pub fn delete_fonts(&self) {
        for font in self.fonts {
            // SAFETY: made by `load_fonts`, or null, which does nothing.
            unsafe { DeleteObject(font) };
        }
    }
}

/// The font that Windows uses in messages, at 100% scaling.
fn message_font() -> LOGFONTW {
    // SAFETY: the size of the structure is passed along with it.
    unsafe {
        let mut metrics: NONCLIENTMETRICSW = std::mem::zeroed();
        metrics.cbSize = size_of::<NONCLIENTMETRICSW>() as u32;
        let (size, to) = (metrics.cbSize, (&raw mut metrics).cast());
        SystemParametersInfoForDpi(SPI_GETNONCLIENTMETRICS, size, to, 0, 96);
        metrics.lfMessageFont
    }
}

/// How much bigger than usual Windows shows text. That can be set apart from
/// the scaling, for people who don't see well.
pub fn text_size() -> f32 {
    (message_font().lfHeight.abs() as f32 / 12.0).clamp(1.0, 2.25)
}

// --- Shapes ---

pub unsafe fn fill(dc: HDC, area: &RECT, colour: COLORREF) {
    SetDCBrushColor(dc, colour);
    FillRect(dc, area, GetStockObject(DC_BRUSH));
}

/// A thin frame that shows where the keyboard is.
unsafe fn outline(dc: HDC, area: &RECT, colour: COLORREF) {
    SetDCBrushColor(dc, colour);
    FrameRect(dc, area, GetStockObject(DC_BRUSH));
}

fn inset(area: &RECT, by: i32) -> RECT {
    RECT {
        left: area.left + by,
        top: area.top + by,
        right: area.right - by,
        bottom: area.bottom - by,
    }
}

fn size(area: &RECT) -> (i32, i32) {
    (area.right - area.left, area.bottom - area.top)
}

/// A card or button on a background of the colour `back`. The border is given
/// as its width and colour.
unsafe fn fill_round(
    dc: HDC,
    area: &RECT,
    radius: i32,
    colour: COLORREF,
    (width, border): (i32, COLORREF),
    back: COLORREF,
) {
    fill(dc, area, border);
    fill(dc, &inset(area, width), colour);
    let (box_size, corner) = ((2.0 * radius as f32, 2.0 * radius as f32), radius as f32);
    for (x, y) in (0..radius * radius).map(|i| (i % radius, i / radius)) {
        let edge = outside(x as f32 + 0.5, y as f32 + 0.5, box_size, corner);
        let colour = mix(colour, border, covered(edge + width as f32));
        let colour = mix(colour, back, covered(edge));
        for x in [area.left + x, area.right - 1 - x] {
            for y in [area.top + y, area.bottom - 1 - y] {
                SetPixelV(dc, x, y, colour);
            }
        }
    }
}

/// A card on the window's background.
unsafe fn card(dc: HDC, area: &RECT) {
    let look = Look::get();
    let p = look.palette;
    let border = (look.scale(1), p.line);
    fill_round(dc, area, look.scale(8), p.card, border, p.back);
}

/// Paints every pixel by itself. `colour` gets how far the pixel's middle is
/// from the left and from the top.
unsafe fn paint_pixels(dc: HDC, area: &RECT, colour: impl Fn(f32, f32) -> COLORREF) {
    let (width, height) = size(area);
    let pixels: Vec<u32> = (0..width * height)
        .map(|i| {
            let [red, green, blue, _] =
                colour((i % width) as f32 + 0.5, (i / width) as f32 + 0.5).to_le_bytes();
            u32::from_le_bytes([blue, green, red, 0])
        })
        .collect();
    let mut info: BITMAPINFO = std::mem::zeroed();
    info.bmiHeader.biSize = size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = width;
    info.bmiHeader.biHeight = -height; // from top to bottom
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    SetDIBitsToDevice(
        dc,
        area.left,
        area.top,
        width as u32,
        height as u32,
        0,
        0,
        0,
        height as u32,
        pixels.as_ptr().cast(),
        &info,
        DIB_RGB_COLORS,
    );
}

/// Paints off screen first, so that nothing flickers.
unsafe fn buffered(dc: HDC, area: &RECT, paint: impl FnOnce(HDC)) {
    let (width, height) = size(area);
    let memory = CreateCompatibleDC(dc);
    let bitmap = CreateCompatibleBitmap(dc, width, height);
    let old = SelectObject(memory, bitmap);
    SetWindowOrgEx(memory, area.left, area.top, null_mut());
    paint(memory);
    let (x, y) = (area.left, area.top);
    BitBlt(dc, x, y, width, height, memory, x, y, SRCCOPY);
    SelectObject(memory, old);
    DeleteObject(bitmap);
    DeleteDC(memory);
}

/// Keeps an owner-drawn text or picture from flickering. Windows would wipe it
/// before it asks us to paint it.
pub unsafe fn keep_calm(control: HWND) {
    SetWindowSubclass(control, Some(calm_proc), 1, 0);
}

unsafe extern "system" fn calm_proc(
    control: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => 1,
        WM_SETTEXT => {
            let result = DefWindowProcW(control, message, wparam, lparam);
            InvalidateRect(control, null(), 0);
            result
        }
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let mut item: DRAWITEMSTRUCT = std::mem::zeroed();
            item.hDC = BeginPaint(control, &mut paint);
            item.hwndItem = control;
            item.CtlID = GetDlgCtrlID(control) as u32;
            GetClientRect(control, &mut item.rcItem);
            let id = item.CtlID as WPARAM;
            SendMessageW(
                GetParent(control),
                WM_DRAWITEM,
                id,
                &raw const item as LPARAM,
            );
            EndPaint(control, &paint);
            0
        }
        _ => DefSubclassProc(control, message, wparam, lparam),
    }
}

/// The app's icon.
pub unsafe fn app_icon(dc: HDC, area: &RECT) {
    let back = Look::get().palette.back;
    let (size, _) = size(area);
    paint_pixels(dc, area, |x, y| {
        let ([red, green, blue], opaque) = icon::pixel(size as usize, x as usize, y as usize);
        mix(u32::from_le_bytes([red, green, blue, 0]), back, opaque)
    });
}

/// How something does, as a colour.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Tone {
    Quick,
    Late,
    Bad,
    /// Doesn't count, or isn't there.
    Faint,
    Good,
}

impl Tone {
    fn colour(self, p: &Palette) -> COLORREF {
        match self {
            Tone::Quick => p.accent,
            Tone::Late => p.late,
            Tone::Bad => p.bad,
            Tone::Faint => p.faint,
            Tone::Good => p.good,
        }
    }

    pub fn of(bar: &Bar) -> Self {
        match bar {
            Bar { counts: false, .. } => Tone::Faint,
            Bar { height, .. } if *height == f32::INFINITY => Tone::Bad,
            Bar { height, .. } if *height > 1.0 => Tone::Late,
            _ => Tone::Quick,
        }
    }
}

impl From<Rating> for Tone {
    fn from(rating: Rating) -> Self {
        match rating {
            Rating::Good => Tone::Good,
            Rating::Fair => Tone::Late,
            Rating::Poor => Tone::Bad,
        }
    }
}

/// The symbol from the icon as a sign of how the connection does.
#[derive(Clone, Copy, PartialEq)]
pub struct Emblem {
    /// How late its right half comes, up to 1.
    pub lag: f32,
    pub tone: Tone,
}

pub unsafe fn emblem(dc: HDC, area: &RECT, emblem: Emblem) {
    let p = Look::get().palette;
    let (size, _) = size(area);
    let ring = size as f32 / 7.5;
    let symbol = Symbol {
        x: (size / 2) as f32,
        y: size as f32 / 2.0 + 2.1 * ring,
        ring,
        lag: emblem.lag,
    };
    let right = emblem.tone.colour(&p);
    let (left, source) = if emblem.tone == Tone::Good {
        (right, right)
    } else {
        (p.accent, p.strong)
    };
    paint_pixels(dc, area, |x, y| {
        let parts = [source, left, left, right, right].into_iter();
        let covers = parts.zip(symbol.covers(x, y));
        covers.fold(p.back, |under, (colour, share)| mix(colour, under, share))
    });
}

// --- Text ---

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain([0]).collect()
}

/// A control's text.
pub unsafe fn text_of(control: HWND) -> String {
    let mut text = vec![0u16; GetWindowTextLengthW(control) as usize + 1];
    let length = GetWindowTextW(control, text.as_mut_ptr(), text.len() as i32);
    String::from_utf16_lossy(&text[..length as usize])
}

/// Writes in a single line, placed as `flags` say.
unsafe fn write(dc: HDC, area: &RECT, text: &str, font: Font, colour: COLORREF, flags: u32) {
    let old = SelectObject(dc, Look::get().fonts[font as usize]);
    SetBkMode(dc, TRANSPARENT as i32);
    SetTextColor(dc, colour);
    let flags = flags | DT_SINGLELINE | DT_VCENTER;
    DrawTextW(dc, wide(text).as_ptr(), -1, &mut { *area }, flags);
    SelectObject(dc, old);
}

unsafe fn measure(dc: HDC, text: &str, font: Font) -> i32 {
    let old = SelectObject(dc, Look::get().fonts[font as usize]);
    let (text, mut size) = (wide(text), SIZE { cx: 0, cy: 0 });
    GetTextExtentPoint32W(dc, text.as_ptr(), text.len() as i32 - 1, &mut size);
    SelectObject(dc, old);
    size.cx
}

/// How wide a control's text gets, without the mark of its shortcut.
pub fn text_width(text: &str, font: Font) -> i32 {
    // SAFETY: a screen-compatible DC of our own, to measure with.
    unsafe {
        let dc = CreateCompatibleDC(null_mut());
        let width = measure(dc, &text.replace('&', ""), font);
        DeleteDC(dc);
        width
    }
}

/// Text in one font and colour.
type Run<'a> = (Font, COLORREF, &'a str);

/// Writes one run after another, wrapped at words, and returns where they end.
/// With `draw` off, it only finds that out.
unsafe fn write_runs(dc: HDC, area: &RECT, runs: &[Run], centred: bool, draw: bool) -> i32 {
    let room = area.right - area.left;
    // How wide each line gets, and its words with how far they are from its start.
    let mut lines = vec![(0, Vec::new())];
    for &(font, colour, text) in runs {
        let space = measure(dc, " ", font);
        for word in text.split(' ') {
            let width = measure(dc, word, font);
            let (used, words) = lines.last_mut().expect("starts with a line");
            let x = if words.is_empty() { 0 } else { *used + space };
            if x > 0 && x + width > room {
                lines.push((width, vec![(0, font, colour, word)]));
            } else {
                *used = x + width;
                words.push((x, font, colour, word));
            }
        }
    }
    let look = Look::get();
    let height = look.scale(Font::ALL[runs[0].0 as usize].2);
    let mut y = area.top;
    for (used, words) in lines {
        let start = area.left + if centred { (room - used) / 2 } else { 0 };
        for (x, font, colour, word) in words.into_iter().filter(|_| draw) {
            let line = RECT {
                left: start + x,
                top: y,
                right: area.right,
                bottom: y + height,
            };
            write(dc, &line, word, font, colour, DT_NOPREFIX | DT_NOCLIP);
        }
        y += height;
    }
    y
}

/// The ways to set a text of several lines.
#[derive(Clone, Copy, PartialEq)]
pub enum Style {
    /// A headline and what there is to say.
    Story,
    /// The same, centred.
    Welcome,
    /// A title. A second line continues it, but less loudly.
    Title,
    /// A highlighted card with what to do next, below a title.
    Next,
    /// A card with side notes, which each begin with a sentence in bold.
    Notes,
    /// A side note without a card.
    Status,
    /// Small and centred.
    Credit,
}

impl Style {
    pub const ALL: [Style; 7] = [
        Style::Story,
        Style::Welcome,
        Style::Title,
        Style::Next,
        Style::Notes,
        Style::Status,
        Style::Credit,
    ];

    /// The space between the edges and the text.
    fn padding(self) -> (i32, i32) {
        match self {
            Style::Next => (PADDING, 10),
            Style::Notes => (PADDING, 12),
            _ => (0, 0),
        }
    }

    /// Splits a text into paragraphs, each with the space above it.
    fn paragraphs<'a>(self, text: &'a str) -> Vec<(i32, Vec<Run<'a>>)> {
        let p = Look::get().palette;
        let paragraph = |(i, line): (usize, &'a str)| match self {
            Style::Story | Style::Welcome if i == 0 => (0, vec![(Font::Headline, p.strong, line)]),
            Style::Story => (3, vec![(Font::Normal, p.text, line)]),
            Style::Welcome => (6, vec![(Font::Normal, p.text, line)]),
            Style::Title if i == 0 => (0, vec![(Font::Bold, p.strong, line)]),
            Style::Title => (0, vec![(Font::Normal, p.muted, line)]),
            Style::Next if i == 0 => (0, vec![(Font::Bold, p.on_tint(p.accent), line)]),
            Style::Next => (0, vec![(Font::Normal, p.text, line)]),
            Style::Notes => {
                let (lead, rest) = line.split_at(line.find(". ").map_or(line.len(), |at| at + 1));
                let mut runs = vec![(Font::SmallBold, p.text, lead)];
                runs.extend(
                    rest.strip_prefix(' ')
                        .map(|rest| (Font::Small, p.muted, rest)),
                );
                (if i == 0 { 0 } else { 6 }, runs)
            }
            Style::Status => (0, vec![(Font::Small, p.muted, line)]),
            Style::Credit => (0, vec![(Font::Tiny, p.muted, line)]),
        };
        let paragraphs = text.lines().enumerate().map(paragraph);
        if self == Style::Title {
            vec![(0, paragraphs.flat_map(|(_, runs)| runs).collect())]
        } else {
            paragraphs.collect()
        }
    }

    unsafe fn write(self, dc: HDC, area: &RECT, text: &str, draw: bool) -> i32 {
        let look = Look::get();
        let (x, y) = self.padding();
        let mut rest = RECT {
            left: area.left + look.scale(x),
            top: area.top + look.scale(y),
            right: area.right - look.scale(x),
            bottom: area.bottom,
        };
        let centred = matches!(self, Style::Welcome | Style::Credit);
        for (above, runs) in self.paragraphs(text) {
            rest.top += look.scale(above);
            rest.top = write_runs(dc, &rest, &runs, centred, draw);
        }
        rest.top + look.scale(y)
    }

    /// How much height a text takes at this width.
    pub fn height(self, text: &str, width: i32) -> i32 {
        let area = RECT {
            left: 0,
            top: 0,
            right: width,
            bottom: 0,
        };
        // SAFETY: a screen-compatible DC of our own, to measure with.
        unsafe {
            let dc = CreateCompatibleDC(null_mut());
            let height = self.write(dc, &area, text, false);
            DeleteDC(dc);
            height
        }
    }

    pub unsafe fn paint(self, dc: HDC, area: &RECT, text: &str) {
        let look = Look::get();
        let p = look.palette;
        buffered(dc, area, |dc| {
            match self {
                Style::Notes => card(dc, area),
                Style::Next => {
                    let (colour, line) = p.tint(p.accent);
                    let border = (look.scale(1), line);
                    fill_round(dc, area, look.scale(8), colour, border, p.back);
                }
                _ => fill(dc, area, p.back),
            }
            self.write(dc, area, text, true);
        });
    }
}

// --- Graphs ---

/// How one part of the connection does.
#[derive(Default)]
pub struct Row {
    pub name: &'static str,
    /// `None` while that is still open.
    pub rating: Option<Rating>,
    pub numbers: String,
    pub bars: Vec<Bar>,
    /// How many of them there is room for.
    pub room: usize,
}

/// A card with a graph.
pub unsafe fn row(dc: HDC, area: &RECT, row: &Row) {
    let look = Look::get();
    let p = look.palette;
    let s = |n| look.scale(n);
    buffered(dc, area, |dc| {
        card(dc, area);
        let inside = RECT {
            left: area.left + s(PADDING),
            right: area.right - s(PADDING),
            ..*area
        };
        let head = RECT {
            top: area.top + s(9),
            bottom: area.top + s(29),
            ..inside
        };
        write(dc, &head, row.name, Font::Bold, p.strong, DT_LEFT);
        write(dc, &head, &row.numbers, Font::Small, p.muted, DT_RIGHT);
        if let Some(rating) = row.rating {
            let (word, colour) = (format!("{rating:?}"), Tone::from(rating).colour(&p));
            let left = head.left + measure(dc, row.name, Font::Bold) + s(8);
            let chip = RECT {
                left,
                top: head.top + s(2),
                right: left + measure(dc, &word, Font::TinyBold) + s(14),
                bottom: head.bottom - s(1),
            };
            let (tint, line) = p.tint(colour);
            let border = if p.contrast { (s(1), line) } else { (0, tint) };
            let radius = (chip.bottom - chip.top) / 2;
            fill_round(dc, &chip, radius, tint, border, p.card);
            write(
                dc,
                &chip,
                &word,
                Font::TinyBold,
                p.on_tint(colour),
                DT_CENTER,
            );
        }

        let graph = RECT {
            top: head.bottom + s(6),
            bottom: area.bottom - s(11),
            ..inside
        };
        let (width, height) = size(&graph);
        if height < s(12) {
            return; // long texts above can leave no room
        }
        let room = row.room.max(1) as i32;
        let x = |place: i32| graph.left + width * place / room;
        for (place, bar) in (0..room).zip(&row.bars) {
            let tall = (LATE_AT * bar.height.powf(0.66) * height as f32) as i32;
            let area = RECT {
                left: x(place),
                top: graph.bottom - tall.clamp(s(2), height),
                right: x(place + 1) - s(1),
                bottom: graph.bottom,
            };
            fill(dc, &area, Tone::of(bar).colour(&p));
        }
        let top = graph.bottom - (LATE_AT * height as f32) as i32;
        for left in (graph.left..graph.right).step_by(s(6) as usize) {
            let dash = RECT {
                left,
                top,
                right: (left + s(3)).min(graph.right),
                bottom: top + s(1),
            };
            fill(dc, &dash, p.muted);
        }
    });
}

/// Says what the colours in the graphs stand for: quick, late and lost replies,
/// and those that don't count. What follows after these four says how long a bar
/// is.
pub unsafe fn legend(dc: HDC, area: &RECT, text: &str) {
    let look = Look::get();
    let p = look.palette;
    let s = |n| look.scale(n);
    buffered(dc, area, |dc| {
        fill(dc, area, p.back);
        let mut rest = *area;
        let tones = [Tone::Quick, Tone::Late, Tone::Bad, Tone::Faint];
        let mut parts = text.split(", ");
        for (tone, name) in tones.into_iter().zip(&mut parts) {
            let top = (area.top + area.bottom - s(8)) / 2 + s(1);
            let mark = RECT {
                left: rest.left,
                top,
                right: rest.left + s(8),
                bottom: top + s(8),
            };
            let colour = tone.colour(&p);
            fill_round(dc, &mark, s(2), colour, (0, colour), p.back);
            rest.left = mark.right + s(5);
            write(dc, &rest, name, Font::Tiny, p.muted, DT_LEFT);
            rest.left += measure(dc, name, Font::Tiny) + s(11);
        }
        let length = parts.next().unwrap_or_default();
        if rest.left + measure(dc, length, Font::Tiny) <= rest.right {
            write(dc, &rest, length, Font::Tiny, p.muted, DT_RIGHT);
        }
    });
}

/// How much of a check is done, up to 1.
pub unsafe fn progress(dc: HDC, area: &RECT, share: f32) {
    let p = Look::get().palette;
    let (width, height) = size(area);
    let (whole, round) = ((width as f32, height as f32), height as f32 / 2.0);
    let done = (whole.0 * share).max(whole.1);
    paint_pixels(dc, area, |x, y| {
        let track = mix(p.line, p.back, covered(outside(x, y, whole, round)));
        mix(
            p.accent,
            track,
            covered(outside(x, y, (done, whole.1), round)),
        )
    });
}

// --- Buttons, switches and theme previews ---

/// What a button looks like. The number belongs to the control.
#[derive(Clone, Copy, PartialEq)]
pub enum Kind {
    Normal,
    /// The one to press next.
    Main,
    /// Lies on a card.
    OnCard,
    /// Lies on the card with the next step.
    OnNext,
    Link,
}

/// Sets a button's own number: its kind, or the theme that it previews.
pub fn set_number(button: HWND, number: isize) {
    // SAFETY: nothing else uses that number.
    unsafe {
        if SetWindowLongPtrW(button, GWLP_USERDATA, number) != number {
            InvalidateRect(button, null(), 0);
        }
    }
}

struct State {
    checked: bool,
    pushed: bool,
    usable: bool,
    /// The mouse is over it.
    hot: bool,
    /// The keyboard is on it, and Windows wants that to be seen.
    focused: bool,
    /// How to write its text: with the shortcut underlined, or not.
    prefix: u32,
}

impl State {
    unsafe fn of(control: HWND) -> Self {
        let state = SendMessageW(control, BM_GETSTATE, 0, 0) as u32;
        let hidden = SendMessageW(control, WM_QUERYUISTATE, 0, 0) as u32;
        let usable = IsWindowEnabled(control) != 0;
        State {
            checked: state & BST_CHECKED != 0,
            pushed: state & BST_PUSHED != 0,
            usable,
            hot: usable && state & BST_HOT != 0,
            focused: GetFocus() == control && hidden & UISF_HIDEFOCUS == 0,
            prefix: if hidden & UISF_HIDEACCEL != 0 {
                DT_HIDEPREFIX
            } else {
                0
            },
        }
    }
}

/// Answers NM_CUSTOMDRAW.
pub unsafe fn button(item: &NMCUSTOMDRAW) -> LRESULT {
    if ![CDDS_PREERASE, CDDS_PREPAINT].contains(&item.dwDrawStage) {
        return 0;
    }
    let (button, area) = (item.hdr.hwndFrom, &item.rc);
    let (text, state) = (text_of(button), State::of(button));
    let number = GetWindowLongPtrW(button, GWLP_USERDATA);
    buffered(item.hdc, area, |dc| {
        fill(dc, area, Look::get().palette.back);
        match GetWindowLongW(button, GWL_STYLE) & BS_TYPEMASK {
            BS_AUTOCHECKBOX => draw_switch(dc, area, &text, &state),
            BS_AUTORADIOBUTTON => {
                draw_preview(dc, area, &text, &state, Theme::ALL[number as usize])
            }
            _ if number == Kind::Link as isize => draw_link(dc, area, &text, &state),
            _ => draw_button(dc, area, &text, &state, number),
        }
    });
    CDRF_SKIPDEFAULT as LRESULT
}

unsafe fn draw_button(dc: HDC, area: &RECT, text: &str, state: &State, kind: isize) {
    let look = Look::get();
    let p = look.palette;
    let s = |n| look.scale(n);
    let is = |other: Kind| kind == other as isize;
    let main = is(Kind::Main);
    let (back, line) = if is(Kind::OnNext) {
        p.tint(p.accent)
    } else {
        (if is(Kind::OnCard) { p.card } else { p.back }, p.line)
    };
    let (colour, on_it, font) = if main {
        (p.accent, p.on_accent, Font::Bold)
    } else {
        (p.card, p.strong, Font::Normal)
    };
    let colour = match state {
        _ if p.contrast => colour,
        State { pushed: true, .. } => mix(colour, p.strong, 0.82),
        State { hot: true, .. } => mix(colour, p.strong, 0.92),
        _ => colour,
    };
    if state.focused {
        fill_round(dc, area, s(6), back, (s(2), p.strong), back);
        let inner = inset(area, s(3));
        fill_round(dc, &inner, s(3), colour, (0, colour), back);
    } else {
        let border = if main { (0, colour) } else { (s(1), line) };
        fill_round(dc, area, s(6), colour, border, back);
    }
    write(dc, area, text, font, on_it, DT_CENTER | state.prefix);
}

/// A card with a name, below it what that does, and a switch.
unsafe fn draw_switch(dc: HDC, area: &RECT, text: &str, state: &State) {
    let look = Look::get();
    let p = look.palette;
    let s = |n| look.scale(n);
    let border = match state {
        State { focused: true, .. } => (s(2), p.strong),
        State { hot: true, .. } => (s(1), p.muted),
        _ => (s(1), p.line),
    };
    fill_round(dc, area, s(8), p.card, border, p.back);

    let (name, about) = text.split_once('\n').unwrap_or((text, ""));
    let middle = (area.top + area.bottom) / 2;
    let top = middle - s(if about.is_empty() { 9 } else { 17 });
    let line = |from: i32, to: i32| RECT {
        left: area.left + s(14),
        top: top + s(from),
        right: area.right - s(14),
        bottom: top + s(to),
    };
    let colour = if state.usable { p.strong } else { p.faint };
    write(dc, &line(0, 18), name, Font::Normal, colour, state.prefix);
    write(dc, &line(18, 34), about, Font::Small, p.muted, DT_NOPREFIX);

    let (width, height) = (s(SWITCH.0), s(SWITCH.1));
    let top = middle - height / 2;
    let switch = RECT {
        left: area.right - s(14) - width,
        top,
        right: area.right - s(14),
        bottom: top + height,
    };
    let (edge, inside, knob) = match (state.checked, state.usable) {
        (true, true) => (p.accent, p.accent, p.on_accent),
        (true, false) => (p.faint, p.faint, p.card),
        (false, true) => (p.muted, p.card, p.muted),
        (false, false) => (p.faint, p.card, p.faint),
    };
    let (whole, round) = ((width as f32, height as f32), height as f32 / 2.0);
    let x_of_knob = if state.checked {
        whole.0 - round
    } else {
        round
    };
    paint_pixels(dc, &switch, |x, y| {
        let from_edge = outside(x, y, whole, round);
        let colour = mix(edge, p.card, covered(from_edge));
        let colour = mix(inside, colour, covered(from_edge + s(1) as f32));
        let from_knob = (x - x_of_knob).hypot(y - round) - 0.6 * round;
        mix(knob, colour, covered(from_knob))
    });
}

/// A small picture of the window in a theme, and the theme's name below it.
unsafe fn draw_preview(dc: HDC, area: &RECT, text: &str, state: &State, theme: Theme) {
    let look = Look::get();
    let p = look.palette;
    let s = |n| look.scale(n);
    let picture = RECT {
        left: area.left + s(RING),
        top: area.top + s(RING),
        right: area.right - s(RING),
        bottom: area.top + s(RING + 44),
    };
    if state.checked {
        let ring = inset(&picture, -s(RING));
        fill_round(dc, &ring, s(10), p.back, (s(2), p.accent), p.back);
    }
    let sizes = size(&picture);
    let (width, height) = (sizes.0 as f32, sizes.1 as f32);
    let unit = look.dpi as f32 / 96.0;
    let picture_of = |p: Palette, x: f32, y: f32| {
        let bar = |left: f32, colour, under| {
            let (x, y) = (x - left * unit, y - height + 14.0 * unit);
            mix(
                colour,
                under,
                covered(outside(x, y, (16.0 * unit, 6.0 * unit), 2.0 * unit)),
            )
        };
        let size = (width - 16.0 * unit, 14.0 * unit);
        let from_card = outside(x - 8.0 * unit, y - 8.0 * unit, size, 3.0 * unit);
        let colour = mix(p.line, p.back, covered(from_card));
        let colour = mix(p.card, colour, covered(from_card + unit));
        bar(26.0, p.late, bar(8.0, p.accent, colour))
    };
    let edge = if state.hot { p.muted } else { p.line };
    paint_pixels(dc, &picture, |x, y| {
        let colour = if theme == Theme::MatchWindows {
            // Half of each, divided by a slanting line.
            let beyond = (width / 2.0 - x) - 0.45 * (y - height / 2.0);
            mix(
                picture_of(DARK, x, y),
                picture_of(LIGHT, x, y),
                covered(0.9 * beyond),
            )
        } else {
            picture_of(Palette::plain(theme), x, y)
        };
        let from_edge = outside(x, y, (width, height), 7.0 * unit);
        let colour = mix(colour, edge, covered(from_edge + unit));
        mix(colour, p.back, covered(from_edge))
    });

    let label = RECT {
        top: picture.bottom + s(RING + 3),
        ..*area
    };
    let colour = if state.checked { p.strong } else { p.muted };
    let mut bottom = label.top;
    for line in text.lines() {
        let line = [(Font::Tiny, colour, line)];
        let area = RECT {
            top: bottom,
            ..label
        };
        bottom = write_runs(dc, &area, &line, true, true);
    }
    if state.focused {
        outline(
            dc,
            &RECT {
                bottom: bottom + s(2),
                ..label
            },
            p.strong,
        );
    }
}

unsafe fn draw_link(dc: HDC, area: &RECT, text: &str, state: &State) {
    let look = Look::get();
    let colour = look.palette.link();
    write(
        dc,
        area,
        text,
        Font::Normal,
        colour,
        DT_CENTER | state.prefix,
    );
    if state.hot || look.palette.contrast {
        let line = RECT {
            top: area.bottom - look.scale(2),
            bottom: area.bottom - look.scale(1),
            ..inset(area, look.scale(4))
        };
        fill(dc, &line, colour);
    }
    if state.focused {
        outline(dc, area, look.palette.strong);
    }
}

// --- Tabs ---

/// Takes over the painting of a tab control. Below the tabs it shows nothing.
pub unsafe fn paint_tabs(tabs: HWND) {
    SetWindowSubclass(tabs, Some(tabs_proc), 1, 0);
}

unsafe extern "system" fn tabs_proc(
    tabs: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    _: usize,
) -> LRESULT {
    match message {
        WM_ERASEBKGND => return 1,
        WM_PAINT => {
            let mut paint: PAINTSTRUCT = std::mem::zeroed();
            let dc = BeginPaint(tabs, &mut paint);
            let mut area: RECT = std::mem::zeroed();
            GetClientRect(tabs, &mut area);
            buffered(dc, &area, |dc| draw_tabs(dc, tabs, &area));
            EndPaint(tabs, &paint);
            return 0;
        }
        _ => {}
    }
    let result = DefSubclassProc(tabs, message, wparam, lparam);
    match message {
        // The control itself only repaints what its own look would change.
        WM_SETFOCUS | WM_KILLFOCUS | WM_UPDATEUISTATE | TCM_SETCURSEL => {
            InvalidateRect(tabs, null(), 0);
        }
        WM_MOUSEMOVE | WM_MOUSELEAVE => {
            let mut hot = 0; // the tab under the mouse, counted from 1
            if message == WM_MOUSEMOVE {
                let mut mouse: TCHITTESTINFO = std::mem::zeroed();
                mouse.pt.x = i32::from(lparam as i16);
                mouse.pt.y = i32::from((lparam >> 16) as i16);
                hot = SendMessageW(tabs, TCM_HITTEST, 0, &raw mut mouse as LPARAM) + 1;
                TrackMouseEvent(&mut TRACKMOUSEEVENT {
                    cbSize: size_of::<TRACKMOUSEEVENT>() as u32,
                    dwFlags: TME_LEAVE,
                    hwndTrack: tabs,
                    dwHoverTime: 0,
                });
            }
            if SetWindowLongPtrW(tabs, GWLP_USERDATA, hot) != hot {
                InvalidateRect(tabs, null(), 0);
            }
        }
        _ => {}
    }
    result
}

unsafe fn draw_tabs(dc: HDC, tabs: HWND, area: &RECT) {
    let look = Look::get();
    let p = look.palette;
    let s = |n| look.scale(n);
    let border = if p.contrast {
        (s(1), p.line)
    } else {
        (0, p.track)
    };
    fill_round(dc, area, s(8), p.track, border, p.back);

    let focused = State::of(tabs).focused;
    let selected = SendMessageW(tabs, TCM_GETCURSEL, 0, 0) as i32;
    let hot = GetWindowLongPtrW(tabs, GWLP_USERDATA) as i32 - 1;
    let count = SendMessageW(tabs, TCM_GETITEMCOUNT, 0, 0) as i32;
    let whole = inset(area, s(3));
    for i in 0..count {
        let mut name = [0u16; 32];
        let mut item: TCITEMW = std::mem::zeroed();
        item.mask = TCIF_TEXT;
        item.pszText = name.as_mut_ptr();
        item.cchTextMax = name.len() as i32;
        SendMessageW(tabs, TCM_GETITEMW, i as WPARAM, &raw mut item as LPARAM);
        let length = name.iter().position(|c| *c == 0).unwrap_or(0);
        let name = String::from_utf16_lossy(&name[..length]);

        let x = |i| whole.left + (whole.right - whole.left) * i / count;
        let tab = RECT {
            left: x(i),
            right: x(i + 1),
            ..whole
        };
        let (font, colour) = match i {
            _ if i == selected && p.contrast => (Font::Bold, p.on_accent),
            _ if i == selected => (Font::Bold, p.strong),
            _ if i == hot => (Font::Normal, p.strong),
            _ => (Font::Normal, p.muted),
        };
        if i == selected {
            let border = if focused {
                (s(2), p.strong)
            } else {
                (0, p.thumb)
            };
            fill_round(dc, &tab, s(6), p.thumb, border, p.track);
        }
        write(dc, &tab, &name, font, colour, DT_CENTER);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn text_wraps_at_words() {
        let mut look = Look::get();
        look.load_fonts();
        look.set();
        let story = |text: &str, width| Style::Story.height(text, width);
        assert_eq!(story("One", 300), 26);
        assert_eq!(story("One\nTwo", 300), 26 + 3 + 18);
        let long = "One\nDo something about it, then look again";
        assert_eq!(story(long, 1000), 26 + 3 + 18);
        assert_eq!(story(long, 160), 26 + 3 + 2 * 18);
        assert_eq!(Style::Title.height("One\nand two", 300), 18);
        assert_eq!(
            Style::Notes.height("One. Two\nThree. Four", 300),
            2 * 12 + 2 * 17 + 6
        );
        look.delete_fonts();
    }

    #[test]
    fn colours_of_bars() {
        let tone = |height, counts| Tone::of(&Bar { height, counts });
        assert_eq!(tone(1.0, true), Tone::Quick);
        assert_eq!(tone(1.1, true), Tone::Late);
        assert_eq!(tone(f32::INFINITY, true), Tone::Bad);
        assert_eq!(tone(f32::INFINITY, false), Tone::Faint);
    }
}
