//! Local-only, isolated jobs. Never pass transcript text on the command line.
use serde_json::{Value, json};
use std::{
    io::{self, BufRead, BufReader, Write},
    path::PathBuf,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

pub fn root() -> io::Result<PathBuf> {
    let mut path =
        crate::paths::data_directory().ok_or_else(|| io::Error::other("Missing data directory"))?;
    if cfg!(target_os = "macos") && path.ends_with("GPUI") {
        path.pop();
    }
    Ok(path)
}

pub fn backend(state: &Value) -> String {
    state["preferences"]["backend"]
        .as_str()
        .unwrap_or(if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
            "metal"
        } else {
            "cpu"
        })
        .to_lowercase()
}

pub fn run(
    config: Value,
    audio: &[u8],
    timeout: u64,
    job: Option<std::sync::Weak<()>>,
) -> io::Result<(Vec<Value>, Duration)> {
    let dir = std::env::current_exe()?.parent().unwrap().to_owned();
    let worker = crate::portable_engine::find_native_worker(&dir)
        .ok_or_else(|| io::Error::other("Native worker unavailable"))?;
    let mut cmd = Command::new(worker);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x08000000);
    }
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut input = child.stdin.take().unwrap();
    let output = child.stdout.take().unwrap();
    let mut bytes = serde_json::to_vec(&config)?;
    bytes.push(b'\n');
    bytes.extend_from_slice(audio);
    thread::spawn(move || input.write_all(&bytes));
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        for line in BufReader::new(output).lines().map_while(Result::ok) {
            if tx.send(line).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + Duration::from_secs(timeout);
    let result = (|| {
        let mut events = vec![];
        let mut ready = Instant::now();
        loop {
            if job.as_ref().is_some_and(|weak| weak.strong_count() == 0) {
                return Err(io::Error::other("Cancelled"));
            }
            let line = match rx.recv_timeout(Duration::from_millis(250)) {
                Ok(line) => line,
                Err(std::sync::mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => {
                    continue;
                }
                Err(_) => return Err(io::Error::other("Worker stopped or timed out")),
            };
            let event: Value = serde_json::from_str(&line)?;
            match event["type"].as_str() {
                Some("error") => {
                    return Err(io::Error::other(
                        event["message"]
                            .as_str()
                            .unwrap_or("Worker failed")
                            .to_owned(),
                    ));
                }
                Some("ready") => ready = Instant::now(),
                Some("session_completed") => return Ok((events, ready.elapsed())),
                Some("translated" | "source") => events.push(event),
                _ => {}
            }
        }
    })();
    if result.is_err() {
        #[cfg(unix)]
        unsafe {
            libc::kill(child.id() as i32, libc::SIGTERM);
        }
        #[cfg(windows)]
        let _ = child.kill();
    }
    if !child.wait()?.success() && result.is_ok() {
        return Err(io::Error::other("Worker exited unsuccessfully"));
    }
    result
}

fn fixture() -> Vec<u8> {
    let wav = include_bytes!("../../docs/fixtures/fr-synthetic.wav");
    let offset = wav.windows(4).position(|w| w == b"data").unwrap() + 4;
    let size = u32::from_le_bytes(wav[offset..offset + 4].try_into().unwrap()) as usize;
    let mut bytes = vec![];
    for chunk in wav[offset + 4..offset + 4 + size].chunks(6400) {
        bytes.push(0);
        bytes.extend_from_slice(&(chunk.len() as u32 * 2).to_le_bytes());
        for pair in chunk.chunks_exact(2) {
            bytes.extend_from_slice(
                &(i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.).to_le_bytes(),
            );
        }
    }
    bytes.extend_from_slice(b"{\"type\":\"stop\"}\n");
    bytes
}

pub fn calibrate(backend: String) -> io::Result<(String, String)> {
    let root = root()?;
    let audio = fixture();
    let mut scores = vec![];
    for (name, repo, suffix) in [
        ("Nemotron", crate::runtime_assets::NEMOTRON_MODEL.repo, ""),
        (
            "Cohere Nano",
            "CohereLabs/cohere-transcribe-2.0-nano",
            "-cohere-nano",
        ),
        (
            "Cohere Full",
            "CohereLabs/cohere-transcribe-2.0",
            "-cohere-full",
        ),
    ] {
        let (mut cfg, key) = if cfg!(target_os = "macos") {
            (
                json!({"speech_model":repo,"cache_dir":root.join("models")}),
                repo,
            )
        } else {
            let Ok(bytes) =
                std::fs::read(root.join(format!("configuration-{backend}{suffix}.json")))
            else {
                continue;
            };
            let Ok(cfg @ Value::Object(_)) = serde_json::from_slice(&bytes) else {
                continue;
            };
            (
                cfg,
                if suffix.is_empty() {
                    "nemotron"
                } else {
                    &suffix[1..]
                },
            )
        };
        cfg["type"] = json!("configure");
        cfg["targets"] = json!([]);
        cfg["allow_downloads"] = json!(false);
        cfg["source_language"] = json!("fr");
        cfg["diarization_model"] = json!("");
        if let Ok((events, time)) = run(cfg, &audio, 180, None) {
            let text = events
                .iter()
                .filter(|v| v["type"] == "source" && v["final"] == true)
                .filter_map(|v| v["text"].as_str())
                .collect::<Vec<_>>()
                .join(" ")
                .to_lowercase();
            if ["train", "demain", "gare", "billet"]
                .iter()
                .filter(|w| text.contains(**w))
                .count()
                >= 3
            {
                scores.push((time, key, name));
            }
        }
    }
    scores.sort();
    let Some((_, key, _)) = scores.first() else {
        return Err(io::Error::other(
            "No installed native model passed the French sample. Selection unchanged.",
        ));
    };
    Ok((
        key.to_string(),
        scores
            .iter()
            .map(|(d, _, name)| format!("{name} {:.2}s", d.as_secs_f32()))
            .collect::<Vec<_>>()
            .join(" · "),
    ))
}

#[test]
#[ignore = "Requires installed native models and a built worker"]
fn installed_calibration() {
    let result = calibrate(backend(&Value::Null)).unwrap();
    println!("{result:?}");
}
