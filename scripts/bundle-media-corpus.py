#!/usr/bin/env python3
"""Write simee's own cases into the prototype bundle corpus (#4054).

  python3 -I scripts/bundle-media-corpus.py            rewrite ondevice/test/fixtures/prototype-bundle/corpus.json
  python3 -I scripts/bundle-media-corpus.py --check    exit 1 when the file isn't what this writes

The corpus came from AutoMobile's TypeScript generator, which knows neither media entries nor the
4 MiB spec cap. This script replaces the three cases whose verdict those change, sets `caps`, and
appends the cases for media; every other case stays as it was generated.

A case carries its archive as `bundleBase64`, or, when the archive is large, as a `recipe`: the
entries of a stored zip in order, each `{name, crc32, headBase64, fill, size, tailBase64}`. Its bytes
are the head, then the byte `fill` repeated, then the tail, `size` bytes in all. Each language's test
builds the zip with the layout `archive` writes. The CRC is given, so building needs no checksum.
"""
import base64, copy, hashlib, json, os, struct, sys, zlib

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
CORPUS = os.path.join(ROOT, "ondevice/test/fixtures/prototype-bundle/corpus.json")

MIB = 1024 * 1024
CAPS = {
    "entries": 36 + 16,
    "plainEntries": 36,
    "mediaEntries": 16,
    "spec": 4 * MIB,
    "manifest": 65536,
    "mediaFile": 64 * MIB,
    "captions": 262144,
    "mediaTotal": 128 * MIB,
    "expanded": 16 * MIB + 4 * MIB + 65536 + 128 * MIB,
    "compressed": 16 * MIB + 4 * MIB + 65536 + 128 * MIB,
    "ratio": 100,
}

# A few bytes with the right signature; none is a recording.
MP4 = b"\0\0\0\x18ftypisom\0\0\0\0isommp42"
MEDIA = {
    "video/mp4": ("mp4", MP4),
    "video/webm": ("webm", b"\x1a\x45\xdf\xa3\x9f\x42\x86\x81\x01"),
    "audio/mp4": ("m4a", b"\0\0\0\x18ftypM4A \0\0\0\0M4A isom"),
    "audio/mpeg": ("mp3", b"ID3\x04\0\0\0\0\0\0\xff\xfb\x90\0"),
    "audio/ogg": ("ogg", b"OggS\0\x02\0\0\0\0\0\0\0\0"),
    "text/vtt": ("vtt", b"WEBVTT\n\n00:00.000 --> 00:01.000\nHello\n"),
}
EXTENSIONS = {**{t: e for t, (e, _) in MEDIA.items()}, "image/png": "png", "font/ttf": "ttf"}
PNG = base64.b64decode(
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg=="
)


def b64(data):
    return base64.b64encode(data).decode("ascii")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def compact(value):
    return json.dumps(value, separators=(",", ":"), ensure_ascii=False).encode()


def spec(root, **fields):
    return compact({"id": "bundle-demo", "window": {"placement": {"type": "fullscreen"}}, "root": root, **fields})


def video(source="clip", **fields):
    return {"type": "videoPlayer", "id": "player", "source": {"asset": source}, **fields}


def video_spec(*args, **fields):
    return spec(video(*args, **fields), requires={"platform": ["media"]})


def folder(kind):
    return "media" if kind in MEDIA else "fonts" if kind.startswith("font/") else "assets"


def path(kind, data):
    return f"{folder(kind)}/{sha(data)}.{EXTENSIONS[kind]}"


def record(name, kind, data, **changes):
    return {"id": name, "file": path(kind, data), "sha256": sha(data), "mediaType": kind, **changes}


def manifest(document, assets=(), fonts=(), media=(), requires=(), **changes):
    """The manifest in the writers' key order; `None` in `changes` drops a key."""
    value = {
        "bundleFormatVersion": 2 if media else 1,
        "specSha256": sha(document),
        "assets": list(assets),
        "fonts": list(fonts),
        **({"media": list(media)} if media else {}),
        "requires": list(requires),
    }
    value.update(changes)
    return compact({k: v for k, v in value.items() if v is not None})


def raw_deflate(data):
    """`data` as one stored DEFLATE block, which every zlib writes the same way."""
    return b"\x01" + struct.pack("<HH", len(data), len(data) ^ 0xFFFF) + data


def archive(entries):
    """A zip of `(name, data)` or `(name, data, method, packed)`, laid out as the canonical writers do."""
    local, central = b"", b""
    for name, data, *packing in entries:
        method, packed = packing or (0, data)
        sizes = struct.pack("<III", zlib.crc32(data), len(packed), len(data))
        head = struct.pack("<HHHHH", 20, 0, method, 0, 0x21) + sizes + struct.pack("<HH", len(name), 0)
        central += b"PK\x01\x02" + struct.pack("<H", 20) + head + struct.pack("<HHHII", 0, 0, 0, 0, len(local))
        central += name.encode()
        local += b"PK\x03\x04" + head + name.encode() + packed
    count = len(entries)
    return local + central + b"PK\x05\x06" + struct.pack("<HHHHIIH", 0, 0, count, count, len(central), len(local), 0)


class Filled:
    """`head`, `fill` repeated, `tail`: `size` bytes that a recipe can spell in a line."""

    def __init__(self, head, fill, size, tail=b""):
        self.head, self.fill, self.size, self.tail = head, fill, size, tail

    def bytes(self):
        return self.head + bytes([self.fill]) * (self.size - len(self.head) - len(self.tail)) + self.tail

    def entry(self, name):
        return {
            "name": name,
            "crc32": zlib.crc32(self.bytes()),
            "headBase64": b64(self.head),
            "fill": self.fill,
            "size": self.size,
            "tailBase64": b64(self.tail),
        }


def whole(data):
    return Filled(data, 0, len(data))


def recipe(*entries):
    return {"recipe": {"entries": [filled.entry(name) for name, filled in entries]}}


def accept(name, body, notes, **more):
    return {"name": name, "expect": "accept", **carried(body), "notes": notes, **more}


def reject(name, code, where, body, notes):
    at = {} if where is None else {"path": where}
    return {"name": name, "expect": "reject", "code": code, **at, **carried(body), "notes": notes}


def carried(body):
    return body if isinstance(body, dict) else {"bundleBase64": b64(body)}


def bundle(document, files=(), **lists):
    return archive([("bundle.json", manifest(document, **lists)), ("spec.json", document), *files])


def exported(document, assets=(), media=()):
    def listed(items):
        return [{"id": i, "mediaType": k, "base64": b64(d)} for i, k, d in items]

    return {"specBase64": b64(document), "assets": listed(assets), "fonts": [], "media": listed(media)}


def media_cases():
    one = video_spec()
    clip = record("clip", "video/mp4", MP4)
    where = clip["file"]
    files = [(where, MP4)]
    needs = ["prototype_platform_media_v1", "prototype_platform_v1"]

    every = [(ext, kind, data) for kind, (ext, data) in MEDIA.items()]
    tracks = [
        {"id": "track", "title": "Track", "artwork": "cover", "source": {"asset": "m4a"}},
        {"id": "next", "title": "Next", "source": {"asset": "mp3"}},
        {"id": "last", "title": "Last", "source": {"asset": "ogg"}},
        {"id": "stream", "title": "Stream", "source": {"url": "https://example.com/a.mp3"}},
    ]
    cover, poster = PNG, PNG + b"\0"
    every_spec = spec(
        video("mp4", poster="poster", captions=[{"id": "en", "language": "en", "label": "English", "source": {"asset": "vtt"}}]),
        requires={"platform": ["media"]},
        data={"tracks": tracks},
        media={
            "players": {
                "music": {"kind": "audio", "queue": "/data/tracks"},
                "film": {"kind": "video", "source": {"asset": "webm"}},
                "tone": {"kind": "audio", "source": {"sample": "tone440"}},
            }
        },
    )
    images = [("cover", "image/png", cover), ("poster", "image/png", poster)]
    ordered = sorted(every)
    every_needs = sorted([*needs, "prototype_data_model_v1", "prototype_platform_media_queue_v1"])
    every_manifest = dict(
        assets=[record(*i) for i in images], media=[record(*m) for m in ordered], requires=every_needs
    )
    every_files = sorted((path(k, d), d) for _, k, d in images + every)

    yield accept(
        "golden-media-video",
        bundle(one, files, media=[clip], requires=needs),
        "Canonical exporter golden bytes: one video, so the manifest is version 2.",
        exportInputs=exported(one, media=[("clip", "video/mp4", MP4)]),
    )
    yield accept(
        "golden-media-every-kind",
        bundle(every_spec, every_files, **every_manifest),
        "Canonical exporter golden bytes: a video with captions and a poster, a player's source, and a "
        "queue in /data with artwork. A url and a sample name no file.",
        exportInputs=exported(every_spec, images, ordered),
    )
    yield reject(
        "media-deflated",
        "method_unsupported",
        where,
        bundle(one, [(where, MP4, 8, raw_deflate(MP4))], media=[clip]),
        "Media is stored only, so an importer never inflates a large file.",
    )
    yield reject(
        "media-in-version-1",
        "manifest_invalid",
        "bundle.json",
        bundle(one, files, media=[clip], bundleFormatVersion=1),
        "A version 1 manifest has no media key.",
    )
    yield reject(
        "version-2-without-media",
        "manifest_invalid",
        "bundle.json",
        bundle(spec({"type": "text", "text": "Hello"}), bundleFormatVersion=2),
        "Version 2 is only for a bundle that carries media.",
    )
    yield reject(
        "version-2-empty-media",
        "manifest_invalid",
        "bundle.json",
        archive([("bundle.json", manifest(one, media=[clip]).replace(compact([clip]), b"[]")), ("spec.json", one)]),
        "The media list of a version 2 manifest is not empty.",
    )
    wrong = where.replace(".mp4", ".webm")
    yield reject(
        "media-wrong-extension",
        "manifest_invalid",
        wrong,
        bundle(one, [(wrong, MP4)], media=[{**clip, "file": wrong}]),
        "The extension belongs to another media type.",
    )
    webm = record("clip", "video/mp4", MEDIA["video/webm"][1])
    yield reject(
        "media-wrong-magic",
        "asset_type_mismatch",
        webm["file"],
        bundle(one, [(webm["file"], MEDIA["video/webm"][1])], media=[webm]),
        "WebM bytes listed as video/mp4.",
    )
    not_text = b"WEBVTT\n\n\xff\xfe\n"
    captions = record("clip", "text/vtt", not_text)
    yield reject(
        "captions-not-utf-8",
        "asset_type_mismatch",
        captions["file"],
        bundle(one, [(captions["file"], not_text)], media=[captions]),
        "Captions are UTF-8 to the end, not only in their first line.",
    )
    yield reject(
        "media-missing", "asset_missing", "clip", bundle(one), "The spec names a video that the bundle doesn't list."
    )
    yield reject(
        "media-listed-not-carried",
        "manifest_entry_missing",
        where,
        bundle(one, media=[clip]),
        "The manifest lists a media file the archive doesn't hold.",
    )
    yield reject(
        "media-not-listed",
        "manifest_entry_missing",
        where,
        bundle(spec({"type": "text", "text": "Hello"}), files),
        "The archive holds a media file the manifest doesn't list.",
    )
    yield reject(
        "media-unreferenced",
        "unreferenced_asset",
        "clip",
        bundle(spec({"type": "text", "text": "Hello"}), files, media=[clip]),
        "The manifest lists a video the spec never names.",
    )
    stem = "media/" + "0" * 64 + ".mp4"
    yield reject(
        "media-wrong-sha",
        "sha256_mismatch",
        stem,
        bundle(one, [(stem, MP4)], media=[{**clip, "file": stem, "sha256": "0" * 64}]),
        "The bytes don't hash to the listed SHA-256.",
    )
    yield reject(
        "media-in-assets-list",
        "manifest_invalid",
        "bundle.json",
        bundle(one, files, assets=[clip]),
        "A media type belongs in the media list.",
    )
    yield reject(
        "image-in-media-list",
        "manifest_invalid",
        "bundle.json",
        bundle(one, [(path("image/png", PNG), PNG)], media=[record("clip", "image/png", PNG)]),
        "The media list holds media types only.",
    )
    yield reject(
        "media-id-across-kinds",
        "manifest_invalid",
        "clip",
        bundle(
            video_spec(poster="clip"),
            sorted([(path("image/png", PNG), PNG), *files]),
            assets=[record("clip", "image/png", PNG)],
            media=[clip],
        ),
        "An id names one file, whatever list it is in.",
    )
    mov = where.replace(".mp4", ".mov")
    yield reject(
        "media-extension-not-allowed", "entry_not_allowed", mov, bundle(one, [(mov, MP4)]), "No type has this extension."
    )
    yield reject(
        "poster-missing",
        "asset_missing",
        "poster",
        bundle(video_spec(poster="poster"), files, media=[clip]),
        "A video's poster is an image the bundle carries.",
    )
    artwork = spec(
        {"type": "text", "text": "Hello"},
        requires={"platform": ["media"]},
        data={"tracks": [{**tracks[0], "source": {"sample": "tone440"}}]},
        media={"players": {"music": {"kind": "audio", "queue": "/data/tracks"}}},
    )
    yield reject(
        "artwork-missing", "asset_missing", "cover", bundle(artwork), "A queue item's artwork is an image the bundle carries."
    )
    remote = {"type": "image", "url": "https://example.com/a.png", "placeholder": {"asset": "cover"}}
    yield accept(
        "image-placeholder-carried",
        bundle(spec(remote), [(path("image/png", PNG), PNG)], assets=[record("cover", "image/png", PNG)]),
        "A remote image's placeholder is an image the bundle carries.",
    )
    yield reject(
        "image-placeholder-missing", "asset_missing", "cover", bundle(spec(remote)), "The placeholder's image isn't listed."
    )
    yield accept(
        "media-on-the-device",
        bundle(video_spec("media:picked")),
        "A media: id is the device's own, so the bundle carries nothing for it and stays version 1.",
    )


def limit_cases(cases):
    one = video_spec()

    def clips(count, artwork=()):
        """`count` distinct videos as a queue, the first ones with `artwork`, and their records and files."""
        data = [MP4 + bytes([i]) for i in range(count)]
        names = [f"clip-{i:02}" for i in range(count)]
        items = [{"id": n, "title": n, "source": {"asset": n}} for n in names]
        for item, image in zip(items, artwork):
            item["artwork"] = image
        document = lambda root: spec(
            root,
            requires={"platform": ["media"]},
            data={"clips": items},
            media={"players": {"reel": {"kind": "video", "queue": "/data/clips"}}},
        )
        return document, [record(n, "video/mp4", d) for n, d in zip(names, data)], [(path("video/mp4", d), d) for d in data]

    text = {"type": "text", "text": "Hello"}
    pictures = [PNG + bytes([i]) for i in range(35)]
    listed = [record(f"image-{i:02}", "image/png", d) for i, d in enumerate(pictures)]
    column = {"type": "column", "children": [{"type": "image", "asset": f"image-{i:02}"} for i in range(32)]}
    stored = [(r["file"], d) for r, d in zip(listed, pictures)]
    document, records, files = clips(16, ["image-32", "image-33"])  # a screen draws at most 32 images
    yield accept(
        "max-52-entries",
        bundle(document(column), sorted(stored[:34] + files), assets=listed[:34], media=records),
        "Inclusive entry count: the 36 a bundle without media holds, and 16 media files.",
    )
    document, records, files = clips(17)
    yield reject(
        "too-many-media-17",
        "too_many_entries",
        None,
        bundle(document(text), files, media=records),
        "Media has its own count, whatever room the other entries leave.",
    )
    yield reject(
        "too-many-entries-53", "too_many_entries", None, archive([("spec.json", one)] * 53), "Refused by the count alone."
    )

    packed = base64.b64decode(cases["ratio-100-plus-one-byte"]["bundleBase64"])
    yield reject(
        "ratio-does-not-count-media",
        "ratio_exceeded",
        "spec.json",
        archive([*entries_of(packed), (path("video/mp4", MP4), MP4)]),
        "ratio-100-plus-one-byte with a stored video beside it, which doesn't buy the spec more room.",
    )

    for name, size, refused in (("captions-cap-exact", 262144, None), ("captions-cap-plus-one", 262145, "entry_too_large")):
        long = Filled(b"WEBVTT\n", 0x0A, size)
        track = record("clip", "text/vtt", long.bytes())
        body = recipe(("bundle.json", whole(manifest(one, media=[track]))), ("spec.json", whole(one)), (track["file"], long))
        note = f"Captions of {size} bytes, built from the recipe."
        yield reject(name, refused, track["file"], body, note) if refused else accept(name, body, note)
    long = Filled(MP4, 0, CAPS["mediaFile"] + 1)
    large = record("clip", "video/mp4", long.bytes())
    yield reject(
        "media-cap-plus-one",
        "entry_too_large",
        large["file"],
        recipe(("bundle.json", whole(manifest(one, media=[large]))), ("spec.json", whole(one)), (large["file"], long)),
        "A video one byte over 64 MiB, built from the recipe.",
    )


def spec_size(name, size, note, refused=None):
    long = Filled(spec({"type": "text", "text": "Hello"}), 0x20, size)
    body = recipe(("bundle.json", whole(manifest(long.bytes()))), ("spec.json", long))
    return reject(name, refused, "spec.json", body, note) if refused else accept(name, body, note)


def replaced():
    """The generated cases whose verdict or meaning the new caps change."""
    names = [f"assets/{i:064x}.png" for i in range(36)]
    return {
        "too-many-entries-37": reject(
            "too-many-entries-37",
            "too_many_entries",
            None,
            archive([("spec.json", b"{}"), *((n, PNG) for n in names)]),
            "37 entries that aren't media: their count didn't grow with the media files.",
        ),
        "spec-cap-exact": spec_size("spec-cap-exact", CAPS["spec"], "Inclusive cap: a spec of 4 MiB."),
        "spec-cap-plus-one": spec_size("spec-cap-plus-one", CAPS["spec"] + 1, "One byte over 4 MiB.", "entry_too_large"),
    }


def spec_cases():
    yield spec_size("spec-over-1-mib", MIB + 1, "One byte over the cap a spec had before media.")
    document = spec({"type": "text", "text": "Hello"}, data={"note": ""})
    head, tail = document[:-3], document[-3:]
    long = Filled(head, 0x61, 1_500_000, tail)
    yield accept(
        "data-over-base-budget",
        recipe(("bundle.json", whole(manifest(long.bytes()))), ("spec.json", long)),
        "More data than the overlay's budget and less than the large one, which is what the format takes.",
    )
    rows = spec({"type": "text", "text": "Hello"}, data={"rows": [0] * 2001})
    yield accept("data-array-over-base-budget", bundle(rows), "A data array of 2,001 items: 10,000 is the large budget's.")


def entries_of(data):
    """The entries of a canonical archive as `archive` takes them, still packed."""
    found, at = [], 0
    while data[at : at + 4] == b"PK\x03\x04":
        method, _, _, _, size, _, name = struct.unpack_from("<HHHIIIH", data, at + 8)
        start = at + 30 + name
        packed = data[start : start + size]
        plain = zlib.decompress(packed, -15) if method == 8 else packed
        found.append((data[at + 30 : start].decode(), plain, method, packed))
        at = start + size
    return found


def rewrite(corpus):
    corpus = copy.deepcopy(corpus)
    corpus["caps"] = CAPS
    changed = replaced()
    kept = {c["name"]: changed.get(c["name"], c) for c in corpus["cases"]}
    for case in [*media_cases(), *limit_cases(kept), *spec_cases()]:
        kept[case["name"]] = case
    corpus["cases"] = list(kept.values())
    return corpus


def main():
    with open(CORPUS, encoding="utf-8") as file:
        before = file.read()
    after = json.dumps(rewrite(json.loads(before)), indent=2, ensure_ascii=False) + "\n"
    if sys.argv[1:] == ["--check"]:
        if before != after:
            sys.exit("ondevice/test/fixtures/prototype-bundle/corpus.json: run python3 -I scripts/bundle-media-corpus.py")
        return
    if sys.argv[1:]:
        sys.exit(__doc__)
    with open(CORPUS, "w", encoding="utf-8") as file:
        file.write(after)


if __name__ == "__main__":
    main()
