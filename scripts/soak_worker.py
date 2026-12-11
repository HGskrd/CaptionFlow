"""Paced native worker soak. Use the portable venv. Writes text-free checkpoints."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import queue
import struct
import subprocess
import threading
import time
import wave

import numpy as np
import psutil


def frames(path):
    manifest = json.loads(path.read_text())
    audio = path.parent / manifest["audio"]
    if hashlib.sha256(audio.read_bytes()).hexdigest() != manifest["sha256"]:
        raise ValueError("Invalid fixture digest")
    with wave.open(str(audio)) as stream:
        if (stream.getframerate(), stream.getsampwidth(), stream.getnchannels()) != (16000, 2, 1):
            raise ValueError("Expected mono PCM16 at 16 kHz")
        speech = np.frombuffer(stream.readframes(stream.getnframes()), dtype="<i2").astype("<f4") / 32768
    padded = np.pad(speech, (0, 16000 + (-len(speech)) % 3200))
    return manifest["language"], [struct.pack("<BI", 0, 12800) + chunk.tobytes() for chunk in padded.reshape(-1, 3200)]


def run(args):
    language, packets = frames(args.fixture)
    config = json.loads(args.config.read_text())
    config.update(type="configure", allow_downloads=False, source_language=language,
                  targets=args.target, silence_threshold=0.001)
    process = subprocess.Popen([args.worker], stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                               stderr=subprocess.DEVNULL, env={**os.environ, "HF_HUB_OFFLINE": "1"})
    worker = psutil.Process(process.pid)
    messages = queue.Queue(maxsize=256)
    def read():
        try:
            for line in process.stdout:
                messages.put(json.loads(line))
        finally:
            messages.put(None)
    threading.Thread(target=read, daemon=True).start()
    started = time.monotonic()
    sequence = 0
    session = None
    final = set()
    translated = set()
    peak = backlog = sent = 0
    complete = False
    def receive(event):
        nonlocal session, sequence, complete, backlog
        if event is None:
            raise RuntimeError("Unexpected EOF")
        session = session or event["session_id"]
        sequence += 1
        if event["sequence"] != sequence or session != event["session_id"]:
            raise RuntimeError("Protocol discontinuity")
        kind = event["type"]
        if kind == "error":
            raise RuntimeError("Worker error")
        if kind == "source":
            backlog = max(backlog, event.get("backlog_seconds", 0))
            if event["final"] and event["text"].strip():
                final.add((event["caption_id"], event["revision"]))
        elif kind == "translation" and event["final"] and event["text"].strip():
            if (event["caption_id"], event["revision"]) in final:
                translated.add((event["caption_id"],event["revision"],event["language"]))
        elif kind == "session_completed":
            complete = True
        return kind

    def checkpoint(status):
        nonlocal peak
        rss = 0
        try:
            for p in [worker, *worker.children(recursive=True)]:
                rss += p.memory_info().rss
        except psutil.NoSuchProcess:
            pass
        peak = max(peak, rss)
        report = dict(status=status, elapsed=round(time.monotonic()-started, 2), audio_seconds=sent/5,
                      fixture_passes=sent//len(packets), source_finals=len(final),
                      matched_translations=len(translated), targets=args.target, peak_backlog=backlog,
                      rss_bytes=rss, peak_sampled_rss_bytes=peak, sequence=sequence)
        print(json.dumps(report), flush=True)
        tmp = args.output.with_suffix(".tmp")
        tmp.write_text(json.dumps(report, indent=2)+"\n")
        tmp.replace(args.output)
    try:
        process.stdin.write((json.dumps(config)+"\n").encode())
        process.stdin.flush()
        while receive(messages.get(timeout=180)) != "ready":
            pass
        started = time.monotonic()
        for i in range(args.seconds*5):
            deadline = started + (i+1)/5
            while (remaining := deadline-time.monotonic()) > 0:
                try:
                    receive(messages.get(timeout=remaining))
                except queue.Empty:
                    break
            if time.monotonic()-deadline > 10:
                raise RuntimeError("Pacing lost")
            process.stdin.write(packets[i % len(packets)])
            process.stdin.flush()
            sent = i+1
            if sent % 150 == 0:
                checkpoint("running")
                if len(final)+3 < sent//len(packets):
                    raise RuntimeError("Source stalled")
        process.stdin.write(b'{"type":"stop"}\n')
        process.stdin.close()
        while not complete:
            receive(messages.get(timeout=60))
        if process.wait(timeout=15) or len(final) < sent//len(packets) or not final:
            raise RuntimeError("Incomplete source coverage")
        if any((cid, rev, target) not in translated for cid, rev in final for target in args.target):
            raise RuntimeError("Incomplete translation coverage")
        checkpoint("passed")
    except BaseException:
        checkpoint("failed")
        raise
    finally:
        if process.poll() is None:
            process.kill()
            process.wait()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", type=Path, required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, default=Path("docs/fixtures/fr-synthetic.json"))
    parser.add_argument("--output", type=Path, required=True)
    parser.add_argument("--seconds", type=int, default=14400)
    parser.add_argument("--target", action="append", default=[])
    run(parser.parse_args())
