"""Exercise the local checkpoint journal without starting inference."""
import importlib.util
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import Mock, patch


class ReplayTest(unittest.TestCase):
    def test_interrupted_pair_resumes_and_invalidates_only_changed_worker(self):
        runner = Path(__file__).with_name("replay_matrix.py")
        spec = importlib.util.spec_from_file_location("replay_matrix", runner)
        matrix = importlib.util.module_from_spec(spec)
        check = Mock(side_effect=[{"source_finals": 1}, RuntimeError("interrupted")])
        stub = SimpleNamespace(ROOT=runner.resolve().parents[1], check=check)
        with patch.dict(sys.modules, streaming_performance_check=stub):
            spec.loader.exec_module(matrix)
        with tempfile.TemporaryDirectory() as tmp, patch("builtins.print") as output:
            root = Path(tmp)
            model = root / "speech"
            model.write_bytes(b"fixture")
            config = root / "config.json"
            config.write_text(json.dumps({"speech_model": str(model), "native_backend": "cpu"}))
            workers = [root / "old", root / "new"]
            for worker in workers:
                worker.write_text(worker.name)
            args = SimpleNamespace(config=config, target=[], worker=workers,
                                   journal=root / "journal.db", repeat=2)
            with self.assertRaisesRegex(RuntimeError, "interrupted"):
                matrix.replay(args)
            check.side_effect = None
            check.return_value = {"source_finals": 1}
            check.reset_mock()
            output.reset_mock()
            matrix.replay(args)
            self.assertEqual(check.call_count, 11)
            self.assertEqual(output.call_count, 12)
            self.assertEqual([Path(c.args[0].worker).name for c in check.call_args_list[:3]],
                             ["new", "new", "old"])
            check.reset_mock()
            matrix.replay(args)
            check.assert_not_called()
            workers[1].write_bytes(b"rebuilt")
            matrix.replay(args)
            self.assertEqual(check.call_count, 6)
            self.assertTrue(all(Path(c.args[0].worker) == workers[1].resolve()
                                for c in check.call_args_list))
