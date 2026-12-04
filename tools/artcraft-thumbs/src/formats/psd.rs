//! Adobe Photoshop `.psd` (v1) and Large Document `.psb` (v2) previews for PhotoCraft.
//!
//! Clean-room parser from the public Adobe Photoshop File Formats Specification:
//! 1. Header (`8BPS`, version 1 or 2, channels, height, width, depth, color mode).
//! 2. Image Resources section (`8BIM` blocks): resource `1036` (Photoshop 5.0+ RGB JPEG
//!    thumbnail) or `1033` (Photoshop 4.0 BGR JPEG thumbnail, channel-swapped to RGB).
//! 3. Fallback when a file carries no thumbnail resource: skips Layer & Mask Information and
//!    decodes the flattened composite Image Data section (Raw or PackBits RLE, 8-bit
//!    Grayscale / RGB / RGBA / CMYK, bounded in size).

use super::{Found, Source, read_vec};
use crate::image::{self, Rgba};

/// Maximum Image Resources section scanned.
const MAX_RESOURCES: usize = 32 << 20;
/// Maximum embedded JPEG thumbnail size.
const MAX_THUMB: usize = 16 << 20;
/// Maximum dimensions and compressed payload decoded by the composite fallback.
const MAX_FALLBACK_SIDE: u32 = 4096;
const MAX_FALLBACK_PIXELS: u64 = 16_777_216;
const MAX_FALLBACK_DATA: usize = 64 << 20;

fn be_u16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn be_u32(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_be_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

fn be_u64(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_be_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

pub fn is_psd(head: &[u8]) -> bool {
    head.len() >= 26
        && head.starts_with(b"8BPS")
        && matches!(be_u16(head, 4), Some(1 | 2))
}

pub fn preview(src: &mut dyn Source) -> Option<Found> {
    let total = src.size()?;
    let header = read_vec(src, 0, 26)?;
    if !is_psd(&header) {
        return None;
    }
    let version = be_u16(&header, 4)?;
    let channels = usize::from(be_u16(&header, 12)?);
    let height = be_u32(&header, 14)?;
    let width = be_u32(&header, 18)?;
    let depth = be_u16(&header, 22)?;
    let color_mode = be_u16(&header, 24)?;

    // Section 2: Color Mode Data.
    let color_len_bytes = read_vec(src, 26, 4)?;
    let color_len = u64::from(be_u32(&color_len_bytes, 0)?);
    let res_len_pos = 30u64.checked_add(color_len)?;

    // Section 3: Image Resources (scan for ID 1036 RGB JPEG or 1033 BGR JPEG).
    let res_len_bytes = read_vec(src, res_len_pos, 4)?;
    let res_len = u64::from(be_u32(&res_len_bytes, 0)?);
    let res_start = res_len_pos.checked_add(4)?;
    let layer_len_pos = res_start.checked_add(res_len)?;

    if res_len > 0
        && res_len <= MAX_RESOURCES as u64
        && let Some(res) = read_vec(src, res_start, res_len as usize)
        && let Some(found) = scan_resources(&res)
    {
        return Some(found);
    }

    // Fallback: Section 4 (Layer & Mask) -> Section 5 (Composite Image Data).
    let layer_len_size = if version == 2 { 8u64 } else { 4u64 };
    let layer_len_bytes = read_vec(src, layer_len_pos, layer_len_size as usize)?;
    let layer_len = if version == 2 {
        be_u64(&layer_len_bytes, 0)?
    } else {
        u64::from(be_u32(&layer_len_bytes, 0)?)
    };
    let img_pos = layer_len_pos.checked_add(layer_len_size)?.checked_add(layer_len)?;
    if img_pos >= total {
        return None;
    }
    decode_composite(src, img_pos, total - img_pos, version, width, height, channels, depth, color_mode)
        .map(Found::Pixels)
}

/// Scans `8BIM` image resource blocks for resource `1036` (RGB JPEG) or `1033` (BGR JPEG).
fn scan_resources(res: &[u8]) -> Option<Found> {
    let mut p = 0usize;
    let mut bgr_fallback: Option<&[u8]> = None;
    while p.checked_add(12)? <= res.len() {
        let sig = res.get(p..p + 4)?;
        if sig != b"8BIM" && sig != b"MeSa" && sig != b"PHUT" && sig != b"DCSR" {
            break;
        }
        let id = be_u16(res, p + 4)?;
        let name_len = usize::from(*res.get(p + 6)?);
        // Pascal string padded so (1 + name_len) is even.
        let padded_name = (1 + name_len + 1) & !1;
        let size_pos = p.checked_add(6)?.checked_add(padded_name)?;
        let size = be_u32(res, size_pos)? as usize;
        let data_start = size_pos.checked_add(4)?;
        let data_end = data_start.checked_add(size)?;
        let data = res.get(data_start..data_end)?;

        if (id == 1036 || id == 1033) && data.len() > 28 && data.len() <= MAX_THUMB + 28 {
            // 28-byte Thumbnail Resource Header: format == 1 means kJpegRGB.
            let fmt = be_u32(data, 0)?;
            let jpeg = data.get(28..)?;
            if fmt == 1 && jpeg.starts_with(&[0xFF, 0xD8]) {
                if id == 1036 {
                    return Some(Found::Image(jpeg.to_vec()));
                }
                bgr_fallback = Some(jpeg);
            }
        }
        let padded_size = (size + 1) & !1;
        p = data_start.checked_add(padded_size)?;
    }
    let jpeg = bgr_fallback?;
    let mut img = image::decode(jpeg)?;
    for px in img.pixels.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    Some(Found::Pixels(img))
}

/// Decodes the flattened composite Image Data section (Raw or PackBits RLE, 8-bit).
#[allow(clippy::too_many_arguments)]
fn decode_composite(
    src: &mut dyn Source,
    offset: u64,
    remaining: u64,
    version: u16,
    width: u32,
    height: u32,
    channels: usize,
    depth: u16,
    color_mode: u16,
) -> Option<Rgba> {
    if depth != 8
        || width == 0
        || height == 0
        || width > MAX_FALLBACK_SIDE
        || height > MAX_FALLBACK_SIDE
        || u64::from(width) * u64::from(height) > MAX_FALLBACK_PIXELS
        || remaining < 2
        || remaining > MAX_FALLBACK_DATA as u64
    {
        return None;
    }
    // 1 = Grayscale, 3 = RGB, 4 = CMYK
    let wanted = match color_mode {
        1 => if channels >= 2 { 2 } else { 1 },
        3 => if channels >= 4 { 4 } else { 3 },
        4 => 4,
        _ => return None,
    };
    if channels < wanted {
        return None;
    }
    let data = read_vec(src, offset, remaining as usize)?;
    let compression = be_u16(&data, 0)?;
    let w = width as usize;
    let h = height as usize;
    let plane_len = w.checked_mul(h)?;

    let planes: Vec<Vec<u8>> = match compression {
        0 => {
            let need = 2usize.checked_add(plane_len.checked_mul(wanted)?)?;
            if data.len() < need {
                return None;
            }
            (0..wanted)
                .map(|c| data[2 + c * plane_len..2 + (c + 1) * plane_len].to_vec())
                .collect()
        }
        1 => {
            let total_lines = channels.checked_mul(h)?;
            let count_bytes = if version == 2 { 4usize } else { 2usize };
            let counts_end = 2usize.checked_add(total_lines.checked_mul(count_bytes)?)?;
            if data.len() < counts_end {
                return None;
            }
            let mut cursor = counts_end;
            let mut planes = Vec::with_capacity(wanted);
            for ch in 0..wanted {
                let mut plane = Vec::with_capacity(plane_len);
                for row in 0..h {
                    let idx = 2 + (ch * h + row) * count_bytes;
                    let row_len = if version == 2 {
                        be_u32(&data, idx)? as usize
                    } else {
                        usize::from(be_u16(&data, idx)?)
                    };
                    let end = cursor.checked_add(row_len)?;
                    let slice = data.get(cursor..end)?;
                    cursor = end;
                    unpack_packbits(slice, w, &mut plane)?;
                }
                planes.push(plane);
            }
            planes
        }
        _ => return None,
    };

    let mut pixels = vec![0u8; plane_len * 4];
    for (i, dst) in pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        match color_mode {
            1 => {
                let g = planes[0][i];
                let a = if wanted >= 2 { planes[1][i] } else { 255 };
                *dst = [g, g, g, a];
            }
            3 => {
                let r = planes[0][i];
                let g = planes[1][i];
                let b = planes[2][i];
                let a = if wanted >= 4 { planes[3][i] } else { 255 };
                *dst = [r, g, b, a];
            }
            4 => {
                // PSD stores CMYK channels inverted (255 = 0% ink, 0 = 100% ink).
                let c = u16::from(planes[0][i]);
                let m = u16::from(planes[1][i]);
                let y = u16::from(planes[2][i]);
                let k = u16::from(planes[3][i]);
                *dst = [
                    ((c * k) / 255) as u8,
                    ((m * k) / 255) as u8,
                    ((y * k) / 255) as u8,
                    255,
                ];
            }
            _ => return None,
        }
    }
    Some(Rgba {
        width,
        height,
        pixels,
    })
}

fn unpack_packbits(src: &[u8], expected: usize, dst: &mut Vec<u8>) -> Option<()> {
    let start = dst.len();
    let mut i = 0usize;
    while i < src.len() && dst.len() - start < expected {
        let h = src[i] as i8;
        i += 1;
        if h >= 0 {
            let n = (h as usize) + 1;
            let chunk = src.get(i..i + n)?;
            let take = n.min(expected - (dst.len() - start));
            dst.extend_from_slice(&chunk[..take]);
            i += n;
        } else if h != -128 {
            let n = (1 - i32::from(h)) as usize;
            let b = *src.get(i)?;
            i += 1;
            let take = n.min(expected - (dst.len() - start));
            dst.resize(dst.len() + take, b);
        }
    }
    if dst.len() - start == expected {
        Some(())
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tiny_jpeg(rgb: [u8; 3]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::RgbImage::from_pixel(4, 4, ::image::Rgb(rgb))
            .write_to(&mut out, ::image::ImageFormat::Jpeg)
            .unwrap();
        out.into_inner()
    }

    fn build_psd(version: u16, res_id: Option<u16>, jpeg: Option<&[u8]>, comp_data: &[u8]) -> Vec<u8> {
        let mut f = b"8BPS".to_vec();
        f.extend_from_slice(&version.to_be_bytes());
        f.extend_from_slice(&[0u8; 6]);
        f.extend_from_slice(&3u16.to_be_bytes()); // channels
        f.extend_from_slice(&2u32.to_be_bytes()); // height
        f.extend_from_slice(&2u32.to_be_bytes()); // width
        f.extend_from_slice(&8u16.to_be_bytes()); // depth
        f.extend_from_slice(&3u16.to_be_bytes()); // RGB
        f.extend_from_slice(&0u32.to_be_bytes()); // color mode len
        if let (Some(id), Some(jpg)) = (res_id, jpeg) {
            let mut block = Vec::new();
            block.extend_from_slice(b"8BIM");
            block.extend_from_slice(&id.to_be_bytes());
            block.extend_from_slice(&[0u8, 0u8]); // empty Pascal name
            let mut payload = vec![0u8; 28];
            payload[0..4].copy_from_slice(&1u32.to_be_bytes()); // kJpegRGB
            payload.extend_from_slice(jpg);
            block.extend_from_slice(&(payload.len() as u32).to_be_bytes());
            block.extend_from_slice(&payload);
            if payload.len() % 2 == 1 {
                block.push(0);
            }
            f.extend_from_slice(&(block.len() as u32).to_be_bytes());
            f.extend_from_slice(&block);
        } else {
            f.extend_from_slice(&0u32.to_be_bytes());
        }
        // Layer & mask len = 0
        if version == 2 {
            f.extend_from_slice(&0u64.to_be_bytes());
        } else {
            f.extend_from_slice(&0u32.to_be_bytes());
        }
        f.extend_from_slice(comp_data);
        f
    }

    #[test]
    fn extracts_psd_and_psb_resource_1036() {
        let jpg = tiny_jpeg([20, 180, 40]);
        for ver in [1u16, 2u16] {
            let bytes = build_psd(ver, Some(1036), Some(&jpg), &[]);
            assert!(is_psd(&bytes));
            let mut src = bytes.as_slice();
            assert_eq!(preview(&mut src), Some(Found::Image(jpg.clone())));
        }
    }

    #[test]
    fn swaps_bgr_for_resource_1033() {
        // Store blue in R and red in B (BGR), expect decoded RGB to be red.
        let jpg = tiny_jpeg([10, 20, 230]);
        let bytes = build_psd(1, Some(1033), Some(&jpg), &[]);
        let mut src = bytes.as_slice();
        let Some(Found::Pixels(img)) = preview(&mut src) else {
            panic!("expected pixels");
        };
        assert!(img.pixels[0] > 200 && img.pixels[2] < 40, "R/B swapped");
    }

    #[test]
    fn decodes_raw_and_packbits_composite_when_no_resource_exists() {
        // 2x2 raw RGB: red everywhere.
        let mut raw = vec![0u8, 0u8];
        raw.extend_from_slice(&[255; 4]); // R
        raw.extend_from_slice(&[10; 4]); // G
        raw.extend_from_slice(&[20; 4]); // B
        let bytes = build_psd(1, None, None, &raw);
        let mut src = bytes.as_slice();
        let Some(Found::Pixels(img)) = preview(&mut src) else {
            panic!("expected raw composite");
        };
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(&img.pixels[0..4], &[255, 10, 20, 255]);

        // 2x2 PackBits RLE RGB: 6 scanlines (3 ch * 2 rows), each 2 bytes: [0xFF, val] -> repeat 2x.
        let mut rle = vec![0u8, 1u8];
        for _ in 0..6 {
            rle.extend_from_slice(&2u16.to_be_bytes());
        }
        rle.extend_from_slice(&[0xFF, 200, 0xFF, 200]); // R
        rle.extend_from_slice(&[0xFF, 100, 0xFF, 100]); // G
        rle.extend_from_slice(&[0xFF, 50, 0xFF, 50]); // B
        let bytes = build_psd(1, None, None, &rle);
        let mut src = bytes.as_slice();
        let Some(Found::Pixels(img)) = preview(&mut src) else {
            panic!("expected rle composite");
        };
        assert_eq!(&img.pixels[0..4], &[200, 100, 50, 255]);
    }

    #[test]
    fn ignores_hostile_or_truncated_psd() {
        for junk in [&b""[..], b"8BPS", b"8BPS\x00\x09\x00\x00\x00\x00\x00\x00"] {
            let mut src = junk;
            assert!(preview(&mut src).is_none());
        }
    }
}
