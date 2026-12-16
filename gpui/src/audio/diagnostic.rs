use super::*;
pub(super) fn save_report(
    (diagnostic, mode, echo): (&Path, &str, bool),
    status: &str,
    code: Option<&str>,
    elapsed: f64,
    dsp_seconds: f64,
    stats: CfAudioStats,
    metrics: &CaptureMetrics,
) {
    let ages: HashMap<String, f64> = metrics
        .seen
        .iter()
        .map(|(k, t)| {
            (
                k.to_string(),
                (t.elapsed().as_secs_f64() * 1000.0).round() / 1000.0,
            )
        })
        .collect();
    let report = json!({
        "schema": 1,
        "mode": mode,
        "echo_cancellation": echo && mode == "mixed",
        "sample_rate": SAMPLE_RATE,
        "inference_streams": 1,
        "alignment": "arrival-estimated with drift correction",
        "buffer_seconds": LATENCY_SECS,
        "status": status,
        "failure_code": code,
        "elapsed_seconds": elapsed,
        "dsp_seconds": dsp_seconds,
        "frames": stats.frames,
        "missing_mic": stats.missing_mic,
        "missing_system": stats.missing_system,
        "resyncs": stats.resyncs,
        "drift_samples": stats.drift_samples,
        "limited_frames": stats.limited_frames,
        "mic_rms": stats.mic_rms,
        "system_rms": stats.system_rms,
        "cleaned_mic_rms": stats.cleaned_mic_rms,
        "output_peak": stats.output_peak,
        "source_channels": metrics.channels,
        "source_peak_rms": metrics.peaks,
        "source_last_callback_age": ages,
    });
    if let Some(parent) = diagnostic.parent() {
        let _ = fs::create_dir_all(parent);
    }
    let tmp = diagnostic.with_extension("tmp");
    if let Ok(text) = serde_json::to_string_pretty(&report)
        && fs::write(&tmp, text).is_ok()
    {
        let _ = fs::rename(&tmp, diagnostic);
    }
}
