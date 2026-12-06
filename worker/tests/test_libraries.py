"""`python -m earshot_worker.libraries`, run as the app runs it."""
import json
import shutil
import subprocess
import sys
from pathlib import Path

import cratelib
import pytest

WORKER_DIR = Path(__file__).resolve().parent.parent


def run(*args) -> list[dict]:
    p = subprocess.run(
        [sys.executable, "-m", "earshot_worker.libraries", *map(str, args)],
        cwd=WORKER_DIR,
        capture_output=True,
        text=True,
        timeout=60,
    )
    lines = [json.loads(line) for line in p.stdout.splitlines()]
    assert ("error" in lines[-1]) == (p.returncode != 0), p.stderr
    return lines


def wine_xml(tmp_path: Path) -> Path:
    """A Rekordbox XML as rekordbox under Wine writes it (`C:/` paths), with one
    track whose file is in `tmp_path/Music` and one that's gone."""
    (tmp_path / "Music" / "house").mkdir(parents=True)
    (tmp_path / "Music" / "house" / "a.mp3").write_bytes(b"not really audio")
    (tmp_path / "Music" / "house" / "b.mp3").write_bytes(b"nor this")
    lib = cratelib.Library("test")
    lib.add_track(cratelib.Track("3", "C:/users/dj/Music/house/b.mp3", title="B", file_size=8))
    lib.add_track(
        cratelib.Track(
            "1",
            "C:/users/dj/Music/house/a.mp3",
            file_size=16,
            title="A",
            artist="X",
            genre="House",
            bpm=124.0,
            key=cratelib.Key(9, True),
            rating=3,
            colour=0xFF0000,
        )
    )
    lib.add_track(cratelib.Track("2", "C:/users/dj/Music/gone.mp3", title="Gone"))
    lib.playlists.children.append(
        cratelib.Playlist.folder("Sets", [cratelib.Playlist("Friday", ["2", "1"])])
    )
    xml = tmp_path / "rekordbox.xml"
    cratelib.write(lib, cratelib.RekordboxXml(xml))
    return xml


def test_read_finds_files_behind_wine_paths(tmp_path):
    xml = wine_xml(tmp_path)
    *progress, last = run("read", "rekordbox_xml", xml, "--root", tmp_path / "Music")
    assert all("progress" in m for m in progress)
    lib = last["library"]
    by_title = {t["title"]: t for t in lib["tracks"]}
    a = by_title["A"]
    assert a["file"] == str(tmp_path / "Music" / "house" / "a.mp3")
    assert a["location"] == "C:/users/dj/Music/house/a.mp3"
    assert (a["artist"], a["genre"], a["bpm"], a["key"], a["rating"]) == ("X", "House", 124.0, "Am", 3)
    assert by_title["Gone"]["file"] is None
    assert lib["paths"] == {str(tmp_path): "C:/users/dj"}
    assert by_title["Gone"]["bpm"] is None and by_title["Gone"]["key"] is None
    [sets] = lib["playlists"]
    assert (sets["name"], sets["kind"]) == ("Sets", "folder")
    [friday] = sets["children"]
    assert friday["kind"] == "playlist"
    assert friday["tracks"] == [by_title["Gone"]["id"], a["id"]]


def test_rules_found_before_are_used_without_searching(tmp_path):
    xml = wine_xml(tmp_path)
    rules = json.dumps({str(tmp_path / "Music"): "C:/users/dj/Music"})
    *progress, last = run("read", "rekordbox_xml", xml, "--paths", rules)
    by_title = {t["title"]: t for t in last["library"]["tracks"]}
    assert by_title["A"]["file"] == str(tmp_path / "Music" / "house" / "a.mp3")
    assert last["library"]["paths"] == json.loads(rules)


def test_find_detects_a_library_at_a_path(tmp_path):
    xml = wine_xml(tmp_path)
    [msg] = run("find", tmp_path)
    assert msg["libraries"] == [
        {"format": "rekordbox_xml", "path": str(xml), "volume_root": None, "name": "Rekordbox XML (rekordbox.xml)"}
    ]


def test_an_unreadable_library_is_an_error(tmp_path):
    bad = tmp_path / "rekordbox.xml"
    bad.write_text("not xml")
    [msg] = run("read", "rekordbox_xml", bad)
    assert msg["error"]


@pytest.mark.skipif(shutil.which("ffmpeg") is None, reason="needs ffmpeg")
def test_cues_and_grids_come_on_earshots_timeline(tmp_path):
    """An MP3's times move earlier by what symphonia trims; other formats' don't."""
    from cratelib.offsets import mp3_gapless_offset_ms

    music = tmp_path / "Music"
    music.mkdir()
    files = {}
    for ext in ("mp3", "flac"):
        files[ext] = music / f"t.{ext}"
        subprocess.run(
            ["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "sine=d=4", str(files[ext])],
            check=True,
        )
    lib = cratelib.Library("test")
    for i, f in enumerate(files.values()):
        lib.add_track(
            cratelib.Track(
                str(i),
                str(f),
                title=f.suffix[1:],
                cues=[
                    cratelib.Cue(cratelib.CueRole.CUE, 1000.0, slot=0, name="drop", colour=0x00FF00),
                    cratelib.Cue(cratelib.CueRole.LOOP, 2000.0, end_ms=3000.0),
                ],
                grid=[cratelib.TempoMarker(500.0, 120.0, 1)],
            )
        )
    xml = tmp_path / "rb.xml"
    cratelib.write(lib, cratelib.RekordboxXml(xml))

    plain = run("read", "rekordbox_xml", xml)[-1]["library"]["tracks"]
    assert all("cues" not in t for t in plain)
    tracks = {t["title"]: t for t in run("read", "rekordbox_xml", xml, "--cues")[-1]["library"]["tracks"]}
    shift = mp3_gapless_offset_ms(files["mp3"]) / 1000
    assert shift > 0.02
    for title, s in (("mp3", shift), ("flac", 0.0)):
        t = tracks[title]
        hot, loop = sorted(t["cues"], key=lambda c: c["start_s"])
        assert hot == pytest.approx(
            {"role": "cue", "start_s": 1.0 - s, "end_s": None, "slot": 0, "name": "drop", "colour": 0x00FF00}
        )
        assert (loop["role"], loop["slot"]) == ("loop", None)
        assert (loop["start_s"], loop["end_s"]) == pytest.approx((2.0 - s, 3.0 - s))
        [m] = t["grid"]
        assert m == pytest.approx({"start_s": 0.5 - s, "bpm": 120.0, "beat": 1})


def test_files_are_looked_for_only_inside_the_roots(tmp_path, monkeypatch):
    """A library from another computer whose music is elsewhere here: not searched
    for above the roots (on macOS listing the home folder raises privacy prompts),
    found once the user picks the folder it's in."""
    from earshot_worker import libraries

    home = tmp_path / "home"
    music, elsewhere = home / "Music", home / "Elsewhere"
    music.mkdir(parents=True)
    (elsewhere / "DJ" / "house").mkdir(parents=True)
    for name, data in (("a.mp3", b"aaaa"), ("b.mp3", b"bbbbbb")):
        (elsewhere / "DJ" / "house" / name).write_bytes(data)
    lib = cratelib.Library("test")
    lib.add_track(cratelib.Track("1", "D:/Music/house/a.mp3", title="A", file_size=4))
    lib.add_track(cratelib.Track("2", "D:/Music/house/b.mp3", title="B", file_size=6))
    monkeypatch.setattr(libraries, "send", lambda _: None)
    monkeypatch.setattr(Path, "home", lambda: home)

    assert libraries.find_files(lib, [music], {}) == {}, "not above the music folder"
    assert lib.tracks["1"].file is None
    assert libraries.find_files(lib, [music, elsewhere], {}) == {str(elsewhere / "DJ"): "D:/Music"}
    assert lib.tracks["1"].file == elsewhere / "DJ" / "house" / "a.mp3"


def test_without_roots_nothing_is_searched(tmp_path, monkeypatch):
    from earshot_worker import libraries

    lib = cratelib.Library("test")
    lib.add_track(cratelib.Track("1", "D:/Music/a.mp3", title="A", file_size=4))
    monkeypatch.setattr(libraries, "discover", lambda *a, **k: pytest.fail("searched"))
    assert libraries.find_files(lib, [], {"x": "y"}) == {"x": "y"}
    assert libraries.find_files(lib, [tmp_path / "gone"], {}) == {}


def test_a_streaming_track_is_sent_as_one_and_not_searched_for(tmp_path, monkeypatch):
    """Rekordbox's SoundCloud and Spotify entries have no file: earshot is told so,
    with the track's id on the service, and no folder is listed looking for one."""
    from earshot_worker import libraries

    lib = cratelib.Library("test")
    lib.add_track(cratelib.Track("1", "soundcloud:tracks:1112985322", title="Streamed"))
    monkeypatch.setattr(libraries, "discover", lambda *a, **k: pytest.fail("searched"))
    assert libraries.find_files(lib, [tmp_path], {}) == {}
    sent = libraries.track_json(lib.tracks["1"], cues=False)
    assert (sent["stream"], sent["stream_ids"], sent["file"]) == (True, {"soundcloud": "1112985322"}, None)
    plain = libraries.track_json(cratelib.Track("2", "/m/a.mp3"), cues=False)
    assert (plain["stream"], plain["stream_ids"]) == (False, {})


def write(spec: dict) -> list[dict]:
    p = subprocess.run(
        [sys.executable, "-m", "earshot_worker.libraries", "write"],
        cwd=WORKER_DIR,
        input=json.dumps(spec),
        capture_output=True,
        text=True,
        timeout=120,
    )
    lines = [json.loads(line) for line in p.stdout.splitlines()]
    assert ("error" in lines[-1]) == (p.returncode != 0), p.stderr
    return lines


def tone(path: Path) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    subprocess.run(
        ["ffmpeg", "-nostdin", "-loglevel", "error", "-f", "lavfi", "-i", "sine=d=4", str(path)],
        check=True,
    )
    return path


needs_ffmpeg = pytest.mark.skipif(shutil.which("ffmpeg") is None, reason="needs ffmpeg")


@needs_ffmpeg
def test_earshots_playlists_go_back_on_rekordboxs_timeline(tmp_path):
    """The reverse of `read --cues`: an MP3's times move later by what symphonia trims."""
    from cratelib.offsets import mp3_gapless_offset_ms

    mp3 = tone(tmp_path / "Music" / "t.mp3")
    spec = {
        "from": {
            "earshot": {
                "tracks": [
                    {
                        "id": 7,
                        "file": str(mp3),
                        "title": "T",
                        "artist": "X",
                        "bpm": 120.0,
                        "key": "Am",
                        "rating": 4,
                        "cues": [
                            {"role": "cue", "start_s": 1.0, "end_s": None, "slot": 0, "name": "drop", "colour": None},
                            {"role": "loop", "start_s": 2.0, "end_s": 3.0, "slot": None, "name": "", "colour": None},
                        ],
                        "grid": [{"start_s": 0.5, "bpm": 120.0, "beat": 1}],
                    }
                ],
                "playlists": [
                    {"name": "Sets", "kind": "folder", "children": [{"name": "Friday", "kind": "playlist", "tracks": [7, 7]}]},
                    {"name": "Digging", "kind": "crate", "tracks": [7]},
                ],
            }
        },
        "target": {"format": "rekordbox_xml", "path": str(tmp_path / "out.xml")},
    }
    *_, last = write(spec)
    assert last["written"]["tracks"] == 1
    assert last["written"]["playlists"] == 2
    back = cratelib.read(cratelib.RekordboxXml(tmp_path / "out.xml"))
    [t] = back.tracks.values()
    assert (t.title, t.artist, t.rating, t.key) == ("T", "X", 4, cratelib.Key(9, True))
    shift = mp3_gapless_offset_ms(mp3)
    hot = next(c for c in t.cues if c.slot == 0)
    assert hot.position_ms == pytest.approx(1000 + shift, abs=1)
    assert t.grid[0].position_ms == pytest.approx(500 + shift, abs=1)
    [sets, digging] = back.playlists.children
    assert sets.children[0].name == "Friday" and len(sets.children[0].track_ids) == 2
    assert digging.name == "Digging"


def test_only_the_chosen_playlists_are_written(tmp_path):
    xml = wine_xml(tmp_path)
    lib = cratelib.read(cratelib.RekordboxXml(xml))
    lib.playlists.children.append(cratelib.Playlist("Other", ["3"]))
    cratelib.write(lib, cratelib.RekordboxXml(xml))
    spec = {
        "from": {
            "source": {"format": "rekordbox_xml", "path": str(xml)},
            "playlists": [[0, 0]],
        },
        "roots": [str(tmp_path / "Music")],
        "target": {"format": "rekordbox_xml", "path": str(tmp_path / "out.xml")},
    }
    *_, last = write(spec)
    back = cratelib.read(cratelib.RekordboxXml(tmp_path / "out.xml"))
    assert [p.name for p in back.playlists.children] == ["Sets"]
    assert [p.name for p in back.playlists.children[0].children] == ["Friday"]
    assert sorted(t.title for t in back.tracks.values()) == ["A", "Gone"]


@needs_ffmpeg
def test_converting_a_stick_moves_its_old_library_aside(tmp_path):
    stick = tmp_path / "STICK"
    stick.mkdir()
    lib = cratelib.Library("test")
    lib.add_track(cratelib.Track("1", str(tone(tmp_path / "Music" / "a.mp3")), title="A"))
    lib.playlists.children.append(cratelib.Playlist("Friday", ["1"]))
    cratelib.write(lib, cratelib.RekordboxUsb(stick), cratelib.RekordboxUsbOptions(waveforms=False, xml=False))
    assert (stick / "PIONEER").is_dir()

    spec = {
        "from": {"source": {"format": "rekordbox_usb", "path": str(stick)}},
        "target": {"format": "serato", "path": str(stick / "_Serato_"), "volume_root": str(stick)},
        "replace": True,
    }
    *_, last = write(spec)
    [moved] = last["written"]["moved"]
    assert Path(moved).name.startswith("PIONEER.earshot-")
    assert not (stick / "PIONEER").exists()
    back = cratelib.read(cratelib.Serato(stick / "_Serato_", str(stick)))
    assert [t.title for t in back.tracks.values()] == ["A"]
    assert [p.name for p in back.playlists.children] == ["Friday"]


def test_without_replace_a_second_library_is_refused(tmp_path):
    stick = tmp_path / "STICK"
    (stick / "PIONEER" / "rekordbox").mkdir(parents=True)
    (stick / "PIONEER" / "rekordbox" / "export.pdb").write_bytes(b"")
    spec = {
        "from": {"earshot": {"tracks": [], "playlists": []}},
        "target": {"format": "serato", "path": str(stick / "_Serato_"), "volume_root": str(stick)},
    }
    *_, last = write(spec)
    assert "already has a rekordbox_usb library" in last["error"]
    assert (stick / "PIONEER").is_dir()


@needs_ffmpeg
def test_merging_adds_a_playlist_to_whats_on_the_stick(tmp_path):
    stick = tmp_path / "STICK"
    stick.mkdir()
    a, b = tone(tmp_path / "Music" / "a.mp3"), tone(tmp_path / "Music" / "b.flac")
    lib = cratelib.Library("test")
    lib.add_track(cratelib.Track("1", str(a), title="A", file_size=a.stat().st_size))
    lib.playlists.children.append(cratelib.Playlist("Friday", ["1"]))
    cratelib.write(lib, cratelib.RekordboxUsb(stick), cratelib.RekordboxUsbOptions(waveforms=False, xml=False))

    track = lambda i, f, title: {"id": i, "file": str(f), "title": title}
    spec = {
        "from": {
            "earshot": {
                "tracks": [track(1, a, "A"), track(2, b, "B")],
                "playlists": [{"name": "Saturday", "kind": "playlist", "tracks": [2, 1]}],
            }
        },
        "target": {"format": "rekordbox_usb", "path": str(stick)},
        "options": {"waveforms": False, "xml": False},
        "merge": True,
    }
    *_, last = write(spec)
    assert last["written"]["on_target"] == 2
    back = cratelib.read(cratelib.RekordboxUsb(stick))
    assert sorted(p.name for p in back.playlists.children) == ["Friday", "Saturday"]
    assert sorted(t.title for t in back.tracks.values()) == ["A", "B"], "A isn't there twice"
