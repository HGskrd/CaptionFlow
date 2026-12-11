# Live sessions

These instructions cover the development branch. Published 0.4.10 packages predate these changes.

## Before the event

1. Choose the input and spoken language, then the languages your audience needs. Offline is transcription only. Light can download speech and translation models. Verify them before travelling.
2. In Models, choose a processing pace. Automatic follows the engine defaults. Live requests earlier Cohere drafts and a shorter translation interval on supported backends. Accurate uses completed phrases for translation. Battery saver also reduces Cohere draft frequency. The pace resets on restart. Each selected language can follow the pace or translate final captions only. These language choices persist locally.

   **Test and select fastest native model** runs a short French recording through installed native speech models, with downloads disabled. It compares elapsed time from worker readiness to completion and requires at least three of four reference words. Only the fastest passing model is selected. This one-pass check excludes startup costs and does not measure recognition quality in your event language. Verify the selected model with a representative recording before going live.
3. In Style, adjust side margins and translation size. Open the audience window, move it to the projector and enter full screen there. Keep the main window on the presenter display. Preview appearance before sharing.
4. Use **View → Pause or Resume Audience** from the presenter window to hold the displayed captions. Capture and History continue. The audience window shares the live session, including previews. Close it before displaying sensitive content.

In the shared caption layout, drafts are dimmer. Words repeated at the start of successive hypotheses brighten, and final text uses full opacity. This indicates revision status, not a probability of accuracy. Classic mode retains its own rendering.

## During and after capture

Stop listening requests a bounded drain. **Session → Finish Now and Cancel Pending Captions** discards unfinished work. Worker interruption, unfinished source text and missing requested translations are marked in History. When translation falls behind, draft work can be skipped. At most eight waiting captions are retained for live translation. Additional completed translations can be missed while recognition continues. Dictation has separate delivery requirements.

History saves by default. Choose **Next session · save** to switch the next session to private. That session keeps its text in memory for copying without creating a transcript or recovery journal. This does not clear the system clipboard or files you export. If a session is already running, the change applies at the next start.

The retention control cycles through indefinite, 7, 30 and 90 days for newly started saved sessions. The choice resets to indefinite on relaunch. Previously assigned expiry dates remain attached to the files. Expired sessions are removed on the next launch. Old sessions without expiry are preserved. Exported copies are independent.

History search covers titles, dates, source text and translations. Press Enter to apply the search or a new name. TXT groups languages, Markdown pairs each source with its translations, and JSON retains segment IDs, revisions, timing and speaker labels when available. SRT and VTT combine languages in each cue and require audio ranges for every segment. Ranges include segmentation padding and are approximate. Choose an unused filename.

If the process exits unexpectedly, the next launch replays the locked journal after the previous writer releases it. Final source revisions, matching finished translations and speaker events are checkpointed. Unfinished speech can be lost. Audio is not stored for replay. If an error reports that saving failed, copy the text before closing. History is local plaintext under the edition’s data directory.

## Correct and retranslate a saved session

Choose **Edit source** in History. Navigate to a cue, use the arrow keys to position the cursor, and press Enter to save or Escape to cancel. A changed cue keeps its timing and speaker. Saving clears that cue’s outdated translations. Export JSON beforehand if you need the earlier wording.

In Light, select target languages under Languages. While idle, choose **Retranslate** in History to replace one language throughout the session. This uses the installed Hy-MT2 GGUF model and llama-server with downloads disabled. Keep the session open until it reports success. Leaving the session cancels the job. A failed or outdated result leaves the saved file unchanged. Sessions saved without individual cues support reading and export only.

## Fill missing translations offline

On Apple Silicon, export JSON, select a trusted local MLX translation model folder, then run the following in the development environment.

```sh
.venv/bin/python scripts/translate_session.py session.json translated.json \
  --model "$MODEL_DIRECTORY" --target German --target English
```

The original file remains intact. Matching completed translations are reused. Add `--replace` to regenerate the requested lanes in the new copy. An optional `--glossary terms.json` accepts a mapping such as `{"German":{"CaptionFlow":"CaptionFlow"}}`. Only terms present in each source caption are suggested to the model. Review the result for accuracy. The command does not import it into History.

## Reproducible checks

Run a verified native worker with a local runtime configuration. The fixture manifest pins the audio checksum and reference. The command disables model downloads. The benchmark reads a single fixture by default. Use `--seconds 600` to repeat audio, or `--seconds 14400` for a four-hour stress run. The harness keeps event history for scoring, so its process memory is separate from the worker’s.

```sh
.venv/bin/python scripts/streaming_performance_check.py \
  --worker dist/CaptionFlow.app/Contents/MacOS/CaptionFlowWorker \
  --native-config "$LOCAL_CONFIG" --fixture docs/fixtures/fr-synthetic.json
.venv/bin/python scripts/streaming_performance_check.py "$WHISPER_DIRECTORY" \
  --translation "$MODEL_DIRECTORY" --target English --target German \
  --fixture docs/fixtures/fr-call-overlap.json
```

The benchmark matches every source ID and final source revision against every requested language. Final lag is relative to the input segmentation boundary. First-word stabilization is measured from the first source hypothesis until its first word stops changing. Normalized erasure counts removed characters relative to final characters. WER uses case-folded words with punctuation removed for a single reference pass. Text is excluded from result JSON unless `--include-text` is set. These are worker arrival times. Measuring microphone-to-screen latency requires capture and display instrumentation.

## Translation revision experiment

`scripts/score_translation_revision.py --model "$MODEL_DIRECTORY"` reads JSON lines from stdin in the MLX environment. Each trial provides `source`, `language` and an array of `candidates`. The experiment compares mean conditional token log probabilities for all candidates under the same source prompt and reports suffix entropy, margin and token scores. The default window is 16 tokens, with a maximum of 32. It performs a full forward pass per candidate and does not change live captions. Evaluate quality, latency, memory and erasure before considering live use.

## Worker contract

Each worker process emits one ordered JSON-lines session. The producer assigns a process-specific `session_id`, consecutive `sequence` values starting at one, and monotonic `elapsed_ms` while holding its output lock. A speech revision carries `caption_id`, `revision`, `final` and an optional `audio_range` in seconds from capture start. Translation events identify the language and source revision. A finished translation decoder run can belong to a speech draft. Only a final translation matching a finalized source revision counts toward coverage. Successful workers send `session_completed` after draining. The portable engine checks sequence and completion when the envelope is present and accepts legacy workers. The Mac bridge continues to check process exit and drain deadlines.

## Validation scope

See [local replay measurements](session-validation-2026-12-11.json). These are synthetic inputs on one Apple M4 Pro. The short comparison is exploratory. The three-target run preceded the final sequence checks and secondary draft cancellation change. The final protocol was replayed on native speech and MLX with two translation languages. The process-kill test writes 900 six-second utterances at accelerated speed, kills its writer and verifies every recovered cue. It does not simulate inference load.

## Test strategy

Run the focused tests locally during development. For a candidate, run the Swift suite, worker and portable suites, Rust formatting, Clippy and locked tests, then smoke-test the packaged Mac app. The two ignored Rust integration tests require installed models. Point `CAPTIONFLOW_NATIVE_WORKER` at a built worker and run them from `gpui` with `cargo test --locked -- --ignored`.

On Apple Silicon, `scripts/shared_audio_check.py --model "$WHISPER_DIRECTORY"` reuses one multilingual Whisper encoding for separate, sequential source and English decodes. It is a standalone experiment. Set `CAPTIONFLOW_EXPERIMENTAL_RESCORE=1` for the Python MLX worker to score the last 16 tokens of the previous translation under the revised prompt. For short, high-probability revisions it holds intermediate output until the new decode completes. The new completed output always wins. The threshold is exploratory.

For sustained inference use the portable environment and keep reports outside the repository. The default run is four hours. Add repeated `--target` arguments for translated coverage. The summary records worker RSS including child processes, protocol continuity, backlog and final counts. RSS excludes some accelerator allocations. The fixture count check can detect a sustained stall but cannot prove every word was heard.

```sh
.venv-portable/bin/python scripts/soak_worker.py \
  --worker dist/CaptionFlow.app/Contents/MacOS/CaptionFlowWorker \
  --config "$LOCAL_CONFIG" --output /tmp/captionflow-soak.json
```

Dispatch Windows and Linux once on the same candidate commit with `validation_only=true`. These jobs exercise builds, packaging and platform acceptance, retain artifacts for two days, skip optional Windows signing and leave Swift testing to the local Mac. Keep the branch unchanged while they run. For infrastructure failures retry only failed jobs. For code failures reproduce locally where possible, then validate the changed candidate on affected platforms. A successful validation run does not publish a release or establish trust in a signed installer.

Outstanding acceptance work includes real microphones and device reconnection, real conference audio and other language directions, comparison against human translation references, screen presentation timing, resource profiling over four hours, projector and overlay checks, Windows and Linux execution, and signed release testing.
