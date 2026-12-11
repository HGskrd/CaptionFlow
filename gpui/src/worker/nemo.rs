//! Native C ABI bindings to pinned `NeMo-Speech.cpp` 0.3.0 (ASR + Sortformer diarization).
//!
//! ABI definitions: `include/nemo_speech/asr.h` and `include/nemo_speech/diar.h`.
//! Models stay resident in memory, streams keep encoder/decoder state across chunks,
//! and audio never touches disk.

use libloading::Library;
use std::{
    collections::{HashMap, VecDeque},
    ffi::{CStr, CString, c_char, c_int, c_void},
    path::{Path, PathBuf},
    ptr,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, SyncSender, TrySendError},
    },
    thread::{self, JoinHandle},
    time::Duration,
};

pub const EXPECTED_NEMO_VERSION: &str = "nemo-speech-asr 0.3.0";

// ---- ASR C ABI structs (append-only, size-prefixed; matches asr.h 0.3.0) ----

#[repr(C)]
struct NemoAsrBackendConfig {
    size: usize,
    gpu: i32,
}

#[repr(C)]
struct NemoAsrModelConfig {
    size: usize,
    path: *const c_char,
    name: *const c_char,
}

#[repr(C)]
struct NemoAsrStreamingConfig {
    size: usize,
    chunk_size: f32,
    ctc_left_padding: f32,
    ctc_right_padding: f32,
    rnnt_right_context: i32,
}

#[repr(C)]
struct NemoAsrEndpointingConfig {
    size: usize,
    enable: bool,
    vad_based: bool,
    stop_history_eou_ms: i32,
}

#[repr(C)]
struct NemoAsrRecognizerConfig {
    size: usize,
    backend: *const NemoAsrBackendConfig,
    model: *const NemoAsrModelConfig,
    streaming: *const NemoAsrStreamingConfig,
    decoder: *const c_void,
    vad: *const c_void,
    endpointing: *const NemoAsrEndpointingConfig,
    postproc: *const c_void,
    diar: *const c_void,
    batching: *const c_void,
    salm: *const c_void,
}

#[repr(C)]
struct NemoAsrRecognitionOptions {
    size: usize,
    request_id: *const c_char,
    language_code: *const c_char,
    interim_results: bool,
    enable_word_time_offsets: bool,
    enable_automatic_punctuation: bool,
    verbatim_transcripts: bool,
    profanity_filter: bool,
    stop_history_eou_ms: i32,
    speech_contexts: *const c_void,
    speech_context_count: usize,
    max_alternatives: i32,
    enable_speaker_diarization: bool,
    max_speaker_count: i32,
}

// ---- Diarization C ABI structs (matches diar.h 0.3.0) ----

#[repr(C)]
struct NemoDiarModelConfig {
    size: usize,
    model_path: *const c_char,
    gpu: i32,
    preset: *const c_char,
    chunk_frames: i32,
    right_context_frames: i32,
    left_context_frames: i32,
    fifo_frames: i32,
    spkcache_frames: i32,
    update_period_frames: i32,
}

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct NemoDiarSegment {
    start_time: f64,
    end_time: f64,
    speaker: i32,
}

// ---- Resolved C function tables ----

type FnVersion = unsafe extern "C" fn() -> *const c_char;
type FnLastError = unsafe extern "C" fn() -> *const c_char;
type FnAsrCreate = unsafe extern "C" fn(*const NemoAsrRecognizerConfig, *mut *mut c_void) -> c_int;
type FnAsrDestroy = unsafe extern "C" fn(*mut c_void);
type FnOptionsDefault = unsafe extern "C" fn() -> NemoAsrRecognitionOptions;
type FnStreamingRecognize =
    unsafe extern "C" fn(*mut c_void, *const NemoAsrRecognitionOptions, *mut *mut c_void) -> c_int;
type FnStreamPushF32 = unsafe extern "C" fn(*mut c_void, *const f32, usize, i32) -> c_int;
type FnStreamNext = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int;
type FnStreamFinish = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnStreamClose = unsafe extern "C" fn(*mut c_void);
type FnResultIsFinal = unsafe extern "C" fn(*const c_void) -> bool;
type FnResultAudioProcessed = unsafe extern "C" fn(*const c_void) -> f32;
type FnResultAltCount = unsafe extern "C" fn(*const c_void) -> usize;
type FnResultTranscript = unsafe extern "C" fn(*const c_void, usize) -> *const c_char;
type FnResultDestroy = unsafe extern "C" fn(*mut c_void);

struct AsrApi {
    version: FnVersion,
    last_error: FnLastError,
    create: FnAsrCreate,
    destroy: FnAsrDestroy,
    recognition_options_default: FnOptionsDefault,
    streaming_recognize: FnStreamingRecognize,
    stream_push_f32: FnStreamPushF32,
    stream_next: FnStreamNext,
    stream_finish: FnStreamFinish,
    stream_close: FnStreamClose,
    result_is_final: FnResultIsFinal,
    result_audio_processed: FnResultAudioProcessed,
    result_alternative_count: FnResultAltCount,
    result_transcript: FnResultTranscript,
    result_destroy: FnResultDestroy,
}

type FnDiarCreate = unsafe extern "C" fn(*const NemoDiarModelConfig, *mut *mut c_void) -> c_int;
type FnDiarDestroy = unsafe extern "C" fn(*mut c_void);
type FnDiarStreamOpen = unsafe extern "C" fn(*mut c_void, *mut *mut c_void) -> c_int;
type FnDiarStreamPushF32 = unsafe extern "C" fn(*mut c_void, *const f32, usize, i32) -> c_int;
type FnDiarStreamFinish = unsafe extern "C" fn(*mut c_void) -> c_int;
type FnDiarStreamClose = unsafe extern "C" fn(*mut c_void);
type FnDiarSegments = unsafe extern "C" fn(
    *const c_void,
    *const c_void,
    *mut NemoDiarSegment,
    usize,
    *mut usize,
) -> c_int;

struct DiarApi {
    last_error: FnLastError,
    create: FnDiarCreate,
    destroy: FnDiarDestroy,
    stream_open: FnDiarStreamOpen,
    stream_push_f32: FnDiarStreamPushF32,
    stream_finish: FnDiarStreamFinish,
    stream_close: FnDiarStreamClose,
    segments: FnDiarSegments,
}

unsafe fn load_sym<T: Copy>(lib: &Library, name: &[u8]) -> Result<T, String> {
    unsafe {
        lib.get::<T>(name)
            .map(|sym| *sym)
            .map_err(|e| format!("Missing NeMo symbol {}: {e}", String::from_utf8_lossy(name)))
    }
}

impl AsrApi {
    fn load(lib: &Library) -> Result<Self, String> {
        unsafe {
            Ok(Self {
                version: load_sym(lib, b"nemo_speech_asr_version\0")?,
                last_error: load_sym(lib, b"nemo_speech_asr_last_error\0")?,
                create: load_sym(lib, b"nemo_speech_asr_create\0")?,
                destroy: load_sym(lib, b"nemo_speech_asr_destroy\0")?,
                recognition_options_default: load_sym(
                    lib,
                    b"nemo_speech_asr_recognition_options_default\0",
                )?,
                streaming_recognize: load_sym(lib, b"nemo_speech_asr_streaming_recognize\0")?,
                stream_push_f32: load_sym(lib, b"nemo_speech_asr_stream_push_f32\0")?,
                stream_next: load_sym(lib, b"nemo_speech_asr_stream_next\0")?,
                stream_finish: load_sym(lib, b"nemo_speech_asr_stream_finish\0")?,
                stream_close: load_sym(lib, b"nemo_speech_asr_stream_close\0")?,
                result_is_final: load_sym(lib, b"nemo_speech_asr_result_is_final\0")?,
                result_audio_processed: load_sym(lib, b"nemo_speech_asr_result_audio_processed\0")?,
                result_alternative_count: load_sym(
                    lib,
                    b"nemo_speech_asr_result_alternative_count\0",
                )?,
                result_transcript: load_sym(lib, b"nemo_speech_asr_result_transcript\0")?,
                result_destroy: load_sym(lib, b"nemo_speech_asr_result_destroy\0")?,
            })
        }
    }

    fn check(&self, status: c_int) -> Result<(), String> {
        if status == 0 {
            return Ok(());
        }
        let ptr = unsafe { (self.last_error)() };
        if !ptr.is_null() {
            let msg = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            if !msg.is_empty() {
                return Err(msg);
            }
        }
        Err(format!("NeMo error {status}"))
    }
}

impl DiarApi {
    fn load(lib: &Library) -> Result<Self, String> {
        unsafe {
            Ok(Self {
                last_error: load_sym(lib, b"nemo_speech_asr_last_error\0")?,
                create: load_sym(lib, b"nemo_speech_diar_create\0")?,
                destroy: load_sym(lib, b"nemo_speech_diar_destroy\0")?,
                stream_open: load_sym(lib, b"nemo_speech_diar_stream_open\0")?,
                stream_push_f32: load_sym(lib, b"nemo_speech_diar_stream_push_f32\0")?,
                stream_finish: load_sym(lib, b"nemo_speech_diar_stream_finish\0")?,
                stream_close: load_sym(lib, b"nemo_speech_diar_stream_close\0")?,
                segments: load_sym(lib, b"nemo_speech_diar_segments\0")?,
            })
        }
    }

    fn check(&self, status: c_int) -> Result<(), String> {
        if status == 0 {
            return Ok(());
        }
        let ptr = unsafe { (self.last_error)() };
        if !ptr.is_null() {
            let msg = unsafe { CStr::from_ptr(ptr) }
                .to_string_lossy()
                .into_owned();
            if !msg.is_empty() {
                return Err(msg);
            }
        }
        Err(format!("Diarization runtime failed ({status})"))
    }
}

fn find_asr_library(sdk_path: &Path) -> Result<PathBuf, String> {
    let root = sdk_path
        .canonicalize()
        .map_err(|_| format!("NeMo SDK directory not found: {}", sdk_path.display()))?;
    let mut matches = Vec::new();
    #[cfg(target_os = "windows")]
    let dirs = [root.join("bin"), root.join("lib")];
    #[cfg(not(target_os = "windows"))]
    let dirs = [root.join("lib")];

    for dir in dirs {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if !path.is_file() {
                continue;
            }
            let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            #[cfg(target_os = "macos")]
            let ok = name.starts_with("libnemo_speech_asr_c") && name.ends_with(".dylib");
            #[cfg(target_os = "windows")]
            let ok = name.contains("asr_c") && name.ends_with(".dll");
            #[cfg(all(not(target_os = "macos"), not(target_os = "windows")))]
            let ok = name.starts_with("libnemo_speech_asr_c.so");
            if ok {
                matches.push(path);
            }
        }
    }
    matches.sort();
    matches
        .into_iter()
        .next()
        .ok_or_else(|| "NeMo ASR library is missing. Run portable setup first.".into())
}

fn load_nemo_library(sdk_path: &Path) -> Result<Library, String> {
    let lib_path = find_asr_library(sdk_path)?;
    #[cfg(target_os = "windows")]
    {
        // Ensure sibling DLLs in `<sdk>/bin` and `<sdk>/lib` resolve cleanly.
        if let Ok(root) = sdk_path.canonicalize() {
            let current = std::env::var_os("PATH").unwrap_or_default();
            let mut paths: Vec<PathBuf> = [root.join("bin"), root.join("lib")]
                .into_iter()
                .filter(|d| d.is_dir())
                .collect();
            paths.extend(std::env::split_paths(&current));
            if let Ok(joined) = std::env::join_paths(paths) {
                // SAFETY: called during single-threaded worker startup before spawning threads.
                unsafe { std::env::set_var("PATH", joined) };
            }
        }
    }
    unsafe { Library::new(&lib_path) }
        .map_err(|e| format!("Failed to load NeMo library {}: {e}", lib_path.display()))
}

#[derive(Debug, Clone)]
pub struct AsrResult {
    pub text: String,
    pub is_final: bool,
    pub audio_processed_seconds: f64,
}

pub struct NemoRecognizer {
    lib: Arc<Library>,
    api: AsrApi,
    handle: *mut c_void,
    pub version: String,
}

// The NeMo recognizer handle is thread-safe per asr.h; streams are driven single-threaded.
unsafe impl Send for NemoRecognizer {}
unsafe impl Sync for NemoRecognizer {}

impl NemoRecognizer {
    pub fn new(
        sdk_path: &Path,
        model_path: &Path,
        gpu: i32,
        right_context: i32,
    ) -> Result<Arc<Self>, String> {
        if !matches!(right_context, 0 | 3 | 6 | 13) {
            return Err("Nemotron right context must be 0, 3, 6 or 13.".into());
        }
        let lib = Arc::new(load_nemo_library(sdk_path)?);
        let api = AsrApi::load(&lib)?;

        let version_ptr = unsafe { (api.version)() };
        let version = if version_ptr.is_null() {
            String::new()
        } else {
            unsafe { CStr::from_ptr(version_ptr) }
                .to_string_lossy()
                .into_owned()
        };
        if version != EXPECTED_NEMO_VERSION {
            return Err(format!(
                "Unsupported NeMo C ABI {version}; install pinned 0.3.0"
            ));
        }

        let resolved_model = model_path
            .canonicalize()
            .map_err(|_| format!("Speech model file not found: {}", model_path.display()))?;
        let model_c = CString::new(resolved_model.to_string_lossy().as_bytes())
            .map_err(|_| "Speech model path contains an interior NUL byte.".to_owned())?;

        let backend = NemoAsrBackendConfig {
            size: std::mem::size_of::<NemoAsrBackendConfig>(),
            gpu,
        };
        let model = NemoAsrModelConfig {
            size: std::mem::size_of::<NemoAsrModelConfig>(),
            path: model_c.as_ptr(),
            name: ptr::null(),
        };
        let streaming = NemoAsrStreamingConfig {
            size: std::mem::size_of::<NemoAsrStreamingConfig>(),
            chunk_size: 0.16,
            ctc_left_padding: 0.0,
            ctc_right_padding: 0.0,
            rnnt_right_context: right_context,
        };
        let endpointing = NemoAsrEndpointingConfig {
            size: std::mem::size_of::<NemoAsrEndpointingConfig>(),
            enable: false,
            vad_based: false,
            stop_history_eou_ms: 0,
        };
        let config = NemoAsrRecognizerConfig {
            size: std::mem::size_of::<NemoAsrRecognizerConfig>(),
            backend: &backend,
            model: &model,
            streaming: &streaming,
            decoder: ptr::null(),
            vad: ptr::null(),
            endpointing: &endpointing,
            postproc: ptr::null(),
            diar: ptr::null(),
            batching: ptr::null(),
            salm: ptr::null(),
        };

        let mut handle: *mut c_void = ptr::null_mut();
        api.check(unsafe { (api.create)(&config, &mut handle) })?;
        if handle.is_null() {
            return Err("NeMo recognizer creation returned a null handle.".into());
        }

        Ok(Arc::new(Self {
            lib,
            api,
            handle,
            version,
        }))
    }

    pub fn library(&self) -> Arc<Library> {
        Arc::clone(&self.lib)
    }

    pub fn open_stream(self: &Arc<Self>, language: &str) -> Result<NemoStream, String> {
        let mut options = unsafe { (self.api.recognition_options_default)() };
        if options.size != std::mem::size_of::<NemoAsrRecognitionOptions>() {
            return Err(format!(
                "NeMo recognition options size mismatch: library={} rust={}",
                options.size,
                std::mem::size_of::<NemoAsrRecognitionOptions>()
            ));
        }
        let lang_str = if language == "auto" { "" } else { language };
        let lang_c = CString::new(lang_str)
            .map_err(|_| "Language code contains an interior NUL byte.".to_owned())?;
        options.language_code = lang_c.as_ptr();
        options.interim_results = true;

        let mut stream: *mut c_void = ptr::null_mut();
        self.api
            .check(unsafe { (self.api.streaming_recognize)(self.handle, &options, &mut stream) })?;
        if stream.is_null() {
            return Err("NeMo streaming_recognize returned a null stream.".into());
        }
        Ok(NemoStream {
            recognizer: Arc::clone(self),
            handle: stream,
        })
    }
}

impl Drop for NemoRecognizer {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.api.destroy)(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

pub struct NemoStream {
    recognizer: Arc<NemoRecognizer>,
    handle: *mut c_void,
}

impl NemoStream {
    pub fn push(&mut self, samples: &[f32], is_final: bool) -> Result<Vec<AsrResult>, String> {
        let api = &self.recognizer.api;
        if !samples.is_empty() {
            api.check(unsafe {
                (api.stream_push_f32)(self.handle, samples.as_ptr(), samples.len(), 16_000)
            })?;
        }
        if is_final {
            api.check(unsafe { (api.stream_finish)(self.handle) })?;
        }
        let mut results = Vec::new();
        loop {
            let mut result_ptr: *mut c_void = ptr::null_mut();
            api.check(unsafe { (api.stream_next)(self.handle, &mut result_ptr) })?;
            if result_ptr.is_null() {
                break;
            }
            let text = if unsafe { (api.result_alternative_count)(result_ptr) } > 0 {
                let c_ptr = unsafe { (api.result_transcript)(result_ptr, 0) };
                if c_ptr.is_null() {
                    String::new()
                } else {
                    unsafe { CStr::from_ptr(c_ptr) }
                        .to_string_lossy()
                        .trim()
                        .to_owned()
                }
            } else {
                String::new()
            };
            let result_final = unsafe { (api.result_is_final)(result_ptr) };
            let processed = unsafe { (api.result_audio_processed)(result_ptr) } as f64;
            unsafe { (api.result_destroy)(result_ptr) };
            results.push(AsrResult {
                text,
                is_final: result_final,
                audio_processed_seconds: processed,
            });
        }
        Ok(results)
    }
}

impl Drop for NemoStream {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            unsafe { (self.recognizer.api.stream_close)(self.handle) };
            self.handle = ptr::null_mut();
        }
    }
}

// ---- Optional Sortformer live speaker diarization sidecar ----

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DiarSegment {
    pub start: f64,
    pub end: f64,
    pub speaker: i32,
}

pub fn dominant_speaker(start: f64, end: f64, segments: &[DiarSegment]) -> Option<String> {
    let mut scores: HashMap<i32, f64> = HashMap::new();
    let mut total = 0.0;
    for seg in segments {
        let overlap = (end.min(seg.end) - start.max(seg.start)).max(0.0);
        if seg.speaker > 0 && overlap > 0.0 {
            *scores.entry(seg.speaker).or_insert(0.0) += overlap;
            total += overlap;
        }
    }
    if scores.is_empty() || total <= 0.0 {
        return None;
    }
    let (&best_speaker, &best_score) =
        scores.iter().max_by(|(a_id, a_score), (b_id, b_score)| {
            a_score.total_cmp(b_score).then_with(|| b_id.cmp(a_id))
        })?;
    if best_score / total >= 0.65 {
        Some(best_speaker.to_string())
    } else {
        None
    }
}

struct DiarShared {
    ranges: VecDeque<(String, f64, f64)>,
    labels: HashMap<String, String>,
    segments: Vec<DiarSegment>,
}

impl DiarShared {
    fn label_turns(&mut self, emit_speaker: &(dyn Fn(&str, &str) + Send + Sync)) {
        for (caption_id, start, end) in &self.ranges {
            let speaker = dominant_speaker(*start, *end, &self.segments);
            match speaker {
                None => {
                    if self.labels.remove(caption_id).is_some() {
                        emit_speaker(caption_id, "");
                    }
                }
                Some(speaker_id) => {
                    if self.labels.get(caption_id).map(String::as_str) != Some(speaker_id.as_str())
                    {
                        self.labels.insert(caption_id.clone(), speaker_id.clone());
                        emit_speaker(caption_id, &speaker_id);
                    }
                }
            }
        }
    }
}

type SpeakerCallback = Arc<dyn Fn(&str, &str) + Send + Sync>;

pub struct LiveDiarization {
    tx: Mutex<Option<SyncSender<Vec<f32>>>>,
    disabled: Arc<AtomicBool>,
    shared: Arc<Mutex<DiarShared>>,
    emit_status: Arc<dyn Fn(&str) + Send + Sync>,
    emit_speaker: SpeakerCallback,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl LiveDiarization {
    pub fn start(
        lib: Arc<Library>,
        model_path: &Path,
        gpu: i32,
        emit_status: Arc<dyn Fn(&str) + Send + Sync>,
        emit_speaker: SpeakerCallback,
    ) -> Result<Arc<Self>, String> {
        let resolved = model_path
            .canonicalize()
            .map_err(|_| "Choose a local Sortformer GGUF speaker model".to_owned())?;
        if !resolved.is_file() {
            return Err("Choose a local Sortformer GGUF speaker model".into());
        }
        let api = DiarApi::load(&lib)?;
        let model_c = CString::new(resolved.to_string_lossy().as_bytes())
            .map_err(|_| "Diarization model path contains an interior NUL byte.".to_owned())?;

        let cfg = NemoDiarModelConfig {
            size: std::mem::size_of::<NemoDiarModelConfig>(),
            model_path: model_c.as_ptr(),
            gpu,
            preset: ptr::null(),
            chunk_frames: 0,
            right_context_frames: 0,
            left_context_frames: -1,
            fifo_frames: 0,
            spkcache_frames: 0,
            update_period_frames: 0,
        };

        let mut model_ptr: *mut c_void = ptr::null_mut();
        api.check(unsafe { (api.create)(&cfg, &mut model_ptr) })?;
        let mut stream_ptr: *mut c_void = ptr::null_mut();
        if let Err(err) = api.check(unsafe { (api.stream_open)(model_ptr, &mut stream_ptr) }) {
            unsafe { (api.destroy)(model_ptr) };
            return Err(err);
        }

        // Wrap raw pointers in usize so the background worker thread can take sole ownership.
        let model_addr = model_ptr as usize;
        let stream_addr = stream_ptr as usize;

        let (tx, rx) = mpsc::sync_channel::<Vec<f32>>(250);
        let disabled = Arc::new(AtomicBool::new(false));
        let shared = Arc::new(Mutex::new(DiarShared {
            ranges: VecDeque::with_capacity(201),
            labels: HashMap::new(),
            segments: Vec::new(),
        }));

        let bg_disabled = Arc::clone(&disabled);
        let bg_shared = Arc::clone(&shared);
        let bg_status = Arc::clone(&emit_status);
        let bg_speaker = Arc::clone(&emit_speaker);
        let bg_lib = Arc::clone(&lib);

        let handle = thread::spawn(move || {
            let _keep_lib = bg_lib;
            let model = model_addr as *mut c_void;
            let stream = stream_addr as *mut c_void;
            let refresh = |stream: *mut c_void| -> Result<(), String> {
                let mut count: usize = 0;
                api.check(unsafe {
                    (api.segments)(stream, ptr::null(), ptr::null_mut(), 0, &mut count)
                })?;
                let mut buf = vec![NemoDiarSegment::default(); count];
                if count > 0 {
                    api.check(unsafe {
                        (api.segments)(stream, ptr::null(), buf.as_mut_ptr(), count, &mut count)
                    })?;
                    buf.truncate(count);
                }
                let segs: Vec<DiarSegment> = buf
                    .into_iter()
                    .map(|s| DiarSegment {
                        start: s.start_time,
                        end: s.end_time,
                        speaker: s.speaker,
                    })
                    .collect();
                let mut guard = bg_shared.lock().unwrap();
                guard.segments = segs;
                guard.label_turns(bg_speaker.as_ref());
                Ok(())
            };

            let run_result: Result<(), String> = (|| {
                while !bg_disabled.load(Ordering::Relaxed) {
                    match rx.recv_timeout(Duration::from_millis(100)) {
                        Ok(frame) => {
                            if !frame.is_empty() {
                                api.check(unsafe {
                                    (api.stream_push_f32)(
                                        stream,
                                        frame.as_ptr(),
                                        frame.len(),
                                        16_000,
                                    )
                                })?;
                                refresh(stream)?;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                    }
                }
                if !bg_disabled.load(Ordering::Relaxed) {
                    api.check(unsafe { (api.stream_finish)(stream) })?;
                    refresh(stream)?;
                }
                Ok(())
            })();

            if let Err(err) = run_result {
                bg_disabled.store(true, Ordering::Relaxed);
                bg_status(&format!(
                    "Speaker detection unavailable; captions continue: {err}"
                ));
            }
            unsafe {
                (api.stream_close)(stream);
                (api.destroy)(model);
            }
        });

        Ok(Arc::new(Self {
            tx: Mutex::new(Some(tx)),
            disabled,
            shared,
            emit_status,
            emit_speaker,
            thread: Mutex::new(Some(handle)),
        }))
    }

    pub fn feed(&self, frame: &[f32]) {
        if self.disabled.load(Ordering::Relaxed) {
            return;
        }
        let guard = self.tx.lock().unwrap();
        let Some(tx) = guard.as_ref() else {
            return;
        };
        if let Err(TrySendError::Full(_)) = tx.try_send(frame.to_vec())
            && !self.disabled.swap(true, Ordering::Relaxed)
        {
            (self.emit_status)(
                "Speaker detection cannot keep up; captions continue without new speaker labels.",
            );
        }
    }

    pub fn register(&self, caption_id: &str, start: f64, end: f64) {
        let mut guard = self.shared.lock().unwrap();
        if let Some(existing) = guard
            .ranges
            .iter_mut()
            .rev()
            .find(|(id, _, _)| id == caption_id)
        {
            existing.1 = start;
            existing.2 = end;
        } else {
            guard.ranges.push_back((caption_id.to_owned(), start, end));
            while guard.ranges.len() > 200 {
                if let Some((old, _, _)) = guard.ranges.pop_front() {
                    guard.labels.remove(&old);
                }
            }
        }
        guard.label_turns(self.emit_speaker.as_ref());
    }

    pub fn finish(&self) {
        // Drop sender so the background loop sees Disconnected and runs stream_finish.
        let _ = self.tx.lock().unwrap().take();
        if let Some(handle) = self.thread.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dominant_speaker_requires_65_percent_overlap() {
        let segs = vec![
            DiarSegment {
                start: 0.0,
                end: 1.0,
                speaker: 1,
            },
            DiarSegment {
                start: 1.0,
                end: 1.4,
                speaker: 2,
            },
        ];
        // Speaker 1 has 1.0 / 1.4 = 71.4%
        assert_eq!(dominant_speaker(0.0, 1.4, &segs), Some("1".into()));
        // 0.6 vs 0.4 => 60% < 65% => ambiguous
        assert_eq!(dominant_speaker(0.4, 1.4, &segs), None);
        // Outside all segments
        assert_eq!(dominant_speaker(2.0, 3.0, &segs), None);
    }

    #[test]
    fn c_abi_struct_sizes_are_non_zero_and_aligned() {
        assert!(std::mem::size_of::<NemoAsrBackendConfig>() >= 12);
        assert!(
            std::mem::size_of::<NemoAsrRecognizerConfig>() == 11 * std::mem::size_of::<usize>()
        );
        assert!(std::mem::size_of::<NemoDiarSegment>() >= 20);
    }
}
