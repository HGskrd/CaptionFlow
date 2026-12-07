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
    user32.ClientToScreen.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.POINT)]
    user32.GetWindowThreadProcessId.argtypes = [wintypes.HWND, ctypes.POINTER(wintypes.DWORD)]
    user32.IsWindowVisible.argtypes = [wintypes.HWND]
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
            client = wintypes.RECT()
            assert user32.GetClientRect(handle, ctypes.byref(client))
            y = round(28 * dpi)

            # GPUI tracks pointer position separately from the native hit-test message.
            # Check all three visible window controls after the toolbar has been drawn.
            for index, expected in enumerate((20, 9, 8)):
                x = client.right - round((12 + 21 + 42 * index) * dpi)
                screen = wintypes.POINT(x, y)
                assert user32.ClientToScreen(handle, ctypes.byref(screen))
                hit_position = position(screen.x, screen.y)

                def hit():
                    user32.SendMessageW(handle, 0x0200, 0, position(x, y))  # WM_MOUSEMOVE
                    return user32.SendMessageW(handle, 0x0084, 0, hit_position) == expected

                wait_until(hit, f"Window control hit test failed for {expected}", seconds=5)
                if expected == 20:
                    close_coordinates = (x, hit_position)

            def listen_click():
                point = position(round(48 * dpi), y)
                user32.SendMessageW(handle, 0x0200, 0, point)  # WM_MOUSEMOVE
                user32.SendMessageW(handle, 0x0201, 1, point)  # WM_LBUTTONDOWN
                user32.SendMessageW(handle, 0x0202, 0, point)  # WM_LBUTTONUP

            listen_click()
            wait_until(done.exists, "Start listening did not keep the audio helper running", seconds=45)
            listen_click()
            transcript = wait_until(
                lambda: next((data / "transcripts").glob("*.jsonl"), None),
                "Stopping the live session did not save its transcript",
            )
            result = json.loads(transcript.read_bytes().splitlines()[1])
            text = result["original"].lower()
            assert "le train part" in text and "leurs billets" in text and not result["translations"], result

            # Send the non-client click to the real Close control and let GPUI finish shutdown.
            close_x, close_point = close_coordinates
            user32.SendMessageW(handle, 0x0200, 0, position(close_x, y))
            user32.SendMessageW(handle, 0x00A1, 20, close_point)  # WM_NCLBUTTONDOWN
            user32.SendMessageW(handle, 0x00A2, 20, close_point)  # WM_NCLBUTTONUP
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
        with tempfile.TemporaryDirectory() as directory:
            scratch = Path(directory)
            capture = verify_native_audio(install, scratch)
            live = verify_listening_ui(app, data, scratch)
        args.evidence.write_text(json.dumps({
            "installed": True, "outbound_blocked": True, "smoke": smoke,
            "transcript": text, "native_audio_initialization": capture,
            "live_transcript": live, "window_buttons": True,
        }, indent=2))

    finally:
        for name in names:
            firewall("delete", name)


if __name__ == "__main__":
    main()
