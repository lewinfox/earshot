"""Stem separation (issue #2): split a track into drums, bass and vocals, on the GPU
if there is one.

Two models can do it, and `choose` picks one: HTDemucs (the default; fine on a CPU), or
Stem Fission's v1-Small, which separates better but needs a GPU to be bearable: on a CPU
it's over ten times slower and takes about 8 GB. `EARSHOT_STEMS_MODEL` says which:
`htdemucs`, `stem-fission-small`, or `auto` to go by the hardware.

Only three stems are written. The app works out the fourth ("other") as the track
minus those three, so with every stem at full level it plays the original exactly.

HTDemucs is given the track in chunks, each with a little audio either side for
context, cross-faded where they overlap. That keeps memory down (a whole 4-minute track
at once peaks around 2.4 GB) and gives progress as it goes. Stem Fission does its own.

A model's weights are downloaded the first time it's used (about 80 MB for HTDemucs,
1.8 GB for Stem Fission), into the Hugging Face cache.
"""
from __future__ import annotations

import logging
import os
from pathlib import Path

import numpy as np
import soundfile as sf

from . import device

log = logging.getLogger(__name__)

HTDEMUCS = "htdemucs"
STEM_FISSION = "stem-fission-small"
MODEL_ENV = "EARSHOT_STEMS_MODEL"
# What `auto` asks of the hardware before it picks Stem Fission. Provisional, until it's
# been measured on more machines (bench_stems.py). Apple Silicon's GPU shares the
# computer's memory, so that's the whole machine's.
MIN_CUDA_GB = 6
MIN_MPS_GB = 16
VERSIONS = {"stems": 1}
# The stems written, in this order. ("other" is derived by the app.)
STORED = ("drums", "bass", "vocals")
# Both models work at this rate.
SAMPLE_RATE = 44100
# HTDemucs' chunks.
CHUNK_S = 60.0
# Overlap between chunks, cross-faded.
OVERLAP_S = 2.0

_models: dict = {}


def _gpu_memory_gb(on: str) -> float:
    """The memory torch device `on` has: the card's own, or on Apple Silicon the
    computer's."""
    if on == "cuda":
        import torch

        return torch.cuda.get_device_properties(0).total_memory / 2**30
    return os.sysconf("SC_PAGE_SIZE") * os.sysconf("SC_PHYS_PAGES") / 2**30


def choose() -> str:
    """The model to separate with: `EARSHOT_STEMS_MODEL`'s, or for `auto` the best this
    computer can run in reasonable time."""
    want = os.environ.get(MODEL_ENV) or HTDEMUCS
    if want in (HTDEMUCS, STEM_FISSION):
        return want
    if want != "auto":
        raise ValueError(f"{MODEL_ENV} must be {HTDEMUCS}, {STEM_FISSION} or auto, not {want!r}")
    on = device.best()
    need = {"cuda": MIN_CUDA_GB, "mps": MIN_MPS_GB}.get(on)
    # Half a GB of slack: a "6 GB" card reports a little less.
    if need is None or _gpu_memory_gb(on) < need - 0.5:
        return HTDEMUCS
    return STEM_FISSION


def fade(start: int, lo: int, hi: int, n: int, chunk: int, ov: int) -> np.ndarray:
    """The weights for the chunk starting at `start` (separated over `lo..hi`, with
    `ov` frames of context either side) in a track of `n` frames. Each overlap with a
    neighbour is a straight cross-fade over `2·ov` frames centred on the boundary, so
    neighbouring chunks' weights always sum to one, wherever the track ends."""
    t = np.arange(lo, hi, dtype=np.float64)
    w = np.ones(hi - lo)
    if start > 0:  # a chunk before
        w *= np.clip((t - (start - ov)) / (2 * ov), 0.0, 1.0)
    if start + chunk < n:  # a chunk after
        w *= np.clip(((start + chunk + ov) - t) / (2 * ov), 0.0, 1.0)
    return w.astype(np.float32)


# How the stems are written, by the `codec` the app asks for: lossless for a lossless
# track, Vorbis (about 3 MB a minute for all three) for a lossy one. Both come back
# sample for sample, which the app relies on.
CODECS = {
    "flac": ("flac", dict(format="FLAC", subtype="PCM_16")),
    "vorbis": ("ogg", dict(format="OGG", subtype="VORBIS", compression_level=0.5)),
}


def check(req: dict) -> None:
    out = req.get("out_dir")
    if not isinstance(out, str) or not out:
        raise ValueError("stems needs an 'out_dir'")
    if req.get("codec", "flac") not in CODECS:
        raise ValueError(f"stems' 'codec' must be one of {', '.join(CODECS)}")


def _download(repo: str, files: list[str], progress) -> None:
    """Fetch a model's files into the Hugging Face cache, with progress by bytes.
    Nothing to do once they're there."""
    from huggingface_hub import hf_hub_download, try_to_load_from_cache
    from tqdm.auto import tqdm

    missing = [f for f in files if not isinstance(try_to_load_from_cache(repo, f), str)]
    if not missing:
        return
    log.info("downloading %s: %s", repo, ", ".join(missing))
    progress(0.0)

    class Report(tqdm):
        """tqdm, quiet, reporting each file's share of the download."""

        def __init__(self, *a, **k):
            k["file"] = open(os.devnull, "w")
            super().__init__(*a, **k)

        def update(self, n=1):
            super().update(n)
            if self.total:
                progress((done + self.n / self.total) / len(missing))

    for done, f in enumerate(missing):
        hf_hub_download(repo, f, tqdm_class=Report)
    progress(1.0)


def _get_htdemucs(progress_for):
    if HTDEMUCS not in _models:
        import yaml
        from demucs.hf import DEFAULT_NAMESPACE, hf_repo_name
        from demucs.pretrained import get_model
        from huggingface_hub import hf_hub_download

        repo = f"{DEFAULT_NAMESPACE}/{hf_repo_name(HTDEMUCS)}"
        with open(hf_hub_download(repo, f"{HTDEMUCS}.yaml")) as f:
            sigs = yaml.safe_load(f)["models"]
        _download(repo, [f"{s}.safetensors" for s in sigs], progress_for("download"))
        log.info("loading %s", HTDEMUCS)
        _models[HTDEMUCS] = get_model(HTDEMUCS).eval()
    return _models[HTDEMUCS]


def _get_stem_fission(progress_for, on: str, dtype):
    key = (STEM_FISSION, on, dtype)
    if key not in _models:
        from huggingface_hub import hf_hub_download
        from stem_fission import StemSeparator
        from stem_fission.models import MODELS

        repo, name = "facebook/stem-fission", "v1-Small"
        spec = MODELS[name]
        files = [spec.encoder_weights, *spec.separator_weights.values()]
        _download(repo, files, progress_for("download"))
        weights = Path(hf_hub_download(repo, files[0])).parent
        log.info("loading %s on %s", STEM_FISSION, on)
        _models[key] = StemSeparator.from_pretrained(
            name, stems=STORED, device=on, dtype=dtype, weights_dir=weights)
    return _models[key]


def _stem_fission(mix, progress_for, on: str, dtype=None) -> np.ndarray:
    """Stem Fission v1-Small's stored stems (stems, 2, frames) of `mix` (2, frames) at
    `SAMPLE_RATE`, run on device `on`. `dtype`: None for the package's choice (bfloat16
    on CUDA, else float32)."""
    model = _get_stem_fission(progress_for, on, dtype)
    progress = progress_for("stems")
    progress(0.0)
    hop = 8 * SAMPLE_RATE // model.overlap  # it works through 8 s chunks
    # One more than the track fills, for the lead-in it adds.
    chunks, done = mix.shape[1] / hop + 1, 0
    whole = type(model)._separate_chunk

    # It has no callback, so report (and stop, when cancelled) as each chunk starts.
    def chunk(x):
        nonlocal done
        progress(min(1.0, done / chunks))
        done += 1
        return whole(model, x)

    model._separate_chunk = chunk
    try:
        stems = model.separate(mix, SAMPLE_RATE)
    finally:
        del model._separate_chunk
    progress(1.0)
    return np.stack([stems[s].numpy() for s in STORED])


def _htdemucs(mix, progress_for) -> np.ndarray:
    """HTDemucs' stored stems (stems, 2, frames) of `mix` (2, frames) at `SAMPLE_RATE`."""
    import torch
    from demucs.apply import apply_model

    model = _get_htdemucs(progress_for)
    progress = progress_for("stems")
    progress(0.0)
    sr, n = SAMPLE_RATE, mix.shape[1]
    # As the demucs CLI does: separate a normalised copy, then undo the scaling.
    ref = mix.mean(0)
    mean, std = float(ref.mean()), float(ref.std()) or 1.0
    norm = (mix - mean) / std

    idx = [model.sources.index(s) for s in STORED]
    out = np.zeros((len(STORED), 2, n), dtype=np.float32)
    chunk, ov = int(CHUNK_S * sr), int(OVERLAP_S * sr)
    starts = list(range(0, n, chunk)) or [0]
    for k, start in enumerate(starts):
        lo, hi = max(0, start - ov), min(n, start + chunk + ov)

        # Demucs calls this after each of its ~8 s slices: progress, and a chance to
        # stop (`progress` raises when the job is cancelled).
        def slice_done(d, k=k, lo=lo, hi=hi):
            if d.get("state") == "end":
                seg = float(getattr(model, "segment", None) or 8.0) * sr
                within = min(1.0, (d["segment_offset"] + seg) / (hi - lo))
                progress((k + within) / len(starts))

        def run(on, lo=lo, hi=hi, slice_done=slice_done):
            with torch.no_grad():
                return apply_model(model, norm[None, :, lo:hi], shifts=1, split=True,
                                   overlap=0.25, progress=False, callback=slice_done,
                                   device=on)[0].cpu()

        # On the GPU if there is one; a failure there is run again on the CPU (a
        # cancelled job's exception isn't an `Exception`, so it isn't caught).
        try:
            part = run(device.best())
        except Exception as e:
            if not device.on_gpu():
                raise
            device.gpu_failed(e)
            part = run("cpu")
        out[:, :, lo:hi] += (part[idx] * std + mean).numpy() * fade(start, lo, hi, n, chunk, ov)
        progress((k + 1) / len(starts))
    return out


def _separate(mix, progress_for) -> tuple[str, np.ndarray]:
    """The model that separated `mix`, and its stored stems."""
    model = choose()
    if model == STEM_FISSION:
        on = device.best()
        try:
            return model, _stem_fission(mix, progress_for, on)
        except Exception:
            if on == "cpu":
                raise
            # Out of memory, most likely. Far too slow on the CPU, and HTDemucs
            # may well still fit on the GPU.
            log.warning("%s on %s failed; using %s", model, on, HTDEMUCS, exc_info=True)
            _models.clear()
    return HTDEMUCS, _htdemucs(mix, progress_for)


def separate(y: np.ndarray, sr: int, req: dict, progress_for, emit) -> None:
    """Separate `y` (frames, channels) and write the stored stems, in the `codec` asked
    for, into `req["out_dir"]`."""
    import torch

    if y.ndim == 1:
        y = y[:, None]
    if y.shape[1] == 1:
        y = np.repeat(y, 2, axis=1)
    y = y[:, :2]
    mix = torch.from_numpy(np.ascontiguousarray(y.T, dtype=np.float32))
    # The models only take their own rate: separate at that, and convert the stems back
    # to the track's, so they line up with it sample for sample. Any error the round
    # trip leaves ends up in "other", which the app derives from the track.
    if sr != SAMPLE_RATE:
        import julius

        mix = julius.resample_frac(mix, sr, SAMPLE_RATE)
    model, out = _separate(mix, progress_for)
    if sr != SAMPLE_RATE:
        out = julius.resample_frac(torch.from_numpy(out), SAMPLE_RATE, sr, output_length=len(y)).numpy()

    dest = Path(req["out_dir"])
    dest.mkdir(parents=True, exist_ok=True)
    ext, opts = CODECS[req.get("codec", "flac")]
    files = {}
    for i, name in enumerate(STORED):
        f = dest / f"{name}.{ext}"
        # In blocks: libsndfile's Vorbis encoder crashes on one big write.
        with sf.SoundFile(f, "w", sr, 2, **opts) as o:
            for k in range(0, out.shape[2], 1 << 15):
                o.write(np.clip(out[i, :, k : k + (1 << 15)].T, -1.0, 1.0))
        files[name] = str(f)
    emit("stems", {"model": model, "files": files})
