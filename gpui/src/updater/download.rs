use super::*;
pub(super) fn check_consent(online: &AtomicBool) -> Result<()> {
    if online.load(Ordering::SeqCst) {
        Ok(())
    } else {
        Err("Update cancelled: local-only mode is enabled".into())
    }
}
pub(super) fn agent() -> ureq::Agent {
    ureq::Agent::new_with_config(
        ureq::Agent::config_builder()
            .https_only(true)
            .timeout_connect(Some(Duration::from_secs(15)))
            .timeout_global(Some(Duration::from_secs(20 * 60)))
            .build(),
    )
}
pub(super) fn fetch(
    url: &str,
    destination: &Path,
    size: u64,
    hash: &str,
    online: &AtomicBool,
) -> Result<()> {
    check_consent(online)?;
    if destination.is_file()
        && fs::metadata(destination)?.len() == size
        && file_digest(destination)? == hash
    {
        return Ok(());
    }
    let part = destination.with_extension("part");
    let outcome = (|| -> Result<()> {
        let mut reader = agent()
            .get(url)
            .header("User-Agent", "CaptionFlow-Updater")
            .call()?
            .into_body()
            .into_reader();
        let mut file = File::create(&part)?;
        let mut count = 0;
        let mut buffer = [0; 128 * 1024];
        loop {
            check_consent(online)?;
            let n = reader.read(&mut buffer)?;
            if n == 0 {
                break;
            }
            count += n as u64;
            if count > size {
                return Err("Oversized component download".into());
            }
            file.write_all(&buffer[..n])?;
        }
        file.sync_all()?;
        if count != size || file_digest(&part)? != hash {
            return Err("Component checksum mismatch".into());
        }
        fs::rename(&part, destination)?;
        Ok(())
    })();
    if outcome.is_err() {
        let _ = fs::remove_file(part);
    }
    outcome
}
