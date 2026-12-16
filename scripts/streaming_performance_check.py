"""Paced offline French -> English stress check using the actual worker protocol.

Run with the app runtime's Python. Models must already exist locally. Audio is
synthesized with macOS say, never captured. JSON output includes every final's
lag relative to its actual input boundary, so growing backlog is visible.
"""
import argparse
import base64
import hashlib
import json
import os
from pathlib import Path
import queue
import subprocess
import sys
import tempfile
import threading
import time

from session_metrics import measure
import numpy as np
from scipy.io import wavfile

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "Sources/CaptionFlow/Resources/worker"))
from worker import AudioInbox, PROTOCOL
sys.stdout = PROTOCOL


def check(args):
    with tempfile.TemporaryDirectory() as directory:
        manifest = {}
        if args.fixture:
            manifest = json.loads(args.fixture.read_text(encoding="utf-8"))
            path = args.fixture.parent / manifest["audio"]
            if hashlib.sha256(path.read_bytes()).hexdigest() != manifest["sha256"]:
                raise ValueError("Fixture checksum mismatch")
        else:
            path = str(Path(directory) / "fixture.wav")
            subprocess.run([
                "/usr/bin/say", "-v", "Thomas (French (France))", "-r", "165", "-o", path,
                "--file-format=WAVE", "--data-format=LEI16@16000",
                "Nous avons envoyé des négociateurs pour organiser la réunion. "
                "Le train part demain matin à neuf heures. Les voyageurs doivent arriver "
                "à la gare avec leurs billets. Nous allons maintenant examiner les résultats "
                "de cette expérience et répondre aux questions du public.",
            ], check=True)
        rate, speech = wavfile.read(path)
        if rate != 16000 or speech.dtype != np.int16 or speech.ndim != 1 or not len(speech):
            raise ValueError("Expected 16 kHz mono PCM16")
        speech = speech.astype(np.float32) / 32768
        speech_samples = int(args.seconds * rate) if args.seconds else len(speech)
        total = speech_samples + rate
        command = [args.worker] if args.native_config else [sys.executable, "-u", args.worker]
        events, stderr = [], []
        ready = queue.Queue()
        process = subprocess.Popen(command, stdin=subprocess.PIPE,
                                   stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True,
                                   env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1",
                                        "HF_HUB_OFFLINE": "1", "TOKENIZERS_PARALLELISM": "false"})
        peak_rss = None
        try:
            import psutil
            worker = psutil.Process(process.pid)
        except ImportError:
            worker = None
        def read_output():
            nonlocal peak_rss
            try:
                for line in process.stdout:
                    event = json.loads(line)
                    events.append((time.monotonic(), event))
                    if worker and event["type"] in ("ready", "source"):
                        try:
                            rss = sum(p.memory_info().rss for p in [worker, *worker.children(recursive=True)])
                            peak_rss = max(peak_rss or 0, rss)
                        except psutil.Error:
                            pass
                    if event["type"] in {"ready", "error"}:
                        ready.put(event)
            finally:
                ready.put(None)
        output = threading.Thread(target=read_output, daemon=True)
        errors = threading.Thread(target=lambda: stderr.append(process.stderr.read()), daemon=True)
        output.start(); errors.start()
        def send(value):
            process.stdin.write(json.dumps(value) + "\n")
            process.stdin.flush()
        try:
            config = json.loads(args.native_config.read_text()) if args.native_config else {
                "speech_model": args.model, "translation_model": args.translation or "unused",
                "cache_dir": directory, "voxtral_dual_delay": True, "voxtral_delay_ms": 240,
                "voxtral_correction_delay_ms": 1200}
            targets = list(dict.fromkeys(args.target or (["English"] if args.translation else [])))
            config.update(type="configure", targets=targets, source_language=manifest.get("language", "fr"),
                          allow_downloads=False, silence_threshold=0.001, profile=args.profile)
            send(config)
            event = ready.get(timeout=120)
            assert event and event["type"] == "ready", "Worker failed during startup"
            # Track the same segmentation as the input side, independently
            # from recognition timing and transcript content.
            tracker = AudioInbox(0.001, tracking_only=True)
            boundaries = {}
            started = time.monotonic()
            for offset in range(0, total, 3200):
                remaining = started + (offset + 3200) / rate / args.rate - time.monotonic()
                if remaining > 0:
                    time.sleep(remaining)
                frame = np.zeros(min(3200, total-offset), dtype="<f4")
                count = max(0, min(len(frame), speech_samples-offset))
                frame[:count] = speech[np.arange(offset, offset+count) % len(speech)]
                pcm = frame.tobytes()
                utterance = tracker.utterance
                tracker.feed(pcm)
                if tracker.utterance != utterance:
                    boundaries[str(utterance)] = time.monotonic()
                send({"type": "audio", "pcm": base64.b64encode(pcm).decode()})
            if tracker.frames:
                boundaries[str(tracker.utterance)] = time.monotonic()
            sent = time.monotonic()
            send({"type": "stop"}); process.stdin.close()
            process.wait(timeout=180)
            stopped = time.monotonic()
            output.join(timeout=5); errors.join(timeout=5)
            assert process.returncode == 0, f"Worker failed ({process.returncode})"
            failures = [e for _, e in events if e["type"] == "error"]
            assert not failures, "Worker reported a failure"
            sources = [(t, e) for t, e in events if e["type"] == "source"]
            finals = [(t, e) for t, e in sources if e["final"]]
            assert finals and sources[0][0] < sent, "No live captions"
            assert {e["caption_id"] for _, e in finals} == set(boundaries), "Lost utterance"
            lags = [round(t - boundaries[e["caption_id"]], 3) for t, e in finals]
            translated = [(t, e) for t, e in events if e["type"] == "translation" and e["final"]]
            metrics = measure(events, boundaries, targets)
            result = {**metrics,
                "stop_seconds": round(stopped - sent, 4), "peak_sampled_rss_bytes": peak_rss,
                "source_finals": len(finals), "expected_finals": len(boundaries),
                "audio_seconds": total / rate, "input_rate": args.rate,
                "first_text_seconds": round(sources[0][0] - started, 3),
                "source_events": len(sources), "final_lag_seconds": lags,
                "source_drain_seconds": round(max(0, finals[-1][0] - sent), 3),
                "translation_drain_seconds": round(max(0, translated[-1][0] - sent), 3) if translated else None,
                "completed_translations": metrics["matched_translations"],
                "decoded_translation_revisions": len(translated),
                "final_texts": [e["text"] for _, e in finals],
            }
            if manifest.get("reference") and speech_samples == len(speech):
                from session_metrics import word_error_rate
                result["word_error_rate"] = word_error_rate(manifest["reference"], " ".join(result["final_texts"]))
            if not args.include_text:
                del result["final_texts"]
            assert max(lags) <= args.max_final_lag, f"Recognition fell behind: {lags}"
            return result
        finally:
            if process.poll() is None:
                process.kill()
            process.wait()
            output.join(timeout=5); errors.join(timeout=5)
            for stream in [process.stdin, process.stdout, process.stderr]:
                stream.close()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("model", nargs="?")
    parser.add_argument("--native-config", type=Path, help="Local verified runtime configuration for a native worker")
    parser.add_argument("--fixture", type=Path, help="Checksummed PCM fixture manifest")
    parser.add_argument("--include-text", action="store_true")
    parser.add_argument("--profile", default="Automatic", choices=["Automatic", "Live", "Accurate", "Battery saver"])
    parser.add_argument("--translation")
    parser.add_argument("--target", action="append", help="Repeat for each translation language")
    parser.add_argument("--worker", default=str(ROOT / "Sources/CaptionFlow/Resources/worker/worker.py"))
    parser.add_argument("--seconds", type=float)
    parser.add_argument("--rate", type=float, default=1)
    parser.add_argument("--max-final-lag", type=float, default=5)
    args = parser.parse_args()
    if args.native_config and (args.model or args.translation or args.worker.endswith(".py")):
        parser.error("Pass --worker /path/to/CaptionFlowWorker and --native-config without positional models")
    if not args.native_config and not args.model:
        parser.error("Provide a speech model or a native configuration")
    if not args.fixture and args.seconds is None:
        args.seconds = 60
    if (args.seconds is not None and args.seconds <= 0) or args.rate <= 0:
        parser.error("seconds and rate must be positive")
    print(json.dumps(check(args), ensure_ascii=False), flush=True)
