use super::*;
pub(super) fn draft_stride(base: usize, backlog: usize) -> usize {
    if backlog >= SAMPLE_RATE * 2 {
        usize::MAX
    } else if backlog >= SAMPLE_RATE / 2 {
        base * 2
    } else {
        base
    }
}

pub(super) fn run_cohere(
    inbox: &AudioInbox,
    model: &mut CohereRecognizer,
    draft_interval: usize,
    dictation: bool,
    publish: &mut impl FnMut(u64, &str, bool, f64, Option<f64>) -> Result<(), String>,
) -> Result<(), String> {
    const MIN_AUDIO: usize = SAMPLE_RATE / 5;
    let mut samples = Vec::new();
    let mut decoded_samples = 0;
    let mut last_text = String::new();
    while let Some(job) = inbox.next_stream() {
        samples.extend(job.samples);
        let started = Instant::now();
        if samples.len() >= MIN_AUDIO
            && (job.is_final && samples.len() > decoded_samples
                || !dictation
                    && samples.len() - decoded_samples
                        >= draft_stride(draft_interval, inbox.queued_samples()))
        {
            let text = model.transcribe(&samples)?;
            decoded_samples = samples.len();
            if !job.is_final && !text.is_empty() && text != last_text {
                publish(
                    job.utterance,
                    &text,
                    false,
                    started.elapsed().as_secs_f64(),
                    Some(decoded_samples as f64 / SAMPLE_RATE as f64),
                )?;
            }
            if !text.is_empty() {
                last_text = text;
            }
        }
        if job.is_final {
            if !last_text.is_empty() {
                publish(
                    job.utterance,
                    &last_text,
                    true,
                    started.elapsed().as_secs_f64(),
                    Some(decoded_samples as f64 / SAMPLE_RATE as f64),
                )?;
            }
            samples.clear();
            decoded_samples = 0;
            last_text.clear();
        }
    }
    Ok(())
}

pub(super) fn run_nemotron(
    inbox: &AudioInbox,
    recognizer: Arc<NemoRecognizer>,
    source_language: &str,
    publish: &mut impl FnMut(u64, &str, bool, f64, Option<f64>) -> Result<(), String>,
) -> Result<(), String> {
    let mut stream = None;
    let mut last_text = String::new();
    while let Some(job) = inbox.next_stream() {
        if stream.is_none() {
            stream = Some(recognizer.open_stream(source_language)?);
            last_text.clear();
        }
        let started = Instant::now();
        let mut got_final = false;
        let results = stream.as_mut().unwrap().push(&job.samples, job.is_final)?;
        for res in results {
            if !res.text.is_empty() && (res.text != last_text || res.is_final) {
                last_text = res.text.clone();
                publish(
                    job.utterance,
                    &res.text,
                    res.is_final,
                    started.elapsed().as_secs_f64(),
                    Some(res.audio_processed_seconds),
                )?;
                got_final |= res.is_final;
            }
        }
        if job.is_final {
            if !last_text.is_empty() && !got_final {
                publish(
                    job.utterance,
                    &last_text,
                    true,
                    started.elapsed().as_secs_f64(),
                    None,
                )?;
            }
            stream = None;
        }
    }
    Ok(())
}
