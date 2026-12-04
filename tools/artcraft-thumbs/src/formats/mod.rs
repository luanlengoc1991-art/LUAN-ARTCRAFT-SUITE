//! What every ArtCraft document shows as its thumbnail, read without starting the app.
//! The file type is told from the content (Explorer passes a stream, not a path):
//!
//! | Content | App | Thumbnail |
//! |---|---|---|
//! | `.pcraft` / `.psd` / `.psb` / `.kra` / `.ora` | PhotoCraft | embedded preview / PSD resource 1036 / composite |
//! | `.vectorcraft` / `.drawcraft` / `.vctemplate` / `.ai` / `.ait` | VectorCraft | JSON/v4-blob PNG preview or rendered page 1 |
//! | `.fcproj` | FilmCraft | embedded preview PNG |
//! | `.ecproj` | EffectCraft | embedded preview PNG |
//! | `.pdf` | PdfCraft | first page rendered by hardened hayro |
//! | `.docx` / `.docm` / `.dotx` / `.dotm` / `.odt` | WordCraft | package thumbnail or first page text |
//! | `.xlsx` / `.xlsm` / `.xltx` / `.xltm` / `.ods` | GridCraft | package thumbnail or first worksheet cells |
//! | `.dwg` / `.dxf` / `.dwt` | CADCraft | drawing preview image |
//! | `.deckcraft` / `.slidecraft` / `.pptx`… / `.odp` | DeckCraft | package thumbnail or first slide card |
//! | `.designcraft` / `.idml` / `.indd` | DesignCraft | `preview.png` or XMP thumbnail |
//! | `.figcraft` / `.fig` / `.jam` / `.sketch` | FigCraft | `thumbnail.png` / `previews/preview.png` |
//! | `.scraft` / `.scraftz` | SoundCraft | multitrack session timeline preview |
//! | `.dng` / `.cr2` / `.cr3` / `.nef` / `.arw` / `.raf` / `.orf` / `.rw2` / `.pef` / `.srw` | LightCraft | largest embedded camera JPEG preview |
//!
//! Files are untrusted: every size read from them is capped, and nothing here panics.

pub mod cad;
pub mod json;
pub mod ooxml;
pub mod pdf;
pub mod psd;
pub mod raw;
pub mod sound;
pub mod zip;

use crate::image::Rgba;

/// Every file extension registered by `DllRegisterServer` and `scripts/install-thumbs.ps1`.
pub const EXTENSIONS: &[&str] = &[
    // PhotoCraft
    ".pcraft",
    ".psd",
    ".psb",
    ".kra",
    ".ora",
    // VectorCraft
    ".vectorcraft",
    ".drawcraft",
    ".vctemplate",
    ".ai",
    ".ait",
    // FilmCraft
    ".fcproj",
    // EffectCraft
    ".ecproj",
    // PdfCraft
    ".pdf",
    // WordCraft
    ".docx",
    ".docm",
    ".dotx",
    ".dotm",
    ".odt",
    // GridCraft
    ".xlsx",
    ".xlsm",
    ".xltx",
    ".xltm",
    ".ods",
    // CADCraft
    ".dwg",
    ".dxf",
    ".dwt",
    // DeckCraft
    ".deckcraft",
    ".slidecraft",
    ".pptx",
    ".pptm",
    ".potx",
    ".potm",
    ".ppsx",
    ".odp",
    // DesignCraft
    ".designcraft",
    ".idml",
    ".indd",
    // FigCraft
    ".figcraft",
    ".fig",
    ".jam",
    ".sketch",
    // SoundCraft
    ".scraft",
    ".scraftz",
    // LightCraft
    ".dng",
    ".cr2",
    ".cr3",
    ".nef",
    ".nrw",
    ".arw",
    ".raf",
    ".orf",
    ".rw2",
    ".pef",
    ".srw",
];

/// Adobe InDesign `.indd` binary magic GUID.
const INDD_MAGIC: &[u8; 16] = &[
    0x06, 0x06, 0xED, 0xF5, 0xD8, 0x1D, 0x46, 0xE5, 0xBD, 0x31, 0xEF, 0xE7, 0xFE, 0x74, 0xB7, 0x1D,
];

/// Which Craft app a file belongs to (decides the embedded Craft icon badge).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum App {
    PhotoCraft = 0,
    VectorCraft = 1,
    FilmCraft = 2,
    EffectCraft = 3,
    PdfCraft = 4,
    WordCraft = 5,
    GridCraft = 6,
    CadCraft = 7,
    DeckCraft = 8,
    DesignCraft = 9,
    FigCraft = 10,
    SoundCraft = 11,
    LightCraft = 12,
}

impl App {
    pub const ALL: [App; 13] = [
        App::PhotoCraft,
        App::VectorCraft,
        App::FilmCraft,
        App::EffectCraft,
        App::PdfCraft,
        App::WordCraft,
        App::GridCraft,
        App::CadCraft,
        App::DeckCraft,
        App::DesignCraft,
        App::FigCraft,
        App::SoundCraft,
        App::LightCraft,
    ];

    /// The app's id (its exe is `<id>.exe`).
    pub fn id(self) -> &'static str {
        match self {
            App::PhotoCraft => "photocraft",
            App::VectorCraft => "vectorcraft",
            App::FilmCraft => "filmcraft",
            App::EffectCraft => "effectcraft",
            App::PdfCraft => "pdfcraft",
            App::WordCraft => "wordcraft",
            App::GridCraft => "gridcraft",
            App::CadCraft => "cadcraft",
            App::DeckCraft => "deckcraft",
            App::DesignCraft => "designcraft",
            App::FigCraft => "figcraft",
            App::SoundCraft => "soundcraft",
            App::LightCraft => "lightcraft",
        }
    }

    /// The app's display / install folder name.
    pub fn name(self) -> &'static str {
        match self {
            App::PhotoCraft => "PhotoCraft",
            App::VectorCraft => "VectorCraft",
            App::FilmCraft => "FilmCraft",
            App::EffectCraft => "EffectCraft",
            App::PdfCraft => "PdfCraft",
            App::WordCraft => "WordCraft",
            App::GridCraft => "GridCraft",
            App::CadCraft => "CADCraft",
            App::DeckCraft => "DeckCraft",
            App::DesignCraft => "DesignCraft",
            App::FigCraft => "FigCraft",
            App::SoundCraft => "SoundCraft",
            App::LightCraft => "LightCraft",
        }
    }
}

/// What a file's thumbnail is made from.
#[derive(Debug, PartialEq)]
pub enum Found {
    /// An image file's bytes (PNG, JPEG or BMP).
    Image(Vec<u8>),
    /// Pixels already rendered.
    Pixels(Rgba),
    /// Spreadsheet cells, drawn by the caller.
    Sheet(ooxml::Sheet),
    /// First-page document paragraphs, drawn by the caller.
    Page(ooxml::DocumentPage),
    /// First-slide title & bullets, drawn by the caller.
    Slide(ooxml::SlideCard),
}

/// Random access to a file's bytes.
pub trait Source {
    fn size(&mut self) -> Option<u64>;
    /// Exactly `buf.len()` bytes at `offset`, or `None`.
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Option<()>;
}

impl Source for &[u8] {
    fn size(&mut self) -> Option<u64> {
        Some(self.len() as u64)
    }
    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Option<()> {
        let start = usize::try_from(offset).ok()?;
        buf.copy_from_slice(self.get(start..start.checked_add(buf.len())?)?);
        Some(())
    }
}

/// `len` bytes at `offset` (capped by the caller).
pub(crate) fn read_vec(src: &mut dyn Source, offset: u64, len: usize) -> Option<Vec<u8>> {
    let mut v = vec![0u8; len];
    src.read_at(offset, &mut v)?;
    Some(v)
}

/// Reads a [`Source`] front to back.
pub(crate) struct SourceReader<'a> {
    pub src: &'a mut dyn Source,
    pub at: u64,
    pub len: u64,
}

impl std::io::Read for SourceReader<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n =
            usize::try_from(self.len.saturating_sub(self.at).min(buf.len() as u64)).unwrap_or(0);
        let Some(out) = buf.get_mut(..n) else {
            return Ok(0);
        };
        if n == 0 {
            return Ok(0);
        }
        self.src
            .read_at(self.at, out)
            .ok_or_else(|| std::io::Error::other("read failed"))?;
        self.at += n as u64;
        Ok(n)
    }
}

/// The app a file belongs to and what its thumbnail is made from, `size` being the pixels on
/// the longer side Explorer asks for.
pub fn preview(src: &mut dyn Source, size: u32) -> Option<(App, Found)> {
    let len = src.size()?;
    let mut head = vec![0u8; usize::try_from(len.min(1024)).ok()?];
    src.read_at(0, &mut head)?;

    // 1. ZIP-based containers (.pcraft, .docx, .xlsx, .pptx, .deckcraft, .designcraft, .idml,
    //    .figcraft, .fig, .jam, .sketch, .kra, .ora, .odt, .ods, .odp, .scraftz).
    if head.starts_with(b"PK\x03\x04") {
        let z = zip::Zip::open(src)?;
        return zip_preview(src, &z, size);
    }

    // 2. Photoshop .psd / .psb -> PhotoCraft.
    if psd::is_psd(&head) {
        return psd::preview(src).map(|f| (App::PhotoCraft, f));
    }

    // 3. PDF (.pdf -> PdfCraft) and PDF-compatible Illustrator (.ai / .ait -> VectorCraft).
    if find(&head, b"%PDF-").is_some() {
        return pdf::first_page(src, size).map(|(app, p)| (app, Found::Pixels(p)));
    }

    // 4. Adobe InDesign .indd -> DesignCraft (embedded XMP thumbnail).
    if head.starts_with(INDD_MAGIC) {
        let scan_len = usize::try_from(len.min(2 << 20)).ok()?;
        let chunk = read_vec(src, 0, scan_len)?;
        return ooxml::xmp_thumbnail(&chunk).map(|img| (App::DesignCraft, Found::Image(img)));
    }

    // 5. CADCraft .dwg / .dwt / .dxf.
    if cad::is_dwg(&head) {
        return cad::dwg_preview(src).map(|img| (App::CadCraft, Found::Image(img)));
    }
    if cad::is_dxf(&head) {
        return cad::dxf_preview(src).map(|img| (App::CadCraft, Found::Image(img)));
    }

    // 6. Camera RAW (.dng, .cr2, .cr3, .nef, .arw, .raf, .orf, .rw2, .pef, .srw) -> LightCraft.
    if raw::is_raw(&head) {
        return raw::preview(src).map(|f| (App::LightCraft, f));
    }

    // 7. JSON (plain or gzip): VectorCraft, FilmCraft, EffectCraft; else SoundCraft .scraft.
    let gz = head.starts_with(&[0x1f, 0x8b]);
    if let Some((app, png)) = json::preview(src, gz) {
        return Some((app, Found::Image(png)));
    }
    if !gz
        && let Some(img) = sound::render_scraft(src, size)
    {
        return Some((App::SoundCraft, Found::Pixels(img)));
    }
    None
}

fn zip_preview(src: &mut dyn Source, z: &zip::Zip, size: u32) -> Option<(App, Found)> {
    // OOXML: WordCraft / GridCraft / DeckCraft.
    if z.has("word/document.xml") {
        return Some((
            App::WordCraft,
            ooxml::thumbnail(src, z)
                .map(Found::Image)
                .or_else(|| ooxml::document_page(src, z).map(Found::Page))?,
        ));
    }
    if z.has("xl/workbook.xml") {
        return Some((
            App::GridCraft,
            ooxml::thumbnail(src, z)
                .map(Found::Image)
                .or_else(|| ooxml::sheet(src, z).map(Found::Sheet))?,
        ));
    }
    if z.has("ppt/presentation.xml") {
        return Some((
            App::DeckCraft,
            ooxml::thumbnail(src, z)
                .map(Found::Image)
                .or_else(|| ooxml::pptx_slide(src, z).map(Found::Slide))?,
        ));
    }

    // Check stored `mimetype` for standards-based ZIP containers.
    let mime = z
        .read(src, "mimetype")
        .map(|b| String::from_utf8_lossy(&b).trim().to_ascii_lowercase());
    if let Some(m) = mime.as_deref() {
        match m {
            "application/vnd.designcraft+zip" => {
                let png = z.read(src, "preview.png")?;
                return Some((App::DesignCraft, Found::Image(png)));
            }
            "application/vnd.adobe.indesign-idml-package" => {
                if let Some(png) = z.read(src, "preview.png") {
                    return Some((App::DesignCraft, Found::Image(png)));
                }
                let meta = z.read(src, "META-INF/metadata.xml")?;
                return ooxml::xmp_thumbnail(&meta)
                    .map(|img| (App::DesignCraft, Found::Image(img)));
            }
            "application/vnd.storyteller.deckcraft+zip"
            | "application/vnd.storyteller.slidecraft+zip" => {
                let found = z
                    .read(src, "preview.png")
                    .or_else(|| z.read(src, "thumb.png"))
                    .map(Found::Image)
                    .or_else(|| ooxml::deckcraft_slide(src, z).map(Found::Slide))?;
                return Some((App::DeckCraft, found));
            }
            "application/x-krita" => {
                let png = z
                    .read(src, "mergedimage.png")
                    .or_else(|| z.read(src, "preview.png"))?;
                return Some((App::PhotoCraft, Found::Image(png)));
            }
            "image/openraster" => {
                let png = z
                    .read(src, "mergedimage.png")
                    .or_else(|| z.read(src, "Thumbnails/thumbnail.png"))?;
                return Some((App::PhotoCraft, Found::Image(png)));
            }
            "application/vnd.oasis.opendocument.text" => {
                let png = z.read(src, "Thumbnails/thumbnail.png")?;
                return Some((App::WordCraft, Found::Image(png)));
            }
            "application/vnd.oasis.opendocument.spreadsheet" => {
                let png = z.read(src, "Thumbnails/thumbnail.png")?;
                return Some((App::GridCraft, Found::Image(png)));
            }
            "application/vnd.oasis.opendocument.presentation" => {
                let png = z.read(src, "Thumbnails/thumbnail.png")?;
                return Some((App::DeckCraft, Found::Image(png)));
            }
            _ => {}
        }
    }

    // Native DeckCraft without mimetype check.
    if z.has("presentation.json") {
        let found = z
            .read(src, "preview.png")
            .or_else(|| z.read(src, "thumb.png"))
            .map(Found::Image)
            .or_else(|| ooxml::deckcraft_slide(src, z).map(Found::Slide))?;
        return Some((App::DeckCraft, found));
    }

    // DesignCraft (preview.png + meta.json) or IDML (designmap.xml).
    if z.has("preview.png") && z.has("meta.json") {
        return z
            .read(src, "preview.png")
            .map(|png| (App::DesignCraft, Found::Image(png)));
    }
    if z.has("designmap.xml") {
        let meta = z.read(src, "META-INF/metadata.xml")?;
        return ooxml::xmp_thumbnail(&meta).map(|img| (App::DesignCraft, Found::Image(img)));
    }

    // FigCraft: .figcraft, .fig, .jam (`thumbnail.png`) and .sketch (`previews/preview.png`).
    if z.has("previews/preview.png") {
        return z
            .read(src, "previews/preview.png")
            .map(|png| (App::FigCraft, Found::Image(png)));
    }
    if z.has("thumbnail.png")
        && (z.has("document.json") || z.has("meta.json") || z.has("canvas.fig"))
    {
        return z
            .read(src, "thumbnail.png")
            .map(|png| (App::FigCraft, Found::Image(png)));
    }

    // SoundCraft `.scraftz` bundle (root-level `*.scraft`).
    if let Some(scraft_name) = z
        .find_name(|n| !n.contains('/') && n.ends_with(".scraft"))
        .map(str::to_owned)
    {
        let bytes = z.read(src, &scraft_name)?;
        return sound::render_scraft_bytes(&bytes, size)
            .map(|img| (App::SoundCraft, Found::Pixels(img)));
    }

    // Krita / OpenRaster without stored mimetype.
    if z.has("maindoc.xml") || z.has("stack.xml") {
        let png = z
            .read(src, "mergedimage.png")
            .or_else(|| z.read(src, "preview.png"))
            .or_else(|| z.read(src, "Thumbnails/thumbnail.png"))?;
        return Some((App::PhotoCraft, Found::Image(png)));
    }

    // PhotoCraft `.pcraft` bundle.
    let names: &[&str] = if size > 256 {
        &["composite/preview.png", "thumb.png", "composite/full.png"]
    } else {
        &["thumb.png", "composite/preview.png", "composite/full.png"]
    };
    let png = names.iter().find_map(|n| z.read(src, n))?;
    Some((App::PhotoCraft, Found::Image(png)))
}

pub(crate) fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    if needle.is_empty() {
        return None;
    }
    hay.windows(needle.len()).position(|w| w == needle)
}
