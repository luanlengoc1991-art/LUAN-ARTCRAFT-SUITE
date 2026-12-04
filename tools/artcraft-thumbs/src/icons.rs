//! Official ArtCraft app icon PNGs embedded directly in the thumbnail handler.
//!
//! Every Craft project file gets ONLY its own Craft app's official icon badge in the bottom-right
//! corner — even when that app is installed portably or not yet installed on this machine.

use std::sync::OnceLock;

use crate::formats::App;
use crate::image::{self, Rgba};

const PHOTOCRAFT: &[u8] =
    include_bytes!("../../../apps/photocraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.photocraft.png");
const VECTORCRAFT: &[u8] =
    include_bytes!("../../../apps/vectorcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.vectorcraft.png");
const FILMCRAFT: &[u8] =
    include_bytes!("../../../apps/filmcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.filmcraft.png");
const EFFECTCRAFT: &[u8] =
    include_bytes!("../../../apps/effectcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.effectcraft.png");
const PDFCRAFT: &[u8] =
    include_bytes!("../../../apps/pdfcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.pdfcraft.png");
const WORDCRAFT: &[u8] =
    include_bytes!("../../../apps/wordcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.wordcraft.png");
const GRIDCRAFT: &[u8] =
    include_bytes!("../../../apps/gridcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.gridcraft.png");
const CADCRAFT: &[u8] =
    include_bytes!("../../../apps/cadcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.cadcraft.png");
const DECKCRAFT: &[u8] =
    include_bytes!("../../../apps/deckcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.deckcraft.png");
const DESIGNCRAFT: &[u8] =
    include_bytes!("../../../apps/designcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.designcraft.png");
const FIGCRAFT: &[u8] =
    include_bytes!("../../../apps/figcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.figcraft.png");
const SOUNDCRAFT: &[u8] =
    include_bytes!("../../../apps/soundcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.soundcraft.png");
const LIGHTCRAFT: &[u8] =
    include_bytes!("../../../apps/lightcraft/assets/app-icon/hicolor/128x128/apps/ai.storyteller.lightcraft.png");

fn raw_png(app: App) -> &'static [u8] {
    match app {
        App::PhotoCraft => PHOTOCRAFT,
        App::VectorCraft => VECTORCRAFT,
        App::FilmCraft => FILMCRAFT,
        App::EffectCraft => EFFECTCRAFT,
        App::PdfCraft => PDFCRAFT,
        App::WordCraft => WORDCRAFT,
        App::GridCraft => GRIDCRAFT,
        App::CadCraft => CADCRAFT,
        App::DeckCraft => DECKCRAFT,
        App::DesignCraft => DESIGNCRAFT,
        App::FigCraft => FIGCRAFT,
        App::SoundCraft => SOUNDCRAFT,
        App::LightCraft => LIGHTCRAFT,
    }
}

fn cache_slot(app: App) -> &'static OnceLock<Option<Rgba>> {
    static SLOTS: [OnceLock<Option<Rgba>>; 13] = [const { OnceLock::new() }; 13];
    &SLOTS[app as usize]
}

/// Official Craft app icon decoded once and scaled to `side`×`side`.
pub fn badge_for(app: App, side: u32) -> Option<Rgba> {
    let icon = cache_slot(app)
        .get_or_init(|| image::decode(raw_png(app)))
        .as_ref()?;
    Some(image::fit(icon, side))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_craft_app_has_a_valid_embedded_icon() {
        for app in App::ALL {
            let icon = badge_for(app, 64).unwrap_or_else(|| panic!("missing icon for {app:?}"));
            assert_eq!((icon.width, icon.height), (64, 64), "{app:?}");
            // Center pixel must be visible (not empty transparent image).
            let mid = ((32 * 64 + 32) * 4) as usize;
            assert!(icon.pixels[mid + 3] > 200, "{app:?} center alpha");
        }
    }
}
