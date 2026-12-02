"""Deterministic dual-delay protocol and alignment checks, without MLX."""
import collections
from pathlib import Path
import sys
from types import SimpleNamespace
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1] / "Sources/CaptionFlow/Resources/worker"))
from caption_core import merge_transcripts, voxtral_delays
from voxtral_stream import run_voxtral_stream, SharedAudio


class DualDelayTest(unittest.TestCase):
    def test_delay_validation(self):
        self.assertEqual(voxtral_delays({}), (480,))
        self.assertEqual(voxtral_delays({"voxtral_dual_delay": True}), (240, 1200))
        for fast, slow in [(0, 1200), (240, 1000), (480, 480), (1200, 960), (True, 2400)]:
            with self.assertRaises(ValueError):
                voxtral_delays({"voxtral_dual_delay": True, "voxtral_delay_ms": fast,
                                "voxtral_correction_delay_ms": slow})

    def test_corrections_keep_the_fast_tail(self):
        cases = [
            ("The train leaves at nine tomorrow morning.", "The train leaves at ten", "The train leaves at ten tomorrow morning."),
            ("I like trains today", "I really like trains", "I really like trains today"),
            ("I really like trains today", "I like trains", "I like trains today"),
            ("We had a meeting today", "We had an important meeting", "We had an important meeting today"),
            ("Go go home now", "Go home", "Go home now"),
            ("你好世界今天", "您好世界", "您好世界今天"),
            ("C'est très bien demain", "C’est très bien", "C’est très bien demain"),
        ]
        for fast, slow, expected in cases:
            with self.subTest(fast=fast, slow=slow):
                self.assertEqual(merge_transcripts(fast, slow), expected)
        self.assertEqual(merge_transcripts("different words", "new phrase"), "different words")
        self.assertEqual(merge_transcripts("different words", "new phrase", final=True), "new phrase")
        self.assertEqual(merge_transcripts("The train", "The train leaves"), "The train leaves")

    def test_shared_conditioning_finalization_and_utterance_reset(self):
        class Scale(int):
            def astype(self, dtype):
                test.assertEqual(dtype, "float16")
                return self
        class Session:
            def __init__(self, model, delay):
                self.model, self.delay = model, delay
                self.done = self.closed = False
                self.chunks = 0
            def feed(self, samples):
                self.chunks += 1
            def close(self):
                self.closed = True
            def step(self, **kwargs):
                self.model_test.assertEqual(self.model.decoder._ada_scales, [self.delay])
                if self.closed:
                    self.done = True
                    return []  # Final must be published even without a new delta.
                if self.chunks == 1:
                    self.chunks += 1
                    return ["The tram leaves tomorrow " if self.delay == 240 else "The train leaves "]
                return []
        class Model:
            encoder = SimpleNamespace(conv_layers_0_conv=SimpleNamespace(
                conv=SimpleNamespace(weight=SimpleNamespace(dtype="float16"))))
            decoder = SimpleNamespace(_ada_scales=None)
            _ada_scale_delay = None
            recomputations = 0
            sessions = []
            def create_streaming_session(self, transcription_delay_ms, **kwargs):
                self._ensure_ada_scales(transcription_delay_ms)
                session = Session(self, transcription_delay_ms)
                session.model_test = test
                self.sessions.append(session)
                return session
            def _ensure_ada_scales(self, delay):
                if self._ada_scale_delay != delay:
                    self.recomputations += 1
                    self.decoder._ada_scales = [Scale(delay)]
                    self._ada_scale_delay = delay
        class Audio:
            def __init__(self, model, decoders):
                self.sessions = [d.session for d in decoders]
            def feed(self, samples, final):
                for session in self.sessions:
                    session.feed(samples)
                    if final:
                        session.close()
        class Inbox:
            jobs = collections.deque([(0, [], False), (0, [], True), (1, [], False), (1, [], True)])
            def next_stream(self):
                return self.jobs.popleft() if self.jobs else None
        test = self
        model, events = Model(), []
        with patch("voxtral_stream.SharedAudio", Audio):
            run_voxtral_stream(Inbox(), model, "en", lambda *args, **metadata: events.append((args, metadata)), (240, 1200))
        self.assertEqual(model.recomputations, 2)
        self.assertEqual(len(model.sessions), 4)
        for utterance in [0, 1]:
            group = [event for event in events if event[0][0] == utterance]
            self.assertEqual(group[0][0][1], "The tram leaves tomorrow")
            self.assertEqual(group[1][0][1], "The train leaves tomorrow")
            self.assertEqual(group[-1][0][1], "The train leaves")
            self.assertTrue(group[-1][0][3])
            self.assertTrue(all(event[1]["revisable"] for event in group))

    def test_shared_audio_encodes_once_and_forks_only_mutable_tail_state(self):
        class Encoder:
            def modules(self):
                return [self]
        encoder = Encoder()
        class Session:
            def __init__(self):
                self._adapter_frames = []
                self._left_pad_seeded = False
                self._mel_filters = object()
                self._smel = {"history": [], "weights": encoder}
                self._sconv = self._senc = self._sproj = self._smel
                self.closed = False
                self.ingests = 0
            def feed(self, samples):
                self.samples = samples
            def _ingest_pending(self):
                self.ingests += 1
                self._smel["history"].extend(self.samples)
                self._adapter_frames.append(tuple(self.samples))
            def close(self):
                self.closed = True
        first, second = Session(), Session()
        shared = SharedAudio(SimpleNamespace(encoder=encoder),
                             [SimpleNamespace(session=s) for s in (first, second)])
        shared.feed([1, 2], False)
        self.assertEqual((first.ingests, second.ingests), (1, 0))
        self.assertEqual(second._adapter_frames, [(1, 2)])
        self.assertFalse(second.closed)
        shared.feed([3], True)
        self.assertEqual(second._smel["history"], [1, 2, 3])
        self.assertIs(second._smel["weights"], encoder)
        self.assertIs(second._smel, second._senc)
        self.assertIsNot(second._smel, first._smel)
        second._smel["history"].append(4)
        self.assertEqual(first._smel["history"], [1, 2, 3])
        self.assertTrue(first.closed and second.closed)

    def test_batched_mel_ingestion_encodes_per_window_and_keeps_remainder(self):
        from voxtral_stream import _enable_batched_mel_ingestion
        class FakeArray:
            def __init__(self, width):
                self.shape = (128, width)
            def __getitem__(self, item):
                sl = item[1]
                start, stop, _ = sl.indices(self.shape[1])
                return FakeArray(stop - start)
        class FakeMX:
            @staticmethod
            def concatenate(parts, axis=0):
                return FakeArray(sum(p.shape[1] for p in parts))
        calls = []
        session = SimpleNamespace(
            _pending_mel=FakeArray(4),
            _mel_frame_group=8,
            _senc=SimpleNamespace(_sw=16),
            _encode_mel=lambda chunk: calls.append(chunk.shape[1]),
        )
        with patch.dict(sys.modules, {"mlx": SimpleNamespace(core=FakeMX), "mlx.core": FakeMX}):
            _enable_batched_mel_ingestion(session)
            # 4 pending + 46 incoming = 50 frames -> 48 usable (split into 32 + 16), 2 pending.
            session._ingest_mel(FakeArray(46))
        self.assertEqual(calls, [32, 16])
        self.assertEqual(session._pending_mel.shape, (128, 2))

    def test_dual_delay_drops_draft_decoder_temporarily_when_catching_up_backlog(self):
        class Scale(int):
            def astype(self, dtype):
                return self
        class Session:
            def __init__(self, delay):
                self.delay = delay
                self.done = False
            def feed(self, samples): pass
            def close(self): self.done = True
            def step(self, **kwargs):
                return [f"d{self.delay} "] if not self.done else []
        class Model:
            encoder = SimpleNamespace(conv_layers_0_conv=SimpleNamespace(
                conv=SimpleNamespace(weight=SimpleNamespace(dtype="float16"))))
            decoder = SimpleNamespace(_ada_scales=None)
            _ada_scale_delay = None
            created = []
            def create_streaming_session(self, transcription_delay_ms, **kwargs):
                self._ensure_ada_scales(transcription_delay_ms)
                self.created.append(transcription_delay_ms)
                return Session(transcription_delay_ms)
            def _ensure_ada_scales(self, delay):
                if self._ada_scale_delay != delay:
                    self.decoder._ada_scales = [Scale(delay)]
                    self._ada_scale_delay = delay
        class Inbox:
            def __init__(self):
                self.queued_samples = 48000
                self.jobs = collections.deque([(0, [], True), (1, [], True)])
            def next_stream(self):
                if not self.jobs:
                    return None
                job = self.jobs.popleft()
                if job[0] == 1:
                    self.queued_samples = 0
                return job
        class Audio:
            def __init__(self, model, decoders):
                self.sessions = [d.session for d in decoders]
            def feed(self, samples, final):
                for session in self.sessions:
                    session.feed(samples)
                    if final:
                        session.close()
        model, events = Model(), []
        with patch("voxtral_stream.SharedAudio", Audio), patch("voxtral_stream._clear_mlx_cache"):
            run_voxtral_stream(Inbox(), model, "en", lambda *a, **kw: events.append((a, kw)), (240, 2400))
        # Utterance 0 had >2s backlog -> only slow (2400); utterance 1 caught up -> dual (240, 2400).
        self.assertEqual(model.created, [2400, 240, 2400])


if __name__ == "__main__":
    unittest.main()
