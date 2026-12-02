"""Portable paths, private worker transport, and bounded diagnostics."""
import base64
import collections
import json
import os
from pathlib import Path
import platform
import queue
import shutil
import struct
import subprocess
import sys
import threading
import time

ROOT = Path(__file__).resolve().parents[1]
WORKER_DIR = ROOT / "Sources/CaptionFlow/Resources/worker"
sys.path.insert(0, str(WORKER_DIR))


def compute_backends():
    return ["Metal", "CPU"] if sys.platform == "darwin" else ["Vulkan", "CPU"]


def default_data_directory():
    override = os.environ.get("CAPTIONFLOW_DATA", "").strip()
    if override:
        return Path(override)
    if sys.platform.startswith("linux"):
        return Path(os.environ.get("XDG_DATA_HOME") or Path.home() / ".local/share") / "captionflow"
    if sys.platform == "win32":
        if (ROOT / "Uninstall.exe").exists():
            return Path(os.environ.get("LOCALAPPDATA") or Path.home()) / "CaptionFlow"
        return ROOT / "portable" / "data"
    return Path(__file__).parent / "data"


def is_offline_bundle(directory=None):
    candidates = [ROOT / "portable/data/offline-only.json"]
    if directory is not None:
        candidates.insert(0, Path(directory) / "offline-only.json")
    for path in candidates:
        try:
            if path.is_file() and json.loads(path.read_text(encoding="utf-8")).get("offline_only") is True:
                return True
        except (OSError, ValueError):
            pass
    return False


def system_audio_label():
    if sys.platform.startswith("linux"):
        return "System audio (PulseAudio / PipeWire)"
    return "System audio (Windows)" if os.name == "nt" else None


def audio_device(soundcard, loopback):
    if not loopback:
        device = soundcard.default_microphone()
    else:
        speaker = soundcard.default_speaker()
        if speaker is None:
            raise RuntimeError("No default audio output is available for system audio capture")
        identity = speaker.id + ".monitor" if sys.platform.startswith("linux") else speaker.id
        device = soundcard.get_microphone(identity, include_loopback=True)
    if device is None:
        raise RuntimeError("No default audio input is available")
    return device


def seed_bundled_data(destination):
    """Keep Linux installs read-only; copy bundled runtime/model caches into XDG data."""
    destination = Path(destination).resolve()
    source = ROOT / "portable/data"
    if source.resolve() == destination:
        return
    for folder in ("downloads", "models"):
        for path in (source / folder).glob("*"):
            target = destination / folder / path.name
            if path.is_file() and not path.name.endswith(".partial") and not target.exists():
                target.parent.mkdir(parents=True, exist_ok=True)
                shutil.copy2(path, target)


def hidden_process():
    return {"creationflags": subprocess.CREATE_NO_WINDOW} if os.name == "nt" else {}


def redact(text):
    text = str(text).replace(str(Path.home()), "<home>").replace(str(ROOT), "<app>")
    for name in ("USERNAME", "USER", "COMPUTERNAME"):
        value = os.environ.get(name)
        if value and len(value) > 2:
            text = text.replace(value, "<redacted>")
    return text


def hardware():
    import psutil
    info = {"os": platform.system(), "os_release": platform.release(), "arch": platform.machine(),
            "cpu": platform.processor(), "physical_cores": psutil.cpu_count(logical=False),
            "logical_cores": psutil.cpu_count(), "ram_bytes": psutil.virtual_memory().total,
            "gpus": [], "power_watts": None, "temperature_c": None}
    try:
        if os.name == "nt":
            # Explicit property allowlist. No serials, hostnames, users, device IDs or MACs.
            command = "$c=Get-CimInstance Win32_Processor|Select-Object -ExpandProperty Name; $g=@(Get-CimInstance Win32_VideoController|Select-Object Name,DriverVersion); @{cpu=$c;gpus=$g}|ConvertTo-Json -Depth 4"
            result = subprocess.run(["powershell.exe", "-NoProfile", "-Command", command], capture_output=True,
                                    text=True, timeout=20, check=True, **hidden_process())
            info.update(json.loads(result.stdout))
        elif sys.platform == "darwin":
            info["cpu"] = subprocess.check_output(["sysctl", "-n", "machdep.cpu.brand_string"], text=True).strip()
    except (OSError, subprocess.SubprocessError, ValueError):
        info["hardware_probe_incomplete"] = True
    return info


def doctor(config):
    if config.get("speech_backend") in {"phonon_cpu"}:
        from small_models import cpu_runtime_check
        return {"requested": "cpu", "placement": "explicit_cpu", **cpu_runtime_check()}
    if config.get("speech_backend") != "nemo":
        return {"requested": "mlx", "placement": "not_probed"}
    binary = Path(config["native_sdk"]) / "bin" / ("nemo-speech.exe" if os.name == "nt" else "nemo-speech")
    result = subprocess.run([str(binary), "doctor", "--json"], capture_output=True, text=True,
                            timeout=30, check=True, **hidden_process())
    raw = json.loads(result.stdout)
    backend = config.get("native_backend", "cpu")
    features = raw.get("features", {})
    if features.get("backend_cuda") is not False:
        raise RuntimeError("Expected a verified CUDA-free native runtime")
    if backend != "cpu" and (not features.get("backend_" + backend) or not raw.get("accelerator_available")):
        raise RuntimeError(f"{backend} is unavailable; explicitly install/select the CPU profile to test CPU")
    gpu = int(config.get("gpu", -1))
    devices = raw.get("devices", [])
    selected = next((d for d in devices if d.get("index") == gpu and d.get("type") == "gpu"), None)
    if backend != "cpu" and selected is None:
        raise RuntimeError(f"GPU index {gpu} is not a reported GPU")
    if backend == "cpu" and gpu != -1:
        raise ValueError("CPU profile must use gpu=-1")
    return {"version": raw.get("version"), "requested": backend, "cuda_compiled": False,
            "selected_device": selected, "devices": devices,
            "placement": "explicit_device_requested; per_operator_offload_not_measured",
            "warnings": raw.get("runtime_warnings", [])}


def find_native_worker():
    if os.environ.get("CAPTIONFLOW_FORCE_PYTHON_WORKER") == "1":
        return None
    name = "CaptionFlowWorker.exe" if os.name == "nt" else "CaptionFlowWorker"
    override = os.environ.get("CAPTIONFLOW_NATIVE_WORKER", "").strip()
    candidates = ([Path(override)] if override else []) + [
        Path(sys.executable).resolve().parent / name,
        ROOT / name,
        ROOT / "gpui/target/release" / name,
        ROOT / "gpui/target/debug" / name,
    ]
    for path in candidates:
        if path.is_file() and (os.name == "nt" or os.access(path, os.X_OK)):
            return path
    return None


def _can_use_native_worker(config):
    if config.get("speech_backend") != "nemo":
        return False
    targets = [t for t in (config.get("targets") or []) if t]
    return not targets or config.get("translation_backend") == "llama"


class WorkerSession:
    def __init__(self, config, callback=None):
        self.events = queue.Queue()
        self.logs = collections.deque(maxlen=120)
        self.callback = callback
        self.waiting_ready = True
        self.lock = threading.Lock()
        native_worker = find_native_worker() if _can_use_native_worker(config) else None
        self.native = native_worker is not None
        command = [str(native_worker)] if native_worker is not None else [sys.executable, "-u", str(WORKER_DIR / "worker.py")]
        self.process = subprocess.Popen(command,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0,
            env={**os.environ, "PYTHONDONTWRITEBYTECODE": "1", "PYTHONIOENCODING": "utf-8", "HF_HUB_OFFLINE": "1", "HF_HUB_DISABLE_TELEMETRY": "1", "DO_NOT_TRACK": "1"}, **hidden_process())
        self.readers = [threading.Thread(target=self._read, daemon=True),
                        threading.Thread(target=self._logs, daemon=True)]
        for thread in self.readers:
            thread.start()
        self.send({**config, "type": "configure", "allow_downloads": False})

    def _read(self):
        try:
            for raw in self.process.stdout:
                line = raw.decode("utf-8").strip()
                if not line:
                    continue
                event = json.loads(line)
                timestamp = time.monotonic()
                if self.waiting_ready:
                    self.events.put((timestamp, event))
                if self.callback:
                    self.callback(timestamp, event)
        except (ValueError, OSError) as exc:
            self.logs.append(redact(exc))
        finally:
            if self.waiting_ready:
                self.events.put((time.monotonic(), {"type": "eof"}))

    def _logs(self):
        try:
            for raw in self.process.stderr:
                line = raw.decode("utf-8", errors="replace").strip()
                self.logs.append(redact(line[:2000]))
        except (ValueError, OSError):
            pass

    def send(self, event):
        payload = (json.dumps(event, ensure_ascii=False) + "\n").encode("utf-8")
        with self.lock:
            self.process.stdin.write(payload)
            self.process.stdin.flush()

    def send_audio(self, pcm):
        if self.native:
            frame = b"\x00" + struct.pack("<I", len(pcm)) + pcm
            with self.lock:
                self.process.stdin.write(frame)
                self.process.stdin.flush()
            return
        self.send({"type": "audio", "pcm": base64.b64encode(pcm).decode("ascii")})

    def ready(self, timeout=180, cancelled=None):
        deadline = time.monotonic() + timeout
        while True:
            if cancelled and cancelled.is_set():
                raise InterruptedError("Cancelled while loading")
            if time.monotonic() >= deadline:
                raise TimeoutError("Worker startup exceeded limit")
            try:
                _, event = self.events.get(timeout=min(.2, max(.01, deadline - time.monotonic())))
            except queue.Empty:
                continue
            if event["type"] == "ready":
                self.waiting_ready = False
                return event
            if event["type"] in ("error", "eof"):
                raise RuntimeError(event.get("message", "Worker exited during startup") + "\n" + "\n".join(self.logs)[-8000:])
            if time.monotonic() >= deadline:
                raise TimeoutError("Worker startup exceeded limit")

    def stop(self, timeout=60):
        if self.process.poll() is None:
            self.send({"type": "stop"})
            self.process.stdin.close()
            self.process.wait(timeout=timeout)
        for thread in self.readers:
            thread.join(timeout=2)

    def cancel(self):
        """Interrupt model loading/inference without waiting for the stdin lock."""
        if self.process.poll() is None:
            self.process.terminate()
            def reap():
                try: self.process.wait(timeout=1)
                except subprocess.TimeoutExpired:
                    self.process.kill(); self.process.wait(timeout=2)
            threading.Thread(target=reap, daemon=True).start()

    def close(self):
        if self.process.poll() is None:
            self.process.terminate()
            try:
                self.process.wait(timeout=8)
            except subprocess.TimeoutExpired:
                self.process.kill(); self.process.wait()
        for thread in self.readers:
            thread.join(timeout=2)
        for stream in (self.process.stdin, self.process.stdout, self.process.stderr):
            stream.close()
