"""
Mimir local speech-to-text server: OpenAI whisper-large-v3-turbo (the model Groq runs) on the RTX 3070.
100% local on 127.0.0.1:9879, no daily limit, nothing leaves the PC.

POST /stt?prompt=<words to expect>   body: a 16 kHz mono 16-bit WAV   ->  {"text": "...", "ms": 180}
POST /stt?song=1                     the same body, a request for a song  ->  {"text": "...", "hindi": "...", "ms": 350}
GET  /health                                                         ->  {"ok": true, "ready": true, ...}
POST /shutdown
"""

import io
import json
import os
import threading
import time
import wave
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import parse_qs, urlparse

import numpy as np

# on its own: two CPU threads that sleep when idle (inside the voice server, its settings already apply)
os.environ.setdefault("OMP_NUM_THREADS", "2")
os.environ.setdefault("KMP_BLOCKTIME", "0")
os.environ.setdefault("OMP_WAIT_POLICY", "PASSIVE")

import hf_models  # noqa: E402

MODEL_ID = "openai/whisper-large-v3-turbo"
hf_models.offline_if_complete(hf_models.HEARING)

import torch  # noqa: E402
from huggingface_hub import hf_hub_download  # noqa: E402
from transformers import AutoProcessor, WhisperForConditionalGeneration  # noqa: E402

torch.set_num_threads(2)

SR = 16000
# Whisper hears 30 s at a time; longer clips are written down window by window (see `windows`)
WINDOW = 30 * SR
# Told that it hears English, Whisper writes Hindi titles by ear or even translates them ("Tere Liye" became "for you").
# A request for a song is heard twice more: with titles of both kinds as the hint, and as Hindi.
SONG_HINT = (
    "Play Tum Hi Ho on Spotify. Play Blinding Lights on Spotify. Play Kabira. Play Believer. "
    "Play Ae Dil Hai Mushkil on Spotify. Play Shape of You. Play Ilahi, Zaalima, Janam Janam."
)
SONG_HINT_HINDI = "प्ले तुम ही हो ऑन स्पॉटिफाई। प्ले कबीरा।"


def windows(audio: np.ndarray) -> list[np.ndarray]:
    """The clip in pieces of up to 30 s. Each ends in the quietest moment of its last 6 s, so no word is cut in two."""
    pieces, start, step = [], 0, SR // 10
    while len(audio) - start > WINDOW:
        end = start + WINDOW
        level = [float(np.square(audio[i:i + 2 * step]).sum()) for i in range(end - 6 * SR, end - 2 * step + 1, step)]
        cut = end - 6 * SR + int(np.argmin(level)) * step + step
        pieces.append(audio[start:cut])
        start = cut
    if len(audio) - start >= SR // 4 or not pieces:
        pieces.append(audio[start:])  # not a sliver at the end of a long clip
    return pieces


class Whisper:
    def __init__(self):
        self.ready = False
        self.error = None
        self.device = "cuda" if torch.cuda.is_available() else "cpu"
        self.dtype = torch.float16 if self.device == "cuda" else torch.float32
        self.lock = threading.Lock()
        self.prompt_cache = {}
        self.processor = None
        self.model = None

    def fetch(self):
        """Gets the model (1.6 GB) if it is not on this PC. Before `load`, because the voice has to wait for that one."""
        try:
            hf_hub_download(MODEL_ID, "model.safetensors")
        except Exception as e:  # noqa: BLE001
            print(f"[MimirSTT] the model could not be fetched: {type(e).__name__}: {e}", flush=True)

    def load(self):
        try:
            t = time.time()
            self.processor = AutoProcessor.from_pretrained(MODEL_ID)
            self.model = (
                WhisperForConditionalGeneration.from_pretrained(MODEL_ID, dtype=self.dtype, attn_implementation="sdpa")
                .to(self.device)
                .eval()
            )
            # the first pass sets up the GPU kernels, so the first real command is not slow
            self.transcribe(np.zeros(SR, dtype=np.float32), "Mimir.")
            self.ready = True
            print(f"[MimirSTT] {MODEL_ID} ready on {self.device} in {time.time() - t:.1f}s", flush=True)
        except Exception as e:  # noqa: BLE001
            self.error = f"{type(e).__name__}: {e}"
            print(f"[MimirSTT] load failed: {self.error}", flush=True)

    def _prompt_ids(self, prompt: str):
        if not prompt:
            return None
        ids = self.prompt_cache.get(prompt)
        if ids is None:
            ids = self.processor.get_prompt_ids(prompt, return_tensors="pt").to(self.device)
            if len(self.prompt_cache) > 8:
                self.prompt_cache.clear()
            self.prompt_cache[prompt] = ids
        return ids

    @torch.inference_mode()
    def _window(self, audio: np.ndarray, prompt: str, language: str = "en", most: int | None = None) -> str:
        feats = self.processor(audio, sampling_rate=SR, return_tensors="pt").input_features
        feats = feats.to(self.device, dtype=self.dtype)
        # up to 448 tokens with the prompt: far more than any command
        kwargs = dict(language=language, task="transcribe", do_sample=False, num_beams=1)
        if most:
            kwargs["max_new_tokens"] = most  # Hindi letters for English words can go round in circles
        ids = self._prompt_ids(prompt)
        if ids is not None:
            kwargs["prompt_ids"] = ids
        out = self.model.generate(feats, **kwargs)
        text = self.processor.batch_decode(out, skip_special_tokens=True)[0].strip()
        # some transformers versions hand the prompt back in front of the words
        if prompt and text.startswith(prompt.strip()):
            text = text[len(prompt.strip()):].strip()
        return text

    def transcribe(self, audio: np.ndarray, prompt: str) -> str:
        with self.lock:
            parts = [self._window(piece, prompt) for piece in windows(audio)]
            return " ".join(p for p in parts if p).strip()

    def song(self, audio: np.ndarray) -> tuple[str, str]:
        with self.lock:
            clip = audio[:WINDOW]
            return (
                self._window(clip, SONG_HINT, most=60),
                self._window(clip, SONG_HINT_HINDI, language="hi", most=50).replace("\ufffd", ""),
            )


ENGINE = Whisper()
SERVER_REF: ThreadingHTTPServer | None = None


def read_wav(raw: bytes) -> np.ndarray:
    with wave.open(io.BytesIO(raw), "rb") as w:
        if w.getframerate() != SR or w.getsampwidth() != 2:
            raise ValueError(f"expected 16 kHz 16-bit audio, got {w.getframerate()} Hz {8 * w.getsampwidth()}-bit")
        pcm = np.frombuffer(w.readframes(w.getnframes()), dtype=np.int16)
        if w.getnchannels() > 1:
            pcm = pcm.reshape(-1, w.getnchannels()).mean(axis=1).astype(np.int16)
    return pcm.astype(np.float32) / 32768.0


class SttServer(ThreadingHTTPServer):
    allow_reuse_address = True
    daemon_threads = True

    def handle_error(self, request, client_address):
        import sys

        if isinstance(sys.exc_info()[1], (ConnectionResetError, ConnectionAbortedError, BrokenPipeError)):
            return  # Mimir dropped a kept-alive connection: nothing went wrong
        super().handle_error(request, client_address)


def from_a_web_page(headers) -> bool:
    """A browser on this PC can reach 127.0.0.1 for any site that is open in it; only Mimir may use this server.
    A page gives itself away by Origin or Sec-Fetch-Site, or by the name of its site in Host."""
    host = (headers.get("Host") or "").rsplit(":", 1)[0].lower()
    return (
        headers.get("Origin") is not None
        or headers.get("Sec-Fetch-Site", "none") != "none"
        or host not in ("", "127.0.0.1", "localhost")
    )


class SttHandler(BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def setup(self):
        super().setup()
        try:
            import socket as _sock

            self.connection.setsockopt(_sock.IPPROTO_TCP, _sock.TCP_NODELAY, 1)
        except Exception:  # noqa: BLE001
            pass

    def log_message(self, format, *args):  # noqa: A002
        pass

    def _json(self, code: int, obj: dict, close: bool = False):
        body = json.dumps(obj).encode()
        self.send_response(code)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        if close:
            self.send_header("Connection", "close")
        self.end_headers()
        self.wfile.write(body)

    def _refused(self) -> bool:
        length = self.headers.get("Content-Length") or "0"
        if not from_a_web_page(self.headers) and length.isdigit() and int(length) <= 64 * 1024 * 1024:
            return False
        self.close_connection = True
        self.send_response(403)
        self.send_header("Content-Length", "0")
        self.send_header("Connection", "close")
        self.end_headers()
        return True

    def do_GET(self):
        if self._refused():
            return
        if urlparse(self.path).path == "/health":
            self._json(200, {
                "ok": True,
                "ready": ENGINE.ready,
                "model": MODEL_ID,
                "device": ENGINE.device,
                "error": ENGINE.error,
            })
        else:
            self._json(404, {"ok": False})

    def do_POST(self):
        if self._refused():
            return
        url = urlparse(self.path)
        length = int(self.headers.get("Content-Length", "0"))
        raw = self.rfile.read(length) if length > 0 else b""
        if url.path == "/shutdown":
            self._json(200, {"ok": True}, close=True)
            if SERVER_REF is not None:
                threading.Thread(target=SERVER_REF.shutdown, daemon=True).start()
            return
        if url.path != "/stt":
            self._json(404, {"ok": False})
            return
        if not ENGINE.ready:
            self._json(503, {"ok": False, "error": ENGINE.error or "still loading"})
            return
        try:
            audio = read_wav(raw)
            query = parse_qs(url.query)
            prompt = query.get("prompt", [""])[0]
            t = time.time()
            if "song" in query:
                text, hindi = ENGINE.song(audio)
                self._json(200, {"ok": True, "text": text, "hindi": hindi, "ms": int((time.time() - t) * 1000)})
                return
            text = ENGINE.transcribe(audio, prompt)
            ms = int((time.time() - t) * 1000)
            self._json(200, {"ok": True, "text": text, "ms": ms, "seconds": round(len(audio) / SR, 2)})
        except (ConnectionAbortedError, BrokenPipeError):
            return
        except Exception as e:  # noqa: BLE001
            self._json(500, {"ok": False, "error": f"{type(e).__name__}: {e}"})


def start(port: int, load: bool = True) -> threading.Thread:
    """Listens on `port` at once and (with `load`) loads the model in the background; returns the serving
    thread. The voice server calls this with load=False so both run in one Python (one copy of PyTorch and
    CUDA) and loads the model itself once the voice is ready."""
    global SERVER_REF
    server = SttServer(("127.0.0.1", port), SttHandler)
    SERVER_REF = server
    # until the model is loaded, /stt answers 503 and Mimir uses its other speech-to-text
    if load:
        threading.Thread(target=ENGINE.load, daemon=True).start()
    print(f"[MimirSTT] Listening on http://127.0.0.1:{port}", flush=True)

    def serve():
        try:
            server.serve_forever(poll_interval=2.0)
        finally:
            server.server_close()

    t = threading.Thread(target=serve, name="mimir-stt", daemon=True)
    t.start()
    return t


def main():
    # on its own only: inside the voice server, the voice keeps its own number formats
    torch.backends.cuda.matmul.allow_tf32 = True
    start(int(os.environ.get("MIMIR_STT_PORT", "9879"))).join()


if __name__ == "__main__":
    main()
