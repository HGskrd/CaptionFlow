import os
os.environ.setdefault('QT_QPA_PLATFORM', 'offscreen')
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT/'portable'))
from PySide6.QtWidgets import QApplication, QMessageBox
import common
from gpui_engine import Backend, LANGUAGES
from common import WorkerSession
import runtime_assets
import zipfile

APP = QApplication.instance() or QApplication([])


class GPUIBackendTests(unittest.TestCase):
    def test_multiple_languages_reach_worker_and_independent_visible_lanes(self):
        with tempfile.TemporaryDirectory() as directory:
            backend=Backend(directory)
            backend.command({'type':'set','key':'targets','value':['French','Spanish','Japanese','French']})
            backend.config_path().write_text('{}')
            self.assertEqual(backend.configuration()['targets'], ['French','Spanish','Japanese'])
            for language,text in [('French','Bonjour le monde.'),('Spanish','Hola al mundo.'),('Japanese','こんにちは世界。')]:
                backend.receive(dict(type='translation', language=language, caption_id='a', revision=1, text=text, final=True))
            backend.receive(dict(type='speaker',caption_id='a',speaker_id='2'))
            state=backend.snapshot()
            for lane in state['canvas']['lanes'][1:]:
                self.assertEqual(lane['rows'][0]['speaker_id'],'2')
            self.assertEqual([lane['id'] for lane in state['canvas']['lanes']], ['original','translation:French','translation:Spanish','translation:Japanese'])
            self.assertEqual(state['translations']['Spanish'],'Hola al mundo.')
            self.assertEqual(state['translations']['Japanese'],'こんにちは世界。')
            self.assertFalse(state['online'])
            self.assertIn('Czech',LANGUAGES)
            backend.deleteLater();APP.processEvents()

    def test_archive_receives_revisions_until_done_and_excludes_preview(self):
        with tempfile.TemporaryDirectory() as directory:
            events = []
            backend = Backend(directory, transcript_event=events.append)
            backend.command({'type': 'preview'})
            self.assertEqual(events, [])
            backend.feedback.state['consent'] = False
            def start():
                backend.task = type('FinishedTask', (), {'is_alive': lambda self: False})()
            with patch.object(backend, 'start_listening', start):
                backend.command({'type': 'start'})
            source = dict(type='source', caption_id='1', revision=1, text='Transcript.')
            backend.receive(source)
            backend.command({'type': 'shutdown'})
            self.assertFalse(backend.snapshot()['shutdownComplete'])
            translation = dict(type='translation', caption_id='1', revision=1,
                               language='French', text='Transcription.', final=True)
            backend.receive(translation)
            backend.done('Stopped')
            self.assertEqual([event['type'] for event in events],
                             ['begin', 'source', 'translation', 'end'])
            self.assertTrue(backend.snapshot()['shutdownComplete'])
            backend.deleteLater(); APP.processEvents()

    def test_loading_is_distinct_from_listening_and_persists_selected_targets(self):
        with tempfile.TemporaryDirectory() as directory:
            backend=Backend(directory)
            backend.command({'type':'set','key':'targets','value':['German','Hindi']})
            backend.deleteLater();APP.processEvents()
            backend=Backend(directory)
            self.assertEqual(backend.extra['targets'],['German','Hindi'])
            class Running:
                def is_alive(self): return True
            backend.task=Running();backend.activity='loading';backend.activity_started=time.monotonic()-8
            state=backend.snapshot()
            self.assertTrue(state['busy']);self.assertFalse(state['listening']);self.assertIn('8s elapsed',state['phase'])
            backend.task=None;backend.deleteLater();APP.processEvents()

    def test_diarization_leaves_ambiguous_and_unlabelled_speech_neutral(self):
        from diarization import dominant_speaker
        self.assertIsNone(dominant_speaker(0,2,[]))
        self.assertEqual(dominant_speaker(0,2,[(0,2,1)]),'1')
        self.assertIsNone(dominant_speaker(0,2,[(0,1,1),(1,2,2)]))
        self.assertEqual(dominant_speaker(0,2,[(0,1.8,2),(1.8,2,1)]),'2')
        from diarization import LiveDiarization
        tracker=object.__new__(LiveDiarization)
        tracker.ranges={'a':(0,2)};tracker.labels={};tracker.segments=[(0,2,1)]
        events=[];tracker.emit=lambda kind,**value: events.append(value)
        tracker.label_turns()
        tracker.segments=[(0,1,1),(1,2,2)];tracker.label_turns()
        self.assertEqual([event['speaker_id'] for event in events],['1',''])

    def test_stop_interrupts_a_worker_that_cannot_read_stdin(self):
        process=subprocess.Popen([sys.executable,'-c','import time; time.sleep(30)'])
        session=object.__new__(WorkerSession);session.process=process
        started=time.monotonic()
        try:
            session.cancel();process.wait(timeout=2)
            self.assertLess(time.monotonic()-started,2)
        finally:
            if process.poll() is None: process.kill();process.wait()

    def test_windows_default_data_directory_prefers_portable_and_env_override(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'portable').mkdir()
            with patch.object(common, 'ROOT', root), \
                 patch.object(common.sys, 'platform', 'win32'), \
                 patch.dict(os.environ, {'LOCALAPPDATA': str(root / 'AppDataLocal'), 'CAPTIONFLOW_DATA': ''}, clear=False):
                self.assertEqual(common.default_data_directory(), root / 'portable' / 'data')
                (root / 'Uninstall.exe').write_bytes(b'MZ')
                self.assertEqual(common.default_data_directory(), root / 'AppDataLocal' / 'CaptionFlow')
            with patch.object(common, 'ROOT', root), \
                 patch.dict(os.environ, {'CAPTIONFLOW_DATA': str(root / 'ExplicitData')}, clear=False):
                self.assertEqual(common.default_data_directory(), root / 'ExplicitData')

    def _populate_offline_windows_assets(self, data_dir, backends=('vulkan', 'cpu')):
        data = Path(data_dir)
        downloads = data / 'downloads'
        models_dir = data / 'models'
        downloads.mkdir(parents=True, exist_ok=True)
        models_dir.mkdir(parents=True, exist_ok=True)
        (data / 'offline-only.json').write_text(json.dumps({'offline_only': True}), encoding='utf-8')
        nemo_hashes = {}
        llama_assets = {}
        for backend in backends:
            key = f'windows-x86_64-{backend}'
            nemo_zip = downloads / f'nemo-speech-{runtime_assets.NEMO_VERSION}-{key}.zip'
            with zipfile.ZipFile(nemo_zip, 'w') as zf:
                zf.writestr('nemo/bin/nemo-speech.exe', b'MZ')
                zf.writestr('nemo/bin/nemo-speech', b'ELF')
            nemo_hashes[key] = runtime_assets.sha256(nemo_zip)
            suffix = runtime_assets.LLAMA_ASSETS[key][0]
            llama_zip = downloads / f'llama-{runtime_assets.LLAMA_TAG}-bin-{suffix}'
            with zipfile.ZipFile(llama_zip, 'w') as zf:
                zf.writestr('llama/llama-server.exe', b'MZ')
                zf.writestr('llama/llama-server', b'ELF')
            llama_assets[key] = (suffix, runtime_assets.sha256(llama_zip))
        models = {}
        for name, spec in runtime_assets.MODELS.items():
            model_file = models_dir / spec['file']
            model_file.write_bytes(f'fake-{name}'.encode())
            models[name] = {**spec, 'sha256': runtime_assets.sha256(model_file)}
        return nemo_hashes, llama_assets, models

    def _wait_backend(self, backend, timeout=10.0):
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline:
            APP.processEvents()
            if backend.task is None or not backend.task.is_alive():
                APP.processEvents()
                if backend.activity != 'setup':
                    return
            time.sleep(0.02)
        self.fail('Timed out waiting for backend background task')

    def test_offline_bundle_auto_verifies_hides_downloads_and_skips_consent(self):
        with tempfile.TemporaryDirectory() as directory:
            nemo_hashes, llama_assets, models = self._populate_offline_windows_assets(directory)
            with patch.object(sys, 'platform', 'win32'), \
                 patch.object(runtime_assets, 'platform_key', return_value='windows-x86_64'), \
                 patch.dict(runtime_assets.NEMO_HASHES, nemo_hashes), \
                 patch.dict(runtime_assets.LLAMA_ASSETS, llama_assets), \
                 patch.object(runtime_assets, 'MODELS', models), \
                 patch.object(common, 'doctor', return_value={'requested': 'vulkan'}), \
                 patch.object(QMessageBox, 'question', side_effect=AssertionError('Consent dialog must not open')), \
                 patch('urllib.request.urlopen', side_effect=AssertionError('Network must not be used')):
                backend = Backend(directory, auto_prepare=False)
                backend.prepare_local_models()
                self._wait_backend(backend)
                state = backend.snapshot()
                self.assertTrue(state['offlineOnly'])
                self.assertFalse(state['online'])
                self.assertTrue(state['installed'])
                self.assertEqual(state['notice'], '')
                self.assertEqual(state['error'], '')
                model_fields = {f['key']: f for f in state['sections'][2][0]['fields']}
                self.assertEqual(model_fields['installed']['value'], 'Ready')
                self.assertNotIn('install', model_fields)
                self.assertNotIn('enableDiarization', model_fields)
                self.assertEqual([o['value'] for o in model_fields['speech']['options']], ['nemotron'])
                backend.command({'type': 'privacy'})
                self.assertIn('local-only', backend.snapshot()['notice'].lower())
                backend.deleteLater(); APP.processEvents()

    def test_offline_auto_setup_falls_back_from_vulkan_to_cpu(self):
        with tempfile.TemporaryDirectory() as directory:
            nemo_hashes, llama_assets, models = self._populate_offline_windows_assets(directory)
            def fake_doctor(config):
                if config['native_backend'] == 'vulkan':
                    raise RuntimeError('vulkan is unavailable')
                return {'requested': 'cpu'}
            with patch.object(sys, 'platform', 'win32'), \
                 patch.object(runtime_assets, 'platform_key', return_value='windows-x86_64'), \
                 patch.dict(runtime_assets.NEMO_HASHES, nemo_hashes), \
                 patch.dict(runtime_assets.LLAMA_ASSETS, llama_assets), \
                 patch.object(runtime_assets, 'MODELS', models), \
                 patch.object(common, 'doctor', side_effect=fake_doctor), \
                 patch('urllib.request.urlopen', side_effect=AssertionError('Network must not be used')):
                backend = Backend(directory, auto_prepare=False)
                self.assertEqual(backend.backend.currentText(), 'Vulkan')
                backend.prepare_local_models()
                self._wait_backend(backend)
                state = backend.snapshot()
                self.assertTrue(state['installed'])
                self.assertEqual(backend.backend.currentText(), 'CPU')
                self.assertIn('CPU', state['notice'])
                self.assertEqual(state['error'], '')
                self.assertTrue((Path(directory) / 'configuration-cpu.json').is_file())
                saved = json.loads((Path(directory) / 'gpui-preferences.json').read_text(encoding='utf-8'))
                self.assertEqual(saved['backend'], 'CPU')
                backend.deleteLater(); APP.processEvents()

    def test_moved_portable_folder_detects_stale_config_and_reconfigures(self):
        with tempfile.TemporaryDirectory() as directory:
            nemo_hashes, llama_assets, models = self._populate_offline_windows_assets(directory)
            stale = {
                'cache_dir': str(Path(directory) / 'old-location' / 'models'),
                'native_sdk': str(Path(directory) / 'old-location' / 'runtimes' / 'nemo'),
                'speech_model': str(Path(directory) / 'old-location' / 'models' / 'nemotron.gguf'),
            }
            (Path(directory) / 'configuration-vulkan.json').write_text(json.dumps(stale), encoding='utf-8')
            with patch.object(sys, 'platform', 'win32'), \
                 patch.object(runtime_assets, 'platform_key', return_value='windows-x86_64'), \
                 patch.dict(runtime_assets.NEMO_HASHES, nemo_hashes), \
                 patch.dict(runtime_assets.LLAMA_ASSETS, llama_assets), \
                 patch.object(runtime_assets, 'MODELS', models), \
                 patch.object(common, 'doctor', return_value={'requested': 'vulkan'}), \
                 patch('urllib.request.urlopen', side_effect=AssertionError('Network must not be used')):
                backend = Backend(directory, auto_prepare=False)
                self.assertFalse(backend.config_is_current())
                self.assertFalse(backend.snapshot()['installed'])
                backend.prepare_local_models()
                self._wait_backend(backend)
                self.assertTrue(backend.config_is_current())
                self.assertTrue(backend.snapshot()['installed'])
                rebuilt = json.loads((Path(directory) / 'configuration-vulkan.json').read_text(encoding='utf-8'))
                self.assertEqual(Path(rebuilt['cache_dir']).resolve(), (Path(directory) / 'models').resolve())
                backend.deleteLater(); APP.processEvents()

    def test_worker_session_uses_native_worker_and_binary_pcm_frames(self):
        import common, struct, subprocess
        with tempfile.TemporaryDirectory() as directory:
            mock = Path(directory) / 'CaptionFlowWorker'
            mock.write_text(
                'import json, struct, sys\n'
                'cfg = json.loads(sys.stdin.buffer.readline().decode())\n'
                'assert cfg["type"] == "configure"\n'
                'sys.stdout.buffer.write(b\'{"type":"ready","engine":"nemotron_native"}\\n\')\n'
                'sys.stdout.buffer.flush()\n'
                'tag = sys.stdin.buffer.read(1)\n'
                'assert tag == b"\\x00"\n'
                'size = struct.unpack("<I", sys.stdin.buffer.read(4))[0]\n'
                'payload = sys.stdin.buffer.read(size)\n'
                'stop = json.loads(sys.stdin.buffer.readline().decode())\n'
                'assert stop["type"] == "stop"\n'
                'sys.stdout.buffer.write((json.dumps({"type":"source","bytes":len(payload)})+"\\n").encode())\n'
                'sys.stdout.buffer.flush()\n',
                encoding='utf-8',
            )
            mock.chmod(0o755)
            received = []
            real_popen = subprocess.Popen

            def launch_fixture(command, **kwargs):
                self.assertEqual(command, [str(mock)])
                return real_popen([sys.executable, "-u", str(mock)], **kwargs)

            with (
                patch.dict(os.environ, {'CAPTIONFLOW_NATIVE_WORKER': str(mock)}, clear=False),
                patch.object(common.subprocess, 'Popen', side_effect=launch_fixture),
            ):
                session = common.WorkerSession(
                    {'speech_backend': 'nemo', 'targets': []},
                    callback=lambda _, ev: received.append(ev),
                )
                try:
                    self.assertTrue(session.native)
                    ready = session.ready(timeout=5)
                    self.assertEqual(ready['engine'], 'nemotron_native')
                    pcm = struct.pack('<4f', 0.1, -0.1, 0.2, -0.2)
                    session.send_audio(pcm)
                    session.stop(timeout=5)
                finally:
                    session.close()
            self.assertEqual([ev['bytes'] for ev in received if ev.get('type') == 'source'], [16])


if __name__=='__main__': unittest.main()
