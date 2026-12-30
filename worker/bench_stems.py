"""Time the stems models on this computer, to decide which it should use.

    .venv/bin/python bench_stems.py TRACK [--seconds 60] [--out FOLDER]

Runs HTDemucs and Stem Fission v1-Small on the GPU (each in its own process, one at a
time) over the middle of TRACK, and writes their stems to FOLDER to compare by ear. Stem
Fission is tried in each number format, and first over 10 s that's also done on the CPU:
"agrees" is how closely the two match (above about 30 dB is as good as identical; a low
figure means the GPU gets it wrong). The 10 s also warm it up, so they aren't timed.

The first run downloads the models (1.9 GB).
"""
from __future__ import annotations

import argparse
import json
import platform
import subprocess
import sys
import tempfile
import time
from pathlib import Path

import numpy as np

CHECK_S = 10


def quiet(_name):
    return lambda _f: None


def load(track: str, seconds: float) -> np.ndarray:
    """`seconds` from the middle of the track, (2, frames) at 44.1 kHz."""
    raw = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", track, "-f", "f32le", "-ac", "2", "-ar", "44100", "-"],
        check=True, stdout=subprocess.PIPE).stdout
    y = np.frombuffer(raw, dtype="<f4").reshape(-1, 2).T
    n = min(y.shape[1], int(seconds * 44100))
    start = (y.shape[1] - n) // 2
    return y[:, start : start + n].copy()


def case(name: str, work: Path, out: Path) -> dict:
    """Run one case, in this process."""
    from earshot_worker import device, stems

    import soundfile as sf
    import torch

    mix = torch.from_numpy(np.load(work / "mix.npy"))
    head = mix[:, : CHECK_S * 44100]
    ref = work / "reference.npy"
    on = device.best()
    model, _, dtype = name.partition(" ")
    if model == stems.HTDEMUCS:
        def run(x):
            return stems._htdemucs(x, quiet)
    else:
        def run(x):
            return stems._stem_fission(x, quiet, on, getattr(torch, dtype))

    if name == "reference":
        np.save(ref, stems._stem_fission(head, quiet, "cpu", torch.float32))
        return {}
    first = run(head)
    r = {"device": on}
    if model == stems.STEM_FISSION and ref.exists():
        want = np.load(ref)
        r["agrees_db"] = float(10 * np.log10((want**2).sum() / (((want - first) ** 2).sum() + 1e-20)))
    t = time.perf_counter()
    got = run(mix)
    r["seconds"] = time.perf_counter() - t
    # HTDemucs carries on on the CPU if the GPU fails.
    r["device"] = device.best()
    if on == "mps":
        r["gpu_gb"] = torch.mps.driver_allocated_memory() / 2**30
    elif on == "cuda":
        r["gpu_gb"] = torch.cuda.max_memory_allocated() / 2**30
    dest = out / name.replace(" ", "-")
    dest.mkdir(parents=True, exist_ok=True)
    rest = mix.numpy() - got.sum(0)
    for stem, x in zip((*stems.STORED, "other"), (*got, rest)):
        sf.write(dest / f"{stem}.wav", np.clip(x.T, -1, 1), 44100)
    return r


def main() -> int:
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("track")
    p.add_argument("--seconds", type=float, default=60)
    p.add_argument("--out", type=Path, default=Path("stems-bench"))
    p.add_argument("--case", help=argparse.SUPPRESS)
    p.add_argument("--work", type=Path, help=argparse.SUPPRESS)
    a = p.parse_args()
    if a.case:
        print(json.dumps(case(a.case, a.work, a.out)))
        return 0

    from earshot_worker import device, stems

    import torch

    on = device.best()
    chip = platform.processor() or platform.machine()
    if sys.platform == "darwin":
        chip = subprocess.run(["sysctl", "-n", "machdep.cpu.brand_string"], capture_output=True, text=True).stdout.strip()
        ram = stems._gpu_memory_gb("mps")
        print(f"{chip}, {ram:.0f} GB, macOS {platform.mac_ver()[0]}, torch {torch.__version__}, on {on}")
    else:
        print(f"{chip}, {platform.system()}, torch {torch.__version__}, on {on}")
    if on == "cpu":
        print("No GPU found: Stem Fission will be slow (about 5 minutes per minute of music).")
    # Weights first, so that no case's time has a download in it.
    print("Fetching the models if they aren't here yet (1.9 GB)...", flush=True)
    stems._get_htdemucs(quiet)
    stems._get_stem_fission(quiet, "cpu", torch.float32)
    stems._models.clear()

    formats = ["float32", "float16", "bfloat16"] if on != "cpu" else ["float32"]
    cases = ["reference"] if on != "cpu" else []
    cases += [stems.HTDEMUCS, *(f"{stems.STEM_FISSION} {d}" for d in formats)]
    with tempfile.TemporaryDirectory() as work:
        mix = load(a.track, a.seconds)
        np.save(Path(work) / "mix.npy", mix)
        length = mix.shape[1] / 44100
        print(f"{length:.0f} s of audio\n")
        for name in cases:
            print(f"{name}...", end=" ", flush=True)
            done = subprocess.run(
                [sys.executable, __file__, a.track, "--case", name, "--work", work, "--out", str(a.out)],
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True)
            if done.returncode:
                print(f"FAILED (exit {done.returncode})\n{done.stderr[-2000:]}")
                continue
            r = json.loads(done.stdout.strip().splitlines()[-1])
            if not r:
                print("done (10 s on the CPU, to check the GPU against)")
                continue
            line = f"{r['seconds']:.1f} s on {r['device']} = {r['seconds'] / length * 6:.1f} min for a 6-minute track"
            if "gpu_gb" in r:
                line += f"; {r['gpu_gb']:.1f} GB GPU memory"
            if "agrees_db" in r:
                line += f"; agrees with the CPU to {r['agrees_db']:.0f} dB"
            print(line, flush=True)
    print(f"\nStems to listen to: {a.out.resolve()}")
    return 0


if __name__ == "__main__":
    sys.exit(main())
