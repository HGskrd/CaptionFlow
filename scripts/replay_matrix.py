"""Resumable native comparisons in the local benchmark journal, without text."""
import argparse
from contextlib import closing
import hashlib
import json
from pathlib import Path
import platform
import sqlite3
from types import SimpleNamespace

from streaming_performance_check import ROOT, check


def sha(path):
    with open(path, "rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def replay(args):
    config = json.loads(args.config.read_text())
    inputs = dict(host=platform.machine(), os=platform.system(), os_release=platform.release(),
                  provider=config["native_backend"], model_sha256=sha(config["speech_model"]),
                  settings_sha256=sha(args.config), targets=args.target,
                  runner_sha256=sha(__file__), check_sha256=sha(Path(__file__).with_name("streaming_performance_check.py")),
                  metrics_sha256=sha(Path(__file__).with_name("session_metrics.py")))
    if args.target:
        inputs.update(translation_sha256=sha(config["translation_model"]), server_sha256=sha(config["llama_server"]))
    args.journal.parent.mkdir(parents=True, exist_ok=True)
    with closing(sqlite3.connect(args.journal, timeout=30)) as db:
        db.execute("CREATE TABLE IF NOT EXISTS native_replays (inputs TEXT PRIMARY KEY, result TEXT NOT NULL)")
        workers = [(path, sha(path)) for path in args.worker]
        for scenario in ("synthetic", "call-turns", "call-overlap"):
            fixture = ROOT / f"docs/fixtures/fr-{scenario}.json"
            audio = json.loads(fixture.read_text())
            if sha(fixture.parent / audio["audio"]) != audio["sha256"]:
                raise ValueError("Invalid fixture")
            for repeat in range(args.repeat):
                # Alternate execution order to distribute cache and thermal effects.
                for path, digest in workers[::1 if repeat % 2 == 0 else -1]:
                    spec = dict(**inputs, scenario=scenario, fixture_sha256=sha(fixture),
                                worker_sha256=digest, repeat=repeat)
                    key = json.dumps(spec, sort_keys=True)
                    row = db.execute("SELECT result FROM native_replays WHERE inputs=?", (key,)).fetchone()
                    if row:
                        result = json.loads(row[0])
                    else:
                        result = check(SimpleNamespace(native_config=args.config, worker=str(path.resolve()),
                            fixture=fixture, seconds=None, profile="Automatic", rate=1, max_final_lag=5,
                            translation=None, target=args.target, include_text=False))
                        with db:
                            db.execute("INSERT OR REPLACE INTO native_replays VALUES (?,?)", (key, json.dumps(result)))
                    print(json.dumps({"inputs": spec, "metrics": result}), flush=True)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--worker", type=Path, action="append", required=True)
    parser.add_argument("--config", type=Path, required=True)
    parser.add_argument("--journal", type=Path, required=True)
    parser.add_argument("--target", action="append", default=[])
    parser.add_argument("--repeat", type=int, default=5)
    options = parser.parse_args()
    if options.repeat < 1:
        parser.error("Pass a positive repeat count")
    replay(options)
