use super::*;
#[repr(C)]
#[derive(Debug, Default, Clone, Copy)]
pub(super) struct CfAudioStats {
    pub(super) frames: u64,
    pub(super) missing_mic: u64,
    pub(super) missing_system: u64,
    pub(super) resyncs: u64,
    pub(super) drift_samples: u64,
    pub(super) limited_frames: u64,
    pub(super) mic_rms: f32,
    pub(super) system_rms: f32,
    pub(super) cleaned_mic_rms: f32,
    pub(super) output_peak: f32,
}

type FnCreate = unsafe extern "C" fn(f64, i32, i32) -> *mut c_void;
type FnDestroy = unsafe extern "C" fn(*mut c_void);
type FnPush = unsafe extern "C" fn(*mut c_void, i32, *const f32, i32, f64);
type FnPull = unsafe extern "C" fn(*mut c_void, f64, *mut f32);
type FnStats = unsafe extern "C" fn(*mut c_void, *mut CfAudioStats);

pub(super) struct AudioMixer {
    _lib: Library,
    handle: *mut c_void,
    destroy: FnDestroy,
    push: FnPush,
    pull: FnPull,
    stats: FnStats,
}

unsafe impl Send for AudioMixer {}

impl AudioMixer {
    pub(super) fn open(
        lib_path: &Path,
        origin: f64,
        mode: &str,
        echo: bool,
    ) -> Result<Self, String> {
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

    pub(super) fn push(&mut self, source: i32, samples: &[f32], start: f64) {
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

    pub(super) fn pull(&mut self, start: f64, out: &mut [f32; FRAME_SAMPLES]) {
        unsafe { (self.pull)(self.handle, start, out.as_mut_ptr()) };
    }

    pub(super) fn stats(&mut self) -> CfAudioStats {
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

pub(super) fn find_caption_audio_library() -> Result<PathBuf, String> {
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
