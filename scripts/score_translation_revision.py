"""Offline MLX experiment. Compare translations under one revised source prompt."""
import argparse
import json
import os
from pathlib import Path
import sys
import time


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--window", type=int, choices=range(1, 33), default=16)
    args = parser.parse_args()
    if not (args.model / "config.json").is_file():
        parser.error("Choose an existing MLX model folder")
    os.environ.update(HF_HUB_OFFLINE="1", HF_HUB_DISABLE_TELEMETRY="1")
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "Sources/CaptionFlow/Resources/worker"))
    import worker
    translator = worker.PrefixTranslator(str(args.model))
    tok = translator.tokenizer
    for line in sys.stdin:
        trial = json.loads(line)
        messages = worker.translation_messages(translator.model_type, trial["source"], trial["language"])
        prompt = tok.apply_chat_template(messages, tokenize=True, add_generation_prompt=True)
        started = time.monotonic()
        results = [worker.score_revision(translator.model, prompt, tok.encode(text, add_special_tokens=False), args.window)
                   for text in trial["candidates"]]
        winner = max(range(len(results)), key=lambda i: results[i]["mean_log_probability"])
        print(json.dumps({"scores": results, "best_index": winner, "seconds": time.monotonic()-started},
                         allow_nan=False), file=worker.PROTOCOL, flush=True)


if __name__ == "__main__":
    main()
