//! Draws the antenna icon in code, so any size and colour is available and no
//! image files are needed. Shared with `build.rs` for the .exe's own icon.

pub type Rgb = [u8; 3];

pub const BLUE: Rgb = [0x1f, 0x6f, 0xc4];
const SAMPLES: usize = 6; // per axis, for smooth edges

/// White antenna on a coloured disc, in the format Windows icon resources use:
/// a BITMAPINFOHEADER, bottom-up BGRA pixels, then an (unused) 1-bit mask.
pub fn dib(size: usize, colour: Rgb) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend(40u32.to_le_bytes()); // header size
    out.extend((size as i32).to_le_bytes());
    out.extend((size as i32 * 2).to_le_bytes()); // pixels and mask together
    out.extend(1u16.to_le_bytes()); // planes
    out.extend(32u16.to_le_bytes()); // bits per pixel
    out.extend([0; 24]); // uncompressed; the rest may be zero
    for y in (0..size).rev() {
        for x in 0..size {
            out.extend(pixel(size, x, y, colour));
        }
    }
    let mask_row = size.div_ceil(32) * 4;
    out.resize(out.len() + mask_row * size, 0);
    out
}

fn pixel(size: usize, x: usize, y: usize, colour: Rgb) -> [u8; 4] {
    let (mut disc, mut glyph) = (0usize, 0usize);
    for sy in 0..SAMPLES {
        for sx in 0..SAMPLES {
            let at = |p: usize, s: usize| {
                (p as f32 + (s as f32 + 0.5) / SAMPLES as f32) / size as f32 - 0.5
            };
            let (px, py) = (at(x, sx), at(y, sy));
            if px.hypot(py) <= 0.49 {
                disc += 1;
                glyph += usize::from(in_antenna(px, py));
            }
        }
    }
    let total = SAMPLES * SAMPLES;
    let mix = |c: u8| {
        let (c, g, d) = (c as usize, glyph, disc.max(1));
        ((c * (d - g.min(d)) + 255 * g) / d) as u8
    };
    [
        mix(colour[2]),
        mix(colour[1]),
        mix(colour[0]),
        (disc * 255 / total) as u8,
    ]
}

/// Coordinates run from -0.5 to 0.5 with the origin in the middle.
fn in_antenna(x: f32, y: f32) -> bool {
    let y = y + 0.06; // the waves sit slightly above the middle
    let r = x.hypot(y);
    let sideways = y.abs() <= x.abs() * 1.1;
    r <= 0.095
        || (x.abs() <= 0.042 && (0.0..=0.40).contains(&y))
        || (sideways && ((0.165..=0.235).contains(&r) || (0.305..=0.375).contains(&r)))
}
