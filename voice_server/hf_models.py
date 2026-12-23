"""The models from Hugging Face that Mimir's voice and hearing need: about 3 GB in <user folder>\\.cache\\huggingface."""

import glob
import os

HUB = os.path.join(os.path.expanduser("~"), ".cache", "huggingface", "hub")
VOICE = {
    "hexgrad/Kokoro-82M": (
        "config.json", "kokoro-v1_0.pth", "voices/bm_lewis.pt", "voices/hm_omega.pt", "voices/hm_psi.pt",
    ),
    "lengyue233/content-vec-best": ("config.json", "pytorch_model.bin"),
    "safe-models/RMVPE": ("model.safetensors",),
}
HEARING = {
    "openai/whisper-large-v3-turbo": (
        "config.json", "generation_config.json", "model.safetensors", "preprocessor_config.json", "tokenizer.json",
        "tokenizer_config.json",
    ),
}


def missing(models: dict, hub: str = HUB) -> list[str]:
    """The files that are not on this PC. A download that was cut off leaves the folder, but not the file in it."""
    out = []
    for repo, files in models.items():
        snapshots = glob.glob(os.path.join(glob.escape(hub), "models--" + repo.replace("/", "--"), "snapshots", "*"))
        out += [f"{repo}/{f}" for f in files if not any(os.path.isfile(os.path.join(s, f)) for s in snapshots)]
    return out


def offline_if_complete(models: dict) -> None:
    """No network at start-up once everything is here. With a file missing (23 Dec: the cache had been emptied), the
    libraries fetch it by themselves. To be called before they are imported."""
    gone = missing(models)
    if not gone:
        os.environ.setdefault("HF_HUB_OFFLINE", "1")
        os.environ.setdefault("TRANSFORMERS_OFFLINE", "1")
    else:
        print(f"[Mimir] Fetching from Hugging Face: {', '.join(gone)}", flush=True)
