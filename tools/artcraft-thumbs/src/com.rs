//! The COM side: class factory, thumbnail provider (`IThumbnailProvider` + `IInitializeWithStream`),
//! GDI text fallback painters (sheets, Word pages, slide cards), and self-registration
//! (`DllRegisterServer` / `DllUnregisterServer` in `HKCU`, zero admin prompt).
//!
//! Explorer must never be taken down by a file: every entry point catches panics and turns
//! any failure into an error HRESULT, so Explorer falls back to the file's normal icon.

use std::cell::RefCell;
use std::collections::HashSet;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::ptr::null_mut;
use std::sync::atomic::{AtomicPtr, AtomicUsize, Ordering};

use windows::Win32::Foundation::{
    CLASS_E_CLASSNOTAVAILABLE, CLASS_E_NOAGGREGATION, COLORREF, E_FAIL, E_POINTER,
    ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HINSTANCE, HMODULE, RECT, S_FALSE, S_OK,
};
use windows::Win32::Graphics::Gdi::{
    ANTIALIASED_QUALITY, BI_RGB, BITMAPINFO, BITMAPINFOHEADER, CLIP_DEFAULT_PRECIS,
    CreateCompatibleDC, CreateDIBSection, CreateFontW, DEFAULT_CHARSET, DIB_RGB_COLORS,
    DT_END_ELLIPSIS, DT_LEFT, DT_NOPREFIX, DT_RIGHT, DT_SINGLELINE, DT_VCENTER, DT_WORDBREAK,
    DeleteDC, DeleteObject, DrawTextW, FW_BOLD, FW_NORMAL, GdiFlush, HBITMAP, HGDIOBJ,
    OUT_DEFAULT_PRECIS, SelectObject, SetBkMode, SetTextColor, TRANSPARENT,
};
use windows::Win32::System::Com::{
    IClassFactory, IClassFactory_Impl, IStream, STREAM_SEEK_END, STREAM_SEEK_SET,
};
use windows::Win32::System::LibraryLoader::GetModuleFileNameW;
use windows::Win32::System::Registry::{
    HKEY, HKEY_CLASSES_ROOT, HKEY_CURRENT_USER, REG_SZ, RRF_RT_REG_SZ, RegDeleteKeyValueW,
    RegDeleteTreeW, RegGetValueW, RegSetKeyValueW,
};
use windows::Win32::System::SystemServices::DLL_PROCESS_ATTACH;
use windows::Win32::UI::Shell::PropertiesSystem::{
    IInitializeWithStream, IInitializeWithStream_Impl,
};
use windows::Win32::UI::Shell::{
    IThumbnailProvider, IThumbnailProvider_Impl, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify,
    WTS_ALPHATYPE, WTSAT_ARGB,
};
use windows_core::{BOOL, GUID, HRESULT, IUnknown, Interface, PCWSTR, Ref, implement};

use crate::TextPainter;
use crate::formats::ooxml::{DocumentPage, Sheet, SlideCard};
use crate::formats::{EXTENSIONS, Source};
use crate::image::Rgba;

/// The provider's class id (`regsvr32` and `scripts/install-thumbs.ps1` register it).
pub const CLSID: GUID = GUID::from_u128(0xDBC0383E_886F_4B5F_B407_AFEA2F1DF2E0);
const CLSID_STR: &str = "{DBC0383E-886F-4B5F-B407-AFEA2F1DF2E0}";
const THUMB_SHELLEX: &str = "{e357fccd-a995-4576-b01f-234630154e96}";
const APPROVED_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Shell Extensions\\Approved";
const THUMBS_STATE_KEY: &str = "Software\\ArtCraft\\Thumbnails";

/// This DLL's module handle, recorded in `DllMain` for `DllRegisterServer`.
static MODULE: AtomicPtr<c_void> = AtomicPtr::new(null_mut());
/// Live objects: the DLL may be unloaded when none is left.
static OBJECTS: AtomicUsize = AtomicUsize::new(0);

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain(Some(0)).collect()
}

#[implement(IThumbnailProvider, IInitializeWithStream)]
struct Provider {
    stream: RefCell<Option<IStream>>,
}

impl Provider {
    fn new() -> Self {
        OBJECTS.fetch_add(1, Ordering::SeqCst);
        Provider {
            stream: RefCell::new(None),
        }
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        OBJECTS.fetch_sub(1, Ordering::SeqCst);
    }
}

impl IInitializeWithStream_Impl for Provider_Impl {
    fn Initialize(&self, pstream: Ref<IStream>, _grfmode: u32) -> windows_core::Result<()> {
        let stream = pstream.ok()?.clone();
        *self
            .stream
            .try_borrow_mut()
            .map_err(|_| windows_core::Error::from(E_FAIL))? = Some(stream);
        Ok(())
    }
}

impl IThumbnailProvider_Impl for Provider_Impl {
    fn GetThumbnail(
        &self,
        cx: u32,
        phbmp: *mut HBITMAP,
        pdwalpha: *mut WTS_ALPHATYPE,
    ) -> windows_core::Result<()> {
        if phbmp.is_null() || pdwalpha.is_null() {
            return Err(E_POINTER.into());
        }
        let stream = self
            .stream
            .try_borrow()
            .ok()
            .and_then(|s| s.clone())
            .ok_or(windows_core::Error::from(E_FAIL))?;
        let size = cx.clamp(16, 2048);
        let img = catch_unwind(AssertUnwindSafe(|| {
            let mut painter = GdiPainter;
            crate::thumbnail(
                &mut StreamSource(&stream),
                size,
                crate::icons::badge_for,
                &mut painter,
            )
        }))
        .ok()
        .flatten()
        .ok_or(windows_core::Error::from(E_FAIL))?;
        let bmp = to_hbitmap(&img).ok_or(windows_core::Error::from(E_FAIL))?;
        // SAFETY: both pointers were checked non-null; Explorer owns the bitmap from here.
        unsafe {
            *phbmp = bmp;
            *pdwalpha = WTSAT_ARGB;
        }
        Ok(())
    }
}

/// The file Explorer passed, read through its stream.
struct StreamSource<'a>(&'a IStream);

impl Source for StreamSource<'_> {
    fn size(&mut self) -> Option<u64> {
        let mut end = 0u64;
        // SAFETY: a valid stream and an out pointer to a local.
        unsafe { self.0.Seek(0, STREAM_SEEK_END, Some(&mut end)) }.ok()?;
        Some(end)
    }

    fn read_at(&mut self, offset: u64, buf: &mut [u8]) -> Option<()> {
        // SAFETY: as above.
        unsafe {
            self.0
                .Seek(i64::try_from(offset).ok()?, STREAM_SEEK_SET, None)
        }
        .ok()?;
        let mut done = 0usize;
        while done < buf.len() {
            let rest = buf.get_mut(done..)?;
            let want = u32::try_from(rest.len()).unwrap_or(1 << 30).min(1 << 30);
            let mut n = 0u32;
            // SAFETY: `rest` has at least `want` writable bytes.
            let hr = unsafe { self.0.Read(rest.as_mut_ptr().cast(), want, Some(&mut n)) };
            if hr.is_err() || n == 0 {
                return None;
            }
            done += n as usize;
        }
        Some(())
    }
}

/// 32-bit top-down DIB header for `w`×`h`.
fn header(w: u32, h: u32) -> BITMAPINFO {
    BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w as i32,
            biHeight: -(h as i32),
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

/// A 32-bit ARGB DIB section of `img` (straight alpha, as `WTSAT_ARGB` expects).
fn to_hbitmap(img: &Rgba) -> Option<HBITMAP> {
    let bi = header(img.width, img.height);
    let mut bits: *mut c_void = null_mut();
    // SAFETY: a valid header; `bits` receives the section's memory.
    let bmp = unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    if bits.is_null() {
        // SAFETY: our bitmap.
        let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
        return None;
    }
    // SAFETY: the section holds width×height 32-bit pixels.
    let out = unsafe { std::slice::from_raw_parts_mut(bits.cast::<u8>(), img.pixels.len()) };
    for (d, s) in out
        .as_chunks_mut::<4>()
        .0
        .iter_mut()
        .zip(img.pixels.as_chunks::<4>().0.iter())
    {
        *d = [s[2], s[1], s[0], s[3]];
    }
    Some(bmp)
}

struct GdiPainter;

impl TextPainter for GdiPainter {
    fn sheet(&mut self, sheet: &Sheet, size: u32) -> Option<Rgba> {
        paint_sheet(sheet, size)
    }

    fn page(&mut self, page: &DocumentPage, size: u32) -> Option<Rgba> {
        paint_page(page, size)
    }

    fn slide(&mut self, slide: &SlideCard, size: u32) -> Option<Rgba> {
        paint_slide(slide, size)
    }
}

fn fill_bgra(px: &mut [u8], dims: (u32, u32), rect: [i32; 4], c: [u8; 3]) {
    let (w, h) = dims;
    let [x0, y0, x1, y1] = rect;
    for y in y0.max(0)..y1.min(h as i32) {
        for x in x0.max(0)..x1.min(w as i32) {
            let i = ((y as u32 * w + x as u32) * 4) as usize;
            if let Some(p) = px.get_mut(i..i + 4) {
                p.copy_from_slice(&[c[2], c[1], c[0], 255]);
            }
        }
    }
}

/// Allocates a top-down 32-bit DIB, runs `draw` with its pixel buffer and memory DC, and converts
/// the resulting opaque BGRA image to straight RGBA.
fn with_gdi_canvas(
    w: u32,
    h: u32,
    draw: impl FnOnce(&mut [u8], windows::Win32::Graphics::Gdi::HDC),
) -> Option<Rgba> {
    let bi = header(w, h);
    let mut bits: *mut c_void = null_mut();
    // SAFETY: valid header; `bits` receives the DIB section memory, freed below.
    let bmp = unsafe { CreateDIBSection(None, &bi, DIB_RGB_COLORS, &mut bits, None, 0) }.ok()?;
    let n = (w * h * 4) as usize;
    let mut out = None;
    if !bits.is_null() {
        // SAFETY: section holds w*h*4 bytes; DC holds bitmap while drawing.
        unsafe {
            let px = std::slice::from_raw_parts_mut(bits.cast::<u8>(), n);
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, HGDIOBJ(bmp.0));
            SetBkMode(dc, TRANSPARENT);
            draw(px, dc);
            let _ = GdiFlush();
            SelectObject(dc, old);
            let _ = DeleteDC(dc);
            let pixels = px
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|p| [p[2], p[1], p[0], 255])
                .collect();
            out = Some(Rgba {
                width: w,
                height: h,
                pixels,
            });
        }
    }
    // SAFETY: our bitmap, no longer selected anywhere.
    let _ = unsafe { DeleteObject(HGDIOBJ(bmp.0)) };
    out
}

unsafe fn make_font(height: i32, bold: bool) -> windows::Win32::Graphics::Gdi::HFONT {
    let face = wide("Segoe UI");
    let weight = if bold { FW_BOLD.0 } else { FW_NORMAL.0 } as i32;
    // SAFETY: valid font parameters and NUL-terminated typeface name.
    unsafe {
        CreateFontW(
            -height.max(6),
            0,
            0,
            0,
            weight,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            PCWSTR(face.as_ptr()),
        )
    }
}

/// A Word document's first page rendered cleanly on white paper.
fn paint_page(page: &DocumentPage, size: u32) -> Option<Rgba> {
    let h = size.clamp(48, 512);
    let w = (h * 3 / 4).max(36);
    with_gdi_canvas(w, h, |px, dc| {
        fill_bgra(px, (w, h), [0, 0, w as i32, h as i32], [255, 255, 255]);
        // Subtle page top accent bar
        fill_bgra(px, (w, h), [0, 0, w as i32, 3], [59, 130, 246]);
        let margin = (w / 10).max(6) as i32;
        let title_h = (h / 16).max(10) as i32;
        let body_h = (h / 24).max(8) as i32;
        let line_step = (body_h * 14 / 10).max(10);
        // SAFETY: valid memory DC.
        unsafe {
            let title_font = make_font(title_h, true);
            let body_font = make_font(body_h, false);
            let mut y = margin;
            for (idx, line) in page.lines.iter().enumerate() {
                if y + body_h >= h as i32 - margin {
                    break;
                }
                if line.is_empty() {
                    y += line_step / 2;
                    continue;
                }
                let is_heading = idx == 0;
                let font = if is_heading { title_font } else { body_font };
                let old_f = SelectObject(dc, HGDIOBJ(font.0));
                SetTextColor(dc, COLORREF(if is_heading { 0x0018_181B } else { 0x0032_3238 }));
                let mut t: Vec<u16> = line.encode_utf16().collect();
                let mut r = RECT {
                    left: margin,
                    top: y,
                    right: w as i32 - margin,
                    bottom: (y + if is_heading { title_h * 3 } else { line_step * 3 })
                        .min(h as i32 - margin),
                };
                let drawn = DrawTextW(
                    dc,
                    &mut t,
                    &mut r,
                    DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                SelectObject(dc, old_f);
                y += drawn.max(line_step) + if is_heading { 6 } else { 3 };
            }
            let _ = DeleteObject(HGDIOBJ(title_font.0));
            let _ = DeleteObject(HGDIOBJ(body_font.0));
        }
    })
}

/// A 16:9 presentation slide card rendered with title + bullet lines.
fn paint_slide(slide: &SlideCard, size: u32) -> Option<Rgba> {
    let w = size.clamp(64, 512);
    let h = (w * 9 / 16).max(36);
    with_gdi_canvas(w, h, |px, dc| {
        fill_bgra(px, (w, h), [0, 0, w as i32, h as i32], [250, 250, 252]);
        // Clean presentation header strip
        let top_bar = (h / 16).max(4) as i32;
        fill_bgra(px, (w, h), [0, 0, w as i32, top_bar], [234, 88, 12]);
        let pad_x = (w / 12).max(8) as i32;
        let title_h = (h / 7).max(11) as i32;
        let body_h = (h / 12).max(8) as i32;
        // SAFETY: valid memory DC.
        unsafe {
            let title_font = make_font(title_h, true);
            let body_font = make_font(body_h, false);
            let old_f = SelectObject(dc, HGDIOBJ(title_font.0));
            SetTextColor(dc, COLORREF(0x0018_181B));
            let mut t: Vec<u16> = slide.title.encode_utf16().collect();
            let mut r = RECT {
                left: pad_x,
                top: top_bar + (h / 10) as i32,
                right: w as i32 - pad_x,
                bottom: (h / 2) as i32,
            };
            let title_drawn = DrawTextW(
                dc,
                &mut t,
                &mut r,
                DT_LEFT | DT_WORDBREAK | DT_NOPREFIX | DT_END_ELLIPSIS,
            );
            SelectObject(dc, HGDIOBJ(body_font.0));
            SetTextColor(dc, COLORREF(0x0045_4854));
            let mut y = r.top + title_drawn.max(title_h) + (h / 18).max(4) as i32;
            let step = (body_h * 14 / 10).max(10);
            for line in &slide.lines {
                if y + body_h >= h as i32 - (h / 12) as i32 {
                    break;
                }
                let mut b: Vec<u16> = format!("• {line}").encode_utf16().collect();
                let mut br = RECT {
                    left: pad_x,
                    top: y,
                    right: w as i32 - pad_x,
                    bottom: (y + step).min(h as i32 - 4),
                };
                DrawTextW(
                    dc,
                    &mut b,
                    &mut br,
                    DT_LEFT | DT_SINGLELINE | DT_NOPREFIX | DT_END_ELLIPSIS,
                );
                y += step + 2;
            }
            SelectObject(dc, old_f);
            let _ = DeleteObject(HGDIOBJ(title_font.0));
            let _ = DeleteObject(HGDIOBJ(body_font.0));
        }
    })
}

/// A spreadsheet's top-left cells drawn as a sheet looks: column letters, row numbers, grid
/// lines and the values (numbers right-aligned), `size` pixels wide and 3/4 of that high.
fn paint_sheet(sheet: &Sheet, size: u32) -> Option<Rgba> {
    let (w, h) = (size.max(32), (size * 3 / 4).max(24));
    let row_h = (size / 16).max(8) as i32;
    let col_w = row_h * 16 / 5;
    let head_w = row_h * 8 / 5;
    let rows = ((h as i32 - row_h) / row_h + 1).max(1) as usize;
    let cols = ((w as i32 - head_w) / col_w + 1).max(1) as usize;
    with_gdi_canvas(w, h, |px, dc| {
        fill_bgra(px, (w, h), [0, 0, w as i32, h as i32], [255, 255, 255]);
        fill_bgra(px, (w, h), [0, 0, w as i32, row_h], [243, 243, 243]);
        fill_bgra(px, (w, h), [0, 0, head_w, h as i32], [243, 243, 243]);
        for c in 0..=cols as i32 {
            let x = head_w + c * col_w - 1;
            fill_bgra(px, (w, h), [x, 0, x + 1, h as i32], [218, 220, 224]);
        }
        for r in 0..=rows as i32 {
            let y = row_h + r * row_h - 1;
            fill_bgra(px, (w, h), [0, y, w as i32, y + 1], [218, 220, 224]);
        }
        // SAFETY: valid memory DC.
        unsafe {
            let font = make_font(row_h * 7 / 10, false);
            let old_font = SelectObject(dc, HGDIOBJ(font.0));
            let text = |s: &str, rect: RECT, right: bool, color: u32| {
                let mut t: Vec<u16> = s.encode_utf16().collect();
                let mut r = rect;
                SetTextColor(dc, COLORREF(color));
                let align = if right { DT_RIGHT } else { DT_LEFT };
                DrawTextW(
                    dc,
                    &mut t,
                    &mut r,
                    DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS | align,
                );
            };
            let pad = (row_h / 5).max(1);
            for c in 0..cols {
                let x = head_w + c as i32 * col_w;
                let mut r = RECT {
                    left: x,
                    top: 0,
                    right: x + col_w - 1,
                    bottom: row_h - 1,
                };
                r.left += (col_w - row_h) / 2;
                text(&column_name(c), r, false, 0x0060_6060);
            }
            for row in 0..rows {
                let y = row_h + row as i32 * row_h;
                text(
                    &(row + 1).to_string(),
                    RECT {
                        left: 0,
                        top: y,
                        right: head_w - pad - 1,
                        bottom: y + row_h - 1,
                    },
                    true,
                    0x0060_6060,
                );
                for c in 0..cols {
                    let Some(v) = sheet
                        .cells
                        .get(row)
                        .and_then(|r| r.get(c))
                        .filter(|v| !v.is_empty())
                    else {
                        continue;
                    };
                    let x = head_w + c as i32 * col_w;
                    let rect = RECT {
                        left: x + pad,
                        top: y,
                        right: x + col_w - pad - 1,
                        bottom: y + row_h - 1,
                    };
                    text(v, rect, v.parse::<f64>().is_ok(), 0x0020_2020);
                }
            }
            SelectObject(dc, old_font);
            let _ = DeleteObject(HGDIOBJ(font.0));
        }
    })
}

/// `0` → `A`, `26` → `AA`.
fn column_name(mut c: usize) -> String {
    let mut s = Vec::new();
    loop {
        s.push(b'A' + (c % 26) as u8);
        if c < 26 {
            break;
        }
        c = c / 26 - 1;
    }
    s.reverse();
    String::from_utf8_lossy(&s).into_owned()
}

// --- Self-registration (`regsvr32 /s` / `regsvr32 /u /s`, per-user HKCU) -----------------------

fn reg_get_sz(root: HKEY, subkey: &str, name: Option<&str>) -> Option<String> {
    let k = wide(subkey);
    let n = name.map(wide);
    let mut buf = vec![0u16; 512];
    let mut bytes = (buf.len() * 2) as u32;
    // SAFETY: NUL-terminated names and writable buffer.
    let status = unsafe {
        RegGetValueW(
            root,
            PCWSTR(k.as_ptr()),
            n.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if status != ERROR_SUCCESS {
        return None;
    }
    let len = buf.iter().position(|&c| c == 0).unwrap_or(0);
    Some(String::from_utf16_lossy(&buf[..len]))
}

fn reg_set_sz(subkey: &str, name: Option<&str>, value: &str) -> Result<(), HRESULT> {
    let k = wide(subkey);
    let n = name.map(wide);
    let v = wide(value);
    let bytes = u32::try_from(v.len() * 2).map_err(|_| E_FAIL)?;
    // SAFETY: NUL-terminated UTF-16 strings.
    let status = unsafe {
        RegSetKeyValueW(
            HKEY_CURRENT_USER,
            PCWSTR(k.as_ptr()),
            n.as_ref().map_or(PCWSTR::null(), |x| PCWSTR(x.as_ptr())),
            REG_SZ.0,
            Some(v.as_ptr().cast()),
            bytes,
        )
    };
    if status == ERROR_SUCCESS {
        Ok(())
    } else {
        Err(status.to_hresult())
    }
}

fn reg_delete_tree(subkey: &str) {
    let k = wide(subkey);
    // SAFETY: NUL-terminated key path.
    let res = unsafe { RegDeleteTreeW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr())) };
    let _ = res == ERROR_FILE_NOT_FOUND;
}

fn reg_delete_value(subkey: &str, name: &str) {
    let k = wide(subkey);
    let n = wide(name);
    // SAFETY: NUL-terminated strings.
    let _ = unsafe { RegDeleteKeyValueW(HKEY_CURRENT_USER, PCWSTR(k.as_ptr()), PCWSTR(n.as_ptr())) };
}

fn module_path() -> Option<String> {
    let h = HMODULE(MODULE.load(Ordering::SeqCst));
    if h.0.is_null() {
        return None;
    }
    let mut buf = vec![0u16; 32_768];
    // SAFETY: valid DLL module handle.
    let len = unsafe { GetModuleFileNameW(Some(h), &mut buf) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    String::from_utf16(&buf[..len]).ok()
}

/// Every class key under `Software\Classes` Explorer may consult for `ext`: the extension itself,
/// its `HKCR\<ext>` ProgId, and the user's chosen `UserChoice\ProgId`.
fn class_keys_for(ext: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut push = |s: String| {
        if !s.is_empty() && seen.insert(s.to_ascii_lowercase()) {
            out.push(s);
        }
    };
    push(ext.to_string());
    if let Some(prog_id) = reg_get_sz(HKEY_CLASSES_ROOT, ext, None) {
        push(prog_id);
    }
    let choice_key =
        format!("Software\\Microsoft\\Windows\\CurrentVersion\\Explorer\\FileExts\\{ext}\\UserChoice");
    if let Some(chosen) = reg_get_sz(HKEY_CURRENT_USER, &choice_key, Some("ProgId"))
        && !chosen.to_ascii_lowercase().starts_with("applications\\")
    {
        push(chosen);
    }
    out
}

fn notify_assoc_changed() {
    // SAFETY: SHCNE_ASSOCCHANGED takes no item pointers.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
}

fn register_server() -> Result<(), HRESULT> {
    let dll = module_path().ok_or(E_FAIL)?;
    let clsid_key = format!("Software\\Classes\\CLSID\\{CLSID_STR}");
    let inproc = format!("{clsid_key}\\InprocServer32");
    reg_set_sz(&clsid_key, None, "ArtCraft Thumbnails")?;
    reg_set_sz(&inproc, None, &dll)?;
    reg_set_sz(&inproc, Some("ThreadingModel"), "Apartment")?;
    reg_set_sz(APPROVED_KEY, Some(CLSID_STR), "ArtCraft Thumbnails")?;
    reg_set_sz(THUMBS_STATE_KEY, Some("Version"), env!("CARGO_PKG_VERSION"))?;
    reg_set_sz(THUMBS_STATE_KEY, Some("DllPath"), &dll)?;

    for ext in EXTENSIONS {
        for key in class_keys_for(ext) {
            let base = format!("Software\\Classes\\{key}");
            let shellex = format!("{base}\\ShellEx\\{THUMB_SHELLEX}");
            reg_set_sz(&shellex, None, CLSID_STR)?;
            // Empty TypeOverlay suppresses Explorer's secondary app-icon overlay so ONLY our
            // embedded Craft app icon badge appears in the bottom-right corner.
            reg_set_sz(&base, Some("TypeOverlay"), "")?;
        }
    }
    notify_assoc_changed();
    Ok(())
}

fn unregister_server() {
    for ext in EXTENSIONS {
        for key in class_keys_for(ext) {
            let base = format!("Software\\Classes\\{key}");
            let shellex = format!("{base}\\ShellEx\\{THUMB_SHELLEX}");
            if reg_get_sz(HKEY_CURRENT_USER, &shellex, None)
                .is_some_and(|v| v.trim().eq_ignore_ascii_case(CLSID_STR))
            {
                reg_delete_tree(&shellex);
                if reg_get_sz(HKEY_CURRENT_USER, &base, Some("TypeOverlay"))
                    .is_some_and(|v| v.is_empty())
                {
                    reg_delete_value(&base, "TypeOverlay");
                }
            }
        }
    }
    reg_delete_tree(&format!("Software\\Classes\\CLSID\\{CLSID_STR}"));
    reg_delete_value(APPROVED_KEY, CLSID_STR);
    reg_delete_tree(THUMBS_STATE_KEY);
    notify_assoc_changed();
}

#[implement(IClassFactory)]
struct Factory;

impl IClassFactory_Impl for Factory_Impl {
    fn CreateInstance(
        &self,
        punkouter: Ref<IUnknown>,
        riid: *const GUID,
        ppvobject: *mut *mut c_void,
    ) -> windows_core::Result<()> {
        if ppvobject.is_null() || riid.is_null() {
            return Err(E_POINTER.into());
        }
        // SAFETY: checked non-null.
        unsafe { *ppvobject = null_mut() };
        if !punkouter.is_null() {
            return Err(CLASS_E_NOAGGREGATION.into());
        }
        let unknown: IUnknown = Provider::new().into();
        // SAFETY: valid riid and out pointer.
        unsafe { unknown.query(riid, ppvobject) }.ok()
    }

    fn LockServer(&self, flock: BOOL) -> windows_core::Result<()> {
        if flock.as_bool() {
            OBJECTS.fetch_add(1, Ordering::SeqCst);
        } else {
            OBJECTS.fetch_sub(1, Ordering::SeqCst);
        }
        Ok(())
    }
}

/// Captures this DLL's module handle for `DllRegisterServer`.
#[unsafe(no_mangle)]
pub extern "system" fn DllMain(module: HINSTANCE, reason: u32, _reserved: *mut c_void) -> BOOL {
    if reason == DLL_PROCESS_ATTACH {
        MODULE.store(module.0, Ordering::SeqCst);
    }
    true.into()
}

/// COM entry point: the class factory for [`CLSID`].
///
/// # Safety
/// Called by COM with valid pointers.
#[unsafe(no_mangle)]
pub unsafe extern "system" fn DllGetClassObject(
    rclsid: *const GUID,
    riid: *const GUID,
    ppv: *mut *mut c_void,
) -> HRESULT {
    catch_unwind(|| {
        if rclsid.is_null() || riid.is_null() || ppv.is_null() {
            return E_POINTER;
        }
        // SAFETY: checked non-null.
        unsafe {
            *ppv = null_mut();
            if *rclsid != CLSID {
                return CLASS_E_CLASSNOTAVAILABLE;
            }
            let factory: IClassFactory = Factory.into();
            factory.query(riid, ppv)
        }
    })
    .unwrap_or(E_FAIL)
}

/// COM entry point: may the DLL be unloaded?
#[unsafe(no_mangle)]
pub extern "system" fn DllCanUnloadNow() -> HRESULT {
    if OBJECTS.load(Ordering::SeqCst) == 0 {
        S_OK
    } else {
        S_FALSE
    }
}

/// `regsvr32 /s artcraft-thumbs.dll`: registers all 13 Craft apps' extensions in HKCU (no admin).
#[unsafe(no_mangle)]
pub extern "system" fn DllRegisterServer() -> HRESULT {
    catch_unwind(|| match register_server() {
        Ok(()) => S_OK,
        Err(hr) => hr,
    })
    .unwrap_or(E_FAIL)
}

/// `regsvr32 /u /s artcraft-thumbs.dll`: removes our HKCU registration cleanly.
#[unsafe(no_mangle)]
pub extern "system" fn DllUnregisterServer() -> HRESULT {
    catch_unwind(|| {
        unregister_server();
        S_OK
    })
    .unwrap_or(E_FAIL)
}
