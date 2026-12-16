use super::*;
pub(super) fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}
pub(super) fn file_digest(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = [0; 1024 * 128];
    loop {
        let n = file.read(&mut buffer)?;
        if n == 0 {
            break;
        }
        hash.update(&buffer[..n]);
    }
    Ok(format!("{:x}", hash.finalize()))
}
pub(super) fn safe_path(value: &str) -> Result<PathBuf> {
    if value.is_empty()
        || value.contains(['\\', ':'])
        || value.starts_with('/')
        || value
            .split('/')
            .any(|s| s.is_empty() || s == "." || s == "..")
    {
        return Err("Invalid update path".into());
    }
    let path = PathBuf::from(value);
    if path
        .components()
        .any(|c| !matches!(c, PathComponent::Normal(_)))
    {
        return Err("Invalid update path".into());
    }
    Ok(path)
}
pub(super) fn valid_hash(hash: &str) -> bool {
    hash.len() == 64
        && hash
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}
pub(super) fn decode(envelope: &str, target: &str, minimum: u64, key: &str) -> Result<Manifest> {
    let value: serde_json::Value = serde_json::from_str(envelope)?;
    let payload = STANDARD.decode(value["payload"].as_str().ok_or("Missing payload")?)?;
    let signature = Signature::from_slice(
        &STANDARD.decode(value["signature"].as_str().ok_or("Missing signature")?)?,
    )?;
    let bytes: [u8; 32] = STANDARD
        .decode(key)?
        .try_into()
        .map_err(|_| "Invalid public key")?;
    VerifyingKey::from_bytes(&bytes)?.verify_strict(&payload, &signature)?;
    let manifest: Manifest = serde_json::from_slice(&payload)?;
    if manifest.schema != 2
        || manifest.platform != target
        || manifest.sequence <= minimum
        || manifest.expires <= now()
        || manifest.components.is_empty()
    {
        return Err("Update version, platform or expiration is invalid".into());
    }
    let mut paths = HashSet::new();
    let mut links = Vec::new();
    for (name, component) in &manifest.components {
        safe_path(name)?;
        if !["app", "worker", "python", "runtimes"].contains(&name.as_str())
            || component.files.is_empty()
            || !valid_hash(&component.sha256)
            || component.size == 0
            || component.size > 8 * 1024 * 1024 * 1024
        {
            return Err("Invalid update component".into());
        }
        let prefix = format!("{ORIGIN}CaptionFlow-{}-", manifest.version);
        let filename = component
            .url
            .strip_prefix(&prefix)
            .ok_or("Update outside the release origin")?;
        if !filename.ends_with(".zip") || filename.contains(['/', '?', '#', '%']) {
            return Err("Invalid component URL".into());
        }
        for entry in &component.files {
            let path = safe_path(&entry.path)?;
            if !paths.insert(entry.path.to_lowercase())
                || !valid_hash(&entry.sha256)
                || entry.size > 8 * 1024 * 1024 * 1024
                || entry.mode & !0o777 != 0
            {
                return Err("Invalid or duplicate update file".into());
            }
            if let Some(target) = &entry.symlink {
                if cfg!(windows) || target.contains(['\\', ':']) || Path::new(target).is_absolute()
                {
                    return Err("Unsafe update symlink".into());
                }
                let mut depth = path.parent().unwrap().components().count();
                for piece in Path::new(target).components() {
                    match piece {
                        PathComponent::ParentDir => {
                            if depth == 0 {
                                return Err("Escaping symlink".into());
                            }
                            depth -= 1;
                        }
                        PathComponent::Normal(_) => depth += 1,
                        PathComponent::CurDir => {}
                        _ => return Err("Unsafe symlink".into()),
                    }
                }
                if entry.size != target.len() as u64 || entry.sha256 != digest(target.as_bytes()) {
                    return Err("Invalid symlink digest".into());
                }
                links.push(PathBuf::from(path.to_string_lossy().to_lowercase()));
            }
        }
    }
    for path in &paths {
        if links
            .iter()
            .any(|link| Path::new(path).starts_with(link) && Path::new(path) != link)
        {
            return Err("File nested beneath a symlink".into());
        }
    }
    Ok(manifest)
}
pub(super) fn matches(root: &Path, entry: &Entry) -> bool {
    let path = root.join(&entry.path);
    let Ok(info) = fs::symlink_metadata(&path) else {
        return false;
    };
    if let Some(link) = &entry.symlink {
        return info.file_type().is_symlink()
            && fs::read_link(path).ok().as_deref() == Some(Path::new(link));
    }
    if !info.is_file() || info.len() != entry.size {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if info.permissions().mode() & 0o777 != entry.mode {
            return false;
        }
    }
    file_digest(&path).is_ok_and(|hash| hash == entry.sha256)
}
