"""Run both bundled speech profiles and translation from an installed kit."""

import json
import sys
import tempfile
from pathlib import Path

root = Path(sys.argv[1]).resolve()
sys.path.insert(0, str(root / "portable"))
from benchmark import trial
from common import OFFLINE_BUNDLE
from diarization import MODEL_ID, resolve_model
from feedback import Feedback
from runtime_assets import install

assert OFFLINE_BUNDLE == root / "portable/data"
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
    Path(sys.argv[2]).write_text(json.dumps(results, indent=2))
