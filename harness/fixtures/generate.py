#!/usr/bin/env python3
"""Regenerate the short synthetic fixtures, or write a long set to a given directory."""

import argparse
import json
from pathlib import Path
import subprocess


def ffmpeg(*args):
    subprocess.run(
        ["ffmpeg", "-v", "error", "-nostdin", "-y", *map(str, args)],
        check=True,
    )


def audio(path, rate, seconds, impulses, channels, seed, *codec, noise=0.025):
    # The low-level noise exercises ordinary Vorbis pages without moving the peaks.
    expression = "val(0)" + "".join(f"+0.8*eq(n,{frame})" for frame in impulses)
    waves = "|".join([expression] * channels)
    ffmpeg(
        "-f", "lavfi", "-i", f"anoisesrc=r={rate}:d={seconds}:a={noise}:seed={seed}",
        "-af", f"aeval=exprs='{waves}'", "-map_metadata", "-1",
        "-fflags", "+bitexact", "-flags:a", "+bitexact", *codec, path,
    )


def song(path, playable, backing):
    instruments = [(25, [64, 59, 55, 50, 45, 40]), (33, [43, 38, 33, 28])]
    tracks = []
    for index in range(playable):
        program, tuning = instruments[index % len(instruments)]

        def bar(signature, marker, frets):
            beats = []
            for beat, fret in enumerate(frets):
                notes = [{"string": 1, "fret": fret}]
                if index % 2 == 0 and beat == 1:
                    notes.append({"string": 2, "fret": fret})
                beats.append({"duration": [1, 4], "notes": notes})
            return {
                "signature": signature,
                "marker": {"text": marker},
                "voices": [{"beats": beats}],
            }

        tracks.append({
            "instrumentId": program,
            "tuning": tuning,
            "strings": len(tuning),
            "measures": [
                bar([2, 4], "Opening", [3, 5]),
                bar([3, 4], "Ending", [7, 9, 10]),
            ],
            "automations": {"tempo": [
                {"measure": 0, "position": 0, "bpm": 120, "type": 4},
                {"measure": 1, "position": 0, "bpm": 180, "type": 4},
            ]},
        })

    entries = [
        {"name": f"Part {index + 1}", "instrumentId": track["instrumentId"], "tuning": track["tuning"]}
        for index, track in enumerate(tracks)
    ]
    entries += [{"name": "Keys", "instrumentId": 0, "tuning": []}] * backing
    meta = {
        "songId": 1, "revisionId": 1, "title": "Synthetic Tab", "artist": "Test Band",
        "audioV4": "fixture", "tracks": entries,
    }
    videos = [{"videoId": "fixture", "points": [0.5, 1.5, 2.5]}]
    rows = ",\n    ".join(json.dumps(track) for track in tracks)
    path.write_text(
        f'{{\n  "meta": {json.dumps(meta)},\n  "tracks": [\n    {rows}\n  ],'
        f'\n  "videos": {json.dumps(videos)}\n}}\n',
        encoding="utf-8",
    )


def short(directory):
    song(directory / "song.json", 2, 1)
    for index, (seconds, frame, channels) in enumerate([(2, 24000, 1), (2.5, 48000, 2), (3, 72000, 2)]):
        audio(directory / f"{index}.opus", 48000, seconds, [frame], channels,
              index + 1, "-c:a", "libopus", "-b:a", "96k")
    wav = directory / "file.wav"
    audio(wav, 16000, 2, [4000, 24000], 1, 4, "-c:a", "pcm_s16le")
    subprocess.run(
        ["oggenc", "-Q", "-q", "5", "-s", "1", "-o", directory / "file.ogg", wav],
        check=True,
    )
    for extension, options in [
        ("flac", ["-c:a", "flac", "-metadata_header_padding", "0"]),
        ("mp3", ["-c:a", "libmp3lame", "-q:a", "4", "-write_xing", "1"]),
        ("m4a", ["-c:a", "aac", "-b:a", "48k"]),
    ]:
        ffmpeg("-i", wav, "-map_metadata", "-1", "-fflags", "+bitexact",
               "-flags:a", "+bitexact", *options, directory / f"file.{extension}")
    ffmpeg("-f", "lavfi", "-i", "color=c=blue:s=8x8", "-frames:v", "1", directory / "cover.jpg")


def long(directory):
    song(directory / "song.json", 6, 2)
    for index in range(8):
        audio(directory / f"{index}.opus", 48000, 90, [48000 * (index + 1)], 1,
              index + 1, "-c:a", "libopus", "-b:a", "64k", noise=0.008)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--long", type=Path, metavar="DIRECTORY")
    args = parser.parse_args()
    if args.long:
        args.long.mkdir(parents=True, exist_ok=True)
        long(args.long)
    else:
        short(Path(__file__).resolve().parent)
