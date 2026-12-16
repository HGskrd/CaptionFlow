"""Verify the installed Cohere-only edition with outbound networking blocked."""

import argparse
import array
import ctypes
from ctypes import wintypes
import json
import os
from pathlib import Path
import struct
import subprocess
import tempfile
import time
import wave

from release_matrix import digest, verify_tree, windows_offline_provider

ROOT = Path(__file__).resolve().parents[1]
PRODUCT = "CaptionFlow Cohere Offline"


def firewall(action, name, program=None):
    command = ["netsh", "advfirewall", "firewall", action, "rule", f"name={name}"]
    if program is not None:
        command.extend(["dir=out", "action=block", f"program={program}", "enable=yes"])
    subprocess.run(command, check=True)


def fixture_pcm():
    with wave.open(str(ROOT / "docs/fixtures/fr-synthetic.wav"), "rb") as audio:
        assert (audio.getnchannels(), audio.getsampwidth(), audio.getframerate()) == (1, 2, 16000)
        speech = array.array("h", audio.readframes(audio.getnframes()))
    return array.array("f", (sample / 32768 for sample in speech)).tobytes()


def wait_until(check, message, seconds=30):
    deadline = time.monotonic() + seconds
    while time.monotonic() < deadline:
        if result := check():
            return result
        time.sleep(0.1)
    raise RuntimeError(message)


def verify_native_audio(install, scratch):
    assert (install / "portable/caption_audio.dll").is_file()
    diagnostic = scratch / "native-capture.json"
    with subprocess.Popen([install / "CaptionFlowAudio.exe", "--mode", "microphone",
                           "--diagnostic", diagnostic], stdout=subprocess.DEVNULL) as child:
        try:
            wait_until(diagnostic.exists, "The installed audio helper failed to initialize")
            report = json.loads(diagnostic.read_bytes())
            assert "dsp_seconds" in report and report.get("phase") != "capture_startup", report
            if report["status"] == "failed":
                print("Hosted runner audio endpoint:", report.get("failure_code"))
            return report["status"]
        finally:
            child.terminate()


def verify_listening_ui(app, data, scratch):
    fixture = scratch / "windows-pcm.exe"
    subprocess.run([os.environ["WINDOWS_CC"], "-O2", "-static-libgcc",
                    ROOT / "scripts/fixtures/windows-pcm.c", "-o", fixture], check=True)
    pcm = scratch / "speech.f32"
    pcm.write_bytes(fixture_pcm())
    done = scratch / "speech-sent"
    environment = {**os.environ, "CAPTIONFLOW_NATIVE_AUDIO": str(fixture),
                   "CAPTIONFLOW_TEST_PCM": str(pcm), "CAPTIONFLOW_TEST_PCM_DONE": str(done)}

    user32 = ctypes.WinDLL("user32", use_last_error=True)
    user32.SetProcessDPIAware()
    user32.SendMessageW.argtypes = [wintypes.HWND, wintypes.UINT, wintypes.WPARAM, wintypes.LPARAM]
    user32.SendMessageW.restype = wintypes.LPARAM
    user32.GetDpiForWindow.argtypes = [wintypes.HWND]
    user32.GetDpiForWindow.restype = wintypes.UINT
    user32.GetClientRect.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.RECT)]
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
    user32.IsZoomed.argtypes = [wintypes.HWND]
    user32.IsIconic.argtypes = [wintypes.HWND]
    user32.ShowWindowAsync.argtypes = [wintypes.HWND, ctypes.c_int]
    callback_type = ctypes.WINFUNCTYPE(wintypes.BOOL, wintypes.HWND, wintypes.LPARAM)
    user32.EnumWindows.argtypes = [callback_type, wintypes.LPARAM]

    def position(x, y):
        return (y & 0xFFFF) << 16 | (x & 0xFFFF)

    with subprocess.Popen([app], env=environment) as process:
        def find_visible_window():
            found = []

            @callback_type
            def scan(handle, _):
                pid = wintypes.DWORD()
                user32.GetWindowThreadProcessId(handle, ctypes.byref(pid))
                if pid.value == process.pid and user32.IsWindowVisible(handle):
                    found.append(handle)
                    return False
                return True

            user32.EnumWindows(scan, 0)
            return found[0] if found else None

        try:
            handle = wait_until(find_visible_window, "CaptionFlow window did not appear")
            dpi = user32.GetDpiForWindow(handle) / 96
            y = round(28 * dpi)

            def click(x):
                point = position(x, y)
                user32.SendMessageW(handle, 0x0200, 0, point)  # WM_MOUSEMOVE
                user32.SendMessageW(handle, 0x0201, 1, point)  # WM_LBUTTONDOWN
                user32.SendMessageW(handle, 0x0202, 0, point)  # WM_LBUTTONUP

            def click_window_button(index):
                client = wintypes.RECT()
                assert user32.GetClientRect(handle, ctypes.byref(client))
                click(client.right - round((12 + 21 + 42 * index) * dpi))

            # Let the first frame and its input hitboxes reach the window.
            time.sleep(0.5)
            click_window_button(1)
            wait_until(lambda: user32.IsZoomed(handle), "Maximize did not work", seconds=5)
            time.sleep(0.3)
            click_window_button(1)
            wait_until(lambda: not user32.IsZoomed(handle), "Restore did not work", seconds=5)
            time.sleep(0.3)
            click_window_button(2)
            wait_until(lambda: user32.IsIconic(handle), "Minimize did not work", seconds=5)
            user32.ShowWindowAsync(handle, 9)  # SW_RESTORE
            wait_until(lambda: not user32.IsIconic(handle), "Window did not restore", seconds=5)
            time.sleep(0.3)

            click(round(48 * dpi))
            wait_until(done.exists, "Start listening did not keep the audio helper running", seconds=45)
            click(round(48 * dpi))
            transcript = wait_until(
                lambda: next((data / "transcripts").glob("*.jsonl"), None),
                "Stopping the live session did not save its transcript",
            )
            result = json.loads(transcript.read_bytes().splitlines()[1])
            text = result["original"].lower()
            assert "le train part" in text and "leurs billets" in text and not result["translations"], result

            click_window_button(0)
            assert process.wait(timeout=15) == 0
            return result["original"]
        finally:
            if process.poll() is None:
                process.terminate()


def verify_worker(worker, configuration):
    pcm = fixture_pcm()
    cfg = {**configuration, "type": "configure", "source_language": "fr", "targets": []}
    payload = bytearray(json.dumps(cfg).encode() + b"\n")
    for start in range(0, len(pcm), 6400):
        frame = pcm[start:start + 6400]
        payload.extend(struct.pack("<BI", 0, len(frame)))
        payload.extend(frame)
    payload.extend(b'{"type":"stop"}\n')
    result = subprocess.run([worker], input=payload, capture_output=True, timeout=120)
    if result.returncode:
        raise RuntimeError(f"Transcription fixture failed: {result.stdout!r} {result.stderr!r}")
    events = [json.loads(line) for line in result.stdout.splitlines()]
    provider = windows_offline_provider(next(e for e in events if e["type"] == "ready"))
    assert provider == "transcribe.cpp", provider
    assert events[-1]["type"] == "session_completed"
    assert not any(event["type"] in {"translation", "error"} for event in events), events
    assert any(event["type"] == "source" and not event["final"] for event in events), events
    text = " ".join(event["text"] for event in events if event["type"] == "source" and event["final"])
    assert "le train part" in text.lower() and "leurs billets" in text.lower(), text
    return text, provider


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("installer", type=Path)
    parser.add_argument("evidence", type=Path)
    args = parser.parse_args()
    install = Path(os.environ["LOCALAPPDATA"]) / "Programs" / PRODUCT
    data = Path(os.environ["LOCALAPPDATA"]) / PRODUCT
    subprocess.run([args.installer.resolve(), "/S"], check=True, timeout=240)
    verify_tree(install, args.installer.name)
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
        text, provider = verify_worker(install / "CaptionFlowWorker.exe", configuration)
        with tempfile.TemporaryDirectory() as directory:
            scratch = Path(directory)
            capture = verify_native_audio(install, scratch)
            live = verify_listening_ui(app, data, scratch)
        args.evidence.write_text(json.dumps({
            "source": os.environ.get("GITHUB_SHA"), "installer_sha256": digest(args.installer),
            "provider": provider, "worker_sha256": digest(install / "CaptionFlowWorker.exe"),
            "installed": True, "outbound_blocked": True, "smoke": smoke,
            "transcript": text, "native_audio_initialization": capture,
            "live_transcript": live, "window_buttons": True,
        }, indent=2))

    finally:
        for name in names:
            firewall("delete", name)


if __name__ == "__main__":
    main()
