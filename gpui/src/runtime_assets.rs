//! Pure-Rust pinned CUDA-free native runtime & model installer + verifier.
//!
//! Mirrors `Sources/CaptionFlow/Resources/worker/runtime_assets.py` and
//! `portable/common.py::doctor`, eliminating Python from model/runtime setup,
//! SHA-256 verification, archive extraction, and native GPU doctor checks.

#![allow(dead_code)]

use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Component, Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

pub const NEMO_VERSION: &str = "0.3.0";
pub const LLAMA_TAG: &str = "b12110";

pub struct ModelSpec {
    pub repo: &'static str,
    pub revision: &'static str,
    pub file: &'static str,
    pub sha256: &'static str,
}

pub const NEMOTRON_MODEL: ModelSpec = ModelSpec {
    repo: "nvidia/nemotron-3.5-asr-streaming-0.6b",
    revision: "ea30d66debe3740a08b573244286791d423d6b3e",
    file: "nemotron-3.5-asr-streaming-0.6b.q8_0.gguf",
    sha256: "3fc991d3badad7277c11030a7519832cddaf2057aafed6d4b25147e953a070b1",
};

pub const HY_MT2_MODEL: ModelSpec = ModelSpec {
    repo: "tencent/Hy-MT2-1.8B-GGUF",
    revision: "a0c709d9fac510f2c807aa3af52872340dc37a4a",
    file: "Hy-MT2-1.8B-Q4_K_M.gguf",
    sha256: "dc5f44fcf1fa496ee7ad725982c0c8c553a4de00259b53af84c4b89fb0c06699",
};

pub const COHERE_VERSION: &str = "0.6.0";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum CohereModel {
    Nano,
    Full,
}

impl CohereModel {
    pub const ALL: [Self; 2] = [Self::Nano, Self::Full];

    pub fn from_identity(identity: &str) -> Option<Self> {
        Self::ALL
            .into_iter()
            .find(|model| model.identity() == identity)
    }

    pub fn from_repo(repo: &str) -> Option<Self> {
        match repo {
            "CohereLabs/cohere-transcribe-2.0-nano" => Some(Self::Nano),
            "CohereLabs/cohere-transcribe-2.0" => Some(Self::Full),
            _ => None,
        }
    }

    pub fn identity(self) -> &'static str {
        match self {
            Self::Nano => "cohere-nano",
            Self::Full => "cohere-full",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Nano => "Cohere Transcribe 2 Nano · 450M",
            Self::Full => "Cohere Transcribe 2 · 2B",
        }
    }

    fn weights(self) -> &'static ModelSpec {
        match self {
            Self::Nano => &ModelSpec {
                repo: "handy-computer/cohere-transcribe-2.0-nano-gguf",
                revision: "e964315c3683c5c767418452ccce0819f455ac11",
                file: "cohere-transcribe-2.0-nano-Q4_K_M.gguf",
                sha256: "96685bb54510d43e6cd7c729d02931a232466721cc4de3cec5d5d4f3438bcf81",
            },
            Self::Full => &ModelSpec {
                repo: "handy-computer/cohere-transcribe-2.0-gguf",
                revision: "c5ee570b152bafdede71a08da15a10526d889209",
                file: "cohere-transcribe-2.0-Q4_K_M.gguf",
                sha256: "27ce7f9d9a69bf00353e8d69a17a4a79f070fad993a3e836ab76514589da8890",
            },
        }
    }
}

fn cohere_archive() -> (&'static str, &'static str) {
    match platform_key() {
        "macos-aarch64" => (
            "macos-arm64-metal",
            "fd0449374270bf29e38669dbb503d9ab646b0ee6f04a6fff208f2e76c41bde2a",
        ),
        "macos-x86_64" => (
            "macos-x86_64-cpu",
            "0b5382a82b973c6d2bed58a6fb309af0eb863fc3296a220d5f548dc2c7c3967f",
        ),
        "windows-x86_64" => (
            "windows-x86_64-cpu-vulkan",
            "d30604227513b5b6545544940806379b5d4e2349efd47265d4db6611cdab453f",
        ),
        _ => (
            "linux-x86_64-cpu-vulkan",
            "6c5825c73f98f7413c66450fabb31e9c3213434f9491356aa78e09ea8964da6d",
        ),
    }
}

pub fn has_local_cohere_assets(roots: &[PathBuf], model: CohereModel) -> bool {
    let (platform, _) = cohere_archive();
    let archive = format!("transcribe-native-{COHERE_VERSION}-{platform}.tar.gz");
    roots.iter().any(|root| {
        root.join("downloads").join(&archive).is_file() || cohere_library(root, platform).is_file()
    }) && roots
        .iter()
        .any(|root| root.join("models").join(model.weights().file).is_file())
}

fn cohere_library(root: &Path, platform: &str) -> PathBuf {
    let name = if cfg!(windows) {
        "transcribe.dll"
    } else if cfg!(target_os = "macos") {
        "libtranscribe.dylib"
    } else {
        "libtranscribe.so"
    };
    root.join("runtimes")
        .join(format!("transcribe-{COHERE_VERSION}-{platform}"))
        .join(name)
}

pub const DIAR_MODEL: ModelSpec = ModelSpec {
    repo: "nvidia/Nemotron-3-Diarization",
    revision: "f667ed73aee57d40cc39428eb768b4fd87a0a29e",
    file: "Nemotron-3-Diarization.q8_0.gguf",
    sha256: "08456d9e22cd9a323c0364d98375f3746d6e68507ebb705cd46438c534c7a3a1",
};

pub fn nemo_hash(key: &str) -> Option<&'static str> {
    match key {
        "macos-aarch64-metal" => {
            Some("2b972ed8b5dba07492212acf8cb75cbf34ecb141198ffa1997febe84b7c4d9ed")
        }
        "macos-aarch64-cpu" => {
            Some("2c3a7a719b778daeb14f147e011891f16e4b2ac62388d8b8d8b365cc2eebdf15")
        }
        "macos-x86_64-cpu" => {
            Some("97e98aa5eb82dffa4f513f26336b5301d792c9fb43f720ac8f9520a0e92ffe3f")
        }
        "windows-x86_64-cpu" => {
            Some("4ed9740e361e4653f56c3dce7d1e81883a1c8b831c1bd7d01567fff1130b5b05")
        }
        "windows-x86_64-vulkan" => {
            Some("72b3b8b41bfe2be0320eff4e9d310594e4f99deefcde4a157799a039656963ce")
        }
        "linux-x86_64-cpu" => {
            Some("255f12b722ab15b2a38a51cf125d56e3fa97058b528f7e895b39d6a473deb06e")
        }
        "linux-x86_64-vulkan" => {
            Some("2a8b2ca4610b6ea5d659ba10794526f6e5a77fb1623d52c35272a9fd1f74abac")
        }
        _ => None,
    }
}

pub fn llama_asset(key: &str) -> Option<(&'static str, &'static str)> {
    match key {
        "linux-x86_64-cpu" => Some((
            "ubuntu-x64.tar.gz",
            "368227edcc229be5f9bed16a2223d79b5e41d0ac2e19bcf5825e82291c060e55",
        )),
        "linux-x86_64-vulkan" => Some((
            "ubuntu-vulkan-x64.tar.gz",
            "a5d741940956ec62e8783aee7e5a4c7c761af867d6f027c3277a51e1a3ac59b0",
        )),
        "macos-x86_64-cpu" => Some((
            "macos-x64.tar.gz",
            "c8094268b6bf62f4998f0e45656fd9f5e2d4afb6b1cd0044d761db64be1dd47d",
        )),
        "macos-aarch64" => Some((
            "macos-arm64.tar.gz",
            "4f5b8de12e0b9516658ca6a5764c6ffb3d7c659c3dd538556b1413c7b4050662",
        )),
        "windows-x86_64-cpu" => Some((
            "win-cpu-x64.zip",
            "98901e327c252875accaf2d1bf364e10e868843b0b63468baad1aa945cdc5da2",
        )),
        "windows-x86_64-vulkan" => Some((
            "win-vulkan-x64.zip",
            "9732a5e48887ca54d0bfe4af4324dc85fd56cd8cda19b52df3542fa6ebe6874f",
        )),
        _ => None,
    }
}

pub fn platform_key() -> &'static str {
    if cfg!(all(target_os = "macos", target_arch = "aarch64")) {
        "macos-aarch64"
    } else if cfg!(all(target_os = "macos", target_arch = "x86_64")) {
        "macos-x86_64"
    } else if cfg!(target_os = "windows") {
        "windows-x86_64"
    } else {
        "linux-x86_64"
    }
}

pub fn has_local_nemotron_assets(
    search_roots: &[PathBuf],
    backend: &str,
    translation: bool,
) -> bool {
    let plat = platform_key();
    let key = format!("{plat}-{backend}");
    if nemo_hash(&key).is_none() {
        return false;
    }
    let ext = if key.starts_with("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    let nemo_name = format!("nemo-speech-{NEMO_VERSION}-{key}.{ext}");
    let has = |rel: &str| search_roots.iter().any(|r| r.join(rel).is_file());
    if !has(&format!("downloads/{nemo_name}")) {
        return false;
    }
    if !has(&format!("models/{}", NEMOTRON_MODEL.file)) {
        return false;
    }
    if translation {
        if !has(&format!("models/{}", HY_MT2_MODEL.file)) {
            return false;
        }
        let llama_key = if plat == "macos-aarch64" {
            plat.to_owned()
        } else {
            key
        };
        let Some((suffix, _)) = llama_asset(&llama_key) else {
            return false;
        };
        let llama_name = format!("llama-{LLAMA_TAG}-bin-{suffix}");
        if !has(&format!("downloads/{llama_name}")) {
            return false;
        }
    }
    true
}

pub fn seed_bundled_data(app_root: &Path, destination: &Path) {
    let source = app_root.join("portable/data");
    let src_canon = source.canonicalize().unwrap_or_else(|_| source.clone());
    let dst_canon = destination
        .canonicalize()
        .unwrap_or_else(|_| destination.to_path_buf());
    if src_canon == dst_canon {
        return;
    }
    for folder in ["downloads", "models"] {
        let Ok(entries) = fs::read_dir(source.join(folder)) else {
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
            if name.ends_with(".partial") {
                continue;
            }
            let target = destination.join(folder).join(name);
            if !target.exists() {
                if let Some(parent) = target.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                let _ = fs::copy(&path, &target);
            }
        }
    }
}

pub fn sha256_file(path: &Path) -> Result<String, String> {
    let mut file =
        File::open(path).map_err(|e| format!("Could not read {}: {e}", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1024 * 1024];
    loop {
        let n = file
            .read(&mut buf)
            .map_err(|e| format!("Read error on {}: {e}", path.display()))?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut hex, "{b:02x}");
    }
    Ok(hex)
}

pub fn download_verified(
    url: &str,
    path: &Path,
    expected_sha256: &str,
    allow_network: bool,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<PathBuf, String> {
    if cancelled.load(Ordering::Relaxed) {
        return Err("Setup stopped".into());
    }
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)
            .map_err(|e| format!("Could not create {}: {e}", parent.display()))?;
    }
    let file_name = path.file_name().and_then(|s| s.to_str()).unwrap_or("asset");
    if path.exists() {
        progress(&format!("Verifying {file_name}…"));
        if sha256_file(path)? == expected_sha256 {
            return Ok(path.to_path_buf());
        }
        if !allow_network {
            return Err(format!(
                "Local-only mode: {file_name} failed checksum verification; re-extract or replace the offline file"
            ));
        }
    } else if !allow_network {
        return Err(format!(
            "Local-only mode: supply {file_name} offline, or enable online participation"
        ));
    }

    let partial = PathBuf::from(format!("{}.partial", path.display()));
    let mut offset = fs::metadata(&partial).map(|m| m.len()).unwrap_or(0);

    let agent = ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .http_status_as_error(false)
            .timeout_connect(Some(Duration::from_secs(30)))
            .timeout_global(Some(Duration::from_secs(30 * 60)))
            .build(),
    );

    progress(&format!("Downloading {file_name}…"));
    let mut req = agent.get(url).header("User-Agent", "CaptionFlow");
    if offset > 0 {
        req = req.header("Range", &format!("bytes={offset}-"));
    }
    let resp = req
        .call()
        .map_err(|e| format!("Download failed for {file_name}: {e}"))?;
    let status = resp.status().as_u16();
    if status == 416 && offset > 0 {
        if sha256_file(&partial)? == expected_sha256 {
            fs::rename(&partial, path)
                .map_err(|e| format!("Could not finalize {file_name}: {e}"))?;
            return Ok(path.to_path_buf());
        }
        let _ = fs::remove_file(&partial);
        return download_verified(
            url,
            path,
            expected_sha256,
            allow_network,
            cancelled,
            progress,
        );
    }
    if status != 200 && status != 206 {
        return Err(format!("Download of {file_name} returned HTTP {status}"));
    }
    let resume = offset > 0 && status == 206;
    let mut out = if resume {
        OpenOptions::new().append(true).open(&partial)
    } else {
        offset = 0;
        File::create(&partial)
    }
    .map_err(|e| format!("Could not open partial file for {file_name}: {e}"))?;

    let mut reader = resp.into_body().into_reader();
    let mut buf = vec![0u8; 1024 * 1024];
    let mut written = offset;
    let mut last_report = offset;
    loop {
        if cancelled.load(Ordering::Relaxed) {
            return Err("Setup stopped".into());
        }
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("Network read error on {file_name}: {e}"))?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])
            .map_err(|e| format!("Disk write error on {file_name}: {e}"))?;
        written += n as u64;
        if written.saturating_sub(last_report) >= 32 * 1024 * 1024 {
            last_report = written;
            progress(&format!("{file_name}: {:.0} MB", written as f64 / 1e6));
        }
    }
    drop(out);

    progress(&format!("Verifying {file_name}…"));
    if sha256_file(&partial)? != expected_sha256 {
        let _ = fs::remove_file(&partial);
        return Err(format!(
            "Checksum mismatch for {file_name}; nothing was installed."
        ));
    }
    fs::rename(&partial, path).map_err(|e| format!("Could not install {file_name}: {e}"))?;
    Ok(path.to_path_buf())
}

fn copy_dir_recursive(src: &Path, dst: &Path) -> Result<(), String> {
    fs::create_dir_all(dst).map_err(|e| format!("Could not create {}: {e}", dst.display()))?;
    for entry in fs::read_dir(src).map_err(|e| format!("Could not list {}: {e}", src.display()))? {
        let entry = entry.map_err(|e| e.to_string())?;
        let path = entry.path();
        let target = dst.join(entry.file_name());
        let meta = fs::symlink_metadata(&path).map_err(|e| e.to_string())?;
        #[cfg(unix)]
        if meta.file_type().is_symlink() {
            let link = fs::read_link(&path).map_err(|e| e.to_string())?;
            std::os::unix::fs::symlink(link, &target).map_err(|e| e.to_string())?;
            continue;
        }
        if meta.is_dir() {
            copy_dir_recursive(&path, &target)?;
        } else {
            fs::copy(&path, &target).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

pub fn extract_verified(archive: &Path, destination: &Path) -> Result<PathBuf, String> {
    if destination.join(".complete").is_file() {
        return Ok(destination.to_path_buf());
    }
    let parent = destination
        .parent()
        .ok_or_else(|| "Invalid extraction destination".to_owned())?;
    fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    let temp = parent.join(format!(".extract-{}-{stamp}", std::process::id()));
    fs::create_dir_all(&temp).map_err(|e| e.to_string())?;

    let result = (|| -> Result<(), String> {
        let name = archive.to_string_lossy();
        if name.ends_with(".zip") {
            let file = File::open(archive).map_err(|e| e.to_string())?;
            let mut zip = zip::ZipArchive::new(file)
                .map_err(|e| format!("Invalid ZIP archive {}: {e}", archive.display()))?;
            for i in 0..zip.len() {
                let mut entry = zip.by_index(i).map_err(|e| e.to_string())?;
                let Some(rel) = entry.enclosed_name() else {
                    return Err("Unsafe archive path".into());
                };
                let out_path = temp.join(&rel);
                if entry.is_dir() {
                    fs::create_dir_all(&out_path).map_err(|e| e.to_string())?;
                } else {
                    if let Some(p) = out_path.parent() {
                        fs::create_dir_all(p).map_err(|e| e.to_string())?;
                    }
                    let mut out = File::create(&out_path).map_err(|e| e.to_string())?;
                    std::io::copy(&mut entry, &mut out).map_err(|e| e.to_string())?;
                    #[cfg(unix)]
                    if let Some(mode) = entry.unix_mode() {
                        use std::os::unix::fs::PermissionsExt;
                        let _ = fs::set_permissions(&out_path, fs::Permissions::from_mode(mode));
                    }
                }
            }
        } else {
            // Inspect tar archive entries first to reject path traversal.
            let mut list_cmd = Command::new("tar");
            list_cmd
                .args(["-tzf"])
                .arg(archive)
                .stdin(Stdio::null())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                list_cmd.creation_flags(0x0800_0000);
            }
            let listing = list_cmd
                .output()
                .map_err(|e| format!("Failed to inspect tar archive: {e}"))?;
            if !listing.status.success() {
                return Err(format!(
                    "Invalid tar archive: {}",
                    String::from_utf8_lossy(&listing.stderr).trim()
                ));
            }
            for line in String::from_utf8_lossy(&listing.stdout).lines() {
                let p = Path::new(line);
                if p.is_absolute()
                    || p.components()
                        .any(|c| matches!(c, Component::ParentDir | Component::RootDir))
                {
                    return Err(format!("Unsafe archive path: {line}"));
                }
            }
            let mut extract_cmd = Command::new("tar");
            extract_cmd
                .args(["-xzf"])
                .arg(archive)
                .arg("-C")
                .arg(&temp)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped());
            #[cfg(windows)]
            {
                use std::os::windows::process::CommandExt;
                extract_cmd.creation_flags(0x0800_0000);
            }
            let out = extract_cmd
                .output()
                .map_err(|e| format!("Failed extracting tar archive: {e}"))?;
            if !out.status.success() {
                return Err(format!(
                    "Archive extraction failed: {}",
                    String::from_utf8_lossy(&out.stderr).trim()
                ));
            }
        }

        let top: Vec<PathBuf> = fs::read_dir(&temp)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.path())
            .collect();
        let payload = if top.len() == 1 && top[0].is_dir() {
            top[0].clone()
        } else {
            temp.clone()
        };
        if destination.exists() {
            fs::remove_dir_all(destination).map_err(|e| e.to_string())?;
        }
        if fs::rename(&payload, destination).is_err() {
            copy_dir_recursive(&payload, destination)?;
        }
        let archive_name = archive
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("archive");
        fs::write(destination.join(".complete"), archive_name).map_err(|e| e.to_string())?;
        Ok(())
    })();

    let _ = fs::remove_dir_all(&temp);
    result?;
    Ok(destination.to_path_buf())
}

fn find_file_recursive(dir: &Path, target_name: &str) -> Option<PathBuf> {
    let entries = fs::read_dir(dir).ok()?;
    let mut dirs = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        if path.is_file() && path.file_name().and_then(|s| s.to_str()) == Some(target_name) {
            return Some(path);
        }
        if path.is_dir() {
            dirs.push(path);
        }
    }
    dirs.sort();
    for sub in dirs {
        if let Some(found) = find_file_recursive(&sub, target_name) {
            return Some(found);
        }
    }
    None
}

pub fn doctor(config: &Value) -> Result<Value, String> {
    if config.get("speech_backend").and_then(Value::as_str) != Some("nemo") {
        return Ok(json!({"requested": "non_nemo", "placement": "not_probed"}));
    }
    let sdk = config
        .get("native_sdk")
        .and_then(Value::as_str)
        .ok_or_else(|| "Missing native_sdk in configuration".to_owned())?;
    let bin_name = if cfg!(windows) {
        "nemo-speech.exe"
    } else {
        "nemo-speech"
    };
    let binary = Path::new(sdk).join("bin").join(bin_name);
    let mut cmd = Command::new(&binary);
    cmd.args(["doctor", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000);
    }
    let output = cmd
        .output()
        .map_err(|e| format!("Failed running nemo-speech doctor: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "nemo-speech doctor failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let raw: Value =
        serde_json::from_slice(&output.stdout).map_err(|e| format!("Invalid doctor JSON: {e}"))?;
    let backend = config
        .get("native_backend")
        .and_then(Value::as_str)
        .unwrap_or("cpu");
    let features = &raw["features"];
    if features["backend_cuda"].as_bool() != Some(false) {
        return Err("Expected a verified CUDA-free native runtime".into());
    }
    let backend_flag = features[format!("backend_{backend}")]
        .as_bool()
        .unwrap_or(false);
    let accel = raw["accelerator_available"].as_bool().unwrap_or(false);
    if backend != "cpu" && (!backend_flag || !accel) {
        return Err(format!(
            "{backend} is unavailable; explicitly install/select the CPU profile to test CPU"
        ));
    }
    let gpu = config.get("gpu").and_then(Value::as_i64).unwrap_or(-1);
    let devices = raw["devices"].as_array().cloned().unwrap_or_default();
    let selected = devices
        .iter()
        .find(|d| d["index"].as_i64() == Some(gpu) && d["type"].as_str() == Some("gpu"))
        .cloned();
    if backend != "cpu" && selected.is_none() {
        return Err(format!("GPU index {gpu} is not a reported GPU"));
    }
    if backend == "cpu" && gpu != -1 {
        return Err("CPU profile must use gpu=-1".into());
    }
    Ok(json!({
        "version": raw["version"],
        "requested": backend,
        "cuda_compiled": false,
        "selected_device": selected,
        "devices": devices,
        "placement": "explicit_device_requested; per_operator_offload_not_measured",
        "warnings": raw["runtime_warnings"],
    }))
}

pub fn install_nemotron(
    root: &Path,
    backend: &str,
    translation: bool,
    diarization_model: &str,
    allow_network: bool,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<Value, String> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let plat = platform_key();
    let key = format!("{plat}-{backend}");
    let expected_nemo =
        nemo_hash(&key).ok_or_else(|| format!("No pinned CUDA-free NeMo runtime for {key}"))?;
    let ext = if key.starts_with("windows") {
        "zip"
    } else {
        "tar.gz"
    };
    let nemo_name = format!("nemo-speech-{NEMO_VERSION}-{key}.{ext}");
    let nemo_url = format!(
        "https://github.com/NVIDIA/NeMo-Speech.cpp/releases/download/v{NEMO_VERSION}/{nemo_name}"
    );
    let sdk_dir = root.join("runtimes").join(format!("nemo-{key}"));
    let sdk = if sdk_dir.join(".complete").is_file() {
        sdk_dir
    } else {
        let nemo_archive = download_verified(
            &nemo_url,
            &root.join("downloads").join(&nemo_name),
            expected_nemo,
            allow_network,
            cancelled,
            progress,
        )?;
        progress(&format!("Extracting {nemo_name}…"));
        extract_verified(&nemo_archive, &sdk_dir)?
    };

    let speech_url = format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        NEMOTRON_MODEL.repo, NEMOTRON_MODEL.revision, NEMOTRON_MODEL.file
    );
    let speech_path = download_verified(
        &speech_url,
        &root.join("models").join(NEMOTRON_MODEL.file),
        NEMOTRON_MODEL.sha256,
        allow_network,
        cancelled,
        progress,
    )?;

    if diarization_model == DIAR_MODEL.repo {
        let diar_url = format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            DIAR_MODEL.repo, DIAR_MODEL.revision, DIAR_MODEL.file
        );
        download_verified(
            &diar_url,
            &root.join("models").join(DIAR_MODEL.file),
            DIAR_MODEL.sha256,
            allow_network,
            cancelled,
            progress,
        )?;
    }

    let mut cfg = json!({
        "type": "configure",
        "speech_backend": "nemo",
        "speech_identity": "nemotron",
        "native_backend": backend,
        "native_sdk": sdk.to_string_lossy(),
        "speech_model": speech_path.to_string_lossy(),
        "gpu": if backend == "cpu" { -1 } else { 0 },
        "nemotron_right_context": 3,
        "source_language": "fr",
        "targets": if translation { json!(["English"]) } else { json!([]) },
        "translation_backend": "llama",
        "translation_model_type": "hunyuan_v1_dense",
        "allow_downloads": false,
        "cache_dir": root.join("models").to_string_lossy(),
        "silence_threshold": 0.008,
    });

    if translation {
        let (model, server) = install_translation(
            &root,
            backend,
            Some(&sdk),
            allow_network,
            cancelled,
            progress,
        )?;
        cfg["translation_model"] = json!(model);
        cfg["llama_server"] = json!(server);
    }

    Ok(cfg)
}

pub fn install_cohere(
    root: &Path,
    variant: CohereModel,
    backend: &str,
    allow_network: bool,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<Value, String> {
    let root = root.canonicalize().unwrap_or_else(|_| root.to_path_buf());
    let (platform, checksum) = cohere_archive();
    let library = cohere_library(&root, platform);
    let sdk = library.parent().expect("transcribe runtime directory");
    let marker = sdk.join(".complete");
    if !marker.is_file() || !library.is_file() {
        let archive = format!("transcribe-native-{COHERE_VERSION}-{platform}.tar.gz");
        let downloaded = download_verified(
            &format!(
                "https://github.com/handy-computer/transcribe.cpp/releases/download/v{COHERE_VERSION}/{archive}"
            ),
            &root.join("downloads").join(&archive),
            checksum,
            allow_network,
            cancelled,
            progress,
        )?;
        if marker.is_file() {
            fs::remove_file(&marker)
                .map_err(|error| format!("Could not reset Cohere runtime: {error}"))?;
        }
        progress(&format!("Extracting {archive}…"));
        extract_verified(&downloaded, sdk)?;
    }
    if !library.is_file() {
        return Err(
            "The verified Cohere runtime archive contains no library for this platform.".into(),
        );
    }
    let weights = variant.weights();
    let model = download_verified(
        &format!(
            "https://huggingface.co/{}/resolve/{}/{}",
            weights.repo, weights.revision, weights.file
        ),
        &root.join("models").join(weights.file),
        weights.sha256,
        allow_network,
        cancelled,
        progress,
    )?;
    Ok(json!({
        "type": "configure",
        "speech_backend": variant.identity(),
        "speech_identity": variant.identity(),
        "native_backend": backend,
        "native_sdk": library,
        "speech_model": model,
        "gpu": if backend == "cpu" { -1 } else { 0 },
        "cache_dir": root.join("models"),
        "allow_downloads": false,
        "translation_backend": "llama",
        "translation_model_type": "hunyuan_v1_dense",
    }))
}

/// Keep the verified speech configuration usable when optional translation assets fail.
/// Dictation needs its requested output language and must fail closed.
pub fn configure_translation(
    cfg: &mut Value,
    root: &Path,
    backend: &str,
    allow_network: bool,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(), String> {
    let sdk = cfg["native_sdk"]
        .as_str()
        .filter(|_| cfg["speech_backend"] == "nemo")
        .map(Path::new);
    match install_translation(root, backend, sdk, allow_network, cancelled, progress) {
        Ok((model, server)) => {
            cfg["translation_model"] = json!(model);
            cfg["llama_server"] = json!(server);
        }
        Err(e) if cancelled.load(Ordering::Relaxed) || cfg["dictation"] == true => return Err(e),
        Err(e) => {
            cfg["translation_warning"] = json!(format!(
                "Translation unavailable. Original captions continue. {e}"
            ));
            cfg["targets"] = json!([]);
        }
    }
    Ok(())
}

pub fn install_translation(
    root: &Path,
    backend: &str,
    #[cfg_attr(not(windows), allow(unused_variables))] nemo_sdk: Option<&Path>,
    allow_network: bool,
    cancelled: &AtomicBool,
    progress: &(dyn Fn(&str) + Send + Sync),
) -> Result<(PathBuf, PathBuf), String> {
    let tx_url = format!(
        "https://huggingface.co/{}/resolve/{}/{}",
        HY_MT2_MODEL.repo, HY_MT2_MODEL.revision, HY_MT2_MODEL.file
    );
    let tx_path = download_verified(
        &tx_url,
        &root.join("models").join(HY_MT2_MODEL.file),
        HY_MT2_MODEL.sha256,
        allow_network,
        cancelled,
        progress,
    )?;
    let plat = platform_key();
    let llama_key = if plat == "macos-aarch64" {
        plat.to_owned()
    } else {
        format!("{plat}-{backend}")
    };
    let (suffix, checksum) = llama_asset(&llama_key)
        .ok_or_else(|| format!("No pinned translation runtime for {llama_key}"))?;
    let llama_name = format!("llama-{LLAMA_TAG}-bin-{suffix}");
    let llama_url =
        format!("https://github.com/ggml-org/llama.cpp/releases/download/{LLAMA_TAG}/{llama_name}");
    let llama_target = root.join("runtimes").join(format!("llama-{llama_key}"));
    let llama_dir = if llama_target.join(".complete").is_file() {
        llama_target
    } else {
        let llama_archive = download_verified(
            &llama_url,
            &root.join("downloads").join(&llama_name),
            checksum,
            allow_network,
            cancelled,
            progress,
        )?;
        progress(&format!("Extracting {llama_name}…"));
        extract_verified(&llama_archive, &llama_target)?
    };
    let server_name = if cfg!(windows) {
        "llama-server.exe"
    } else {
        "llama-server"
    };
    let server = find_file_recursive(&llama_dir, server_name)
        .ok_or_else(|| "Pinned llama release contains no llama-server".to_owned())?;
    #[cfg(windows)]
    if let (Some(parent), Some(sdk)) = (server.parent(), nemo_sdk) {
        seed_windows_crt(&sdk.join("bin"), parent);
    }

    Ok((tx_path, server))
}

#[cfg(windows)]
pub fn seed_windows_crt(source: &Path, destination: &Path) {
    let Ok(entries) = fs::read_dir(source) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let lower = name.to_string_lossy().to_ascii_lowercase();
        if lower.ends_with(".dll")
            && (lower.starts_with("msvcp140")
                || lower.starts_with("vcruntime140")
                || lower == "concrt140.dll"
                || lower == "vcomp140.dll")
        {
            let target = destination.join(&name);
            if !target.is_file() {
                let _ = fs::copy(entry.path(), target);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use zip::write::SimpleFileOptions;

    fn temp_dir(label: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "captionflow-assets-{label}-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn offline_verification_accepts_matching_sha256_and_rejects_tampering() {
        let dir = temp_dir("sha");
        let file = dir.join("model.gguf");
        fs::write(&file, b"hello captionflow").unwrap();
        let expected = sha256_file(&file).unwrap();
        let cancel = AtomicBool::new(false);

        let ok = download_verified(
            "https://example.invalid/x",
            &file,
            &expected,
            false,
            &cancel,
            &|_| {},
        );
        assert!(ok.is_ok());

        let bad = download_verified(
            "https://example.invalid/x",
            &file,
            "0000000000000000000000000000000000000000000000000000000000000000",
            false,
            &cancel,
            &|_| {},
        );
        assert!(bad.is_err());
        assert!(bad.unwrap_err().contains("checksum verification"));

        let missing = download_verified(
            "https://example.invalid/x",
            &dir.join("absent.gguf"),
            &expected,
            false,
            &cancel,
            &|_| {},
        );
        assert!(missing.is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn zip_extraction_unwraps_root_dir_and_rejects_traversal() {
        let dir = temp_dir("zip");
        let safe_zip = dir.join("safe.zip");
        {
            let f = File::create(&safe_zip).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file("bundle/bin/llama-server", SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"binary").unwrap();
            w.finish().unwrap();
        }
        let dest = dir.join("out");
        extract_verified(&safe_zip, &dest).unwrap();
        assert!(dest.join(".complete").is_file());
        assert_eq!(fs::read(dest.join("bin/llama-server")).unwrap(), b"binary");

        let evil_zip = dir.join("evil.zip");
        {
            let f = File::create(&evil_zip).unwrap();
            let mut w = zip::ZipWriter::new(f);
            w.start_file("../escape.txt", SimpleFileOptions::default())
                .unwrap();
            w.write_all(b"nope").unwrap();
            w.finish().unwrap();
        }
        let err = extract_verified(&evil_zip, &dir.join("evil-out")).unwrap_err();
        assert!(err.contains("Unsafe archive path"));
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn seed_bundled_data_copies_complete_files_and_skips_partials() {
        let dir = temp_dir("seed");
        let bundled = dir.join("portable/data/models");
        fs::create_dir_all(&bundled).unwrap();
        fs::write(bundled.join("a.gguf"), b"ok").unwrap();
        fs::write(bundled.join("b.gguf.partial"), b"partial").unwrap();

        let dst = dir.join("user-data");
        seed_bundled_data(&dir, &dst);
        assert_eq!(fs::read(dst.join("models/a.gguf")).unwrap(), b"ok");
        assert!(!dst.join("models/b.gguf.partial").exists());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn missing_translation_preserves_speech_except_for_dictation() {
        let dir = temp_dir("translation-offline");
        let cancel = AtomicBool::new(false);
        let mut cfg = json!({"speech_model":"local","targets":["French"]});
        configure_translation(&mut cfg, &dir, "cpu", false, &cancel, &|_| {}).unwrap();
        assert_eq!(cfg["speech_model"], "local");
        assert_eq!(cfg["targets"], json!([]));
        assert!(cfg["translation_warning"].is_string());
        cfg["dictation"] = json!(true);
        assert!(configure_translation(&mut cfg, &dir, "cpu", false, &cancel, &|_| {}).is_err());
        let _ = fs::remove_dir_all(dir);
    }
}
