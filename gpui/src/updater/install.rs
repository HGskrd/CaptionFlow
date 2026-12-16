use super::*;

fn launch(root: &Path, stage: Option<&Path>) -> std::io::Result<std::process::Child> {
    let binary = if cfg!(target_os = "macos") {
        "Contents/MacOS/CaptionFlowGPUI"
    } else if cfg!(windows) {
        "CaptionFlowGPUI.exe"
    } else {
        "start-captionflow.sh"
    };
    let mut command = Command::new(root.join(binary));
    command.current_dir(root);
    if let Some(stage) = stage {
        command.arg("--ack-update").arg(stage);
    }
    command.spawn()
}

// Called only after the engine loads and GPUI creates its first window.
pub fn acknowledge_launch() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    if args.next().is_none_or(|a| a != "--ack-update") {
        return Ok(());
    }
    let stage = PathBuf::from(args.next().ok_or("Missing update path")?).canonicalize()?;
    if stage.parent() != app_root()?.canonicalize()?.parent()
        || !stage
            .file_name()
            .is_some_and(|name| name.to_string_lossy().starts_with(".CaptionFlow-update-"))
    {
        return Err("Invalid launch directory".into());
    }
    let manifest = decode(
        &fs::read_to_string(stage.join("manifest.json"))?,
        platform(),
        sequence().saturating_sub(1),
        PUBLIC_KEY,
    )?;
    if manifest.sequence != sequence() || manifest.version != env!("CARGO_PKG_VERSION") {
        return Err("Installed version differs from signed release".into());
    }
    File::create_new(stage.join(format!("ready-{}", std::process::id())))?;
    Ok(())
}

fn wait_for_window(child: &mut std::process::Child, stage: &Path) -> Result<()> {
    let ready = stage.join(format!("ready-{}", child.id()));
    for _ in 0..600 {
        let exited = child.try_wait()?.is_some();
        if ready.is_file() {
            return Ok(());
        }
        if exited {
            return Err("Replacement closed before opening a window".into());
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    Err("Replacement did not acknowledge startup".into())
}
pub(super) fn leave_installation_directory(stage: &Path) -> Result<()> {
    // Windows locks a process's current directory against renaming. The helper
    // can inherit the install directory from a shortcut or portable launcher.
    // This runs before GPUI or any other threads are started in the helper.
    std::env::set_current_dir(stage)?;
    Ok(())
}
#[cfg(windows)]
pub(super) fn preserve_uninstaller(root: &Path, app: &Path) -> Result<()> {
    // NSIS creates this at install time, so it is absent from the component
    // archives. Keep the installed uninstaller when replacing the app tree.
    let existing = root.join("Uninstall.exe");
    let destination = app.join("Uninstall.exe");
    if !destination.exists() {
        match fs::symlink_metadata(&existing) {
            Ok(info) if info.file_type().is_file() => {
                fs::copy(existing, destination)?;
            }
            Ok(_) => return Err("The installed uninstaller is not a regular file".into()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}
pub(super) fn retire_installation(root: &Path, backup: &Path) -> std::io::Result<()> {
    for attempt in 0..50 {
        match fs::rename(root, backup) {
            Ok(()) => return Ok(()),
            Err(error)
                if cfg!(windows)
                    && matches!(error.raw_os_error(), Some(5 | 32 | 33))
                    && attempt < 49 =>
            {
                // The caption engine or a scanner may still be closing files.
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(error) => return Err(error),
        }
    }
    unreachable!()
}
pub fn run_helper() -> bool {
    let args = std::env::args_os().collect::<Vec<_>>();
    if args.get(1).is_none_or(|a| a != "--apply-update") {
        return false;
    }
    let result = (|| -> Result<()> {
        if args.len() != 5 {
            return Err("Invalid updater arguments".into());
        }
        let stage = PathBuf::from(&args[2]).canonicalize()?;
        let root = PathBuf::from(&args[3]).canonicalize()?;
        if stage.parent() != root.parent()
            || !stage
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with(".CaptionFlow-update-")
        {
            return Err("Invalid staging directory".into());
        }
        leave_installation_directory(&stage)?;
        let pid: u32 = args[4].to_string_lossy().parse()?;
        for _ in 0..1200 {
            if !process_exists(pid) {
                break;
            }
            std::thread::sleep(Duration::from_millis(100));
        }
        if process_exists(pid) {
            return Err("CaptionFlow did not finish shutting down".into());
        }
        let manifest = decode(
            &fs::read_to_string(stage.join("manifest.json"))?,
            platform(),
            sequence(),
            PUBLIC_KEY,
        )?;
        let app = stage.join(root.file_name().unwrap());
        verify_tree(&app, &manifest)?;
        #[cfg(windows)]
        preserve_uninstaller(&root, &app)?;
        for entry in fs::read_dir(&stage)? {
            if entry?.file_name().to_string_lossy().starts_with("ready-") {
                return Err("Stale launch acknowledgement".into());
            }
        }
        let backup = stage.join("previous");
        retire_installation(&root, &backup)?;
        if let Err(error) = fs::rename(&app, &root) {
            fs::rename(&backup, &root)?;
            return Err(error.into());
        }
        let startup = match launch(&root, Some(&stage)) {
            Ok(mut child) => {
                let result = wait_for_window(&mut child, &stage);
                if result.is_err() && child.try_wait()?.is_none() {
                    child.kill()?;
                    child.wait()?;
                }
                result
            }
            Err(error) => Err(error.into()),
        };
        if let Err(error) = startup {
            fs::rename(&root, &app)?;
            fs::rename(&backup, &root)?;
            let _ = launch(&root, None);
            return Err(error);
        }
        // Keep the backup even after acknowledgement for manual recovery.
        fs::write(
            stage.join("installed.json"),
            serde_json::to_vec(
                &serde_json::json!({"version":manifest.version,"sequence":manifest.sequence,"root":root}),
            )?,
        )?;
        Ok(())
    })();
    if let Err(error) = result {
        let path = args
            .get(2)
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir);
        let _ = fs::write(path.join("update-error.txt"), error.to_string());
    }
    true
}
