//! The Ottili Files mark. `assets/files.svg` is the master; the PNG sizes next to it were rendered from it
//! (see `assets/README.md`) and are built into the program, so no image files are needed at run time.

/// A small dot in the corner that says something is not as usual.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Badge { None, Attention, Paused }

const SIZES: [(u32, &[u8]); 8] = [
    (16, include_bytes!("../assets/mark-16.png")),
    (24, include_bytes!("../assets/mark-24.png")),
    (32, include_bytes!("../assets/mark-32.png")),
    (48, include_bytes!("../assets/mark-48.png")),
    (64, include_bytes!("../assets/mark-64.png")),
    (128, include_bytes!("../assets/mark-128.png")),
    (256, include_bytes!("../assets/mark-256.png")),
    (512, include_bytes!("../assets/mark-512.png")),
];

fn decode(png_bytes: &[u8]) -> (u32, Vec<u8>) {
    let mut reader = png::Decoder::new(png_bytes).read_info().expect("built-in icon");
    let mut buf = vec![0; reader.output_buffer_size()];
    let info = reader.next_frame(&mut buf).expect("built-in icon");
    buf.truncate(info.buffer_size());
    (info.width, buf)
}

/// Straight-alpha RGBA pixels, `size` x `size`, taken from the smallest built-in picture that is at least that big.
pub fn rgba(size: u32, badge: Badge) -> Vec<u8> {
    let (w, mut px) = {
        let (_, bytes) = SIZES.iter().find(|(s, _)| *s >= size).unwrap_or(&SIZES[SIZES.len() - 1]);
        decode(bytes)
    };
    let px = if w == size { std::mem::take(&mut px) } else { scale(&px, w, size) };
    if badge == Badge::None { px } else { with_badge(px, size, badge) }
}

/// The same picture as ARGB32 in network byte order (what the Linux tray protocol wants).
pub fn argb(size: u32, badge: Badge) -> Vec<u8> {
    let mut v = rgba(size, badge);
    for p in v.as_chunks_mut::<4>().0 { p.rotate_right(1); }
    v
}

/// Box filter, premultiplied, good enough for the few sizes that are not shipped as they are.
fn scale(src: &[u8], from: u32, to: u32) -> Vec<u8> {
    let (f, t) = (from as usize, to as usize);
    let mut out = vec![0u8; t * t * 4];
    for y in 0..t {
        for x in 0..t {
            let (x0, x1) = (x * f / t, ((x + 1) * f).div_ceil(t).min(f));
            let (y0, y1) = (y * f / t, ((y + 1) * f).div_ceil(t).min(f));
            let (mut r, mut g, mut b, mut a, mut n) = (0f32, 0f32, 0f32, 0f32, 0f32);
            for sy in y0..y1 {
                for sx in x0..x1 {
                    let p = &src[(sy * f + sx) * 4..][..4];
                    let al = p[3] as f32 / 255.0;
                    r += p[0] as f32 * al; g += p[1] as f32 * al; b += p[2] as f32 * al; a += al; n += 1.0;
                }
            }
            let i = (y * t + x) * 4;
            if a > 0.0 && n > 0.0 {
                out[i] = (r / a).round() as u8; out[i + 1] = (g / a).round() as u8; out[i + 2] = (b / a).round() as u8;
                out[i + 3] = (a / n * 255.0).round() as u8;
            }
        }
    }
    out
}

/// A dot with a white edge in the lower right corner, so it reads on light and dark panels.
fn with_badge(mut px: Vec<u8>, size: u32, badge: Badge) -> Vec<u8> {
    let fill: [f32; 3] = if badge == Badge::Attention { [214.0, 138.0, 0.0] } else { [115.0, 120.0, 128.0] };
    let s = size as f32;
    for y in 0..size {
        for x in 0..size {
            let d = (((x as f32 + 0.5) / s - 0.76).powi(2) + ((y as f32 + 0.5) / s - 0.76).powi(2)).sqrt();
            let c = if d < 0.12 { Some(fill) } else if d < 0.17 { Some([255.0, 255.0, 255.0]) } else { None };
            if let Some(c) = c {
                let i = ((y * size + x) * 4) as usize;
                px[i] = c[0] as u8; px[i + 1] = c[1] as u8; px[i + 2] = c[2] as u8; px[i + 3] = 255;
            }
        }
    }
    px
}

pub fn image(size: u32, badge: Badge) -> slint::Image {
    let px = rgba(size, badge);
    let buf = slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&px, size, size);
    slint::Image::from_rgba8(buf)
}

/// The built-in PNG file for `size` (the smallest one that is at least that big).
pub fn png_file(size: u32) -> &'static [u8] {
    SIZES.iter().find(|(s, _)| *s >= size).unwrap_or(&SIZES[SIZES.len() - 1]).1
}

/// A Windows `.ico` that carries the 256 px picture (PNG inside ICO, understood since Windows Vista).
pub fn ico_file() -> Vec<u8> {
    let png = png_file(256);
    let mut v = Vec::with_capacity(22 + png.len());
    v.extend_from_slice(&[0, 0, 1, 0, 1, 0]);                 // reserved, type icon, one image
    v.extend_from_slice(&[0, 0, 0, 0, 1, 0, 32, 0]);          // 256x256 (stored as 0), no palette, 1 plane, 32 bit
    v.extend_from_slice(&(png.len() as u32).to_le_bytes());
    v.extend_from_slice(&22u32.to_le_bytes());
    v.extend_from_slice(png);
    v
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_built_in_size_decodes_to_its_own_size() {
        for (size, bytes) in SIZES {
            let (w, px) = decode(bytes);
            assert_eq!(w, size);
            assert_eq!(px.len(), (size * size * 4) as usize);
        }
    }

    #[test]
    fn odd_sizes_are_scaled_and_corners_stay_see_through() {
        let px = rgba(20, Badge::None);
        assert_eq!(px.len(), 20 * 20 * 4);
        assert_eq!(px[3], 0);
        assert!(px.as_chunks::<4>().0.iter().any(|p| p[3] == 255), "the folder itself is opaque");
    }

    #[test]
    fn a_badge_changes_the_lower_right_corner_only() {
        let (a, b) = (rgba(64, Badge::None), rgba(64, Badge::Attention));
        let corner = (48 * 64 + 48) * 4;
        assert_ne!(a[corner..corner + 4], b[corner..corner + 4]);
        assert_eq!(a[..4], b[..4]);
    }

    #[test]
    fn the_windows_installer_icon_is_the_built_in_picture() {
        // packaging/windows/ottili-files.ico feeds the NSIS installer; it must stay the mark-256 picture.
        let committed = std::fs::read(concat!(env!("CARGO_MANIFEST_DIR"), "/../../packaging/windows/ottili-files.ico"))
            .expect("packaging/windows/ottili-files.ico");
        assert_eq!(committed, ico_file());
    }

    #[test]
    fn argb_moves_alpha_first() {
        let (r, a) = (rgba(16, Badge::None), argb(16, Badge::None));
        let i = (8 * 16 + 8) * 4;
        assert_eq!([a[i], a[i + 1], a[i + 2], a[i + 3]], [r[i + 3], r[i], r[i + 1], r[i + 2]]);
    }
}
