//! The window's colours. If Windows shows a contrast theme, that one counts
//! instead.
//!
//! Gruvbox is by morhetz, and its base16 version by Dawid Kurek
//! (licenses/gruvbox.txt).

use std::ptr::null_mut;

use windows_sys::Win32::Foundation::{COLORREF, HWND};
use windows_sys::Win32::Graphics::Dwm::*;
use windows_sys::Win32::Graphics::Gdi::*;
use windows_sys::Win32::UI::Accessibility::{HCF_HIGHCONTRASTON, HIGHCONTRASTW};
use windows_sys::Win32::UI::WindowsAndMessaging::*;

use lagnosis::settings::{windows_is_dark, Theme};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    pub back: COLORREF,
    /// Cards and most buttons, and the line around them.
    pub card: COLORREF,
    pub line: COLORREF,
    /// Behind the tabs, and the one that is open.
    pub track: COLORREF,
    pub thumb: COLORREF,
    /// What can't be used, and bars that don't count.
    pub faint: COLORREF,
    pub muted: COLORREF,
    pub text: COLORREF,
    pub strong: COLORREF,
    /// The main button, switches and quick replies.
    pub accent: COLORREF,
    pub on_accent: COLORREF,
    pub good: COLORREF,
    pub late: COLORREF,
    pub bad: COLORREF,
    /// From a contrast theme: colours must not be mixed, and shapes need lines.
    pub contrast: bool,
}

pub const LIGHT: Palette = Palette {
    back: rgb(0xf4f5f7),
    card: rgb(0xffffff),
    line: rgb(0xe2e5ea),
    track: rgb(0xe7e9ee),
    thumb: rgb(0xffffff),
    faint: rgb(0xb4bac5),
    muted: rgb(0x5a6270),
    text: rgb(0x2b303a),
    strong: rgb(0x11141a),
    accent: rgb(0x1f5fbf),
    on_accent: rgb(0xffffff),
    good: rgb(0x197a48),
    late: rgb(0xd9680f),
    bad: rgb(0xc4291c),
    contrast: false,
};

pub const DARK: Palette = Palette {
    back: rgb(0x191b20),
    card: rgb(0x23262d),
    line: rgb(0x343842),
    track: rgb(0x23262d),
    thumb: rgb(0x3a3f4a),
    faint: rgb(0x59606d),
    muted: rgb(0x9ca4b2),
    text: rgb(0xd3d8e0),
    strong: rgb(0xf2f4f8),
    accent: rgb(0x8db7ff),
    on_accent: rgb(0x101c31),
    good: rgb(0x62d095),
    late: rgb(0xff9a4d),
    bad: rgb(0xff6e61),
    contrast: false,
};

const GRUVBOX_LIGHT: Palette = Palette {
    back: rgb(0xf9f5d7),
    card: rgb(0xfbf1c7),
    line: rgb(0xd5c4a1),
    track: rgb(0xebdbb2),
    thumb: rgb(0xf9f5d7),
    faint: rgb(0xbdae93),
    muted: rgb(0x665c54),
    text: rgb(0x504945),
    strong: rgb(0x3c3836),
    accent: rgb(0x076678),
    on_accent: rgb(0xf9f5d7),
    good: rgb(0x79740e),
    late: rgb(0xaf3a03),
    bad: rgb(0x9d0006),
    contrast: false,
};

const GRUVBOX_DARK: Palette = Palette {
    back: rgb(0x1d2021),
    card: rgb(0x282828),
    line: rgb(0x504945),
    track: rgb(0x282828),
    thumb: rgb(0x504945),
    faint: rgb(0x665c54),
    muted: rgb(0xbdae93),
    text: rgb(0xd5c4a1),
    strong: rgb(0xebdbb2),
    accent: rgb(0x83a598),
    on_accent: rgb(0x1d2021),
    good: rgb(0xb8bb26),
    late: rgb(0xfe8019),
    bad: rgb(0xfb4934),
    contrast: false,
};

/// From 0xRRGGBB to the other way round, as Windows wants it.
const fn rgb(colour: u32) -> COLORREF {
    colour >> 16 | colour & 0xff00 | (colour & 0xff) << 16
}

/// `share` of one colour and the rest of the other.
pub fn mix(colour: COLORREF, other: COLORREF, share: f32) -> COLORREF {
    let (a, b) = (colour.to_le_bytes(), other.to_le_bytes());
    let mixed = [0, 1, 2, 3].map(|i| {
        let (a, b) = (f32::from(a[i]), f32::from(b[i]));
        (b + (a - b) * share).round() as u8
    });
    u32::from_le_bytes(mixed)
}

impl Palette {
    /// What to paint the window with.
    pub fn of(theme: Theme) -> Self {
        if contrast_theme_is_on() {
            Self::of_contrast_theme()
        } else {
            Self::plain(theme)
        }
    }

    /// The theme's own colours.
    pub fn plain(theme: Theme) -> Self {
        match theme {
            Theme::MatchWindows if windows_is_dark() => DARK,
            Theme::MatchWindows | Theme::Light => LIGHT,
            Theme::Dark => DARK,
            Theme::GruvboxLight => GRUVBOX_LIGHT,
            Theme::GruvboxDark => GRUVBOX_DARK,
        }
    }

    fn of_contrast_theme() -> Self {
        // SAFETY: only looks up colours.
        let [back, faint, text, link, accent, on_accent] = [
            COLOR_WINDOW,
            COLOR_GRAYTEXT,
            COLOR_WINDOWTEXT,
            COLOR_HOTLIGHT,
            COLOR_HIGHLIGHT,
            COLOR_HIGHLIGHTTEXT,
        ]
        .map(|colour| unsafe { GetSysColor(colour) });
        Palette {
            back,
            card: back,
            line: text,
            track: back,
            thumb: accent,
            faint,
            muted: text,
            text,
            strong: text,
            accent,
            on_accent,
            good: text,
            late: text,
            bad: link,
            contrast: true,
        }
    }

    /// The accent colour for text.
    pub fn link(&self) -> COLORREF {
        if self.contrast {
            self.text
        } else {
            self.accent
        }
    }

    /// What to put behind something in this colour, and around it.
    pub fn tint(&self, colour: COLORREF) -> (COLORREF, COLORREF) {
        if self.contrast {
            (self.card, self.line)
        } else {
            (mix(colour, self.card, 0.13), mix(colour, self.card, 0.36))
        }
    }

    /// This colour for text on its own tint.
    pub fn on_tint(&self, colour: COLORREF) -> COLORREF {
        if self.contrast {
            self.text
        } else {
            mix(colour, self.strong, 0.7)
        }
    }

    /// Gives the title bar the same colours. Before Windows 11 it can only be
    /// dark or light.
    pub fn dress(&self, window: HWND) {
        let [caption, text, border] = if self.contrast {
            [DWMWA_COLOR_DEFAULT; 3]
        } else {
            [self.back, self.strong, self.line]
        };
        let is_dark = !self.contrast && self.back & 0xff < 0x80;
        for (what, value) in [
            (DWMWA_USE_IMMERSIVE_DARK_MODE, is_dark.into()),
            (DWMWA_CAPTION_COLOR, caption),
            (DWMWA_TEXT_COLOR, text),
            (DWMWA_BORDER_COLOR, border),
        ] {
            // SAFETY: each of these is four bytes long. Windows refuses what it
            // doesn't know, and then the title bar stays as it is.
            unsafe { DwmSetWindowAttribute(window, what as u32, (&raw const value).cast(), 4) };
        }
        // Windows 10 only repaints the title bar if its frame changes.
        let flags = SWP_FRAMECHANGED | SWP_NOMOVE | SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE;
        // SAFETY: plain call for one of our own windows.
        unsafe { SetWindowPos(window, null_mut(), 0, 0, 0, 0, flags) };
    }
}

fn contrast_theme_is_on() -> bool {
    // SAFETY: the size of the structure is passed along with it.
    unsafe {
        let mut contrast: HIGHCONTRASTW = std::mem::zeroed();
        contrast.cbSize = size_of::<HIGHCONTRASTW>() as u32;
        let to = (&raw mut contrast).cast();
        SystemParametersInfoW(SPI_GETHIGHCONTRAST, contrast.cbSize, to, 0) != 0
            && contrast.dwFlags & HCF_HIGHCONTRASTON != 0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The contrast between two colours as defined for websites (WCAG).
    fn contrast(a: COLORREF, b: COLORREF) -> f32 {
        let brightness = |colour: COLORREF| {
            let [r, g, b, _] = colour.to_le_bytes().map(|part| {
                let part = f32::from(part) / 255.0;
                if part <= 0.04045 {
                    part / 12.92
                } else {
                    ((part + 0.055) / 1.055).powf(2.4)
                }
            });
            0.2126 * r + 0.7152 * g + 0.0722 * b + 0.05
        };
        let (a, b) = (brightness(a), brightness(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn everything_can_be_read() {
        for theme in [
            Theme::Light,
            Theme::Dark,
            Theme::GruvboxLight,
            Theme::GruvboxDark,
        ] {
            let p = Palette::plain(theme);
            let mut text = vec![
                (p.strong, p.thumb),
                (p.muted, p.track),
                (p.on_accent, p.accent),
                (p.link(), p.back),
                (p.text, p.tint(p.accent).0),
            ];
            for on in [p.back, p.card] {
                text.extend([p.strong, p.text, p.muted].map(|what| (what, on)));
            }
            for colour in [p.accent, p.good, p.late, p.bad] {
                text.push((p.on_tint(colour), p.tint(colour).0));
            }
            for (what, on) in text {
                let contrast = contrast(what, on);
                assert!(
                    contrast >= 4.5,
                    "{theme:?}: {what:06x} on {on:06x}: {contrast}"
                );
            }
            // Shapes need less.
            for what in [p.accent, p.good, p.late, p.bad] {
                for on in [p.back, p.card] {
                    let contrast = contrast(what, on);
                    assert!(
                        contrast >= 3.0,
                        "{theme:?}: {what:06x} on {on:06x}: {contrast}"
                    );
                }
            }
        }
        assert!((contrast(rgb(0xffffff), rgb(0x000000)) - 21.0).abs() < 0.01);
    }

    #[test]
    fn colours_mix() {
        assert_eq!(mix(0x102030, 0x506070, 1.0), 0x102030);
        assert_eq!(mix(0x102030, 0x506070, 0.0), 0x506070);
        assert_eq!(mix(0x102030, 0x506070, 0.5), 0x304050);
    }
}
