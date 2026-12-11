"""Text-free worker metrics. Times are event arrival times, not screen paints."""
from collections import defaultdict
from math import ceil
from os.path import commonprefix


def p95(values):
    return sorted(values)[ceil(len(values) * .95) - 1] if values else None


def measure(events, boundaries, targets):
    if events and "sequence" in events[0][1]:
        session = events[0][1]["session_id"]
        elapsed = 0
        for seq, (_, event) in enumerate(events, 1):
            if (event.get("session_id") != session or event.get("sequence") != seq or
                    event.get("elapsed_ms", -1) < elapsed):
                raise ValueError(f"Worker session discontinuity at event {seq}")
            elapsed = event["elapsed_ms"]
        if events[-1][1]["type"] != "session_completed":
            raise ValueError("Worker did not confirm shutdown")
    sources = defaultdict(list)
    translations = {}
    for at, event in events:
        if event["type"] == "source":
            sources[event["caption_id"]].append((at, event))
        elif event["type"] == "translation" and event.get("final") and event["text"].strip():
            translations[event["caption_id"], event["revision"], event["language"]] = at
    expected = set()
    erased = characters = 0
    lag, stable, translated = [], [], []
    for key, boundary in boundaries.items():
        revisions = sources[key]
        if not revisions or not revisions[-1][1]["final"]:
            raise ValueError(f"Unfinished source caption {key}")
        end, final = revisions[-1]
        lag.append(end - boundary)
        first = final["text"].split()[:1]
        stable_at = end
        for at, event in reversed(revisions):
            if event["text"].split()[:1] != first:
                break
            stable_at = at
        stable.append(stable_at - revisions[0][0])
        previous = ""
        for _, event in revisions:
            text = event["text"]
            erased += len(previous) - len(commonprefix([previous, text]))
            previous = text
        characters += len(previous)
        for language in targets:
            job = (key, final["revision"], language)
            expected.add(job)
            if job in translations:
                translated.append(translations[job] - boundary)
    missing = expected.difference(translations)
    if missing:
        raise ValueError(f"Missing final translations {sorted(missing)}")
    return {"source_final_lag_p95": p95(lag), "translation_final_lag_p95": p95(translated),
            "first_word_stabilization_p95": p95(stable), "normalized_erasure": erased / max(characters, 1),
            "matched_translations": len(expected),
            "max_backlog_seconds": max((e.get("backlog_seconds", 0) for _, e in events), default=0)}


def word_error_rate(reference, hypothesis):
    """Case-insensitive, punctuation-stripped WER for space-delimited speech."""
    import re
    expected, actual = [re.findall(r"\w+", s.casefold()) for s in (reference, hypothesis)]
    if not expected:
        raise ValueError("Expected a non-empty reference")
    previous = list(range(len(actual) + 1))
    for i, word in enumerate(expected, 1):
        row = [i]
        for j, candidate in enumerate(actual, 1):
            row.append(min(row[-1] + 1, previous[j] + 1, previous[j-1] + (word != candidate)))
        previous = row
    return previous[-1] / len(expected)
