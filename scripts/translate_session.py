"""Translate a CaptionFlow JSON export offline using a local MLX translation model."""
import argparse
import json
import os
from pathlib import Path
import sys


def translate(session, targets, translator, glossary, *, replace=False):
    segments = session.get("segments")
    if not segments:
        raise ValueError("This export predates timed session history.")
    for language in dict.fromkeys(targets):
        terms = glossary.get(language, {})
        for segment in segments:
            original = segment.get("original")
            if not original:
                continue
            existing = segment["translations"].get(language) or {}
            if not replace and existing.get("final_text") and existing.get("revision") == original["revision"]:
                continue
            text = translator(original["text"], language, terms).strip()
            if not text:
                raise ValueError(f"No {language} translation for segment {segment['id']}")
            segment["translations"][language] = {
                "text": text, "revision": original["revision"], "final_text": True,
            }
        session["translations"][language] = "\n".join(
            seg["translations"][language]["text"] for seg in segments if language in seg["translations"])
        if session.get("session"):
            selected = session["session"].setdefault("targets", [])
            if language not in selected:
                selected.append(language)
    return session


def local_translator(path):
    if not (path / "config.json").is_file():
        raise ValueError("Choose a local MLX model directory.")
    os.environ.update(HF_HUB_OFFLINE="1", HF_HUB_DISABLE_TELEMETRY="1")
    sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "Sources/CaptionFlow/Resources/worker"))
    import worker
    from mlx_lm import generate
    translator = worker.PrefixTranslator(str(path))

    def run(text, language, terms):
        matches = {k: v for k, v in terms.items() if k.casefold() in text.casefold()}
        messages = worker.translation_messages(translator.model_type, text, language)
        if matches:
            messages[-1]["content"] = ("Use this terminology when applicable. " +
                                      json.dumps(matches, ensure_ascii=False) + "\n" + messages[-1]["content"])
        tokens = translator.tokenizer.apply_chat_template(messages, tokenize=True, add_generation_prompt=True)
        return generate(translator.model, translator.tokenizer, prompt=tokens, max_tokens=512, verbose=False)
    return run


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("source", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--model", type=Path, required=True)
    parser.add_argument("--target", action="append", required=True)
    parser.add_argument("--glossary", type=Path)
    parser.add_argument("--replace", action="store_true", help="Regenerate all selected translations in the copy")
    args = parser.parse_args()
    if args.output.exists():
        parser.error("Choose an unused output path")
    data = json.loads(args.source.read_text(encoding="utf-8"))
    glossary = json.loads(args.glossary.read_text(encoding="utf-8")) if args.glossary else {}
    result = translate(data, args.target, local_translator(args.model), glossary, replace=args.replace)
    with open(
            args.output, "x", encoding="utf-8", opener=lambda path, flags: os.open(path, flags, 0o600)) as output:
        json.dump(result, output, ensure_ascii=False, indent=2)


if __name__ == "__main__":
    main()
