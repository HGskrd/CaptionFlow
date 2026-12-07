"""Verify the installed Cohere-only edition with outbound networking blocked."""

import argparse
import array
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import time
import wave

ROOT = Path(__file__).resolve().parents[1]
PRODUCT = "CaptionFlow Cohere Offline"


def firewall(action, name, program=None):
    command = ["netsh", "advfirewall", "firewall", action, "rule", f"name={name}"]
    if program is not None:
        command.extend(["dir=out", "action=block", f"program={program}", "enable=yes"])
    subprocess.run(command, check=True)


def verify_worker(worker, configuration):
    with wave.open(str(ROOT / "docs/fixtures/fr-synthetic.wav"), "rb") as audio:
        assert (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) == (1, 2, 16000)
        speech = array.array("h", audio.readframes(audio.getnframes()))
    cfg = {**configuration, "type": "configure", "source_language": "fr", "targets": []}
    payload = bytearray(json.dumps(cfg).encode() + b"\n")
    for start in range(0, len(speech), 1600):
        samples = array.array("f", (sample / 32768 for sample in speech[start:start + 1600]))
        frame = samples.tobytes()
        payload.extend(struct.pack("<BI", 0, len(frame)))
        payload.extend(frame)
    payload.extend(b'{"type":"stop"}\n')
    result = subprocess.run([worker], input=payload, capture_output=True, timeout=120)
    if result.returncode:
        raise RuntimeError(f"Transcription fixture failed: {result.stdout!r} {result.stderr!r}")
    events = [json.loads(line) for line in result.stdout.splitlines()]
    assert any(event.get("engine") == "cohere_nano" and event.get("backend") == "cpu" for event in events), events
    assert not any(event["type"] in {"translation", "error"} for event in events), events
    assert any(event["type"] == "source" and not event["final"] for event in events), events
    text = " ".join(event["text"] for event in events if event["type"] == "source" and event["final"])
    assert "le train part" in text.lower() and "leurs billets" in text.lower(), text
    return text


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installer", type=Path)
    parser.add_argument("evidence", type=Path)
    args = parser.parse_args()
    install = Path(os.environ["LOCALAPPDATA"]) / "Programs" / PRODUCT
    data = Path(os.environ["LOCALAPPDATA"]) / PRODUCT
    subprocess.run([args.installer.resolve(), "/S"], check=True, timeout=240)
    models = list(install.rglob("*.gguf"))
    assert [model.name for model in models] == ["cohere-transcribe-2.0-nano-Q4_K_M.gguf"], models
    assert not list(install.rglob("llama*.dll")) and not (install / "python").exists()
    assert not list(install.rglob("ggml-vulkan.dll"))
    for name in ("msvcp140.dll", "vcruntime140.dll", "vcruntime140_1.dll"):
        assert (install / name).is_file(), name
    assert not (data / "models").exists(), "The model should be loaded in place"
    names = []
    try:
        for program in ("CaptionFlowGPUI.exe", "CaptionFlowWorker.exe", "CaptionFlowAudio.exe"):
            assert (install / program).is_file(), program
            rule = "CaptionFlow-Cohere-acceptance-" + program
            firewall("add", rule, install / program)
            names.append(rule)
        # Start normally to exercise bundled-model discovery and setup on the Windows app.
        app = install / "CaptionFlowGPUI.exe"
        configuration_path = data / "configuration-cpu-cohere-nano.json"
        with subprocess.Popen([app]) as process:
            try:
                for _ in range(120):
                    if configuration_path.exists() or process.poll() is not None:
                        break
                    time.sleep(0.5)
            finally:
                process.terminate()
            process.wait(timeout=10)
        assert configuration_path.exists(), ("Bundled model was not verified", list(data.glob("*")))
        configuration = json.loads(configuration_path.read_bytes())
        assert configuration["allow_downloads"] is False
        assert not configuration.get("translation_model") and not configuration.get("llama_server")
        assert Path(configuration["speech_model"]).samefile(models[0])
        assert not (data / "models").exists(), "Unexpected duplicate model cache"

        with tempfile.TemporaryDirectory() as directory:
            evidence = Path(directory) / "smoke.json"
            subprocess.run([app, "--smoke-test"], check=True, timeout=60,
                           env={**os.environ, "CAPTIONFLOW_SMOKE_EVIDENCE": str(evidence)})
            smoke = json.loads(evidence.read_bytes())
            assert smoke["offline_only"] and smoke["speech"] == "cohere-nano", smoke
            assert smoke["target_count"] == 0 and smoke["preview"] and smoke["shutdown_received"], smoke
        text = verify_worker(install / "CaptionFlowWorker.exe", configuration)
        args.evidence.write_text(json.dumps({"installed": True, "outbound_blocked": True,
                                              "smoke": smoke, "transcript": text}, indent=2))
    finally:
        for name in names:
            firewall("delete", name)


if __name__ == "__main__":
    main()
