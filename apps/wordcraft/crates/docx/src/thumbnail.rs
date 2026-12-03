//! The package thumbnail: a picture of the first page that file browsers show
//! (`docProps/thumbnail.png`, OPC relationship `metadata/thumbnail`, ECMA-376 Part 2 §8.5).

use crate::{DocxError, Flavor};
use craft_zip::{Archive, Compression, Limits, Writer};
use wordcraft_doc::Document;

const PART: &str = "docProps/thumbnail.png";
const REL_TYPE: &str = "http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail";

/// [`crate::write_as`], with `png` stored as the package thumbnail.
pub fn write_as_with_thumbnail(doc: &Document, flavor: Flavor, png: &[u8]) -> Result<Vec<u8>, DocxError> {
    let base = crate::write_as(doc, flavor)?;
    let mut parts = read_parts(&base)?;
    add(&mut parts, png);
    write_parts(&parts)
}

fn read_parts(zip_bytes: &[u8]) -> Result<Vec<(String, Vec<u8>)>, DocxError> {
    const MAX_BYTES: u64 = 512 * 1024 * 1024;
    let mut archive = Archive::open(zip_bytes, Limits { max_entries: 65_536, max_total_bytes: MAX_BYTES })
        .map_err(|e| DocxError::Xml(e.to_string()))?;
    let mut parts = Vec::with_capacity(archive.len() + 1);
    for idx in 0..archive.len() {
        let Some(name) = archive.entry_name(idx).map_err(|e| DocxError::Xml(e.to_string()))? else { continue };
        if archive.entry_is_dir(idx).map_err(|e| DocxError::Xml(e.to_string()))?.unwrap_or(false) {
            continue;
        }
        if name == PART {
            continue;
        }
        if let Some(data) = archive.read_index(idx, MAX_BYTES).map_err(|e| DocxError::Xml(e.to_string()))? {
            parts.push((name, data));
        }
    }
    Ok(parts)
}

fn write_parts(parts: &[(String, Vec<u8>)]) -> Result<Vec<u8>, DocxError> {
    let mut writer = Writer::new();
    for (name, bytes) in parts {
        let compression = if name == PART { Compression::Stored } else { Compression::Deflated };
        writer.add(name, bytes, compression).map_err(|e| DocxError::Xml(e.to_string()))?;
    }
    writer.finish().map_err(|e| DocxError::Xml(e.to_string()))
}

/// Add the thumbnail part to written parts: its root relationship and, unless PNG already has
/// one, a content type default. Parts that aren't there (none written) are left alone.
fn add(parts: &mut Vec<(String, Vec<u8>)>, png: &[u8]) {
    let mut done = false;
    for (name, bytes) in parts.iter_mut() {
        match name.as_str() {
            "_rels/.rels" => {
                if !contains(bytes, PART.as_bytes()) {
                    let rel = format!(r#"<Relationship Id="rIdThumbnail" Type="{REL_TYPE}" Target="{PART}"/>"#);
                    done = insert_before(bytes, b"</Relationships>", rel.as_bytes());
                } else {
                    done = true;
                }
            }
            "[Content_Types].xml" if !contains(bytes, br#"Extension="png""#) => {
                insert_before(bytes, b"</Types>", br#"<Default Extension="png" ContentType="image/png"/>"#);
            }
            _ => {}
        }
    }
    if done {
        parts.push((PART.into(), png.to_vec()));
    }
}

fn contains(hay: &[u8], needle: &[u8]) -> bool {
    hay.windows(needle.len()).any(|w| w == needle)
}

/// Insert `what` before the last `before`; false when there is none.
fn insert_before(bytes: &mut Vec<u8>, before: &[u8], what: &[u8]) -> bool {
    match bytes.windows(before.len()).rposition(|w| w == before) {
        Some(at) => {
            bytes.splice(at..at, what.iter().copied());
            true
        }
        None => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_thumbnail_is_a_related_part_with_a_content_type() {
        let mut doc = Document::new();
        doc.ensure_nonempty();
        let png = b"\x89PNG\r\n\x1a\nfake";
        let bytes = write_as_with_thumbnail(&doc, Flavor::Document, png).unwrap();
        let with = read_parts(&bytes).unwrap();
        let get = |name: &str| with.iter().find(|(n, _)| n == name).map(|(_, b)| String::from_utf8_lossy(b).into_owned()).unwrap();
        assert!(
            get("_rels/.rels").contains(
                r#"Type="http://schemas.openxmlformats.org/package/2006/relationships/metadata/thumbnail" Target="docProps/thumbnail.png""#
            )
        );
        assert_eq!(get("[Content_Types].xml").matches(r#"Extension="png""#).count(), 1);
        let mut arch = Archive::open(&bytes, Limits { max_entries: 1024, max_total_bytes: 16 * 1024 * 1024 }).unwrap();
        assert_eq!(arch.read(PART, 1024).unwrap().unwrap(), png.to_vec());
        // the package still opens as the same document (ignoring passthrough parts like the thumbnail itself)
        let mut a = crate::read(&bytes).unwrap();
        let mut b = crate::read(&crate::write(&doc).unwrap()).unwrap();
        a.passthrough.clear();
        b.passthrough.clear();
        assert_eq!(a.body.len(), b.body.len());
        assert_eq!(a.styles, b.styles);
        assert_eq!(a.settings, b.settings);
        assert_eq!(a.core, b.core);
    }
}
