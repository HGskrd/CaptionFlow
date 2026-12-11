//! Native Rust/C isolated audio capture helper (`CaptionFlowAudio`).
//!
//! Links `libCaptionAudio` (SpeexDSP AEC + drift-compensated 16 kHz mono mixer)
//! and captures directly from WASAPI (Windows) or PulseAudio/PipeWire (Linux).
//! Wire contract matches `portable/audio_capture.py`:
//!   - stdout: raw 16 kHz mono f32_le PCM in 100 ms (6400-byte) blocks
//!   - diagnostic file: metrics-only JSON (no audio, transcripts, paths, or device names)

use libloading::Library;
use serde_json::{Value, json};
use std::{
    collections::{HashMap, HashSet},
    ffi::c_void,
    fs,
    io::{self, Write},
    path::{Path, PathBuf},
    process::ExitCode,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

const SAMPLE_RATE: usize = 16_000;
const FRAME_SAMPLES: usize = 160; // 10 ms at 16 kHz
const LATENCY_SECS: f64 = 0.08;
const BLOCK_FRAMES: usize = 10; // 100 ms = 1600 f32 samples = 6400 bytes

#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
struct CfAudioStats {
    frames: u64,
    missing_mic: u64,
    missing_system: u64,
    resyncs: u64,
    drift_samples: u64,
    limited_frames: u64,
    mic_rms: f32,
    system_rms: f32,
    cleaned_mic_rms: f32,
    output_peak: f32,
}

type FnCreate = unsafe extern "C" fn(f64, i32, i32) -> *mut c_void;
type FnDestroy = unsafe extern "C" fn(*mut c_void);
type FnPush = unsafe extern "C" fn(*mut c_void, i32, *const f32, i32, f64);
type FnPull = unsafe extern "C" fn(*mut c_void, f64, *mut f32);
type FnStats = unsafe extern "C" fn(*mut c_void, *mut CfAudioStats);

struct AudioMixer {
    _lib: Library,
    handle: *mut c_void,
    destroy: FnDestroy,
    push: FnPush,
    pull: FnPull,
    stats: FnStats,
}

unsafe impl Send for AudioMixer {}

impl AudioMixer {
    fn open(lib_path: &Path, origin: f64, mode: &str, echo: bool) -> Result<Self, String> {
        let mode_id = match mode {
            "microphone" => 1,
            "system" => 2,
            "mixed" => 3,
            _ => return Err(format!("Unsupported capture mode: {mode}")),
        };
        let lib = unsafe { Library::new(lib_path) }
            .map_err(|e| format!("Failed loading {}: {e}", lib_path.display()))?;
        let (create, destroy, push, pull, stats) = unsafe {
            (
                *lib.get::<FnCreate>(b"cf_audio_create\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<FnDestroy>(b"cf_audio_destroy\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<FnPush>(b"cf_audio_push\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<FnPull>(b"cf_audio_pull\0")
                    .map_err(|e| e.to_string())?,
                *lib.get::<FnStats>(b"cf_audio_stats\0")
                    .map_err(|e| e.to_string())?,
            )
        };
        let handle = unsafe { create(origin, mode_id, i32::from(echo)) };
        if handle.is_null() {
            return Err("Could not initialize CaptionAudio mixer".into());
        }
        Ok(Self {
            _lib: lib,
            handle,
            destroy,
            push,
            pull,
            stats,
        })
    }

    fn push(&mut self, source: i32, samples: &[f32], start: f64) {
        if samples.is_empty() || samples.len() >= 16_384 {
            return;
        }
        unsafe {
            (self.push)(
                self.handle,
                source,
                samples.as_ptr(),
                samples.len() as i32,
                start,
            )
        };
    }

    fn pull(&mut self, start: f64, out: &mut [f32; FRAME_SAMPLES]) {
        unsafe { (self.pull)(self.handle, start, out.as_mut_ptr()) };
    }

    fn stats(&mut self) -> CfAudioStats {
        let mut s = CfAudioStats::default();
        unsafe { (self.stats)(self.handle, &mut s) };
        s
    }
}

impl Drop for AudioMixer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.destroy)(self.handle) };
            self.handle = std::ptr::null_mut();
        }
    }
}

fn find_caption_audio_library() -> Result<PathBuf, String> {
    if let Ok(explicit) = std::env::var("CAPTIONFLOW_AUDIO_LIB")
        && !explicit.is_empty()
    {
        let p = PathBuf::from(explicit);
        if p.is_file() {
            return Ok(p);
        }
    }
    let names: &[&str] = if cfg!(target_os = "windows") {
        &["caption_audio.dll", "CaptionAudio.dll"]
    } else if cfg!(target_os = "macos") {
        &["libCaptionAudio.dylib", "caption_audio.dylib"]
    } else {
        &["caption_audio.so", "libCaptionAudio.so"]
    };
    let mut dirs = Vec::new();
    if let Ok(exe) = std::env::current_exe()
        && let Some(dir) = exe.parent()
    {
        dirs.push(dir.to_path_buf());
        dirs.push(dir.join("portable"));
        dirs.push(dir.join("../Frameworks"));
    }
    if let Ok(root) = std::env::var("CAPTIONFLOW_SOURCE_ROOT")
        && !root.is_empty()
    {
        let r = PathBuf::from(root);
        dirs.push(r.join("portable"));
        dirs.push(r);
    }
    if let Ok(cwd) = std::env::current_dir() {
        dirs.push(cwd.join("portable"));
        dirs.push(cwd.join("dist/CaptionFlow.app/Contents/Frameworks"));
    }
    for dir in dirs {
        for name in names {
            let cand = dir.join(name);
            if cand.is_file() {
                return Ok(cand);
            }
        }
    }
    Err("CaptionAudio native DSP library not found".into())
}

struct SharedCapture {
    origin: Instant,
    mixer: Mutex<AudioMixer>,
    stopped: AtomicBool,
    state: Mutex<CaptureMetrics>,
}

#[derive(Default)]
struct CaptureMetrics {
    seen: HashMap<i32, Instant>,
    ready: HashSet<i32>,
    channels: HashMap<String, u32>,
    peaks: HashMap<String, f32>,
    errors: Vec<(i32, String)>,
}

impl SharedCapture {
    fn now_secs(&self) -> f64 {
        self.origin.elapsed().as_secs_f64()
    }

    #[allow(dead_code)]
    fn record_block(&self, source: i32, samples: &[f32], channels: u32) {
        let now = self.now_secs();
        let stamp = (now - samples.len() as f64 / SAMPLE_RATE as f64).max(0.0);
        self.mixer.lock().unwrap().push(source, samples, stamp);
        let rms = if samples.is_empty() {
            0.0
        } else {
            (samples.iter().map(|&v| v * v).sum::<f32>() / samples.len() as f32).sqrt()
        };
        let mut st = self.state.lock().unwrap();
        st.seen.insert(source, Instant::now());
        st.ready.insert(source);
        st.channels.insert(source.to_string(), channels);
        let entry = st.peaks.entry(source.to_string()).or_insert(0.0);
        if rms > *entry {
            *entry = rms;
        }
    }

    #[allow(dead_code)]
    fn mark_alive(&self, source: i32, channels: u32) {
        let mut st = self.state.lock().unwrap();
        st.seen.insert(source, Instant::now());
        st.ready.insert(source);
        st.channels.insert(source.to_string(), channels);
    }

    fn fail(&self, source: i32, code: &str) {
        self.state
            .lock()
            .unwrap()
            .errors
            .push((source, code.to_owned()));
        self.stopped.store(true, Ordering::SeqCst);
    }
}

// ---- Linux: PulseAudio / PipeWire via libpulse-simple.so.0 ----

#[cfg(target_os = "linux")]
mod platform_capture {
    use super::*;
    use std::ffi::CString;

    #[repr(C)]
    struct PaSampleSpec {
        format: i32,
        rate: u32,
        channels: u8,
    }

    #[repr(C)]
    struct PaBufferAttr {
        maxlength: u32,
        tlength: u32,
        prebuf: u32,
        minreq: u32,
        fragsize: u32,
    }

    type FnPaSimpleNew = unsafe extern "C" fn(
        *const std::ffi::c_char,
        *const std::ffi::c_char,
        i32,
        *const std::ffi::c_char,
        *const std::ffi::c_char,
        *const PaSampleSpec,
        *const c_void,
        *const PaBufferAttr,
        *mut i32,
    ) -> *mut c_void;
    type FnPaSimpleRead = unsafe extern "C" fn(*mut c_void, *mut c_void, usize, *mut i32) -> i32;
    type FnPaSimpleFree = unsafe extern "C" fn(*mut c_void);

    pub fn capture_source(shared: Arc<SharedCapture>, source: i32) {
        let lib = unsafe {
            Library::new("libpulse-simple.so.0").or_else(|_| Library::new("libpulse-simple.so"))
        };
        let Ok(lib) = lib else {
            shared.fail(source, "PulseSimpleMissing");
            return;
        };
        let (pa_new, pa_read, pa_free) = unsafe {
            let Ok(a) = lib.get::<FnPaSimpleNew>(b"pa_simple_new\0") else {
                shared.fail(source, "PulseSymbolMissing");
                return;
            };
            let Ok(b) = lib.get::<FnPaSimpleRead>(b"pa_simple_read\0") else {
                shared.fail(source, "PulseSymbolMissing");
                return;
            };
            let Ok(c) = lib.get::<FnPaSimpleFree>(b"pa_simple_free\0") else {
                shared.fail(source, "PulseSymbolMissing");
                return;
            };
            (*a, *b, *c)
        };

        let app_name = CString::new("CaptionFlow").unwrap();
        let stream_name = CString::new(if source == 0 {
            "Microphone"
        } else {
            "System audio"
        })
        .unwrap();
        let dev_name = CString::new(if source == 0 {
            "@DEFAULT_SOURCE@"
        } else {
            "@DEFAULT_MONITOR@"
        })
        .unwrap();

        let spec = PaSampleSpec {
            format: 5, // PA_SAMPLE_FLOAT32LE
            rate: SAMPLE_RATE as u32,
            channels: 1,
        };
        let frag_bytes = (FRAME_SAMPLES * 2 * 4) as u32; // 20 ms
        let attr = PaBufferAttr {
            maxlength: u32::MAX,
            tlength: u32::MAX,
            prebuf: u32::MAX,
            minreq: u32::MAX,
            fragsize: frag_bytes,
        };
        let mut err: i32 = 0;
        let handle = unsafe {
            pa_new(
                std::ptr::null(),
                app_name.as_ptr(),
                2, // PA_STREAM_RECORD
                dev_name.as_ptr(),
                stream_name.as_ptr(),
                &spec,
                std::ptr::null(),
                &attr,
                &mut err,
            )
        };
        if handle.is_null() {
            shared.fail(source, "PulseOpenFailed");
            return;
        }

        let mut samples = vec![0.0f32; FRAME_SAMPLES * 2];
        while !shared.stopped.load(Ordering::Relaxed) {
            let rc = unsafe {
                pa_read(
                    handle,
                    samples.as_mut_ptr().cast(),
                    samples.len() * 4,
                    &mut err,
                )
            };
            if rc < 0 {
                shared.fail(source, "PulseReadFailed");
                break;
            }
            shared.record_block(source, &samples, 1);
        }
        unsafe { pa_free(handle) };
    }
}

// ---- Windows: Native WASAPI capture + loopback ----

#[cfg(target_os = "windows")]
mod platform_capture {
    use super::*;

    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Guid {
        data1: u32,
        data2: u16,
        data3: u16,
        data4: [u8; 8],
    }

    const CLSID_MM_DEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xBCDE0395,
        data2: 0xE52F,
        data3: 0x467C,
        data4: [0x8E, 0x3D, 0xC4, 0x57, 0x92, 0x91, 0x69, 0x2E],
    };
    const IID_IMM_DEVICE_ENUMERATOR: Guid = Guid {
        data1: 0xA95664D2,
        data2: 0x9614,
        data3: 0x4F35,
        data4: [0xA7, 0x46, 0xDE, 0x8D, 0xB6, 0x36, 0x17, 0xE6],
    };
    const IID_IAUDIO_CLIENT: Guid = Guid {
        data1: 0x1CB9AD4C,
        data2: 0xDBFA,
        data3: 0x4C32,
        data4: [0xB1, 0x78, 0xC2, 0xF5, 0x68, 0xA7, 0x03, 0xB2],
    };
    const IID_IAUDIO_CAPTURE_CLIENT: Guid = Guid {
        data1: 0xC8ADBD64,
        data2: 0xE71E,
        data3: 0x48A0,
        data4: [0xA4, 0xDE, 0x18, 0x5C, 0x39, 0x5C, 0xD3, 0x17],
    };

    #[repr(C, packed)]
    struct WaveFormatEx {
        format_tag: u16,
        channels: u16,
        samples_per_sec: u32,
        avg_bytes_per_sec: u32,
        block_align: u16,
        bits_per_sample: u16,
        cb_size: u16,
    }

    #[link(name = "ole32")]
    unsafe extern "system" {
        fn CoInitializeEx(reserved: *mut c_void, coinit: u32) -> i32;
        fn CoUninitialize();
        fn CoCreateInstance(
            rclsid: *const Guid,
            outer: *mut c_void,
            clsctx: u32,
            riid: *const Guid,
            ppv: *mut *mut c_void,
        ) -> i32;
    }

    unsafe fn vtable(obj: *mut c_void) -> *const *const c_void {
        unsafe { *(obj as *const *const *const c_void) }
    }

    unsafe fn release(obj: *mut c_void) {
        if !obj.is_null() {
            let f: unsafe extern "system" fn(*mut c_void) -> u32 =
                unsafe { std::mem::transmute(*vtable(obj).add(2)) };
            unsafe { f(obj) };
        }
    }

    pub fn capture_source(shared: Arc<SharedCapture>, source: i32) {
        unsafe {
            let hr = CoInitializeEx(std::ptr::null_mut(), 0);
            if hr != 0 && hr != 1 {
                shared.fail(source, "ComInitFailed");
                return;
            }
            let result = capture_wasapi(&shared, source);
            CoUninitialize();
            if let Err(code) = result {
                shared.fail(source, code);
            }
        }
    }

    unsafe fn capture_wasapi(shared: &SharedCapture, source: i32) -> Result<(), &'static str> {
        let mut enumerator: *mut c_void = std::ptr::null_mut();
        let hr = unsafe {
            CoCreateInstance(
                &CLSID_MM_DEVICE_ENUMERATOR,
                std::ptr::null_mut(),
                23, // CLSCTX_ALL
                &IID_IMM_DEVICE_ENUMERATOR,
                &mut enumerator,
            )
        };
        if hr < 0 || enumerator.is_null() {
            return Err("WasapiEnumeratorFailed");
        }

        let mut device: *mut c_void = std::ptr::null_mut();
        let get_default: unsafe extern "system" fn(*mut c_void, u32, u32, *mut *mut c_void) -> i32 =
            unsafe { std::mem::transmute(*vtable(enumerator).add(4)) };
        let data_flow = if source == 0 { 1 } else { 0 }; // 1 = eCapture, 0 = eRender (loopback)
        let hr = unsafe { get_default(enumerator, data_flow, 0, &mut device) };
        unsafe { release(enumerator) };
        if hr < 0 || device.is_null() {
            return Err("WasapiEndpointUnavailable");
        }

        let mut client: *mut c_void = std::ptr::null_mut();
        let activate: unsafe extern "system" fn(
            *mut c_void,
            *const Guid,
            u32,
            *mut c_void,
            *mut *mut c_void,
        ) -> i32 = unsafe { std::mem::transmute(*vtable(device).add(3)) };
        let hr = unsafe {
            activate(
                device,
                &IID_IAUDIO_CLIENT,
                23,
                std::ptr::null_mut(),
                &mut client,
            )
        };
        unsafe { release(device) };
        if hr < 0 || client.is_null() {
            return Err("WasapiActivateFailed");
        }

        let format = WaveFormatEx {
            format_tag: 3, // WAVE_FORMAT_IEEE_FLOAT
            channels: 1,
            samples_per_sec: SAMPLE_RATE as u32,
            avg_bytes_per_sec: (SAMPLE_RATE * 4) as u32,
            block_align: 4,
            bits_per_sample: 32,
            cb_size: 0,
        };
        // AUTOCONVERTPCM | SRC_DEFAULT_QUALITY (+ LOOPBACK for render capture)
        let mut flags: u32 = 0x8000_0000 | 0x0800_0000;
        if source == 1 {
            flags |= 0x0002_0000;
        }
        let initialize: unsafe extern "system" fn(
            *mut c_void,
            u32,
            u32,
            i64,
            i64,
            *const WaveFormatEx,
            *const Guid,
        ) -> i32 = unsafe { std::mem::transmute(*vtable(client).add(3)) };
        let hr = unsafe { initialize(client, 0, flags, 1_000_000, 0, &format, std::ptr::null()) };
        if hr < 0 {
            unsafe { release(client) };
            return Err("WasapiInitializeFailed");
        }

        let mut capture: *mut c_void = std::ptr::null_mut();
        let get_service: unsafe extern "system" fn(
            *mut c_void,
            *const Guid,
            *mut *mut c_void,
        ) -> i32 = unsafe { std::mem::transmute(*vtable(client).add(14)) };
        let hr = unsafe { get_service(client, &IID_IAUDIO_CAPTURE_CLIENT, &mut capture) };
        if hr < 0 || capture.is_null() {
            unsafe { release(client) };
            return Err("WasapiCaptureServiceFailed");
        }

        let start_fn: unsafe extern "system" fn(*mut c_void) -> i32 =
            unsafe { std::mem::transmute(*vtable(client).add(10)) };
        let stop_fn: unsafe extern "system" fn(*mut c_void) -> i32 =
            unsafe { std::mem::transmute(*vtable(client).add(11)) };
        let get_next_packet: unsafe extern "system" fn(*mut c_void, *mut u32) -> i32 =
            unsafe { std::mem::transmute(*vtable(capture).add(5)) };
        let get_buffer: unsafe extern "system" fn(
            *mut c_void,
            *mut *const u8,
            *mut u32,
            *mut u32,
            *mut u64,
            *mut u64,
        ) -> i32 = unsafe { std::mem::transmute(*vtable(capture).add(3)) };
        let release_buffer: unsafe extern "system" fn(*mut c_void, u32) -> i32 =
            unsafe { std::mem::transmute(*vtable(capture).add(4)) };

        if unsafe { start_fn(client) } < 0 {
            unsafe {
                release(capture);
                release(client);
            }
            return Err("WasapiStartFailed");
        }

        let mut scratch = Vec::with_capacity(FRAME_SAMPLES * 4);
        while !shared.stopped.load(Ordering::Relaxed) {
            let mut packet_frames: u32 = 0;
            if unsafe { get_next_packet(capture, &mut packet_frames) } < 0 {
                unsafe {
                    stop_fn(client);
                    release(capture);
                    release(client);
                }
                return Err("WasapiPacketError");
            }
            if packet_frames == 0 {
                // Loopback outputs no packets during silence; keep watchdog alive.
                shared.mark_alive(source, 1);
                thread::sleep(Duration::from_millis(5));
                continue;
            }
            while packet_frames > 0 && !shared.stopped.load(Ordering::Relaxed) {
                let mut data_ptr: *const u8 = std::ptr::null();
                let mut num_frames: u32 = 0;
                let mut buf_flags: u32 = 0;
                let hr = unsafe {
                    get_buffer(
                        capture,
                        &mut data_ptr,
                        &mut num_frames,
                        &mut buf_flags,
                        std::ptr::null_mut(),
                        std::ptr::null_mut(),
                    )
                };
                if hr < 0 {
                    unsafe {
                        stop_fn(client);
                        release(capture);
                        release(client);
                    }
                    return Err("WasapiGetBufferError");
                }
                if num_frames > 0 {
                    scratch.clear();
                    if (buf_flags & 0x2) != 0 || data_ptr.is_null() {
                        scratch.resize(num_frames as usize, 0.0);
                    } else {
                        let slice = unsafe {
                            std::slice::from_raw_parts(data_ptr as *const f32, num_frames as usize)
                        };
                        scratch.extend_from_slice(slice);
                    }
                    shared.record_block(source, &scratch, 1);
                }
                let _ = unsafe { release_buffer(capture, num_frames) };
                packet_frames = 0;
                if unsafe { get_next_packet(capture, &mut packet_frames) } < 0 {
                    break;
                }
            }
        }

        unsafe {
            stop_fn(client);
            release(capture);
            release(client);
        }
        Ok(())
    }
}

#[cfg(not(any(target_os = "linux", target_os = "windows")))]
mod platform_capture {
    use super::*;

    pub fn capture_source(shared: Arc<SharedCapture>, source: i32) {
        shared.fail(source, "UnsupportedPlatform");
    }
}

fn save_report(
    (diagnostic, mode, echo): (&Path, &str, bool),
    status: &str,
    code: Option<&str>,
    elapsed: f64,
    dsp_seconds: f64,
    stats: CfAudioStats,
    metrics: &CaptureMetrics,
) {
    let ages: HashMap<String, f64> = metrics
        .seen
        .iter()
        .map(|(k, t)| {
            (
                k.to_string(),
                (t.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
            )
        })
        .collect();
    let report = json!({
        "schema": 1,
        "mode": mode,
        "echo_cancellation": echo && mode == "mixed",
        "sample_rate": SAMPLE_RATE,
        "inference_streams": 1,
        "alignment": "arrival-estimated with drift correction",
        "buffer_seconds": LATENCY_SECS,
        "status": status,
        "failure_code": code,
        "elapsed_seconds": elapsed,
        "dsp_seconds": dsp_seconds,
        "frames": stats.frames,
        "missing_mic": stats.missing_mic,
        "missing_system": stats.missing_system,
        "resyncs": stats.resyncs,
        "drift_samples": stats.drift_samples,
        "limited_frames": stats.limited_frames,
        "mic_rms": stats.mic_rms,
        "system_rms": stats.system_rms,
        "cleaned_mic_rms": stats.cleaned_mic_rms,
        "output_peak": stats.output_peak,
        "source_channels": metrics.channels,
        "source_peak_rms": metrics.peaks,
        "source_last_callback_age": ages,
    });
    if let Some(parent) = diagnostic.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = diagnostic.with_extension("tmp");
    if let Ok(text) = serde_json::to_string_pretty(&report)
        && fs::write(&tmp, text).is_ok()
    {
        let _ = fs::rename(&tmp, diagnostic);
    }
}

fn run(mode: &str, diagnostic: &Path, echo: bool) -> Result<(), String> {
    let lib_path = find_caption_audio_library()?;
    let origin = Instant::now();
    let mixer = AudioMixer::open(&lib_path, 0.25, mode, echo)?;
    let sources: Vec<i32> = match mode {
        "microphone" => vec![0],
        "system" => vec![1],
        "mixed" => vec![0, 1],
        _ => return Err(format!("Unsupported mode: {mode}")),
    };

    let shared = Arc::new(SharedCapture {
        origin,
        mixer: Mutex::new(mixer),
        stopped: AtomicBool::new(false),
        state: Mutex::new(CaptureMetrics::default()),
    });

    {
        let st = shared.state.lock().unwrap();
        let stats = shared.mixer.lock().unwrap().stats();
        save_report(
            (diagnostic, mode, echo),
            "starting",
            None,
            0.0,
            0.0,
            stats,
            &st,
        );
    }

    let mut threads = Vec::new();
    for &src in &sources {
        let bg = Arc::clone(&shared);
        threads.push(thread::spawn(move || {
            platform_capture::capture_source(bg, src);
        }));
    }

    let mut next_frame: Option<f64> = None;
    let mut pending = Vec::<u8>::with_capacity(BLOCK_FRAMES * FRAME_SAMPLES * 4);
    let mut frame_buf = [0.0f32; FRAME_SAMPLES];
    let mut last_save = Instant::now();
    let mut dsp_seconds = 0.0;
    let mut stdout = io::stdout().lock();

    let loop_result: Result<(), String> = (|| {
        while !shared.stopped.load(Ordering::Relaxed) {
            let now = shared.now_secs();
            let (max_age, all_ready) = {
                let st = shared.state.lock().unwrap();
                let all_ready = st.ready.len() == sources.len();
                let max_age = sources
                    .iter()
                    .map(|s| {
                        st.seen
                            .get(s)
                            .map(|t| t.elapsed().as_secs_f64())
                            .unwrap_or(now)
                    })
                    .fold(0.0_f64, f64::max);
                (max_age, all_ready)
            };
            if max_age > if all_ready { 3.0 } else { 10.0 } {
                return Err("capture_callback_stalled".into());
            }
            if !all_ready {
                thread::sleep(Duration::from_millis(10));
                continue;
            }
            let current = *next_frame.get_or_insert(now);
            let wait = current + LATENCY_SECS - now;
            if wait > 0.0 {
                thread::sleep(Duration::from_secs_f64(wait.min(0.02)));
                continue;
            }
            if -wait > 0.5 {
                return Err("capture_processing_backlog".into());
            }
            let t0 = Instant::now();
            shared.mixer.lock().unwrap().pull(current, &mut frame_buf);
            dsp_seconds += t0.elapsed().as_secs_f64();
            next_frame = Some(current + FRAME_SAMPLES as f64 / SAMPLE_RATE as f64);
            for sample in frame_buf {
                pending.extend_from_slice(&sample.to_le_bytes());
            }
            if pending.len() >= BLOCK_FRAMES * FRAME_SAMPLES * 4 {
                if stdout.write_all(&pending).is_err() || stdout.flush().is_err() {
                    break;
                }
                pending.clear();
            }
            if last_save.elapsed() >= Duration::from_secs(2) {
                let st = shared.state.lock().unwrap();
                let stats = shared.mixer.lock().unwrap().stats();
                save_report(
                    (diagnostic, mode, echo),
                    "capturing",
                    None,
                    shared.now_secs(),
                    dsp_seconds,
                    stats,
                    &st,
                );
                last_save = Instant::now();
            }
        }
        let errors = shared.state.lock().unwrap().errors.clone();
        if let Some((src, code)) = errors.first() {
            return Err(format!("capture_device_error_{src}_{code}"));
        }
        Ok(())
    })();

    shared.stopped.store(true, Ordering::SeqCst);
    for t in threads {
        let _ = t.join();
    }

    let st = shared.state.lock().unwrap();
    let stats = shared.mixer.lock().unwrap().stats();
    match &loop_result {
        Ok(()) => save_report(
            (diagnostic, mode, echo),
            "stopped",
            None,
            shared.now_secs(),
            dsp_seconds,
            stats,
            &st,
        ),
        Err(code) => save_report(
            (diagnostic, mode, echo),
            "failed",
            Some(code),
            shared.now_secs(),
            dsp_seconds,
            stats,
            &st,
        ),
    }
    loop_result
}

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let mut mode = String::new();
    let mut diagnostic = PathBuf::new();
    let mut echo = true;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--mode" if i + 1 < args.len() => {
                mode = args[i + 1].clone();
                i += 2;
            }
            "--diagnostic" if i + 1 < args.len() => {
                diagnostic = PathBuf::from(&args[i + 1]);
                i += 2;
            }
            "--no-echo" => {
                echo = false;
                i += 1;
            }
            _ => i += 1,
        }
    }
    if mode.is_empty() || diagnostic.as_os_str().is_empty() {
        eprintln!(
            "Usage: CaptionFlowAudio --mode <microphone|system|mixed> --diagnostic <path> [--no-echo]"
        );
        return ExitCode::FAILURE;
    }
    match run(&mode, &diagnostic, echo) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            if !diagnostic.exists() {
                if let Some(parent) = diagnostic.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let fallback: Value = json!({
                    "schema": 1,
                    "status": "failed",
                    "failure_code": err,
                    "phase": "capture_startup",
                    "inference_streams": 1,
                });
                let _ = fs::write(&diagnostic, fallback.to_string());
            }
            eprintln!("CaptionFlowAudio: {err}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mixer_ffi_pushes_and_pulls_10ms_frames_when_caption_audio_is_present() {
        let Ok(lib_path) = find_caption_audio_library() else {
            // Skip gracefully if libCaptionAudio hasn't been built yet (e.g. clean cargo test).
            return;
        };
        let mut mixer = AudioMixer::open(&lib_path, 0.0, "microphone", false).unwrap();
        let tone = vec![0.25f32; FRAME_SAMPLES * 4];
        mixer.push(0, &tone, 0.0);
        let mut out = [0.0f32; FRAME_SAMPLES];
        mixer.pull(0.0, &mut out);
        let stats = mixer.stats();
        assert_eq!(stats.frames, 1);
    }
}
