"""Run real installed inference and prove that Windows blocks its network access."""

import json
import socket
import subprocess
import sys
import tempfile
from pathlib import Path

root = Path(sys.argv[1]).resolve()
output = Path(sys.argv[2])
sys.path.insert(0, str(root / "portable"))
from benchmark import trial
from common import OFFLINE_BUNDLE, inference_command, inference_environment
from diarization import MODEL_ID, resolve_model
from feedback import Feedback
from runtime_assets import install

assert OFFLINE_BUNDLE == root / "portable/data"
# The control process is the same executable outside the AppContainer.
address = sys.argv[3]
with socket.create_connection((address, 443), timeout=10):
    pass
probe = """
import ctypes
import socket
import sys
from ctypes import wintypes

kernel = ctypes.WinDLL("kernel32", use_last_error=True)
advapi = ctypes.WinDLL("advapi32", use_last_error=True)
kernel.GetCurrentProcess.restype = wintypes.HANDLE
advapi.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
advapi.GetTokenInformation.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p, wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)]
token = wintypes.HANDLE()
assert advapi.OpenProcessToken(kernel.GetCurrentProcess(), 8, ctypes.byref(token))
value, returned = wintypes.DWORD(), wintypes.DWORD()
assert advapi.GetTokenInformation(token, 29, ctypes.byref(value), ctypes.sizeof(value), ctypes.byref(returned))
assert value.value == 1, "Inference is not running in an AppContainer"
try:
    with socket.create_connection((sys.argv[1], 443), timeout=10):
        raise AssertionError("AppContainer reached the public TCP endpoint")
except OSError as error:
    assert error.winerror == 10013, error
"""
result = subprocess.run(inference_command([sys.executable, "-B", "-c", probe, address]),
                        input="", capture_output=True, text=True, env=inference_environment(), timeout=30)
assert result.returncode == 0, (result.stdout, result.stderr)

with tempfile.TemporaryDirectory() as scratch:
    data = Path(scratch)
    (data / "network-consent.json").write_text('{"consent": true}')
    feedback = Feedback(data, offline=True)
    assert not feedback.allowed
    try:
        feedback.consent(True)
    except PermissionError:
        pass
    else:
        raise AssertionError("Offline consent can be enabled")

    diarization = resolve_model(MODEL_ID, OFFLINE_BUNDLE / "models", False, print)
    assert Path(diarization).is_file()
    fixture = root / "docs/fixtures/fr-synthetic.json"
    results = {}
    for speech in ("nemotron", "phonon"):
        config = install(data, "cpu", allow_network=False, speech=speech, bundle=OFFLINE_BUNDLE)
        if speech == "nemotron":
            config["diarization_model"] = diarization
        result = trial(config, fixture, 6, "realtime")
        assert result["status"] == "ok", result
        assert result["source_events"] > 0 and result["missing_final_captions"] == 0, result
        assert result["missing_final_translations"] == 0 and result["translation_lag_seconds"], result
        results[speech] = result
    (output / "offline-inference.json").write_text(json.dumps(results, indent=2))
