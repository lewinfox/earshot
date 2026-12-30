"""Stems: the chunks' cross-fade weights cover every frame exactly once, wherever the
track ends, and the model is chosen by the setting and the hardware (the models
themselves aren't run here)."""
import numpy as np
import pytest

from earshot_worker import device, stems
from earshot_worker.stems import HTDEMUCS, STEM_FISSION, fade

SR = 100  # frames per "second", to keep the arrays small
CHUNK, OV = 60 * SR, 2 * SR


@pytest.mark.parametrize("seconds", [10, 59.99, 60, 61, 61.99, 62, 62.01, 120, 180.5, 182, 185, 243.7])
def test_chunk_weights_sum_to_one(seconds):
    n = int(seconds * SR)
    total = np.zeros(n)
    for start in range(0, n, CHUNK):
        lo, hi = max(0, start - OV), min(n, start + CHUNK + OV)
        total[lo:hi] += fade(start, lo, hi, n, CHUNK, OV)
    np.testing.assert_allclose(total, 1.0, atol=1e-6)


@pytest.mark.parametrize(
    "setting, on, gb, model",
    [
        (None, "mps", 64, HTDEMUCS),  # the default, whatever the hardware
        ("", "mps", 64, HTDEMUCS),
        (HTDEMUCS, "cuda", 24, HTDEMUCS),
        (STEM_FISSION, "cpu", 8, STEM_FISSION),
        ("auto", "cpu", 64, HTDEMUCS),
        ("auto", "mps", 8, HTDEMUCS),
        ("auto", "mps", 16, STEM_FISSION),
        ("auto", "cuda", 4, HTDEMUCS),
        ("auto", "cuda", 5.8, STEM_FISSION),  # a "6 GB" card
    ],
)
def test_choice_of_model(monkeypatch, setting, on, gb, model):
    monkeypatch.delenv(stems.MODEL_ENV, raising=False)
    if setting is not None:
        monkeypatch.setenv(stems.MODEL_ENV, setting)
    monkeypatch.setattr(device, "best", lambda: on)
    monkeypatch.setattr(stems, "_gpu_memory_gb", lambda _on: gb)
    assert stems.choose() == model


def test_unknown_model_is_refused(monkeypatch):
    monkeypatch.setenv(stems.MODEL_ENV, "demucs")
    with pytest.raises(ValueError, match="stem-fission-small"):
        stems.choose()


@pytest.mark.parametrize("on, falls_back", [("mps", True), ("cpu", False)])
def test_stem_fission_failing(monkeypatch, on, falls_back):
    """On a GPU, HTDemucs does the job instead; on the CPU, the job fails."""

    def fail(*_a):
        raise RuntimeError("out of memory")

    monkeypatch.setenv(stems.MODEL_ENV, STEM_FISSION)
    monkeypatch.setattr(device, "best", lambda: on)
    monkeypatch.setattr(stems, "_stem_fission", fail)
    monkeypatch.setattr(stems, "_htdemucs", lambda *_a: "stems")
    if falls_back:
        assert stems._separate(None, None) == (HTDEMUCS, "stems")
    else:
        with pytest.raises(RuntimeError):
            stems._separate(None, None)
