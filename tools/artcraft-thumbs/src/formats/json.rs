//! Documents saved as JSON (plain or gzip) with `"preview": {"mime": "image/png", ...}`:
//!
//! - VectorCraft `.vectorcraft` / `.drawcraft` / `.vctemplate`: inline `"data": "<base64>"` OR
//!   version 4 tail blobs `"blob": [offset, length]` stored after `\n\0VCBLOBS\0` (plain or gzip);
//! - FilmCraft `.fcproj`: `"preview"` spliced at the start, followed by `"format": "filmcraft.project"`;
//! - EffectCraft `.ecproj`: `"preview"` at the start, followed by `"savedBy"`.

use std::io::Read;

use super::{App, Source, SourceReader, find};

/// Bytes of the head searched for the preview member.
const HEAD: usize = 8 << 10;
/// Most bytes read for a preview (base64 inline or scanned up to the VCBLOBS tail).
const MAX: usize = 64 << 20;
/// Maximum raw blob preview size.
const MAX_BLOB: usize = 16 << 20;
/// Bytes after the preview searched for format markers (`filmcraft.project`, `savedBy`, etc.).
const AFTER: usize = 2 << 10;
/// VectorCraft v4 binary tail marker separating JSON from binary blobs.
const VCBLOBS_MAGIC: &[u8] = b"\n\0VCBLOBS\0";

fn detect_app(slice: &[u8]) -> Option<App> {
    if find(slice, b"\"vectorcraft\"").is_some() || find(slice, b"\"drawcraft\"").is_some() {
        Some(App::VectorCraft)
    } else if find(slice, b"\"filmcraft.project\"").is_some() {
        Some(App::FilmCraft)
    } else if find(slice, b"\"savedBy\"").is_some() {
        Some(App::EffectCraft)
    } else {
        None
    }
}

/// The app and preview image bytes of a JSON document (`gz`: gzip-compressed).
pub fn preview(src: &mut dyn Source, gz: bool) -> Option<(App, Vec<u8>)> {
    let len = src.size()?;
    let reader = SourceReader { src, at: 0, len };
    let mut text: Box<dyn Read + '_> = if gz {
        Box::new(flate2::read::GzDecoder::new(reader))
    } else {
        Box::new(reader)
    };
    let mut buf = Vec::new();
    let mut chunk = vec![0u8; 64 << 10];
    let mut fill = |buf: &mut Vec<u8>, want: usize| -> Option<()> {
        while buf.len() < want {
            let n = text.read(&mut chunk).ok()?;
            if n == 0 {
                break;
            }
            buf.extend_from_slice(chunk.get(..n)?);
        }
        Some(())
    };
    fill(&mut buf, HEAD)?;
    let head = buf.get(..HEAD.min(buf.len()))?;
    let head = head.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(head);
    if head.iter().find(|b| !b.is_ascii_whitespace()) != Some(&b'{') {
        return None;
    }
    let marked = detect_app(head);
    let at = find(head, b"\"preview\"")?;
    // The envelope's member is an object; a layer's `"preview": true` is not it.
    let mut o = at + 9;
    while buf
        .get(o)
        .is_some_and(|b| b.is_ascii_whitespace() || *b == b':')
    {
        o += 1;
    }
    if buf.get(o) != Some(&b'{') {
        return None;
    }
    let window = buf.get(o..buf.len().min(o + 512))?;

    // Case 1: VectorCraft v4 tail blob `"blob": [offset, length]`.
    if let Some(rel) = find(window, b"\"blob\"") {
        let app = marked?;
        if app != App::VectorCraft {
            return None;
        }
        let after_blob = window.get(rel + 6..)?;
        let (blob_off, blob_len) = parse_u64_pair(after_blob)?;
        if blob_len == 0 || blob_len > MAX_BLOB as u64 {
            return None;
        }
        let need_end = blob_off.checked_add(blob_len)?;
        // Stream until we locate VCBLOBS_MAGIC + need_end bytes (bounded by MAX).
        let mut search_from = 0usize;
        let marker_end = loop {
            if let Some(pos) = find(buf.get(search_from..)?, VCBLOBS_MAGIC) {
                break search_from + pos + VCBLOBS_MAGIC.len();
            }
            search_from = buf.len().saturating_sub(VCBLOBS_MAGIC.len());
            if buf.len() >= MAX {
                return None;
            }
            let before = buf.len();
            fill(&mut buf, (before + (1 << 20)).min(MAX))?;
            if buf.len() == before {
                return None;
            }
        };
        let target_end = marker_end.checked_add(usize::try_from(need_end).ok()?)?;
        if target_end > MAX + MAX_BLOB {
            return None;
        }
        fill(&mut buf, target_end)?;
        let start = marker_end.checked_add(usize::try_from(blob_off).ok()?)?;
        let end = start.checked_add(usize::try_from(blob_len).ok()?)?;
        return Some((app, buf.get(start..end)?.to_vec()));
    }

    // Case 2: Inline base64 `"data": "..."`.
    let data = o + find(window, b"\"data\"")? + 6;
    let mut i = data;
    while buf
        .get(i)
        .is_some_and(|b| b.is_ascii_whitespace() || *b == b':')
    {
        i += 1;
    }
    if buf.get(i) != Some(&b'"') {
        return None;
    }
    let start = i + 1;
    let end = loop {
        if let Some(e) = buf
            .get(start..)
            .and_then(|b| b.iter().position(|&c| c == b'"'))
        {
            break start + e;
        }
        if buf.len() > MAX {
            return None;
        }
        let before = buf.len();
        fill(&mut buf, before + (1 << 20))?;
        if buf.len() == before {
            return None;
        }
    };
    let app = match marked {
        Some(app) => app,
        None => {
            fill(&mut buf, end + AFTER)?;
            detect_app(buf.get(end..buf.len().min(end + AFTER))?)?
        }
    };
    base64_decode(buf.get(start..end)?).map(|png| (app, png))
}

fn parse_u64_pair(s: &[u8]) -> Option<(u64, u64)> {
    let open = s.iter().position(|&b| b == b'[')?;
    let rest = s.get(open + 1..)?;
    let close = rest.iter().position(|&b| b == b']')?;
    let inside = std::str::from_utf8(rest.get(..close)?).ok()?;
    let mut parts = inside.split(',');
    let a = parts.next()?.trim().parse::<u64>().ok()?;
    let b = parts.next()?.trim().parse::<u64>().ok()?;
    if parts.next().is_some() {
        return None;
    }
    Some((a, b))
}

pub(crate) fn base64_decode(s: &[u8]) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = s
        .iter()
        .copied()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'\\')
        .collect();
    if clean.is_empty() || !clean.len().is_multiple_of(4) {
        return None;
    }
    let mut out = Vec::with_capacity(clean.len() / 4 * 3);
    for c in clean.chunks(4) {
        let mut n = 0u32;
        let mut pad = 0;
        for &b in c {
            n <<= 6;
            if b == b'=' {
                pad += 1;
            } else {
                n |= val(b)?;
            }
        }
        out.push((n >> 16) as u8);
        if pad < 2 {
            out.push((n >> 8) as u8);
        }
        if pad < 1 {
            out.push(n as u8);
        }
    }
    Some(out)
}

#[cfg(test)]
pub(crate) fn b64(data: &[u8]) -> String {
    const B: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::new();
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16
            | (*c.get(1).unwrap_or(&0) as u32) << 8
            | *c.get(2).unwrap_or(&0) as u32;
        s.push(B[(n >> 18) as usize & 63] as char);
        s.push(B[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 {
            B[(n >> 6) as usize & 63] as char
        } else {
            '='
        });
        s.push(if c.len() > 2 {
            B[n as usize & 63] as char
        } else {
            '='
        });
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;

    const PNG: &[u8] = b"\x89PNG fake";

    fn read(bytes: &[u8]) -> Option<(App, Vec<u8>)> {
        let mut src = bytes;
        preview(&mut src, bytes.starts_with(&[0x1f, 0x8b]))
    }

    #[test]
    fn vectorcraft_plain_pretty_gzip_and_v4_tail_blob() {
        let compact = format!(
            r#"{{"format":"vectorcraft","version":4,"generator":"VectorCraft 0.25.1","preview":{{"mime":"image/png","data":"{}"}},"document":{{}}}}"#,
            b64(PNG)
        );
        assert_eq!(
            read(compact.as_bytes()),
            Some((App::VectorCraft, PNG.to_vec()))
        );
        let pretty = format!(
            "{{\n  \"format\": \"drawcraft\",\n  \"version\": 2,\n  \"preview\": {{\n    \"mime\": \"image/png\",\n    \"data\": \"{}\"\n  }}\n}}",
            b64(PNG)
        );
        assert_eq!(
            read(pretty.as_bytes()),
            Some((App::VectorCraft, PNG.to_vec()))
        );
        // Version 4 tail blob (plain & gzipped):
        let mut v4 = format!(
            r#"{{"format":"vectorcraft","version":4,"preview":{{"mime":"image/png","blob":[4,{}]}},"document":{{}}}}"#,
            PNG.len()
        )
        .into_bytes();
        v4.extend_from_slice(VCBLOBS_MAGIC);
        v4.extend_from_slice(b"PAD!");
        v4.extend_from_slice(PNG);
        assert_eq!(read(&v4), Some((App::VectorCraft, PNG.to_vec())));

        let mut gz = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gz, &v4).unwrap();
        assert_eq!(
            read(&gz.finish().unwrap()),
            Some((App::VectorCraft, PNG.to_vec()))
        );
    }

    #[test]
    fn filmcraft_and_effectcraft_even_with_large_preview_first() {
        let big = vec![7u8; 20_000];
        // FilmCraft 0.21 splices `preview` before `format: "filmcraft.project"`!
        let fc = format!(
            "{{\n  \"preview\": {{\"mime\": \"image/png\", \"data\": \"{}\"}},\n  \"format\": \"filmcraft.project\",\n  \"schema_version\": 19\n}}",
            b64(&big)
        );
        assert_eq!(read(fc.as_bytes()), Some((App::FilmCraft, big.clone())));
        // EffectCraft: preview first, `savedBy` after it.
        let ec = format!(
            "{{\n  \"preview\": {{\"mime\": \"image/png\", \"data\": \"{}\"}},\n  \"savedBy\": \"0.26.0\",\n  \"schema\": 2\n}}",
            b64(&big)
        );
        assert_eq!(read(ec.as_bytes()), Some((App::EffectCraft, big)));
    }

    #[test]
    fn no_preview_or_other_files() {
        let none =
            r#"{"format":"vectorcraft","version":4,"document":{"layers":[{"preview":true}]}}"#;
        assert_eq!(read(none.as_bytes()), None);
        assert_eq!(
            read(br#"{"preview":{"data":"AAAA"},"other":1}"#),
            None,
            "not an ArtCraft file"
        );
        for junk in [
            &b""[..],
            b"{",
            &[0x1f, 0x8b, 1, 2, 3],
            b"{\"preview\": {\"data\": \"AAA",
        ] {
            assert_eq!(read(junk), None);
        }
    }
}
