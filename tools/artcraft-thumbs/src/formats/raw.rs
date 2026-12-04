//! Embedded JPEG previews inside camera RAW files for LightCraft:
//!
//! - TIFF-based RAWs (`.dng`, `.cr2`, `.nef`, `.nrw`, `.arw`, `.orf`, `.rw2`, `.pef`, `.srw`):
//!   walks IFD0, SubIFDs (`0x014A`), EXIF IFD (`0x8769`) and chained IFDs for the largest
//!   baseline/progressive JPEG (`JPEGInterchangeFormat`, JPEG-compressed strips, Panasonic
//!   `JpgFromRaw`), respecting EXIF Orientation (`0x0112`).
//! - Fujifilm `.raf` (`FUJIFILMCCD-RAW `): reads the embedded JPEG offset and length at `0x54`.
//! - Canon `.cr3` (ISO BMFF `ftypcrx `): walks `moov` boxes for `PRVW` / `THMB` or JPEG tracks.

use std::collections::HashSet;

use super::{Found, Source, read_vec};
use crate::image;

/// Largest embedded preview JPEG read from a RAW file.
const MAX_JPEG: usize = 32 << 20;
const MIN_JPEG: usize = 64;
const MAX_IFDS: usize = 32;
const MAX_ENTRIES: usize = 256;

#[derive(Clone, Copy)]
enum Endian {
    Little,
    Big,
}

impl Endian {
    fn u16(self, b: &[u8], at: usize) -> Option<u16> {
        let a: [u8; 2] = b.get(at..at + 2)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u16::from_le_bytes(a),
            Endian::Big => u16::from_be_bytes(a),
        })
    }

    fn u32(self, b: &[u8], at: usize) -> Option<u32> {
        let a: [u8; 4] = b.get(at..at + 4)?.try_into().ok()?;
        Some(match self {
            Endian::Little => u32::from_le_bytes(a),
            Endian::Big => u32::from_be_bytes(a),
        })
    }
}

pub fn is_raw(head: &[u8]) -> bool {
    is_raf(head) || is_cr3(head) || tiff_endian(head).is_some()
}

fn is_raf(head: &[u8]) -> bool {
    head.len() >= 0x5C && head.starts_with(b"FUJIFILMCCD-RAW ")
}

fn is_cr3(head: &[u8]) -> bool {
    head.len() >= 12 && &head[4..12] == b"ftypcrx "
}

fn tiff_endian(head: &[u8]) -> Option<Endian> {
    if head.len() < 8 {
        return None;
    }
    match &head[0..4] {
        // Standard TIFF LE, Panasonic RW2 (0x0055), Olympus ORF (RO / RS).
        b"II\x2A\x00" | b"II\x55\x00" | b"IIRO" | b"IIRS" => Some(Endian::Little),
        b"MM\x00\x2A" => Some(Endian::Big),
        _ => None,
    }
}

pub fn preview(src: &mut dyn Source) -> Option<Found> {
    let total = src.size()?;
    let head = read_vec(src, 0, usize::try_from(total.min(128)).ok()?)?;
    if is_raf(&head) {
        return raf_preview(src, &head, total).map(Found::Image);
    }
    if is_cr3(&head) {
        return cr3_preview(src, total).map(Found::Image);
    }
    if let Some(endian) = tiff_endian(&head) {
        let (jpeg, orientation) = tiff_preview(src, &head, total, endian)?;
        if matches!(orientation, 2..=8) {
            let img = image::decode(&jpeg)?;
            return Some(Found::Pixels(image::apply_orientation(img, orientation)));
        }
        return Some(Found::Image(jpeg));
    }
    None
}

fn raf_preview(src: &mut dyn Source, head: &[u8], total: u64) -> Option<Vec<u8>> {
    let offset = u64::from(Endian::Big.u32(head, 0x54)?);
    let len = Endian::Big.u32(head, 0x58)? as usize;
    read_jpeg(src, offset, len, total)
}

/// Verifies `offset..offset+len` holds a baseline/progressive JPEG (not lossless SOF3).
fn read_jpeg(src: &mut dyn Source, offset: u64, len: usize, total: u64) -> Option<Vec<u8>> {
    if !(MIN_JPEG..=MAX_JPEG).contains(&len) || offset.checked_add(len as u64)? > total {
        return None;
    }
    let probe = read_vec(src, offset, len.min(1024))?;
    if !is_renderable_jpeg(&probe) {
        return None;
    }
    read_vec(src, offset, len)
}

fn is_renderable_jpeg(head: &[u8]) -> bool {
    if !head.starts_with(&[0xFF, 0xD8]) {
        return false;
    }
    // Reject lossless JPEG (SOF3 0xFFC3) used by camera sensor raw strips.
    let mut i = 2usize;
    while i + 3 < head.len() {
        if head[i] != 0xFF {
            return true;
        }
        while i < head.len() && head[i] == 0xFF {
            i += 1;
        }
        let Some(&marker) = head.get(i) else {
            return true;
        };
        i += 1;
        match marker {
            0xC0..=0xC2 => return true, // Baseline / Extended / Progressive DCT
            0xC3 | 0xC7 | 0xCB | 0xCF => return false, // Lossless
            0xD8 | 0xD9 | 0x01 | 0xD0..=0xD7 => continue,
            _ => {
                let Some(seg) = Endian::Big.u16(head, i) else {
                    return true;
                };
                if seg < 2 {
                    return false;
                }
                i = i.saturating_add(usize::from(seg));
            }
        }
    }
    true
}

/// Walks TIFF IFDs to locate the largest embedded JPEG preview and EXIF orientation.
fn tiff_preview(
    src: &mut dyn Source,
    head: &[u8],
    total: u64,
    endian: Endian,
) -> Option<(Vec<u8>, u16)> {
    let first_ifd = u64::from(endian.u32(head, 4)?);
    let mut queue = vec![first_ifd];
    let mut seen = HashSet::new();
    let mut orientation = 1u16;
    let mut got_orientation = false;
    let mut best: Option<(u64, usize)> = None;

    while let Some(ifd_off) = queue.pop() {
        if seen.len() >= MAX_IFDS || ifd_off == 0 || ifd_off >= total || !seen.insert(ifd_off) {
            continue;
        }
        let Some(cnt_bytes) = read_vec(src, ifd_off, 2) else {
            continue;
        };
        let count = usize::from(endian.u16(&cnt_bytes, 0)?).min(MAX_ENTRIES);
        let table_bytes = count * 12 + 4;
        let Some(table) = read_vec(src, ifd_off + 2, table_bytes) else {
            continue;
        };
        let mut jpg_off: Option<u64> = None;
        let mut jpg_len: Option<usize> = None;
        let mut strip_off: Option<u64> = None;
        let mut strip_len: Option<usize> = None;
        let mut compression: Option<u16> = None;

        for e in 0..count {
            let base = e * 12;
            let tag = endian.u16(&table, base)?;
            let ty = endian.u16(&table, base + 2)?;
            let cnt = endian.u32(&table, base + 4)? as usize;
            let val_u32 = endian.u32(&table, base + 8)?;
            let val_u16 = endian.u16(&table, base + 8)?;

            match tag {
                0x0112 if !got_orientation && matches!(val_u16, 1..=8) => {
                    orientation = val_u16;
                    got_orientation = true;
                }
                0x0103 => compression = Some(val_u16),
                0x0111 if cnt == 1 => {
                    strip_off = Some(if ty == 3 {
                        u64::from(val_u16)
                    } else {
                        u64::from(val_u32)
                    });
                }
                0x0117 if cnt == 1 => {
                    strip_len = Some(if ty == 3 {
                        usize::from(val_u16)
                    } else {
                        val_u32 as usize
                    });
                }
                0x0201 => jpg_off = Some(u64::from(val_u32)),
                0x0202 => jpg_len = Some(val_u32 as usize),
                // Panasonic RW2 JpgFromRaw (inline UNDEFINED array).
                0x002E if (MIN_JPEG..=MAX_JPEG).contains(&cnt) => {
                    consider(src, total, u64::from(val_u32), cnt, &mut best);
                }
                // ExifIFD pointer.
                0x8769 if cnt == 1 => queue.push(u64::from(val_u32)),
                // SubIFDs array.
                0x014A if (1..=16).contains(&cnt) => {
                    if cnt == 1 {
                        queue.push(u64::from(val_u32));
                    } else if let Some(raw_offs) = read_vec(src, u64::from(val_u32), cnt * 4) {
                        for i in 0..cnt {
                            if let Some(sub) = endian.u32(&raw_offs, i * 4) {
                                queue.push(u64::from(sub));
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        if let (Some(o), Some(l)) = (jpg_off, jpg_len) {
            consider(src, total, o, l, &mut best);
        }
        if matches!(compression, Some(6 | 7))
            && let (Some(o), Some(l)) = (strip_off, strip_len)
        {
            consider(src, total, o, l, &mut best);
        }
        if let Some(next_ifd) = endian.u32(&table, count * 12)
            && next_ifd != 0
        {
            queue.push(u64::from(next_ifd));
        }
    }

    let (off, len) = best?;
    let jpeg = read_vec(src, off, len)?;
    Some((jpeg, orientation))
}

fn consider(
    src: &mut dyn Source,
    total: u64,
    off: u64,
    len: usize,
    best: &mut Option<(u64, usize)>,
) {
    if !(MIN_JPEG..=MAX_JPEG).contains(&len) {
        return;
    }
    if best.is_some_and(|(_, bl)| len <= bl) {
        return;
    }
    let Some(end) = off.checked_add(len as u64) else {
        return;
    };
    if end > total {
        return;
    }
    if let Some(probe) = read_vec(src, off, len.min(1024))
        && is_renderable_jpeg(&probe)
    {
        *best = Some((off, len));
    }
}

/// Canon CR3 (ISO BMFF): locates PRVW / THMB preview inside Canon UUID box or JPEG track samples.
fn cr3_preview(src: &mut dyn Source, total: u64) -> Option<Vec<u8>> {
    const CANON_UUID: [u8; 16] = [
        0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B, 0x6A,
        0x48,
    ];
    let mut best: Option<(u64, usize)> = None;
    let mut stack = vec![(0u64, total, 0u8)];
    let mut visited = 0usize;

    while let Some((mut pos, end, depth)) = stack.pop() {
        if depth > 5 {
            continue;
        }
        while pos.checked_add(8).is_some_and(|p| p <= end) && visited < 256 {
            visited += 1;
            let Some(hdr) = read_vec(src, pos, 8) else {
                break;
            };
            let size32 = u64::from(Endian::Big.u32(&hdr, 0)?);
            let box_type = &hdr[4..8];
            let (box_size, hdr_len) = match size32 {
                0 => (end - pos, 8u64),
                1 => {
                    let Some(ext) = read_vec(src, pos + 8, 8) else {
                        break;
                    };
                    let s = u64::from_be_bytes(ext.try_into().ok()?);
                    (s, 16u64)
                }
                s => (s, 8u64),
            };
            if box_size < hdr_len || pos.checked_add(box_size).is_none_or(|b| b > end) {
                break;
            }
            let body = pos + hdr_len;
            let box_end = pos + box_size;

            match box_type {
                b"moov" | b"trak" | b"mdia" | b"minf" | b"stbl" => {
                    stack.push((body, box_end, depth + 1));
                }
                b"uuid" if box_size >= hdr_len + 16 => {
                    if let Some(u) = read_vec(src, body, 16)
                        && u == CANON_UUID
                    {
                        stack.push((body + 16, box_end, depth + 1));
                    }
                }
                // Canon PRVW box: 4 bytes version/flags + 2 unk + 2 w + 2 h + 2 unk + 4 jpeg_len + JPEG.
                b"PRVW" if box_size > hdr_len + 16 => {
                    if let Some(meta) = read_vec(src, body, 16) {
                        let len = Endian::Big.u32(&meta, 12).unwrap_or(0) as usize;
                        consider(src, total, body + 16, len, &mut best);
                    }
                }
                // Canon THMB box: 4 bytes version/flags + 2 w + 2 h + 4 jpeg_len + 4 unk + JPEG.
                b"THMB" if box_size > hdr_len + 16 => {
                    if let Some(meta) = read_vec(src, body, 16) {
                        let len = Endian::Big.u32(&meta, 8).unwrap_or(0) as usize;
                        consider(src, total, body + 16, len, &mut best);
                    }
                }
                _ => {}
            }
            pos = box_end;
        }
    }
    let (off, len) = best?;
    read_vec(src, off, len)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_jpeg(w: u32, h: u32) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::RgbImage::from_pixel(w, h, ::image::Rgb([40, 120, 220]))
            .write_to(&mut out, ::image::ImageFormat::Jpeg)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn extracts_tiff_raw_preview_and_applies_orientation() {
        let jpg = sample_jpeg(16, 8);
        let mut f = b"II\x2A\x00".to_vec();
        f.extend_from_slice(&8u32.to_le_bytes()); // IFD0 at 8
        f.extend_from_slice(&3u16.to_le_bytes()); // 3 entries
        let jpg_off = 8 + 2 + 3 * 12 + 4;
        // Entry 1: Orientation = 6 (rotate 90 CW)
        f.extend_from_slice(&0x0112u16.to_le_bytes());
        f.extend_from_slice(&3u16.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes());
        f.extend_from_slice(&6u16.to_le_bytes());
        f.extend_from_slice(&0u16.to_le_bytes());
        // Entry 2: JPEGInterchangeFormat
        f.extend_from_slice(&0x0201u16.to_le_bytes());
        f.extend_from_slice(&4u16.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes());
        f.extend_from_slice(&(jpg_off as u32).to_le_bytes());
        // Entry 3: JPEGInterchangeFormatLength
        f.extend_from_slice(&0x0202u16.to_le_bytes());
        f.extend_from_slice(&4u16.to_le_bytes());
        f.extend_from_slice(&1u32.to_le_bytes());
        f.extend_from_slice(&(jpg.len() as u32).to_le_bytes());
        f.extend_from_slice(&0u32.to_le_bytes()); // next IFD
        f.extend_from_slice(&jpg);

        assert!(is_raw(&f));
        let mut src = f.as_slice();
        let Some(Found::Pixels(img)) = preview(&mut src) else {
            panic!("expected rotated RAW preview");
        };
        assert_eq!((img.width, img.height), (8, 16));
    }

    #[test]
    fn extracts_raf_and_cr3_previews() {
        let jpg = sample_jpeg(12, 8);
        // Fujifilm RAF
        let mut raf = b"FUJIFILMCCD-RAW ".to_vec();
        raf.resize(0x60, 0);
        raf[0x54..0x58].copy_from_slice(&(0x60u32).to_be_bytes());
        raf[0x58..0x5C].copy_from_slice(&(jpg.len() as u32).to_be_bytes());
        raf.extend_from_slice(&jpg);
        let mut src = raf.as_slice();
        assert_eq!(preview(&mut src), Some(Found::Image(jpg.clone())));

        // Canon CR3 with moov -> uuid(Canon) -> PRVW
        let mut prvw = Vec::new();
        let prvw_size = (8 + 16 + jpg.len()) as u32;
        prvw.extend_from_slice(&prvw_size.to_be_bytes());
        prvw.extend_from_slice(b"PRVW");
        prvw.extend_from_slice(&[0u8; 12]);
        prvw.extend_from_slice(&(jpg.len() as u32).to_be_bytes());
        prvw.extend_from_slice(&jpg);

        let mut uuid = Vec::new();
        let uuid_size = (8 + 16 + prvw.len()) as u32;
        uuid.extend_from_slice(&uuid_size.to_be_bytes());
        uuid.extend_from_slice(b"uuid");
        uuid.extend_from_slice(&[
            0x85, 0xC0, 0xB6, 0x87, 0x82, 0x0F, 0x11, 0xE0, 0x81, 0x11, 0xF4, 0xCE, 0x46, 0x2B,
            0x6A, 0x48,
        ]);
        uuid.extend_from_slice(&prvw);

        let mut cr3 = Vec::new();
        cr3.extend_from_slice(&16u32.to_be_bytes());
        cr3.extend_from_slice(b"ftypcrx ");
        cr3.extend_from_slice(&[0u8; 4]);
        let moov_size = (8 + uuid.len()) as u32;
        cr3.extend_from_slice(&moov_size.to_be_bytes());
        cr3.extend_from_slice(b"moov");
        cr3.extend_from_slice(&uuid);

        let mut src = cr3.as_slice();
        assert_eq!(preview(&mut src), Some(Found::Image(jpg)));
    }
}
