"""Local Hy-MT3 translation over anonymous pipes, inside the Windows AppContainer."""

import codecs
import ctypes
import json
import os
from pathlib import Path
import subprocess
import sys

from caption_core import visible_words


def require_appcontainer():
    from ctypes import wintypes

    kernel = ctypes.WinDLL("kernel32", use_last_error=True)
    advapi = ctypes.WinDLL("advapi32", use_last_error=True)
    kernel.GetCurrentProcess.restype = wintypes.HANDLE
    kernel.CloseHandle.argtypes = [wintypes.HANDLE]
    advapi.OpenProcessToken.argtypes = [wintypes.HANDLE, wintypes.DWORD, ctypes.POINTER(wintypes.HANDLE)]
    advapi.GetTokenInformation.argtypes = [wintypes.HANDLE, ctypes.c_int, ctypes.c_void_p,
                                           wintypes.DWORD, ctypes.POINTER(wintypes.DWORD)]
    token = wintypes.HANDLE()
    if not advapi.OpenProcessToken(kernel.GetCurrentProcess(), 8, ctypes.byref(token)):
        raise ctypes.WinError(ctypes.get_last_error())
    try:
        value, length = wintypes.DWORD(), wintypes.DWORD()
        if not advapi.GetTokenInformation(token, 29, ctypes.byref(value), ctypes.sizeof(value), ctypes.byref(length)):
            raise ctypes.WinError(ctypes.get_last_error())
        if not value.value:
            raise RuntimeError("Windows offline inference requires an AppContainer.")
        advapi.GetTokenInformation(token, 30, None, 0, ctypes.byref(length))
        storage = ctypes.create_string_buffer(length.value)
        if not advapi.GetTokenInformation(token, 30, storage, length, ctypes.byref(length)):
            raise ctypes.WinError(ctypes.get_last_error())
        if wintypes.DWORD.from_buffer_copy(storage).value:
            raise RuntimeError("The offline AppContainer unexpectedly has capabilities.")
    finally:
        kernel.CloseHandle(token)


class LocalTranslator:
    def __init__(self, configuration, emit, message_builder):
        self.emit = emit
        self.messages = message_builder
        self.model_type = configuration["translation_model_type"]
        # NeMo ships DLLs with the same basenames. A second process keeps both
        # engines in the same AppContainer and gives each its own DLL namespace.
        self.process = subprocess.Popen([sys.executable, "-u", __file__],
                                        stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                                        text=True, encoding="utf-8")
        try:
            self.send({key: configuration[key] for key in ("translation_library", "translation_model", "gpu")})
            if not self.receive().get("ready"):
                raise RuntimeError("The local translator could not start.")
        except BaseException:
            self.close()
            raise

    def send(self, value):
        self.process.stdin.write(json.dumps(value, ensure_ascii=True) + "\n")
        self.process.stdin.flush()

    def receive(self):
        line = self.process.stdout.readline()
        if not line:
            raise RuntimeError("The local translator closed its pipe.")
        response = json.loads(line)
        if "error" in response:
            raise RuntimeError(response["error"])
        return response

    def translate(self, text, language, source_language, revision, caption_id):
        self.send({"instruction": self.messages(self.model_type, text, language)[0]["content"]})
        output = ""
        previous = ""
        while True:
            response = self.receive()
            if response.get("done"):
                break
            output += response["piece"]
            words = visible_words(output)
            if words and words != previous:
                self.emit("translation", revision=revision, caption_id=caption_id, language=language,
                          text=words, cached_tokens=0, final=False)
                previous = words
        self.emit("translation", revision=revision, caption_id=caption_id, language=language,
                  text=output.strip(), cached_tokens=0, final=True)

    def close(self):
        self.process.stdin.close()
        try:
            self.process.wait(timeout=2)
        except subprocess.TimeoutExpired:
            self.process.kill()
            self.process.wait()
        self.process.stdout.close()


class NativeModel:
    def __init__(self, configuration):
        path = Path(configuration["translation_library"])
        self.library = ctypes.CDLL(str(path))
        signature = (
            ("open", [ctypes.c_char_p, ctypes.c_char_p, ctypes.c_int, ctypes.c_int], ctypes.c_void_p),
            ("prompt", [ctypes.c_void_p, ctypes.c_char_p], ctypes.c_int),
            ("next", [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int], ctypes.c_int),
            ("close", [ctypes.c_void_p], None),
        )
        for name, parameters, result in signature:
            method = getattr(self.library, "cf_llama_" + name)
            method.argtypes = parameters
            method.restype = result
        self.handle = self.library.cf_llama_open(
            os.fsencode(configuration["translation_model"]), os.fsencode(path.parent),
            0 if configuration["gpu"] < 0 else 99, 2,
        )
        if not self.handle:
            raise RuntimeError("Could not load the bundled Hy-MT3 model.")

    def generate(self, instruction):
        if self.library.cf_llama_prompt(self.handle, instruction.encode("utf-8")) != 0:
            raise RuntimeError("Could not prepare the local translation prompt.")
        decoder = codecs.getincrementaldecoder("utf-8")(errors="replace")
        buffer = ctypes.create_string_buffer(1024)
        while True:
            count = self.library.cf_llama_next(self.handle, buffer, len(buffer))
            if count == -2:
                tail = decoder.decode(b"", final=True)
                if tail:
                    yield tail
                return
            if count < 0:
                raise RuntimeError("The local translation engine could not decode a token.")
            piece = decoder.decode(buffer.raw[:count])
            if piece:
                yield piece

    def close(self):
        self.library.cf_llama_close(self.handle)


def serve():
    sys.stdin.reconfigure(encoding="utf-8")
    sys.stdout.reconfigure(encoding="utf-8", line_buffering=True)

    def send(value):
        print(json.dumps(value, ensure_ascii=True))

    try:
        require_appcontainer()
        model = NativeModel(json.loads(sys.stdin.readline()))
        send({"ready": True})
        try:
            for line in sys.stdin:
                instruction = json.loads(line)["instruction"]
                for piece in model.generate(instruction):
                    send({"piece": piece})
                send({"done": True})
        finally:
            model.close()
    except (OSError, RuntimeError, ValueError) as error:
        send({"error": str(error)})
        sys.exit(1)


if __name__ == "__main__":
    serve()
