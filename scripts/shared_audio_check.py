"""Experimental single-encoder Whisper replay with separate source and English decoders."""
import argparse
import hashlib
import json
import os
from pathlib import Path
import time
import wave

import numpy as np


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--fixture", type=Path, default=Path("docs/fixtures/fr-synthetic.json"))
    args = parser.parse_args()
    if not (args.model / "config.json").is_file():
        parser.error("Choose an installed multilingual Whisper model.")
    meta = json.loads(args.fixture.read_text())
    path = args.fixture.parent / meta["audio"]
    if hashlib.sha256(path.read_bytes()).hexdigest() != meta["sha256"]:
        parser.error("Fixture digest mismatch.")
    with wave.open(str(path)) as stream:
        if stream.getparams()[:3] != (1, 2, 16000) or stream.getnframes() > 480000:
            parser.error("Expected up to 30 seconds of mono PCM16 at 16 kHz.")
        audio = np.frombuffer(stream.readframes(stream.getnframes()), dtype="<i2").astype(np.float32)/32768
    os.environ["HF_HUB_OFFLINE"] = "1"
    import mlx.core as mx
    from mlx_whisper.audio import log_mel_spectrogram, N_FRAMES, pad_or_trim
    from mlx_whisper.decoding import decode
    from mlx_whisper.load_models import load_model

    model = load_model(str(args.model), dtype=mx.float16)
    if not model.is_multilingual:
        parser.error("An English-only model cannot perform this comparison.")
    mel = pad_or_trim(log_mel_spectrogram(audio, n_mels=model.dims.n_mels), N_FRAMES, axis=-2)
    mx.eval(mel)
    start = time.monotonic()
    features = model.encoder(mel[None].astype(mx.float16))[0]
    mx.eval(features)
    if features.shape != (model.dims.n_audio_ctx, model.dims.n_audio_state):
        raise ValueError("Unexpected feature dimensions")
    result = {"sha256": meta["sha256"], "encoder_seconds": time.monotonic()-start}
    for task in ("transcribe", "translate"):
        start = time.monotonic()
        text = decode(model, features, language=meta["language"], task=task, without_timestamps=True).text.strip()
        if not text:
            raise ValueError(f"No {task} result")
        result[task] = {"text": text, "decoder_seconds": time.monotonic()-start}
    result["peak_mlx_bytes"] = mx.get_peak_memory()
    print(json.dumps(result, ensure_ascii=False, indent=2))


if __name__ == "__main__":
    main()
