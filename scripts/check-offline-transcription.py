#!/usr/bin/env python3
"""Verify that a release's bundled worker can transcribe without network access."""

import argparse
from array import array
import json
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import wave


MODEL = "cohere-transcribe-2.0-nano-Q4_K_M.gguf"


def verify(worker, assets, fixture, backend):
    models = list(assets.glob("models/*.gguf"))
    assert [model.name for model in models] == [MODEL], models
    assert json.loads((assets / "offline-only.json").read_text()) == {
        "offline_only": True, "cohere_only": True,
    }
    command = [str(worker)]
    if sys.platform == "darwin":
        command = ["/usr/bin/sandbox-exec", "-p", "(version 1)(allow default)(deny network*)", *command]
    with tempfile.TemporaryDirectory() as home:
        config = {
            "type": "configure", "speech_model": "CohereLabs/cohere-transcribe-2.0-nano",
            "targets": [], "source_language": "fr", "cache_dir": str(assets / "models"),
            "allow_downloads": False,
        }
        payload = bytearray(json.dumps(config).encode() + b"\n")
        with wave.open(str(fixture), "rb") as audio:
            assert (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) == (1, 2, 16000)
            while raw := audio.readframes(1600):
                samples = array("f", (sample / 32768 for (sample,) in struct.iter_unpack("<h", raw)))
                if sys.byteorder != "little":
                    samples.byteswap()
                pcm = samples.tobytes()
                payload.extend(struct.pack("<BI", 0, len(pcm)))
                payload.extend(pcm)
        payload.extend(b'{"type":"stop"}\n')
        # Retain the AppImage's library search path on Linux. Use a fresh home
        # so a package can never pass using an earlier installation's cache.
        result = subprocess.run(command, input=payload, capture_output=True, timeout=120,
                                env={**os.environ, "HOME": home, "XDG_DATA_HOME": home})
    if result.returncode:
        raise RuntimeError(f"Offline worker failed: {result.stdout!r}\n{result.stderr[-3000:]!r}")
    events = [json.loads(line) for line in result.stdout.splitlines()]
    assert any(e.get("engine") == "cohere_nano" and e.get("backend") == backend for e in events), events
    assert not any(e["type"] in {"translation", "error"} for e in events), events
    transcript = " ".join(e["text"] for e in events if e["type"] == "source" and e.get("final"))
    assert "le train part" in transcript.lower() and "leurs billets" in transcript.lower(), transcript
    return transcript


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", type=Path, required=True)
    parser.add_argument("--assets", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, required=True)
    parser.add_argument("--backend", choices=["cpu", "metal"], required=True)
    args = parser.parse_args()
    print(verify(args.worker.resolve(), args.assets.resolve(), args.fixture.resolve(), args.backend))
