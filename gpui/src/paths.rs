use std::{
    env, fs,
    path::{Path, PathBuf},
};

fn resolve_data_directory(
    override_dir: Option<PathBuf>,
    app_root: Option<&Path>,
    is_macos: bool,
    is_windows: bool,
    local_appdata: Option<PathBuf>,
    xdg_data_home: Option<PathBuf>,
    home: Option<PathBuf>,
) -> Option<PathBuf> {
    if let Some(value) = override_dir.filter(|value| !value.as_os_str().is_empty()) {
        return Some(value);
    }
    if is_macos {
        let edition = if is_cohere_only(app_root) {
            "CaptionFlow Offline"
        } else {
            "CaptionFlow"
        };
        return Some(
            home?
                .join("Library/Application Support")
                .join(edition)
                .join("GPUI"),
        );
    }
    if is_windows {
        if let Some(root) = app_root
            && root.join("portable").is_dir()
            && !root.join("Uninstall.exe").exists()
        {
            return Some(root.join("portable").join("data"));
        }
        return Some(
            local_appdata
                .filter(|value| !value.as_os_str().is_empty())
                .or(home)?
                .join(if is_cohere_only(app_root) {
                    "CaptionFlow Cohere Offline"
                } else {
                    "CaptionFlow"
                }),
        );
    }
    Some(
        xdg_data_home
            .filter(|value| !value.as_os_str().is_empty())
            .or_else(|| Some(home?.join(".local/share")))?
            .join(if is_cohere_only(app_root) {
                "captionflow-offline"
            } else {
                "captionflow"
            }),
    )
}

pub(crate) fn data_directory_for(app_root: Option<&Path>) -> Option<PathBuf> {
    let home = env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    resolve_data_directory(
        env::var_os("CAPTIONFLOW_DATA").map(PathBuf::from),
        app_root,
        cfg!(target_os = "macos"),
        cfg!(windows),
        env::var_os("LOCALAPPDATA").map(PathBuf::from),
        env::var_os("XDG_DATA_HOME").map(PathBuf::from),
        home,
    )
}

pub(crate) fn data_directory() -> Option<PathBuf> {
    let executable = env::current_exe().ok();
    data_directory_for(executable.as_deref().and_then(Path::parent))
}

fn marker_enabled(path: &Path, key: &str) -> bool {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| serde_json::from_str::<serde_json::Value>(&text).ok())
        .and_then(|value| value[key].as_bool())
        .unwrap_or(false)
}

fn bundled_marker(app_root: Option<&Path>, key: &str) -> bool {
    app_root.is_some_and(|root| {
        let mac_resources = if root.ends_with("Contents/MacOS") {
            root.join("../Resources")
        } else {
            root.join("Contents/Resources")
        };
        marker_enabled(&root.join("portable/data/offline-only.json"), key)
            || (cfg!(target_os = "macos")
                && marker_enabled(&mac_resources.join("offline/offline-only.json"), key))
    })
}

pub(crate) fn is_cohere_only(app_root: Option<&Path>) -> bool {
    bundled_marker(app_root, "cohere_only")
}

pub(crate) fn is_offline_only(app_root: Option<&Path>) -> bool {
    is_cohere_only(app_root)
        || bundled_marker(app_root, "offline_only")
        || data_directory_for(app_root)
            .is_some_and(|dir| marker_enabled(&dir.join("offline-only.json"), "offline_only"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_root(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!(
            "captionflow-paths-{label}-{}-{}",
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
    fn windows_portable_folder_stays_inside_portable_data() {
        let root = temp_root("portable");
        fs::create_dir_all(root.join("portable/data")).unwrap();

        let resolved = resolve_data_directory(
            None,
            Some(&root),
            false,
            true,
            Some(PathBuf::from("C:/Users/alice/AppData/Local")),
            None,
            Some(PathBuf::from("C:/Users/alice")),
        );
        assert_eq!(resolved, Some(root.join("portable/data")));

        // An NSIS installation places Uninstall.exe beside CaptionFlowGPUI.exe.
        fs::write(root.join("Uninstall.exe"), b"MZ").unwrap();
        let installed = resolve_data_directory(
            None,
            Some(&root),
            false,
            true,
            Some(PathBuf::from("C:/Users/alice/AppData/Local")),
            None,
            Some(PathBuf::from("C:/Users/alice")),
        );
        assert_eq!(
            installed,
            Some(PathBuf::from("C:/Users/alice/AppData/Local/CaptionFlow"))
        );

        // Explicit CAPTIONFLOW_DATA always takes precedence.
        let explicit = resolve_data_directory(
            Some(PathBuf::from("D:/CustomData")),
            Some(&root),
            false,
            true,
            Some(PathBuf::from("C:/Users/alice/AppData/Local")),
            None,
            Some(PathBuf::from("C:/Users/alice")),
        );
        assert_eq!(explicit, Some(PathBuf::from("D:/CustomData")));

        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn offline_only_marker_is_detected_in_bundled_data() {
        let root = temp_root("offline");
        let data = root.join("portable/data");
        fs::create_dir_all(&data).unwrap();
        assert!(!is_offline_only(Some(&root)));

        fs::write(data.join("offline-only.json"), r#"{"offline_only": true}"#).unwrap();
        assert!(is_offline_only(Some(&root)));

        fs::remove_dir_all(root).unwrap();
    }
}
