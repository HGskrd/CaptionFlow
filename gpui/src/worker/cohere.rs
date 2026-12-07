//! Chunked on-device recognition using the pinned transcribe.cpp 0.6 C ABI.

use libloading::Library;
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    mem::MaybeUninit,
    path::Path,
    ptr,
};

const STATUS_OK: c_int = 0;
const STATUS_OUTPUT_TRUNCATED: c_int = 18;
const STATUS_OUTPUT_REPETITION: c_int = 19;
const TIMESTAMPS_NONE: c_int = 0;

#[repr(C)]
struct BackendParams {
    size: u64,
    artifact_dir: *const c_char,
    allowed: u32,
}

#[repr(C)]
struct LoadParams {
    size: u64,
    backend: c_int,
    device: *mut c_void,
    no_mmap: bool,
    metadata_only: bool,
}

#[repr(C)]
struct RunParams {
    size: u64,
    task: c_int,
    timestamps: c_int,
    pnc: c_int,
    itn: c_int,
    diarize: c_int,
    language: *const c_char,
    target_language: *const c_char,
    keep_special_tags: bool,
    family: *const c_void,
    spec_k_drafts: i32,
    vocabulary: *const *const c_char,
    n_vocabulary: i32,
    prompt: *const c_char,
    prefix: *const c_char,
    transcript_style: c_int,
}

type Session = *mut c_void;
type Close = unsafe extern "C" fn(Session);
type Run = unsafe extern "C" fn(Session, *const f32, c_int, *const RunParams) -> c_int;
type ReadText = unsafe extern "C" fn(Session) -> *const c_char;
type StatusString = unsafe extern "C" fn(c_int) -> *const c_char;

struct Runtime {
    library: Library,
    backend: c_int,
}

impl Runtime {
    fn open(path: &Path, backend: &str) -> Result<Self, String> {
        // Only register CPU and the requested accelerator. In particular CPU
        // mode can start on systems with a missing or broken Vulkan driver.
        let (kind, allowed) = match backend {
            "cpu" => (1, 0x01),
            "metal" => (2, 0x03),
            "vulkan" => (3, 0x05),
            _ => return Err(format!("Unsupported Cohere compute backend: {backend}")),
        };
        #[cfg(not(windows))]
        let library = unsafe { Library::new(path) };
        #[cfg(windows)]
        let library = {
            use libloading::os::windows::{
                LOAD_LIBRARY_SEARCH_DEFAULT_DIRS, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
            };
            unsafe {
                libloading::os::windows::Library::load_with_flags(
                    path,
                    LOAD_LIBRARY_SEARCH_DEFAULT_DIRS | LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR,
                )
            }
            .map(Library::from)
        };
        let library = library.map_err(|e| format!("Could not load {}: {e}", path.display()))?;
        let runtime = Self {
            library,
            backend: kind,
        };
        unsafe {
            let init = runtime.symbol::<unsafe extern "C" fn(&BackendParams) -> c_int>(
                b"transcribe_init_backends_ex",
            )?;
            let mut params =
                runtime.params::<BackendParams>(b"transcribe_backend_init_params_init")?;
            params.allowed = allowed;
            let status = init(&params);
            if status != STATUS_OK {
                return Err(runtime.error("initialize compute backend", status)?);
            }
            let available = runtime
                .symbol::<unsafe extern "C" fn(c_int) -> bool>(b"transcribe_backend_available")?;
            if !available(kind) {
                return Err(format!(
                    "Cohere {backend} backend is unavailable. Select CPU in Settings."
                ));
            }
        }
        Ok(runtime)
    }

    fn symbol<T: Copy>(&self, name: &[u8]) -> Result<T, String> {
        // Signatures and parameter layouts match include/transcribe.h at v0.6.0.
        unsafe { self.library.get::<T>(name) }
            .map(|symbol| *symbol)
            .map_err(|e| format!("Cohere runtime is incompatible: {e}"))
    }

    unsafe fn params<T>(&self, init: &[u8]) -> Result<T, String> {
        let init = self.symbol::<unsafe extern "C" fn(*mut T)>(init)?;
        let mut params = MaybeUninit::uninit();
        unsafe {
            init(params.as_mut_ptr());
            Ok(params.assume_init())
        }
    }

    fn error(&self, action: &str, status: c_int) -> Result<String, String> {
        let describe = self.symbol::<StatusString>(b"transcribe_status_string")?;
        let detail = read_c_string(unsafe { describe(status) });
        Ok(format!(
            "Could not {action} with Cohere: {detail} ({status})"
        ))
    }
}

pub fn probe(library: &Path, backend: &str) -> Result<(), String> {
    Runtime::open(library, backend)?;
    Ok(())
}

pub struct CohereRecognizer {
    runtime: Runtime,
    session: Session,
    close: Close,
    run: Run,
    text: ReadText,
    params: RunParams,
    // transcribe_run borrows this string through params.language.
    _requested_language: Option<CString>,
}

impl CohereRecognizer {
    pub fn new(
        library: &Path,
        model: &Path,
        backend: &str,
        language: &str,
    ) -> Result<Self, String> {
        let runtime = Runtime::open(library, backend)?;
        let model = CString::new(model.to_str().ok_or("Cohere model path must be UTF-8.")?)
            .map_err(|_| "Invalid Cohere model path.")?;
        let requested_language = match language {
            "" | "auto" => None,
            code => Some(CString::new(code).map_err(|_| "Invalid Cohere language code.")?),
        };
        unsafe {
            let close = runtime.symbol::<Close>(b"transcribe_close")?;
            let run = runtime.symbol::<Run>(b"transcribe_run")?;
            let text = runtime.symbol::<ReadText>(b"transcribe_full_text")?;
            let mut params = runtime.params::<RunParams>(b"transcribe_run_params_init")?;
            params.timestamps = TIMESTAMPS_NONE;
            params.language = requested_language
                .as_ref()
                .map_or(ptr::null(), |code| code.as_ptr());

            let open = runtime.symbol::<unsafe extern "C" fn(
                *const c_char,
                *const LoadParams,
                *const c_void,
                *mut Session,
            ) -> c_int>(b"transcribe_open")?;
            let mut load = runtime.params::<LoadParams>(b"transcribe_model_load_params_init")?;
            load.backend = runtime.backend;
            let mut session = ptr::null_mut();
            let status = open(model.as_ptr(), &load, ptr::null(), &mut session);
            if status != STATUS_OK {
                return Err(runtime.error("load the model", status)?);
            }
            Ok(Self {
                runtime,
                session,
                close,
                run,
                text,
                params,
                _requested_language: requested_language,
            })
        }
    }

    pub fn transcribe(&mut self, audio: &[f32]) -> Result<String, String> {
        let status = unsafe {
            (self.run)(
                self.session,
                audio.as_ptr(),
                audio.len() as c_int,
                &self.params,
            )
        };
        match status {
            STATUS_OK => {}
            STATUS_OUTPUT_TRUNCATED | STATUS_OUTPUT_REPETITION => {
                eprintln!("{}", self.runtime.error("finish decoding", status)?);
            }
            _ => return Err(self.runtime.error("decode audio", status)?),
        }
        Ok(read_c_string(unsafe { (self.text)(self.session) })
            .trim()
            .to_owned())
    }
}

impl Drop for CohereRecognizer {
    fn drop(&mut self) {
        unsafe { (self.close)(self.session) }
    }
}

fn read_c_string(pointer: *const c_char) -> String {
    if pointer.is_null() {
        return String::new();
    }
    unsafe { CStr::from_ptr(pointer) }
        .to_string_lossy()
        .into_owned()
}
