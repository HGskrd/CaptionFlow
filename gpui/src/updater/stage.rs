use super::*;
pub(super) fn write_entry(root: &Path, entry: &Entry, source: impl Read) -> Result<()> {
    let path = root.join(safe_path(&entry.path)?);
    fs::create_dir_all(path.parent().unwrap())?;
    if let Some(target) = &entry.symlink {
        #[cfg(unix)]
        std::os::unix::fs::symlink(target, path)?;
        #[cfg(not(unix))]
        {
            let _ = target;
            return Err("Unsupported symlink".into());
        }
    } else {
        let mut file = File::create(&path)?;
        let count = std::io::copy(&mut source.take(entry.size + 1), &mut file)?;
        if count != entry.size {
            return Err("Wrong update file length".into());
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(path, fs::Permissions::from_mode(entry.mode))?;
        }
    }
    Ok(())
}
pub(super) fn unpack(archive: &Path, root: &Path, component: &Component) -> Result<()> {
    let mut zip = zip::ZipArchive::new(File::open(archive)?)?;
    if zip.len() != component.files.len() {
        return Err("Unexpected files in component".into());
    }
    let mut seen = HashSet::new();
    for index in 0..zip.len() {
        let mut member = zip.by_index(index)?;
        let entry = component
            .files
            .iter()
            .find(|entry| entry.path == member.name())
            .ok_or("Unknown archive member")?;
        if !seen.insert(entry.path.clone()) || member.size() != entry.size {
            return Err("Invalid archive member".into());
        }
        if let Some(link) = &entry.symlink {
            let mut value = Vec::new();
            (&mut member).take(entry.size + 1).read_to_end(&mut value)?;
            if value != link.as_bytes() {
                return Err("Wrong symlink target".into());
            }
        }
        write_entry(root, entry, member)?;
    }
    Ok(())
}
pub(super) fn verify_tree(root: &Path, manifest: &Manifest) -> Result<()> {
    for component in manifest.components.values() {
        for entry in &component.files {
            if !matches(root, entry) {
                return Err(format!("Update verification failed: {}", entry.path).into());
            }
        }
    }
    #[cfg(target_os = "macos")]
    if !Command::new("/usr/bin/codesign")
        .args(["--verify", "--deep", "--strict"])
        .arg(root)
        .status()?
        .success()
    {
        return Err("Updated app signature is invalid".into());
    }
    Ok(())
}
