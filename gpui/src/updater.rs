//! Signed component updates. Stage a complete verified installation beside the
//! current one, drain capture, then let a separate process swap and relaunch it.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use ed25519_dalek::{Signature, VerifyingKey};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    fs::{self, File},
    io::{Read, Write},
    path::{Component as PathComponent, Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;
const PUBLIC_KEY: &str = "yTp27s/gWvh5/qBk/I6/IcszfL0oPFANbj1ffM+QDiQ=";
const ORIGIN: &str = "https://h.gskrd.me/apps/captionflow/releases/";
const METADATA: &str = include_str!("../../Sources/CaptionFlow/Resources/worker/release.json");
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Manifest {
    schema: u32,
    platform: String,
    version: String,
    sequence: u64,
    expires: u64,
    components: BTreeMap<String, Component>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Component {
    url: String,
    sha256: String,
    size: u64,
    files: Vec<Entry>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
struct Entry {
    path: String,
    sha256: String,
    size: u64,
    mode: u32,
    #[serde(default)]
    symlink: Option<String>,
}
#[derive(Clone, Default, PartialEq)]
pub struct Status {
    pub phase: String,
    pub message: String,
    pub version: String,
    pub bytes: u64,
    envelope: Option<String>,
    stage: Option<PathBuf>,
}
pub struct Updates {
    state: Arc<Mutex<Status>>,
    online: Arc<AtomicBool>,
    offline_only: bool,
    root: PathBuf,
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs()
}
fn platform() -> &'static str {
    if cfg!(target_os = "windows") {
        "windows-x86_64"
    } else if cfg!(target_os = "linux") {
        "linux-x86_64"
    } else if cfg!(target_arch = "aarch64") {
        "macos-aarch64"
    } else {
        "macos-x86_64"
    }
}
fn sequence() -> u64 {
    serde_json::from_str::<serde_json::Value>(METADATA).unwrap()["sequence"]
        .as_u64()
        .unwrap()
}
mod manifest;
use manifest::*;
mod download;
use download::*;
mod stage;
use stage::*;
fn app_root() -> Result<PathBuf> {
    let executable = std::env::current_exe()?;
    #[cfg(target_os = "macos")]
    {
        Ok(executable
            .parent()
            .and_then(Path::parent)
            .and_then(Path::parent)
            .ok_or("Not an app bundle")?
            .to_path_buf())
    }
    #[cfg(not(target_os = "macos"))]
    {
        Ok(executable
            .parent()
            .ok_or("Missing install folder")?
            .to_path_buf())
    }
}
impl Updates {
    pub fn new() -> Self {
        let root = app_root().expect("application path");
        let offline_only = crate::paths::is_offline_only(Some(&root));
        Self {
            state: Arc::new(Mutex::new(Status::default())),
            online: Arc::new(AtomicBool::new(false)),
            offline_only,
            root,
        }
    }
    pub fn status(&self) -> Status {
        self.state.lock().unwrap().clone()
    }
    pub fn online(&self) -> bool {
        !self.offline_only && self.online.load(Ordering::SeqCst)
    }
    pub fn set_online(&self, value: bool) {
        let value = !self.offline_only && value;
        let previous = self.online.swap(value, Ordering::SeqCst);
        if value && !previous {
            self.check();
        } else if !value && previous {
            *self.state.lock().unwrap() = Status::default();
        }
    }
    pub fn dismiss(&self) {
        self.state.lock().unwrap().message.clear();
    }
    pub fn check(&self) {
        if self.offline_only {
            return;
        }
        if cfg!(target_os = "linux") {
            let mut state = self.state.lock().unwrap();
            state.phase = "current".into();
            state.message = "Linux preview updates are available on GitHub Releases".into();
            return;
        }
        if !self.online() {
            return;
        }
        {
            let mut state = self.state.lock().unwrap();
            if ["checking", "downloading", "ready"].contains(&state.phase.as_str()) {
                return;
            }
            state.phase = "checking".into();
            state.message.clear();
        }
        let state = self.state.clone();
        let online = self.online.clone();
        let root = self.root.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<(String, Manifest, u64)> {
                check_consent(&online)?;
                let url = format!(
                    "https://h.gskrd.me/apps/captionflow/v2/releases/{}",
                    platform()
                );
                let mut reader = agent()
                    .get(url)
                    .header("User-Agent", "CaptionFlow-Updater")
                    .call()?
                    .into_body()
                    .into_reader()
                    .take(16 * 1024 * 1024 + 1);
                let mut envelope = String::new();
                reader.read_to_string(&mut envelope)?;
                if envelope.len() > 16 * 1024 * 1024 {
                    return Err("Oversized update manifest".into());
                }
                // A manual install can be newer than the signed component feed.
                // Only download and apply require strictly newer sequences.
                let manifest = decode(&envelope, platform(), 0, PUBLIC_KEY)?;
                if manifest.sequence <= sequence() {
                    return Ok((envelope, manifest, 0));
                }
                let bytes = manifest
                    .components
                    .values()
                    .filter(|c| !c.files.iter().all(|e| matches(&root, e)))
                    .map(|c| c.size)
                    .sum();
                Ok((envelope, manifest, bytes))
            })();
            let mut status = state.lock().unwrap();
            if !online.load(Ordering::SeqCst) {
                *status = Status::default();
                return;
            }
            match result {
                Ok((envelope, manifest, bytes)) if manifest.sequence > sequence() => {
                    status.phase = "available".into();
                    status.message = format!(
                        "CaptionFlow {} is available · {:.1} MB to download",
                        manifest.version,
                        bytes as f64 / 1e6
                    );
                    status.version = manifest.version;
                    status.bytes = bytes;
                    status.envelope = Some(envelope);
                }
                Ok(_) => {
                    *status = Status {
                        phase: "current".into(),
                        ..Status::default()
                    };
                }
                Err(error) => {
                    status.phase = "error".into();
                    status.message = format!("Update check unavailable: {error}");
                }
            }
        });
    }
    pub fn download(&self) {
        if !self.online() {
            return;
        }
        let envelope;
        {
            let mut state = self.state.lock().unwrap();
            if state.phase != "available" {
                return;
            }
            envelope = state.envelope.clone().unwrap();
            state.phase = "downloading".into();
            state.message = "Downloading changed components…".into();
        }
        let state = self.state.clone();
        let online = self.online.clone();
        let root = self.root.clone();
        std::thread::spawn(move || {
            let result = (|| -> Result<PathBuf> {
                let manifest = decode(&envelope, platform(), sequence(), PUBLIC_KEY)?;
                let token = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
                let stage = root
                    .parent()
                    .ok_or("Missing application parent")?
                    .join(format!(".CaptionFlow-update-{token}"));
                fs::create_dir(&stage)?;
                let outcome = (|| -> Result<()> {
                    let app = stage.join(root.file_name().ok_or("Missing application name")?);
                    fs::create_dir(&app)?;
                    for (name, component) in &manifest.components {
                        check_consent(&online)?;
                        state.lock().unwrap().message = format!("Preparing {name}…");
                        if component.files.iter().all(|entry| matches(&root, entry)) {
                            for entry in &component.files {
                                check_consent(&online)?;
                                if entry.symlink.is_none() {
                                    write_entry(&app, entry, File::open(root.join(&entry.path))?)?;
                                } else {
                                    write_entry(&app, entry, std::io::empty())?;
                                }
                            }
                        } else {
                            let archive = stage.join(format!("{}.zip", component.sha256));
                            fetch(
                                &component.url,
                                &archive,
                                component.size,
                                &component.sha256,
                                &online,
                            )?;
                            unpack(&archive, &app, component)?;
                            fs::remove_file(archive)?;
                        }
                    }
                    verify_tree(&app, &manifest)?;
                    check_consent(&online)?;
                    fs::write(stage.join("manifest.json"), &envelope)?;
                    Ok(())
                })();
                if let Err(error) = outcome {
                    let _ = fs::remove_dir_all(&stage);
                    return Err(error);
                }
                Ok(stage)
            })();
            let mut status = state.lock().unwrap();
            match result {
                Ok(stage) => {
                    status.phase = "ready".into();
                    status.message =
                        "Update verified. Restart to install; your models and settings are kept."
                            .into();
                    status.stage = Some(stage);
                }
                Err(error) => {
                    status.phase = "error".into();
                    status.message = format!("Update stopped: {error}");
                }
            }
        });
    }
    pub fn launch_helper(&self) -> Result<()> {
        check_consent(&self.online)?;
        let status = self.status();
        let stage = status.stage.ok_or("No verified update is ready")?;
        let helper = stage.join(if cfg!(windows) {
            "CaptionFlowUpdater.exe"
        } else {
            "CaptionFlowUpdater"
        });
        fs::copy(std::env::current_exe()?, &helper)?;
        let mut command = Command::new(helper);
        command
            .arg("--apply-update")
            .arg(&stage)
            .arg(&self.root)
            .arg(std::process::id().to_string());
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            command.creation_flags(0x08000000);
        }
        command.spawn()?;
        Ok(())
    }
    pub fn failed(&self, message: String) {
        let mut state = self.state.lock().unwrap();
        state.phase = "error".into();
        state.message = message;
    }
}
#[cfg(unix)]
pub(crate) fn process_exists(pid: u32) -> bool {
    unsafe { libc::kill(pid as i32, 0) == 0 }
}
#[cfg(windows)]
pub(crate) fn process_exists(pid: u32) -> bool {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid);
        if handle.is_null() {
            return false;
        }
        let mut code = 0;
        let ok = GetExitCodeProcess(handle, &mut code);
        CloseHandle(handle);
        ok != 0 && code == 259
    }
}
mod install;
#[cfg(all(test, windows))]
use install::*;
pub use install::{acknowledge_launch, run_helper};
#[cfg(test)]
mod tests {
    use super::*;
    use ed25519_dalek::{Signer, SigningKey};
    #[cfg(windows)]
    #[test]
    fn helper_releases_inherited_install_directory_lock() {
        const CHILD: &str = "CAPTIONFLOW_DIRECTORY_LOCK_TEST";
        if let Some(directory) = std::env::var_os(CHILD) {
            let base = PathBuf::from(directory);
            let root = base.join("CaptionFlow");
            let stage = base.join(".CaptionFlow-update-test");
            assert_eq!(
                std::env::current_dir().unwrap().canonicalize().unwrap(),
                root.canonicalize().unwrap()
            );
            assert!(fs::rename(&root, stage.join("locked")).is_err());
            leave_installation_directory(&stage).unwrap();
            preserve_uninstaller(&root, &stage.join("CaptionFlow")).unwrap();
            retire_installation(&root, &stage.join("previous")).unwrap();
            fs::rename(stage.join("CaptionFlow"), &root).unwrap();
            assert_eq!(fs::read(root.join("version")).unwrap(), b"new");
            assert_eq!(
                fs::read(root.join("Uninstall.exe")).unwrap(),
                b"installed uninstaller"
            );
            assert_eq!(fs::read(stage.join("previous/version")).unwrap(), b"old");
            return;
        }
        let base =
            std::env::temp_dir().join(format!("captionflow-lock-test-{}", std::process::id()));
        let root = base.join("CaptionFlow");
        let stage = base.join(".CaptionFlow-update-test");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(stage.join("CaptionFlow")).unwrap();
        fs::write(root.join("version"), b"old").unwrap();
        fs::write(root.join("Uninstall.exe"), b"installed uninstaller").unwrap();
        fs::write(stage.join("CaptionFlow/version"), b"new").unwrap();
        let status = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "updater::tests::helper_releases_inherited_install_directory_lock",
                "--nocapture",
            ])
            .env(CHILD, &base)
            .current_dir(&root)
            .status()
            .unwrap();
        assert!(status.success());
        fs::remove_dir_all(base).unwrap();
    }
    fn fixture() -> (SigningKey, Manifest) {
        let key = SigningKey::from_bytes(&[17; 32]);
        let entry = Entry {
            path: "Contents/worker.py".into(),
            sha256: digest(b"new worker"),
            size: 10,
            mode: 0o644,
            symlink: None,
        };
        let component = Component {
            url: format!("{ORIGIN}CaptionFlow-9.0.0-worker.zip"),
            sha256: "a".repeat(64),
            size: 100,
            files: vec![entry],
        };
        (
            key,
            Manifest {
                schema: 2,
                platform: platform().into(),
                version: "9.0.0".into(),
                sequence: sequence() + 1,
                expires: now() + 3600,
                components: BTreeMap::from([("worker".into(), component)]),
            },
        )
    }
    fn envelope(key: &SigningKey, manifest: &Manifest) -> String {
        let payload = serde_json::to_vec(manifest).unwrap();
        serde_json::json!({"payload":STANDARD.encode(&payload),"signature":STANDARD.encode(key.sign(&payload).to_bytes())}).to_string()
    }
    fn accept(key: &SigningKey, manifest: &Manifest) -> bool {
        decode(
            &envelope(key, manifest),
            platform(),
            sequence(),
            &STANDARD.encode(key.verifying_key().to_bytes()),
        )
        .is_ok()
    }
    #[test]
    fn signed_updates_reject_tampering_replay_wrong_platform_and_expiration() {
        let (key, mut manifest) = fixture();
        assert!(accept(&key, &manifest));
        let signed = envelope(&key, &manifest).replace("signature", "bad-signature");
        assert!(decode(&signed, platform(), sequence(), PUBLIC_KEY).is_err());
        manifest.sequence = sequence();
        assert!(!accept(&key, &manifest));
        manifest.sequence += 1;
        manifest.platform = "wrong".into();
        assert!(!accept(&key, &manifest));
        manifest.platform = platform().into();
        manifest.expires = now() - 1;
        assert!(!accept(&key, &manifest));
        manifest.expires = now() + 3600;
        manifest.components.get_mut("worker").unwrap().url =
            "https://example.org/worker.zip".into();
        assert!(!accept(&key, &manifest));
    }
    #[test]
    fn older_signed_feed_can_be_checked_but_never_installed() {
        let (key, mut manifest) = fixture();
        manifest.sequence = sequence() - 1;
        let signed = envelope(&key, &manifest);
        let public_key = STANDARD.encode(key.verifying_key().to_bytes());
        let checked = decode(&signed, platform(), 0, &public_key).unwrap();
        assert!(checked.sequence < sequence());
        assert!(decode(&signed, platform(), sequence(), &public_key).is_err());
    }
    #[test]
    fn update_paths_reject_traversal_duplicates_and_symlink_ancestors() {
        let (key, mut manifest) = fixture();
        for bad in [
            "../outside",
            "/absolute",
            "C:/outside",
            "worker/../../outside",
            "worker\\file",
            "worker//file",
            "worker/./file",
        ] {
            manifest.components.get_mut("worker").unwrap().files[0].path = bad.into();
            assert!(!accept(&key, &manifest), "accepted {bad}");
        }
        let (_, mut manifest) = fixture();
        let mut duplicate = manifest.components["worker"].files[0].clone();
        duplicate.path = duplicate.path.to_uppercase();
        manifest
            .components
            .get_mut("worker")
            .unwrap()
            .files
            .push(duplicate);
        assert!(!accept(&key, &manifest));
        let (_, mut manifest) = fixture();
        let entry = &mut manifest.components.get_mut("worker").unwrap().files[0];
        entry.symlink = Some("../../escape".into());
        entry.size = 12;
        entry.sha256 = digest(b"../../escape");
        assert!(!accept(&key, &manifest));
    }
    #[test]
    fn unchanged_component_files_are_reused_and_stale_files_are_excluded() {
        let (_, manifest) = fixture();
        let root = std::env::temp_dir().join(format!(
            "captionflow-update-test-{}-{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let installed = root.join("installed");
        let staged = root.join("staged");
        fs::create_dir_all(installed.join("Contents")).unwrap();
        fs::create_dir_all(&staged).unwrap();
        let entry = &manifest.components["worker"].files[0];
        write_entry(&installed, entry, &b"new worker"[..]).unwrap();
        fs::write(installed.join("obsolete"), b"old").unwrap();
        assert!(matches(&installed, entry));
        write_entry(
            &staged,
            entry,
            File::open(installed.join(&entry.path)).unwrap(),
        )
        .unwrap();
        assert!(matches(&staged, entry));
        assert!(!staged.join("obsolete").exists());
        fs::write(installed.join(&entry.path), b"corruption").unwrap();
        assert!(!matches(&installed, entry));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn archive_unpack_rejects_extra_files_and_wrong_content() {
        use zip::write::SimpleFileOptions;
        let (_, manifest) = fixture();
        let component = &manifest.components["worker"];
        let root =
            std::env::temp_dir().join(format!("captionflow-archive-test-{}", std::process::id()));
        fs::create_dir_all(&root).unwrap();
        let archive = root.join("component.zip");
        let mut zip = zip::ZipWriter::new(File::create(&archive).unwrap());
        zip.start_file("../escape", SimpleFileOptions::default())
            .unwrap();
        zip.write_all(b"new worker").unwrap();
        zip.finish().unwrap();
        assert!(unpack(&archive, &root.join("stage"), component).is_err());
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn revoked_consent_stops_downloads_before_network_access() {
        let online = AtomicBool::new(false);
        assert!(
            fetch(
                "https://example.org/",
                Path::new("must-not-exist"),
                1,
                &"a".repeat(64),
                &online
            )
            .is_err()
        );
    }
    #[test]
    fn dismiss_clears_update_message_without_discarding_phase() {
        let updates = Updates {
            state: Arc::new(Mutex::new(Status {
                phase: "error".into(),
                message:
                    "Update check unavailable: Update version, platform or expiration is invalid"
                        .into(),
                version: String::new(),
                bytes: 0,
                envelope: None,
                stage: None,
            })),
            online: Arc::new(AtomicBool::new(true)),
            offline_only: false,
            root: PathBuf::from("/tmp"),
        };
        updates.dismiss();
        let status = updates.status();
        assert!(status.message.is_empty());
        assert_eq!(status.phase, "error");
        updates.set_online(false);
        assert!(updates.status() == Status::default());
    }
    #[test]
    fn offline_only_updater_stays_offline() {
        let updates = Updates {
            state: Arc::new(Mutex::new(Status::default())),
            online: Arc::new(AtomicBool::new(false)),
            offline_only: true,
            root: PathBuf::from("/tmp"),
        };
        updates.set_online(true);
        updates.check();
        assert!(!updates.online());
        assert!(updates.status() == Status::default());
    }
}
