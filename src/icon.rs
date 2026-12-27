//! Draws the icon in code, so any size is available and no image files are
//! needed. Shared with `build.rs` for the .exe's own icon.
//!
//! It is a Wi-Fi signal whose right half comes too late. The window uses the
//! same symbol to show how the connection does.

type Rgb = [u8; 3];

const TOP: Rgb = [0x36, 0x3d, 0x50];
const BOTTOM: Rgb = [0x1b, 0x20, 0x2e];
const WHITE: Rgb = [0xff; 3];
const ON_TIME: Rgb = [0xa9, 0xc7, 0xff];
const TOO_LATE: Rgb = [0xff, 0x9a, 0x4d];

/// Two rings around their source, or rather the upper quarter of each.
pub struct Symbol {
    /// Where the rings are cut in two.
    pub x: f32,
    /// The height of their source.
    pub y: f32,
    /// How wide a ring is, and the space beside it.
    pub ring: f32,
    /// How far the right half lags behind. At 1 its rings meet the spaces.
    pub lag: f32,
}

impl Symbol {
    /// How much of the pixel at a point each part covers: the source, the inner
    /// and outer ring on the left, and the same on the right.
    pub fn covers(&self, x: f32, y: f32) -> [f32; 5] {
        let (right, up) = (x - self.x, self.y - y);
        let far = right.hypot(up);
        // How far the point is outside of a shape, or inside if negative.
        let source = far - 0.75 * self.ring;
        let quarter = (right.abs() - up) * std::f32::consts::FRAC_1_SQRT_2;
        let ring = |inner: f32, side: f32| {
            let middle = (inner + 0.5) * self.ring;
            let ring = (far - middle).abs() - self.ring / 2.0;
            ring.max(quarter).max(side)
        };
        [
            source,
            ring(2.0, right),
            ring(4.0, right),
            ring(2.0 - self.lag, -right),
            ring(4.0 - self.lag, -right),
        ]
        .map(covered)
    }
}

/// How far a point lies outside of a box with round corners, or inside of it if
/// that is negative.
pub fn outside(x: f32, y: f32, (width, height): (f32, f32), radius: f32) -> f32 {
    let x = (x - width / 2.0).abs() - width / 2.0 + radius;
    let y = (y - height / 2.0).abs() - height / 2.0 + radius;
    x.max(0.0).hypot(y.max(0.0)) + x.max(y).min(0.0) - radius
}

/// How much of a pixel lies inside a shape whose edge is this far away.
pub fn covered(distance: f32) -> f32 {
    (0.5 - distance).clamp(0.0, 1.0)
}

/// The colour of a pixel, and how opaque it is.
pub fn pixel(size: usize, x: usize, y: usize) -> (Rgb, f32) {
    let whole = size as f32;
    let (x, y) = (x as f32 + 0.5, y as f32 + 0.5);

    // Whole pixels keep the edges sharp, even in the smallest icons.
    let ring = (0.12 * whole).round();
    let symbol = Symbol {
        x: (whole / 2.0 + 0.354 * ring).round(),
        y: (whole / 2.0 + 2.125 * ring).round(),
        ring,
        lag: 1.0,
    };

    let edge = outside(x, y, (whole, whole), 0.235 * whole);
    let rim = covered(edge) - covered(edge + (whole / 64.0).max(1.0));

    let plate = mix(BOTTOM, TOP, y / whole);
    let mut colour = mix(WHITE, plate, 0.12 * rim);
    let parts = [WHITE, ON_TIME, ON_TIME, TOO_LATE, TOO_LATE];
    for (part, share) in parts.into_iter().zip(symbol.covers(x, y)) {
        colour = mix(part, colour, share);
    }
    (colour, covered(edge))
}

/// The icon in the format that Windows' resources use: a BITMAPINFOHEADER,
/// bottom-up BGRA pixels, then an (unused) 1-bit mask.
pub fn dib(size: usize) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(40u32.to_le_bytes()); // header size
    out.extend((size as i32).to_le_bytes());
    out.extend((size as i32 * 2).to_le_bytes()); // pixels and mask together
    out.extend(1u16.to_le_bytes()); // planes
    out.extend(32u16.to_le_bytes()); // bits per pixel
    out.extend([0; 24]); // uncompressed; the rest may be zero
    for y in (0..size).rev() {
        for x in 0..size {
            let ([red, green, blue], opaque) = pixel(size, x, y);
            out.extend([blue, green, red, (255.0 * opaque).round() as u8]);
        }
    }
    let mask_row = size.div_ceil(32) * 4;
    out.resize(out.len() + mask_row * size, 0);
    out
}

/// `share` of one colour and the rest of the other.
fn mix(colour: Rgb, other: Rgb, share: f32) -> Rgb {
    let part = |i: usize| {
        let (colour, other) = (f32::from(colour[i]), f32::from(other[i]));
        (other + (colour - other) * share).round() as u8
    };
    [part(0), part(1), part(2)]
}
