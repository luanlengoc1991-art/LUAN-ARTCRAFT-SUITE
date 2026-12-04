//! SoundCraft `.scraft` (JSON) and `.scraftz` (ZIP bundle) arrangement preview renderer.
//!
//! Draws a dark-studio multitrack timeline preview showing the session's actual colored tracks
//! and clip blocks across time, pure Rust with zero external font dependencies.

use serde_json::Value;

use super::{Source, read_vec};
use crate::image::Rgba;

const MAX_SESSION: usize = 32 << 20;

struct TrackLane {
    color: [u8; 3],
    clips: Vec<(u64, u64)>, // (start, length) in samples
}

pub fn render_scraft_bytes(bytes: &[u8], size: u32) -> Option<Rgba> {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    if bytes.is_empty() || bytes.len() > MAX_SESSION {
        return None;
    }
    let v: Value = serde_json::from_slice(bytes).ok()?;
    let obj = v.as_object()?;
    // Must look like a SoundCraft session (tracks + sample_rate or tempo or mixer).
    let tracks_arr = obj.get("tracks")?.as_array()?;
    if !(obj.contains_key("sample_rate") || obj.contains_key("tempo") || obj.contains_key("mixer")) {
        return None;
    }

    let palette: [[u8; 3]; 6] = [
        [74, 158, 255],
        [66, 211, 146],
        [255, 169, 77],
        [232, 106, 146],
        [177, 130, 255],
        [86, 204, 242],
    ];

    let mut lanes = Vec::new();
    let mut max_end = 1u64;
    for (idx, tr) in tracks_arr.iter().take(12).enumerate() {
        let color = tr
            .get("color")
            .and_then(Value::as_array)
            .filter(|a| a.len() == 3)
            .and_then(|a| {
                Some([
                    a[0].as_u64()? as u8,
                    a[1].as_u64()? as u8,
                    a[2].as_u64()? as u8,
                ])
            })
            .unwrap_or(palette[idx % palette.len()]);
        let active = tr
            .get("active_playlist")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;
        let mut clips = Vec::new();
        if let Some(pl) = tr
            .get("playlists")
            .and_then(Value::as_array)
            .and_then(|pls| pls.get(active).or_else(|| pls.first()))
            .and_then(|pl| pl.get("clips"))
            .and_then(Value::as_array)
        {
            for c in pl.iter().take(128) {
                let start = c.get("start").and_then(Value::as_u64).unwrap_or(0);
                let len = c.get("length").and_then(Value::as_u64).unwrap_or(0);
                if len > 0 {
                    max_end = max_end.max(start.saturating_add(len));
                    clips.push((start, len));
                }
            }
        }
        lanes.push(TrackLane { color, clips });
    }
    Some(paint_timeline(&lanes, max_end, size))
}

pub fn render_scraft(src: &mut dyn Source, size: u32) -> Option<Rgba> {
    let len = src.size()?;
    if len == 0 || len > MAX_SESSION as u64 {
        return None;
    }
    let bytes = read_vec(src, 0, len as usize)?;
    render_scraft_bytes(&bytes, size)
}

fn paint_timeline(lanes: &[TrackLane], max_end: u64, size: u32) -> Rgba {
    let w = size.clamp(64, 512);
    let h = (w * 3 / 4).max(48);
    let mut px = vec![0u8; (w * h * 4) as usize];

    let mut fill = |x0: u32, y0: u32, x1: u32, y1: u32, c: [u8; 3]| {
        for y in y0.min(h)..y1.min(h) {
            for x in x0.min(w)..x1.min(w) {
                let o = ((y * w + x) * 4) as usize;
                px[o..o + 4].copy_from_slice(&[c[0], c[1], c[2], 255]);
            }
        }
    };

    // Dark studio canvas
    fill(0, 0, w, h, [22, 25, 34]);
    let ruler_h = (h / 9).max(8);
    let header_w = (w / 6).max(14);
    fill(0, 0, w, ruler_h, [33, 38, 50]);
    fill(0, ruler_h, header_w, h, [28, 32, 43]);
    fill(0, ruler_h, w, ruler_h + 1, [52, 59, 76]);
    fill(header_w, 0, header_w + 1, h, [52, 59, 76]);

    // Vertical timeline beat/bar grid
    let timeline_w = w.saturating_sub(header_w + 6).max(1);
    let bars = 8u32;
    for b in 1..bars {
        let gx = header_w + (timeline_w * b) / bars;
        fill(gx, ruler_h + 1, gx + 1, h, [32, 37, 49]);
        fill(gx, ruler_h.saturating_sub(4), gx + 1, ruler_h, [92, 102, 126]);
    }

    let count = lanes.len().clamp(1, 10) as u32;
    let body_h = h.saturating_sub(ruler_h + 4);
    let lane_h = (body_h / count).clamp(6, (h / 4).max(12));

    for (i, lane) in lanes.iter().take(count as usize).enumerate() {
        let y0 = ruler_h + 2 + (i as u32) * lane_h;
        let y1 = (y0 + lane_h.saturating_sub(2)).min(h);
        if y1 <= y0 + 2 {
            break;
        }
        // Subtle lane zebra & divider
        if i % 2 == 1 {
            fill(header_w + 1, y0, w, y1, [26, 30, 40]);
        }
        fill(0, y1, w, (y1 + 1).min(h), [36, 42, 56]);
        // Colored track strip in header
        let accent = lane.color;
        fill(3, y0 + 1, 7.min(header_w), y1.saturating_sub(1), accent);
        // Muted track name placeholder bar
        let bar_end = (header_w.saturating_sub(4)).max(9);
        let mid_y = (y0 + y1) / 2;
        fill(10.min(bar_end), mid_y.saturating_sub(1), bar_end, (mid_y + 1).min(y1), [76, 84, 104]);

        // Clip blocks
        let clip_bg = [
            ((u16::from(accent[0]) * 65 + 22 * 35) / 100) as u8,
            ((u16::from(accent[1]) * 65 + 25 * 35) / 100) as u8,
            ((u16::from(accent[2]) * 65 + 34 * 35) / 100) as u8,
        ];
        let wave_hi = [
            accent[0].saturating_add(55),
            accent[1].saturating_add(55),
            accent[2].saturating_add(55),
        ];
        for &(start, len) in &lane.clips {
            let cx0 = header_w + 2 + ((start as u128 * u128::from(timeline_w)) / u128::from(max_end)) as u32;
            let cw = (((len as u128 * u128::from(timeline_w)) / u128::from(max_end)) as u32).max(3);
            let cx1 = (cx0 + cw).min(w.saturating_sub(2));
            if cx1 <= cx0 {
                continue;
            }
            fill(cx0, y0 + 1, cx1, y1.saturating_sub(1), clip_bg);
            // Bright top clip header strip
            fill(cx0, y0 + 1, cx1, (y0 + 3).min(y1), accent);
            // Stylized waveform ticks inside the clip
            let cy_mid = (y0 + y1 + 2) / 2;
            let max_amp = (y1.saturating_sub(y0) / 3).max(1);
            let mut x = cx0 + 2;
            while x + 1 < cx1 {
                let hash = (x.wrapping_mul(2654435761) ^ (i as u32).wrapping_mul(40503)) >> 24;
                let amp = 1 + (hash % max_amp);
                fill(x, cy_mid.saturating_sub(amp), x + 1, (cy_mid + amp + 1).min(y1.saturating_sub(1)), wave_hi);
                x += 2;
            }
        }
    }

    Rgba {
        width: w,
        height: h,
        pixels: px,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_soundcraft_session_timeline() {
        let json = br#"{
            "name": "Demo Song",
            "sample_rate": 48000,
            "tempo": 120.0,
            "tracks": [
                {
                    "name": "Vocals",
                    "color": [240, 80, 120],
                    "active_playlist": 0,
                    "playlists": [{"clips": [{"start": 0, "length": 48000}, {"start": 60000, "length": 40000}]}]
                },
                {
                    "name": "Drums",
                    "color": [70, 180, 250],
                    "active_playlist": 0,
                    "playlists": [{"clips": [{"start": 0, "length": 100000}]}]
                }
            ]
        }"#;
        let img = render_scraft_bytes(json, 256).unwrap();
        assert_eq!((img.width, img.height), (256, 192));
        // Must contain non-background bright pixels from colored tracks/clips.
        assert!(
            img.pixels
                .as_chunks::<4>()
                .0
                .iter()
                .any(|p| p[0] > 180 && p[1] < 120)
        );
    }

    #[test]
    fn rejects_non_soundcraft_json() {
        assert!(render_scraft_bytes(br#"{"hello": 1}"#, 256).is_none());
        assert!(render_scraft_bytes(b"not json", 256).is_none());
    }
}
