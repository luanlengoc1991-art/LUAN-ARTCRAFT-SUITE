//! # artcraft-thumbs
//!
//! A Windows shell thumbnail provider (`IThumbnailProvider`) for ALL 13 ArtCraft apps:
//! Explorer shows the actual content inside every Craft project and creative document, badged
//! cleanly in the bottom-right corner with ONLY that Craft app's official icon.
//!
//! Exports `DllRegisterServer` / `DllUnregisterServer` (per-user `HKCU`, zero admin UAC prompt),
//! called automatically by ArtCraft Launcher and `scripts/install-thumbs.ps1`.

pub mod formats;
pub mod icons;
pub mod image;

#[cfg(windows)]
mod com;

use formats::{App, Found, Source};
use image::Rgba;

/// Renders non-image previews (spreadsheet grids, Word pages, slide cards) using platform fonts.
pub trait TextPainter {
    fn sheet(&mut self, sheet: &formats::ooxml::Sheet, size: u32) -> Option<Rgba>;
    fn page(&mut self, page: &formats::ooxml::DocumentPage, size: u32) -> Option<Rgba>;
    fn slide(&mut self, slide: &formats::ooxml::SlideCard, size: u32) -> Option<Rgba>;
}

/// The thumbnail Explorer gets for a file at `size` pixels: the file's preview fitted to it,
/// badged in the bottom-right corner with ONLY the owning Craft app's official icon.
pub fn thumbnail(
    src: &mut dyn Source,
    size: u32,
    icon: impl FnOnce(App, u32) -> Option<Rgba>,
    painter: &mut dyn TextPainter,
) -> Option<Rgba> {
    let (app, found) = formats::preview(src, size)?;
    let img = match found {
        Found::Image(bytes) => image::decode(&bytes)?,
        Found::Pixels(p) => p,
        Found::Sheet(s) => painter.sheet(&s, size)?,
        Found::Page(p) => painter.page(&p, size)?,
        Found::Slide(s) => painter.slide(&s, size)?,
    };
    let mut img = image::fit(&img, size);
    let side = image::badge_size(img.width, img.height);
    if side >= 8
        && let Some(b) = icon(app, side)
    {
        image::badge(&mut img, &image::fit(&b, side));
    }
    Some(img)
}

#[cfg(test)]
mod tests {
    use super::*;

    struct DummyPainter;
    impl TextPainter for DummyPainter {
        fn sheet(&mut self, _: &formats::ooxml::Sheet, size: u32) -> Option<Rgba> {
            Some(Rgba {
                width: size,
                height: (size * 3 / 4).max(1),
                pixels: vec![255; (size * (size * 3 / 4).max(1) * 4) as usize],
            })
        }
        fn page(&mut self, _: &formats::ooxml::DocumentPage, size: u32) -> Option<Rgba> {
            Some(Rgba {
                width: (size * 3 / 4).max(1),
                height: size,
                pixels: vec![255; ((size * 3 / 4).max(1) * size * 4) as usize],
            })
        }
        fn slide(&mut self, _: &formats::ooxml::SlideCard, size: u32) -> Option<Rgba> {
            Some(Rgba {
                width: size,
                height: (size * 9 / 16).max(1),
                pixels: vec![240; (size * (size * 9 / 16).max(1) * 4) as usize],
            })
        }
    }

    fn tiny_png(rgb: [u8; 3]) -> Vec<u8> {
        let mut out = std::io::Cursor::new(Vec::new());
        ::image::RgbImage::from_pixel(64, 64, ::image::Rgb(rgb))
            .write_to(&mut out, ::image::ImageFormat::Png)
            .unwrap();
        out.into_inner()
    }

    #[test]
    fn end_to_end_thumbnails_carry_embedded_craft_badges() {
        let png = tiny_png([240, 240, 240]);
        // DesignCraft .designcraft ZIP
        let design = formats::zip::build(
            &[
                ("mimetype", b"application/vnd.designcraft+zip"),
                ("preview.png", &png),
            ],
            false,
        );
        let mut src = design.as_slice();
        let thumb = thumbnail(&mut src, 128, icons::badge_for, &mut DummyPainter).unwrap();
        assert_eq!((thumb.width, thumb.height), (64, 64));
        // Bottom-right corner must differ from the uniform [240, 240, 240] background because of the badge.
        let br = ((55 * 64 + 55) * 4) as usize;
        assert_ne!(&thumb.pixels[br..br + 3], &[240, 240, 240]);

        // FigCraft .figcraft ZIP
        let fig = formats::zip::build(
            &[("document.json", b"{}"), ("thumbnail.png", &png)],
            true,
        );
        let mut src = fig.as_slice();
        let (app, _) = formats::preview(&mut src, 128).unwrap();
        assert_eq!(app, App::FigCraft);

        // Sketch .sketch ZIP -> FigCraft
        let sketch = formats::zip::build(&[("previews/preview.png", &png)], true);
        let mut src = sketch.as_slice();
        let (app, _) = formats::preview(&mut src, 128).unwrap();
        assert_eq!(app, App::FigCraft);

        // SoundCraft .scraftz ZIP -> SoundCraft
        let scraft = br#"{"sample_rate":48000,"tempo":120.0,"tracks":[{"color":[200,50,50],"playlists":[{"clips":[{"start":0,"length":1000}]}]}]}"#;
        let scraftz = formats::zip::build(&[("demo.scraft", scraft)], false);
        let mut src = scraftz.as_slice();
        let thumb = thumbnail(&mut src, 128, icons::badge_for, &mut DummyPainter).unwrap();
        assert_eq!((thumb.width, thumb.height), (128, 96));
    }
}
