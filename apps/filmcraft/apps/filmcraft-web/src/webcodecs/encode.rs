//! H.264 export through the browser's hardware `VideoEncoder`, used when the export's "Hardware
//! encoding" is Auto and the browser has one. The software encoder makes everything else.
//!
//! The browser answers through callbacks, which only run between UI frames. So
//! [`VideoEncoder::encode`] hands over the packets that have arrived so far, and
//! [`VideoEncoder::ready`] tells the export to come back later while the browser is behind.
//! Whatever goes wrong is kept and reported from `ready`: the export then starts over in software.
//!
//! JavaScript objects can't leave their thread and an encoder must be `Send`, so they live in a
//! thread-local table and the encoder holds the key.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::rc::Rc;

use filmcraft_export::{
    BitrateMode, ColorSignal, EncodedPacket, EncoderFrame, EncoderWork, ExportError, ExportSettings, FieldOrder, Format, H264Pass, H264Profile,
    HardwareEncoding, Result, Stage, VideoEncoder,
};
use filmcraft_isobmff::{AvcConfig, SampleEntry};
use filmcraft_time::FrameRate;
use serde_json::json;
use wasm_bindgen::JsCast;
use wasm_bindgen::prelude::*;
use wasm_bindgen_futures::JsFuture;

use super::{call, ctor, get, now_ms, obj};

/// What reports and logs call this encoder.
const NAME: &str = "WebCodecs";
/// Pictures the browser may have waiting before the export pauses. Asking again costs a whole UI
/// frame, so this is several pictures of work.
const MAX_QUEUE: f64 = 6.0;
/// The browser is taken for stuck after this long without a packet, and this many questions (a
/// page that was asleep gets a chance to catch up).
const STUCK_MS: f64 = 15_000.0;
const STUCK_ASKS: u32 = 30;

thread_local! {
    static AVAILABLE: Cell<bool> = const { Cell::new(false) };
    static SESSIONS: RefCell<HashMap<u64, Session>> = RefCell::new(HashMap::new());
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static ENCODED: Cell<u64> = const { Cell::new(0) };
    static FAILURES: Cell<u64> = const { Cell::new(0) };
}

/// What the callbacks have delivered.
#[derive(Default)]
struct Arrived {
    packets: Vec<EncodedPacket>,
    config: Option<AvcConfig>,
    /// Pictures sent and packets received.
    sent: u64,
    received: u64,
    last_timestamp: Option<f64>,
    flushed: bool,
    failure: Option<String>,
    /// Since when, and how often, the export has been told to wait without a packet arriving.
    waiting: Option<(f64, u32)>,
}

impl Arrived {
    fn fail(&mut self, why: impl Into<String>) {
        if self.failure.is_none() {
            let why = why.into();
            log::warn!("WebCodecs encoder: {why}");
            FAILURES.with(|c| c.set(c.get() + 1));
            self.failure = Some(why);
        }
    }
}

struct Session {
    encoder: JsValue,
    frame_ctor: js_sys::Function,
    arrived: Rc<RefCell<Arrived>>,
    flushing: bool,
    _output: Closure<dyn FnMut(JsValue, JsValue)>,
    _error: Closure<dyn FnMut(JsValue)>,
}

/// An export's settings as the browser's encoder takes them.
#[derive(Clone, Debug, PartialEq)]
struct Config {
    /// `avc1.PPCCLL`.
    codec: String,
    /// The highest `profile_idc` and `level_idc` the stream may have.
    profile: u8,
    level: u8,
    fps: f64,
    timescale: u32,
    frame_duration: u32,
    keyint: u64,
    bits_per_second: f64,
    constant: bool,
}

/// `None`: another encoder's job. `Err`: this one can't do what the settings ask, and why.
fn config(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> std::result::Result<Option<Config>, &'static str> {
    if format != Format::H264 || s.hardware_encoding != HardwareEncoding::Auto || s.signal.is_hdr() {
        return Ok(None);
    }
    if s.format.is_mxf() {
        return Err("MXF needs the software encoder");
    }
    if s.signal != ColorSignal::default() {
        return Err("this colour signal needs the software encoder");
    }
    if s.bitrate_mode == BitrateMode::Vbr2Pass || !matches!(s.h264_pass, H264Pass::Single) {
        return Err("two-pass VBR needs the software encoder");
    }
    if matches!(s.bitrate_mode, BitrateMode::Crf | BitrateMode::Cqp) {
        return Err("constant quality needs the software encoder");
    }
    if s.h264_intra_only {
        return Err("all-intra H.264 needs the software encoder");
    }
    if s.pixel_aspect.is_some_and(|(n, d)| n != d) {
        return Err("non-square pixels need the software encoder");
    }
    if s.field_order != FieldOrder::Progressive {
        return Err("interlaced output needs the software encoder");
    }
    if w == 0 || h == 0 || !w.is_multiple_of(2) || !h.is_multiple_of(2) || w > u32::from(u16::MAX) || h > u32::from(u16::MAX) {
        return Err("this frame size needs the software encoder");
    }
    let (profile, constraints) = match s.h264_profile {
        H264Profile::Baseline => (66_u8, 0xE0_u8),
        H264Profile::Main => (77, 0x40),
        H264Profile::High => (100, 0),
        H264Profile::High10 => return Err("H.264 High 10 needs the software encoder"),
    };
    let (Ok(timescale), Ok(frame_duration)) = (u32::try_from(rate.num), u32::try_from(rate.den)) else {
        return Err("this frame rate needs the software encoder");
    };
    if timescale == 0 || frame_duration == 0 {
        return Err("this frame rate needs the software encoder");
    }
    let fps = f64::from(timescale) / f64::from(frame_duration);
    let kbps = s.bitrate_kbps.max(100);
    let level = match s.h264_level {
        Some(l) => l,
        None => level_for(w, h, fps, s.max_bitrate_kbps.unwrap_or(kbps).max(kbps), profile).ok_or("no H.264 level covers this size, frame rate and bitrate")?,
    };
    Ok(Some(Config {
        codec: format!("avc1.{profile:02x}{constraints:02x}{level:02x}"),
        profile,
        level,
        fps,
        timescale,
        frame_duration,
        keyint: s.keyframe_distance.filter(|&k| k > 0).map_or_else(|| (fps * 2.0).round().max(1.0) as u64, u64::from),
        bits_per_second: f64::from(kbps) * 1000.0,
        constant: s.bitrate_mode == BitrateMode::Cbr,
    }))
}

/// The lowest level (× 10) that takes the picture size, rate and bitrate (H.264 table A-1).
fn level_for(w: u32, h: u32, fps: f64, kbps: u32, profile: u8) -> Option<u8> {
    // level, macroblocks per second, macroblocks per picture, kbit/s (High: 1.25 times as many)
    const LEVELS: [(u8, u32, u32, u32); 12] = [
        (30, 40_500, 1_620, 10_000),
        (31, 108_000, 3_600, 14_000),
        (32, 216_000, 5_120, 20_000),
        (40, 245_760, 8_192, 20_000),
        (41, 245_760, 8_192, 50_000),
        (42, 522_240, 8_704, 50_000),
        (50, 589_824, 22_080, 135_000),
        (51, 983_040, 36_864, 240_000),
        (52, 2_073_600, 36_864, 240_000),
        (60, 4_177_920, 139_264, 240_000),
        (61, 8_355_840, 139_264, 480_000),
        (62, 16_711_680, 139_264, 800_000),
    ];
    let (mw, mh) = (f64::from(w.div_ceil(16)), f64::from(h.div_ceil(16)));
    let rate = f64::from(kbps) / if profile == 100 { 1.25 } else { 1.0 };
    LEVELS
        .iter()
        .find(|&&(_, mbps, size, max)| {
            let side = (f64::from(size) * 8.0).sqrt();
            mw * mh <= f64::from(size) && mw <= side && mh <= side && mw * mh * fps <= f64::from(mbps) && rate <= f64::from(max)
        })
        .map(|l| l.0)
}

fn js_config(c: &Config, w: u32, h: u32) -> JsValue {
    obj(&[
        ("codec", c.codec.as_str().into()),
        ("width", w.into()),
        ("height", h.into()),
        ("bitrate", c.bits_per_second.into()),
        ("framerate", c.fps.into()),
        ("hardwareAcceleration", "prefer-hardware".into()),
        ("latencyMode", "quality".into()),
        ("bitrateMode", if c.constant { "constant" } else { "variable" }.into()),
        ("avc", obj(&[("format", "avc".into())])),
    ])
}

/// Ask the browser whether it encodes 1080p H.264 in hardware.
pub async fn probe() {
    let c = Config {
        codec: "avc1.640028".into(),
        profile: 100,
        level: 40,
        fps: 30.0,
        timescale: 30,
        frame_duration: 1,
        keyint: 60,
        bits_per_second: 10e6,
        constant: false,
    };
    let answer = match ctor("VideoEncoder") {
        Some(ve) => call(&ve, "isConfigSupported", &[&js_config(&c, 1920, 1080)]).and_then(|p| p.dyn_into::<js_sys::Promise>()).ok(),
        None => None,
    };
    let ok = match answer {
        Some(p) => JsFuture::from(p).await.is_ok_and(|r| get(&r, "supported").as_bool() == Some(true)),
        None => false,
    };
    AVAILABLE.with(|a| a.set(ok));
    crate::set_info("webcodecsEncoder", json!(ok));
}

/// Register the encoder (when the browser has one in hardware).
pub fn install() {
    if AVAILABLE.with(Cell::get) {
        filmcraft_export::register_encoder(factory);
    }
}

pub fn stats() -> serde_json::Value {
    json!({
        "available": AVAILABLE.with(Cell::get),
        "framesEncoded": ENCODED.with(Cell::get),
        "failures": FAILURES.with(Cell::get),
        "sessions": SESSIONS.with(|s| s.borrow().len()),
    })
}

fn factory(format: Format, w: u32, h: u32, rate: FrameRate, s: &ExportSettings) -> Option<Result<Box<dyn VideoEncoder>>> {
    let c = match config(format, w, h, rate, s) {
        Ok(Some(c)) => c,
        Ok(None) => return None,
        Err(why) => {
            log::info!("WebCodecs encoder: {why}");
            filmcraft_export::note_hw_encode_declined_by(NAME, why);
            return None;
        }
    };
    match open(&c, w, h) {
        Ok(id) => {
            log::info!("WebCodecs encoder: {w}x{h} {} at {:.0} kbit/s", c.codec, c.bits_per_second / 1000.0);
            filmcraft_export::note_hw_encode_session();
            Some(Ok(Box::new(WebEncoder { id, w, h, config: c, y: Vec::new(), u: Vec::new(), v: Vec::new() })))
        }
        Err(why) => {
            log::warn!("WebCodecs encoder: {why}");
            filmcraft_export::note_hw_encode_declined_by(NAME, &why);
            None
        }
    }
}

fn message(e: &JsValue) -> String {
    get(e, "message").as_string().filter(|m| !m.is_empty()).unwrap_or_else(|| format!("{e:?}"))
}

fn construct(f: &js_sys::Function, args: &[&JsValue]) -> std::result::Result<JsValue, String> {
    let list = js_sys::Array::new();
    for a in args {
        list.push(a);
    }
    js_sys::Reflect::construct(f, &list).map_err(|e| message(&e))
}

fn open(c: &Config, w: u32, h: u32) -> std::result::Result<u64, String> {
    let encoder_ctor = ctor("VideoEncoder").ok_or("this browser has no VideoEncoder")?;
    let frame_ctor = ctor("VideoFrame").ok_or("this browser has no VideoFrame")?;
    let arrived = Rc::new(RefCell::new(Arrived::default()));
    let (to, frame_duration, profile, level) = (arrived.clone(), c.frame_duration, c.profile, c.level);
    let output = Closure::<dyn FnMut(JsValue, JsValue)>::new(move |chunk: JsValue, meta: JsValue| {
        receive(&mut to.borrow_mut(), &chunk, &meta, frame_duration, (profile, level));
        crate::repaint();
    });
    let to = arrived.clone();
    let error = Closure::<dyn FnMut(JsValue)>::new(move |e: JsValue| {
        to.borrow_mut().fail(message(&e));
        crate::repaint();
    });
    let init = obj(&[("output", output.as_ref().clone()), ("error", error.as_ref().clone())]);
    let encoder = construct(&encoder_ctor, &[&init])?;
    call(&encoder, "configure", &[&js_config(c, w, h)]).map_err(|e| message(&e))?;
    let id = NEXT_ID.with(|n| n.replace(n.get() + 1));
    SESSIONS.with(|s| s.borrow_mut().insert(id, Session { encoder, frame_ctor, arrived, flushing: false, _output: output, _error: error }));
    Ok(id)
}

/// One encoded chunk from the browser.
fn receive(a: &mut Arrived, chunk: &JsValue, meta: &JsValue, duration: u32, (profile, level): (u8, u8)) {
    a.waiting = None;
    if a.failure.is_some() {
        return;
    }
    let description = get(&get(meta, "decoderConfig"), "description");
    if !description.is_undefined() && !description.is_null() && a.config.is_none() {
        // an ArrayBuffer, or a view of one
        let bytes = if description.is_instance_of::<js_sys::ArrayBuffer>() {
            js_sys::Uint8Array::new(&description).to_vec()
        } else {
            let part = |k| get(&description, k).as_f64().unwrap_or(0.0) as u32;
            js_sys::Uint8Array::new_with_byte_offset_and_length(&get(&description, "buffer"), part("byteOffset"), part("byteLength")).to_vec()
        };
        match AvcConfig::parse(&bytes) {
            // a player chosen for the asked profile and level must be able to play the file
            Ok(c) if c.profile > profile || c.level > level => {
                return a.fail(format!("the browser made profile {} level {} instead of {profile} level {level}", c.profile, c.level));
            }
            Ok(c) => a.config = Some(c),
            Err(e) => return a.fail(format!("the browser described its stream in a way that can't be read: {e}")),
        }
    }
    // The file stores the packets in display order: a stream with reordered pictures would need offsets.
    let timestamp = get(chunk, "timestamp").as_f64().unwrap_or(0.0);
    if a.last_timestamp.is_some_and(|last| timestamp <= last) {
        return a.fail("the browser reordered the pictures");
    }
    a.last_timestamp = Some(timestamp);
    let data = js_sys::Uint8Array::new_with_length(get(chunk, "byteLength").as_f64().unwrap_or(0.0) as u32);
    if let Err(e) = call(chunk, "copyTo", &[&data]) {
        return a.fail(message(&e));
    }
    let key = get(chunk, "type").as_string().as_deref() == Some("key");
    a.packets.push(EncodedPacket { data: data.to_vec(), key, duration, composition_offset: 0 });
    a.received += 1;
    ENCODED.with(|c| c.set(c.get() + 1));
    filmcraft_export::note_hw_encode_frame();
}

struct WebEncoder {
    id: u64,
    w: u32,
    h: u32,
    config: Config,
    y: Vec<u8>,
    u: Vec<u8>,
    v: Vec<u8>,
}

impl WebEncoder {
    /// Run `f` on this encoder's browser objects; a session that is gone gives `None`.
    fn with<R>(&self, f: impl FnOnce(&mut Session) -> R) -> Option<R> {
        SESSIONS.with(|s| s.borrow_mut().get_mut(&self.id).map(f))
    }

    fn take_packets(&self) -> Vec<EncodedPacket> {
        self.with(|s| std::mem::take(&mut s.arrived.borrow_mut().packets)).unwrap_or_default()
    }

    /// Send the converted picture to the browser.
    fn send(&self, s: &Session, index: u64) -> std::result::Result<(), String> {
        let len = |v: &Vec<u8>| u32::try_from(v.len()).map_err(|_| "the picture is too large".to_string());
        let (y, u, v) = (len(&self.y)?, len(&self.u)?, len(&self.v)?);
        let total = y.checked_add(u).and_then(|n| n.checked_add(v)).ok_or("the picture is too large")?;
        let data = js_sys::Uint8Array::new_with_length(total);
        data.subarray(0, y).copy_from(&self.y);
        data.subarray(y, y + u).copy_from(&self.u);
        data.subarray(y + u, total).copy_from(&self.v);
        let at = |i: u64| (i as f64 * 1e6 / self.config.fps).round();
        let init = obj(&[
            ("format", "I420".into()),
            ("codedWidth", self.w.into()),
            ("codedHeight", self.h.into()),
            ("timestamp", at(index).into()),
            ("duration", (at(index + 1) - at(index)).into()),
            ("colorSpace", obj(&[("primaries", "bt709".into()), ("transfer", "bt709".into()), ("matrix", "bt709".into()), ("fullRange", false.into())])),
        ]);
        let frame = construct(&s.frame_ctor, &[&data, &init])?;
        let options = obj(&[("keyFrame", index.is_multiple_of(self.config.keyint).into())]);
        let sent = call(&s.encoder, "encode", &[&frame, &options]).map_err(|e| message(&e));
        // the encoder keeps its own copy; an open frame would hold the memory until it is collected
        let _ = call(&frame, "close", &[]);
        sent.map(drop)
    }
}

/// Ask for the last packets; `flushed` is set once the browser has delivered them.
fn start_flush(s: &mut Session) {
    if std::mem::replace(&mut s.flushing, true) {
        return;
    }
    let arrived = s.arrived.clone();
    match call(&s.encoder, "flush", &[]).and_then(|p| p.dyn_into::<js_sys::Promise>()) {
        Ok(p) => wasm_bindgen_futures::spawn_local(async move {
            let done = JsFuture::from(p).await;
            let mut a = arrived.borrow_mut();
            match done {
                Ok(_) if a.received == a.sent => a.flushed = true,
                Ok(_) => {
                    let why = format!("{} of {} pictures came back", a.received, a.sent);
                    a.fail(why);
                }
                Err(e) => a.fail(message(&e)),
            }
            a.waiting = None;
            drop(a);
            crate::repaint();
        }),
        Err(e) => arrived.borrow_mut().fail(message(&e)),
    }
}

impl VideoEncoder for WebEncoder {
    fn sample_entry(&self) -> SampleEntry {
        let config = self.with(|s| s.arrived.borrow().config.clone()).flatten().unwrap_or_default();
        // `config()` refuses sizes over u16
        let mut e = SampleEntry::avc(config, self.w as u16, self.h as u16);
        // browsers leave the colour out of the stream, and a player that has to guess may take
        // BT.601 and show other colours: the file says it (`config()` takes this signal only)
        ColorSignal::default().apply_to(&mut e, false);
        e
    }

    fn timescale(&self) -> u32 {
        self.config.timescale
    }

    fn encode(&mut self, f: &EncoderFrame) -> Result<Vec<EncodedPacket>> {
        if f.width != self.w || f.height != self.h {
            return Err(ExportError::Encode(format!("the picture is {}x{}, the export {}x{}", f.width, f.height, self.w, self.h)));
        }
        if f.hdr.is_some() {
            return Err(ExportError::Unsupported("the browser's H.264 encoder takes SDR pictures only".into()));
        }
        let (w, h) = (self.w as usize, self.h as usize);
        filmcraft_export::timed(Stage::Convert, || filmcraft_export::rgba_to_yuv420_8(f.rgba, w, h, &mut self.y, &mut self.u, &mut self.v));
        self.with(|s| match self.send(s, f.index) {
            Ok(()) => s.arrived.borrow_mut().sent += 1,
            Err(why) => s.arrived.borrow_mut().fail(why),
        });
        Ok(self.take_packets())
    }

    fn flush(&mut self) -> Result<Vec<EncodedPacket>> {
        Ok(self.take_packets())
    }

    fn hardware(&self) -> Option<&'static str> {
        Some(NAME)
    }

    fn ready(&mut self, work: EncoderWork) -> Result<bool> {
        let answer = self.with(|s| {
            if work == EncoderWork::Flush {
                start_flush(s);
            }
            let queued = get(&s.encoder, "encodeQueueSize").as_f64().unwrap_or(0.0);
            let mut a = s.arrived.borrow_mut();
            let ready = match work {
                EncoderWork::Picture => queued <= MAX_QUEUE,
                EncoderWork::SampleEntry => a.config.is_some(),
                EncoderWork::Flush => a.flushed && a.config.is_some(),
            };
            // `SampleEntry` is asked in passing: the export goes on without the answer
            if !ready && work != EncoderWork::SampleEntry {
                let (since, asks) = a.waiting.map_or_else(|| (now_ms(), 1), |(t, n)| (t, n + 1));
                a.waiting = Some((since, asks));
                if asks > STUCK_ASKS && now_ms() - since > STUCK_MS {
                    a.fail(format!("no answer from the browser for {:.0} s", STUCK_MS / 1000.0));
                }
            }
            match &a.failure {
                Some(why) => Err(ExportError::Encode(why.clone())),
                None => Ok(ready),
            }
        });
        answer.unwrap_or_else(|| Err(ExportError::Encode("the browser's encoder is gone".into())))
    }
}

impl Drop for WebEncoder {
    fn drop(&mut self) {
        // taken out first: closing may run JavaScript that comes back here
        let session = SESSIONS.try_with(|s| s.try_borrow_mut().ok().and_then(|mut s| s.remove(&self.id))).ok().flatten();
        if let Some(s) = session
            && get(&s.encoder, "state").as_string().as_deref() != Some("closed")
        {
            let _ = call(&s.encoder, "close", &[]);
        }
    }
}
