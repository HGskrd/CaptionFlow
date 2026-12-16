use captionflow_gpui::protocol::{Event, Origin, Stream};
use std::sync::{LazyLock, Mutex};

static STREAM: LazyLock<Mutex<Stream>> = LazyLock::new(|| Mutex::new(Stream::default()));

/// Serialize host callbacks before either projection sees them. The Swift bridge
/// also fences old callbacks with its UUID, and the legacy pipe has one reader.
pub(crate) fn deliver(event: Event, generation: Option<u64>) -> Option<u64> {
    let mut stream = STREAM.lock().unwrap();
    let current = stream.generation();
    let stamp = match &event {
        Event::Begin { source, .. } => stream.begin(if source == "Dictation" {
            Origin::Dictation
        } else {
            Origin::Live
        }),
        Event::PreviewBegin => stream.begin(Origin::Preview),
        _ => stream.next_event(generation.unwrap_or(current))?,
    };
    let preview = matches!(
        event,
        Event::PreviewBegin | Event::PreviewSource { .. } | Event::PreviewTranslation { .. }
    );
    if preview != (stamp.origin == Origin::Preview) {
        return None;
    }
    if matches!(
        event,
        Event::Source { .. }
            | Event::Translation { .. }
            | Event::PreviewSource { .. }
            | Event::PreviewTranslation { .. }
    ) {
        crate::frame_metrics::received();
    }
    crate::document::LIVE.lock().unwrap().receive(&event);
    if matches!(event, Event::End | Event::Interrupted) {
        stream.close();
    }
    if !preview && !matches!(event, Event::SpeechActivity) {
        crate::history::HISTORY.lock().unwrap().receive(event);
    }
    Some(stamp.generation)
}
#[cfg(target_os = "macos")]
fn dispatch_transcript_event(bytes: &[u8]) {
    match serde_json::from_slice(bytes) {
        Ok(event) => {
            deliver(event, None);
        }
        Err(_) => eprintln!("Invalid caption event"),
    }
}

#[cfg(target_os = "macos")]
mod native {
    use libloading::Library;
    use serde_json::Value;
    use std::{
        ffi::{CStr, CString, c_char},
        mem::ManuallyDrop,
        path::Path,
    };

    extern "C" fn receive_transcript(pointer: *const c_char) {
        // Swift owns the string for the duration of this callback.
        let bytes = unsafe { CStr::from_ptr(pointer) }.to_bytes();
        super::dispatch_transcript_event(bytes);
    }

    // The Swift engine is main-thread confined, as are all callers in this module.
    // Keep the library alive for every stored function pointer and pending Swift task.
    pub struct Engine {
        // AppKit retains Swift delegate methods and signal handlers until process exit.
        // Unloading this library when the last GPUI view drops would invalidate them.
        _library: ManuallyDrop<Library>,
        command: unsafe extern "C" fn(*const c_char),
        snapshot: unsafe extern "C" fn() -> *mut c_char,
        free: unsafe extern "C" fn(*mut c_char),
    }
    impl Engine {
        pub fn load(path: &Path) -> Result<Self, Box<dyn std::error::Error>> {
            // SAFETY: this app builds and signs the library alongside its executable.
            // The C ABI is defined in native/GPUIEngine.swift and called on AppKit's thread.
            unsafe {
                let library = Library::new(path)?;
                type TranscriptCallback = extern "C" fn(*const c_char);
                let initialize = *library
                    .get::<unsafe extern "C" fn(TranscriptCallback)>(b"captionflow_initialize\0")?;
                let command = *library.get(b"captionflow_command\0")?;
                let snapshot = *library.get(b"captionflow_snapshot\0")?;
                let free = *library.get(b"captionflow_free\0")?;
                initialize(receive_transcript);
                extern "C" fn history_ready() -> i32 {
                    i32::from(crate::history::HISTORY.lock().unwrap().poll())
                }
                type Register = unsafe extern "C" fn(extern "C" fn() -> i32);
                if let Ok(register) = library.get::<Register>(b"captionflow_history_ready\0") {
                    register(history_ready);
                }
                Ok(Self {
                    _library: ManuallyDrop::new(library),
                    command,
                    snapshot,
                    free,
                })
            }
        }
        pub fn command(&self, command: Value) {
            let json = CString::new(command.to_string()).expect("JSON contains no raw NUL");
            // SAFETY: the string is valid throughout this synchronous main-thread call.
            unsafe {
                (self.command)(json.as_ptr());
            }
        }
        pub fn poll(&self) -> Option<Value> {
            // SAFETY: Swift returns either null or a strdup allocation; copy and release
            // it exactly once, including when decoding fails. Calls stay on the main thread.
            unsafe {
                let pointer = (self.snapshot)();
                if pointer.is_null() {
                    return None;
                }
                let result = serde_json::from_slice(CStr::from_ptr(pointer).to_bytes()).ok();
                (self.free)(pointer);
                result
            }
        }
    }
}
#[cfg(target_os = "macos")]
pub use native::Engine;

#[cfg(not(target_os = "macos"))]
mod portable {
    use crate::portable_engine::PortableEngine;
    use serde_json::{Value, json};
    use std::{
        io::{BufRead, BufReader, Write},
        path::Path,
        process::{Child, ChildStdin, Command, Stdio},
        sync::{Arc, Mutex},
    };

    pub enum Engine {
        Native(PortableEngine),
        Legacy(LegacyEngine),
    }

    impl Engine {
        pub fn load(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
            if !crate::paths::is_cohere_only(Some(root))
                && std::env::var("CAPTIONFLOW_LEGACY_PY_ENGINE")
                    .ok()
                    .as_deref()
                    == Some("1")
            {
                Ok(Self::Legacy(LegacyEngine::load(root)?))
            } else {
                Ok(Self::Native(PortableEngine::load(root)?))
            }
        }
        pub fn command(&self, command: Value) {
            match self {
                Self::Native(engine) => engine.command(command),
                Self::Legacy(engine) => engine.command(command),
            }
        }
        pub fn poll(&self) -> Option<Value> {
            match self {
                Self::Native(engine) => engine.poll(),
                Self::Legacy(engine) => engine.poll(),
            }
        }
    }

    pub struct LegacyEngine {
        child: Mutex<Child>,
        input: Mutex<ChildStdin>,
        latest: Arc<Mutex<Option<Value>>>,
    }
    impl LegacyEngine {
        pub fn load(root: &Path) -> Result<Self, Box<dyn std::error::Error>> {
            #[cfg(target_os = "linux")]
            let python = std::env::var_os("CAPTIONFLOW_PYTHON")
                .ok_or("Launch CaptionFlow using start-captionflow.sh after setup")?;
            #[cfg(target_os = "linux")]
            let source_root = std::env::var_os("CAPTIONFLOW_SOURCE_ROOT");
            #[cfg(target_os = "linux")]
            let root = source_root.as_deref().map(Path::new).unwrap_or(root);
            #[cfg(not(target_os = "linux"))]
            let python = root.join("python/python.exe");
            let data_dir = crate::paths::data_directory_for(Some(root));
            let log_path = data_dir
                .as_ref()
                .filter(|dir| std::fs::create_dir_all(dir.as_path()).is_ok())
                .map(|dir| dir.join("CaptionFlow-engine.log"))
                .unwrap_or_else(|| std::env::temp_dir().join("CaptionFlow-engine.log"));
            let log = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(log_path)?;
            let mut command = Command::new(python);
            command
                .arg("-u")
                .arg(root.join("portable/gpui_engine.py"))
                .env("PYTHONDONTWRITEBYTECODE", "1")
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(log);
            if std::env::var_os("CAPTIONFLOW_DATA").is_none_or(|value| value.is_empty())
                && let Some(dir) = &data_dir
            {
                command.env("CAPTIONFLOW_DATA", dir);
            }
            if std::env::args().any(|arg| arg == "--smoke-test") {
                command.env("CAPTIONFLOW_SMOKE_TEST", "1");
            }
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                command.creation_flags(0x08000000);
            }
            let mut child = command.spawn()?;
            let input = child.stdin.take().ok_or("engine stdin")?;
            let output = child.stdout.take().ok_or("engine stdout")?;
            let latest = Arc::new(Mutex::new(None));
            let receiver = latest.clone();
            std::thread::spawn(move || {
                for line in BufReader::new(output).lines() {
                    let Ok(line) = line else { break };
                    if let Ok(mut value) = serde_json::from_str::<Value>(&line) {
                        if let Some(event) = value.as_object_mut().and_then(|v| {
                            v.remove("transcriptEvent")
                                .or_else(|| v.remove("liveEvent"))
                        }) {
                            if let Ok(event) = serde_json::from_value(event) {
                                super::deliver(event, None);
                            }
                        } else {
                            *receiver.lock().unwrap() = Some(value);
                        }
                    }
                }
                super::deliver(super::Event::Interrupted, None);
                let mut state = receiver.lock().unwrap();
                let value = state.get_or_insert_with(|| json!({}));
                value["error"] = json!(
                    "The caption engine stopped. Restart CaptionFlow; diagnostics are in CaptionFlow-engine.log."
                );
                value["shutdownComplete"] = json!(true);
            });
            Ok(Self {
                child: Mutex::new(child),
                input: Mutex::new(input),
                latest,
            })
        }
        pub fn command(&self, command: Value) {
            let _ = writeln!(self.input.lock().unwrap(), "{command}");
        }
        pub fn poll(&self) -> Option<Value> {
            self.latest.lock().unwrap().take()
        }
    }
    impl Drop for LegacyEngine {
        fn drop(&mut self) {
            if self
                .child
                .lock()
                .unwrap()
                .try_wait()
                .ok()
                .flatten()
                .is_none()
            {
                let _ = self.child.lock().unwrap().kill();
                let _ = self.child.lock().unwrap().wait();
            }
        }
    }
}
#[cfg(not(target_os = "macos"))]
pub use portable::Engine;
