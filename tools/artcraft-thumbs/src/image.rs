//! Decoding the preview, fitting it to the size Explorer asks for, EXIF orientation, and badging.

/// Straight-alpha RGBA, 8 bits a channel, rows top to bottom.
#[derive(Clone, Debug, PartialEq)]
pub struct Rgba {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

/// Longest side of a preview decoded (the apps write 1024 at most; RAW JPEGs can be up to 8K).
const MAX_SIDE: u32 = 12_288;

/// A PNG, JPEG or BMP file as RGBA.
pub fn decode(bytes: &[u8]) -> Option<Rgba> {
    let mut r = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(MAX_SIDE);
    limits.max_image_height = Some(MAX_SIDE);
    limits.max_alloc = Some(512 << 20);
    r.limits(limits);
    let img = r.decode().ok()?.to_rgba8();
    Some(Rgba {
        width: img.width(),
        height: img.height(),
        pixels: img.into_raw(),
    })
}

/// Applies EXIF Orientation (`1..=8`) to `img`. Unknown/normal values return `img` unchanged.
pub fn apply_orientation(img: Rgba, orientation: u16) -> Rgba {
    let (w, h) = (img.width, img.height);
    if w == 0 || h == 0 || !matches!(orientation, 2..=8) {
        return img;
    }
    let (nw, nh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let (nx, ny) = match orientation {
                2 => (w - 1 - x, y),
                3 => (w - 1 - x, h - 1 - y),
                4 => (x, h - 1 - y),
                5 => (y, x),
                6 => (h - 1 - y, x),
                7 => (h - 1 - y, w - 1 - x),
                8 => (y, w - 1 - x),
                _ => (x, y),
            };
            let s = ((y * w + x) * 4) as usize;
            let d = ((ny * nw + nx) * 4) as usize;
            if let (Some(sp), Some(dp)) = (img.pixels.get(s..s + 4), out.get_mut(d..d + 4)) {
                dp.copy_from_slice(sp);
            }
        }
    }
    Rgba {
        width: nw,
        height: nh,
        pixels: out,
    }
}

/// `img` fitted into `size`×`size` (aspect kept; never enlarged), by area averaging in
/// premultiplied alpha.
pub fn fit(img: &Rgba, size: u32) -> Rgba {
    let longest = img.width.max(img.height);
    if longest <= size || size == 0 {
        return img.clone();
    }
    let scale = f64::from(size) / f64::from(longest);
    let w = ((f64::from(img.width) * scale).round() as u32).max(1);
    let h = ((f64::from(img.height) * scale).round() as u32).max(1);
    let (sx, sy) = (
        f64::from(img.width) / f64::from(w),
        f64::from(img.height) / f64::from(h),
    );
    let mut out = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        let (y0, y1) = (f64::from(y) * sy, f64::from(y + 1) * sy);
        for x in 0..w {
            let (x0, x1) = (f64::from(x) * sx, f64::from(x + 1) * sx);
            let mut acc = [0f64; 4];
            let mut area = 0f64;
            let mut yy = y0.floor() as u32;
            while f64::from(yy) < y1 && yy < img.height {
                let wy = (y1.min(f64::from(yy + 1)) - y0.max(f64::from(yy))).max(0.0);
                let mut xx = x0.floor() as u32;
                while f64::from(xx) < x1 && xx < img.width {
                    let wx = (x1.min(f64::from(xx + 1)) - x0.max(f64::from(xx))).max(0.0);
                    let i = ((yy * img.width + xx) * 4) as usize;
                    if let Some(p) = img.pixels.get(i..i + 4) {
                        let a = f64::from(p[3]) / 255.0;
                        let k = wx * wy;
                        acc[0] += f64::from(p[0]) * a * k;
                        acc[1] += f64::from(p[1]) * a * k;
                        acc[2] += f64::from(p[2]) * a * k;
                        acc[3] += a * k;
                    }
                    area += wx * wy;
                    xx += 1;
                }
                yy += 1;
            }
            let o = ((y * w + x) * 4) as usize;
            if area > 0.0 && acc[3] > 0.0 {
                out[o] = (acc[0] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[o + 1] = (acc[1] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[o + 2] = (acc[2] / acc[3]).round().clamp(0.0, 255.0) as u8;
                out[o + 3] = (acc[3] / area * 255.0).round().clamp(0.0, 255.0) as u8;
            }
        }
    }
    Rgba {
        width: w,
        height: h,
        pixels: out,
    }
}

/// The badge's side for a thumbnail of `w`×`h`: a quarter of the longer side (18 to 72 pixels),
/// never more than half the shorter side so thin strips remain visible.
pub fn badge_size(w: u32, h: u32) -> u32 {
    let s = (w.max(h) as f64 * 0.25).round() as u32;
    s.clamp(18, 72).min(w.min(h) / 2)
}

/// Composite straight-alpha pixel `sp` over `dp`.
fn over(dp: &mut [u8], sp: [u8; 4]) {
    let sa = f32::from(sp[3]) / 255.0;
    if sa <= 0.0 {
        return;
    }
    let da = f32::from(dp[3]) / 255.0;
    let oa = sa + da * (1.0 - sa);
    if oa <= 0.0 {
        return;
    }
    for c in 0..3 {
        let v = (f32::from(sp[c]) * sa + f32::from(dp[c]) * da * (1.0 - sa)) / oa;
        dp[c] = v.round().clamp(0.0, 255.0) as u8;
    }
    dp[3] = (oa * 255.0).round().clamp(0.0, 255.0) as u8;
}

/// `badge` drawn over the bottom-right corner of `img` (source-over, straight alpha) with a soft
/// drop shadow behind it so the Craft icon pops cleanly on both bright documents and dark photos.
pub fn badge(img: &mut Rgba, badge: &Rgba) {
    let margin = (img.width.max(img.height) / 48).max(2);
    let (Some(bx), Some(by)) = (
        img.width.checked_sub(badge.width + margin),
        img.height.checked_sub(badge.height + margin),
    ) else {
        return;
    };
    // Soft drop shadow (1 px down-right, 3x3 average of badge alpha, 38% black).
    let (bw, bh) = (badge.width as i32, badge.height as i32);
    let alpha_at = |x: i32, y: i32| -> u32 {
        if x < 0 || y < 0 || x >= bw || y >= bh {
            return 0;
        }
        let i = ((y as u32 * badge.width + x as u32) * 4 + 3) as usize;
        u32::from(badge.pixels.get(i).copied().unwrap_or(0))
    };
    for sy in -1..=bh {
        let dy = by as i32 + sy + 1;
        if dy < 0 || dy >= img.height as i32 {
            continue;
        }
        for sx in -1..=bw {
            let dx = bx as i32 + sx + 1;
            if dx < 0 || dx >= img.width as i32 {
                continue;
            }
            let mut sum = 0u32;
            for oy in -1..=1 {
                for ox in -1..=1 {
                    sum += alpha_at(sx + ox, sy + oy);
                }
            }
            let sa = ((sum / 9) * 38 / 100) as u8;
            if sa > 0 {
                let d = ((dy as u32 * img.width + dx as u32) * 4) as usize;
                if let Some(dp) = img.pixels.get_mut(d..d + 4) {
                    over(dp, [0, 0, 0, sa]);
                }
            }
        }
    }
    // Crisp Craft app icon badge on top.
    for y in 0..badge.height {
        for x in 0..badge.width {
            let s = ((y * badge.width + x) * 4) as usize;
            let d = (((by + y) * img.width + bx + x) * 4) as usize;
            let (Some(sp), Some(dp)) = (badge.pixels.get(s..s + 4), img.pixels.get_mut(d..d + 4))
            else {
                continue;
            };
            over(dp, [sp[0], sp[1], sp[2], sp[3]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, p: [u8; 4]) -> Rgba {
        Rgba {
            width: w,
            height: h,
            pixels: p.repeat((w * h) as usize),
        }
    }

    #[test]
    fn fit_keeps_aspect_and_never_enlarges() {
        let img = solid(1024, 512, [10, 20, 30, 255]);
        let f = fit(&img, 256);
        assert_eq!((f.width, f.height), (256, 128));
        assert_eq!(&f.pixels[..4], &[10, 20, 30, 255]);
        assert_eq!(fit(&solid(40, 30, [0; 4]), 256).width, 40);
    }

    #[test]
    fn fit_averages_in_premultiplied_alpha() {
        // Red opaque next to transparent green: the colour stays red, half covered.
        let img = Rgba {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 255, 0, 255, 0, 0],
        };
        let f = fit(&img, 1);
        assert_eq!(f.pixels, vec![255, 0, 0, 128]);
    }

    #[test]
    fn badge_goes_bottom_right() {
        let mut img = solid(100, 100, [0, 0, 0, 255]);
        badge(&mut img, &solid(20, 20, [255, 255, 255, 255]));
        let at = |x: u32, y: u32| img.pixels[((y * 100 + x) * 4) as usize];
        assert_eq!((at(96, 96), at(70, 70), at(5, 5)), (255, 0, 0));
        assert_eq!(badge_size(256, 256), 64);
        assert_eq!(badge_size(256, 20), 10);
    }

    #[test]
    fn orientation_rotates_90_cw() {
        // 2x1: red left, blue right -> rotated 90 CW (orientation 6) -> 1x2: red top, blue bottom.
        let img = Rgba {
            width: 2,
            height: 1,
            pixels: vec![255, 0, 0, 255, 0, 0, 255, 255],
        };
        let rot = apply_orientation(img, 6);
        assert_eq!((rot.width, rot.height), (1, 2));
        assert_eq!(&rot.pixels[0..4], &[255, 0, 0, 255]);
        assert_eq!(&rot.pixels[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn decodes_png_and_jpeg() {
        let src = image::RgbImage::from_raw(2, 1, vec![1, 2, 3, 4, 5, 6]).unwrap();
        let mut png = std::io::Cursor::new(Vec::new());
        src.write_to(&mut png, image::ImageFormat::Png).unwrap();
        let img = decode(png.get_ref()).unwrap();
        assert_eq!(img.pixels, vec![1, 2, 3, 255, 4, 5, 6, 255]);
        let mut jpeg = std::io::Cursor::new(Vec::new());
        image::RgbImage::from_pixel(8, 4, image::Rgb([200, 10, 10]))
            .write_to(&mut jpeg, image::ImageFormat::Jpeg)
            .unwrap();
        let img = decode(jpeg.get_ref()).unwrap();
        assert_eq!((img.width, img.height), (8, 4));
        assert!(decode(b"\x89PNG nope").is_none());
    }
}
