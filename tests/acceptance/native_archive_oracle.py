"""T014 independent native container oracle and bounded adversarial fixture writer.

Only Python standard library is used. No production archive/hash/PNG reader is
used for expected values. Called by the repository-owned Rust acceptance tests.
"""
import copy
import hashlib
import io
import json
import math
from pathlib import Path
import re
import struct
import sys
import zipfile
import zlib


def canonical(value):
    def normalize(v):
        if isinstance(v, float) and v == 0:
            return 0
        if isinstance(v, list):
            return [normalize(x) for x in v]
        if isinstance(v, dict):
            return {k: normalize(x) for k, x in v.items()}
        return v
    return json.dumps(normalize(value), sort_keys=True, ensure_ascii=False,
                      separators=(",", ":"), allow_nan=False).encode()


def typed(tag, data):
    tag = tag.encode()
    return hashlib.sha256(struct.pack("<Q", len(tag)) + tag + data).hexdigest()


def page_tuple(page):
    return {"state": page["root"]["state"],
            "names": [[k, v["label"], v["root"]["state"]]
                      for k, v in sorted(page["names"].items())]}


def roots(project):
    for page in [project["current"]] + [
            p for h in project["history"] for p in [h["before"], h["after"]]]:
        yield page["root"]
        for named in page["names"].values():
            yield named["root"]


def png_pixels(data):
    assert data[:8] == b"\x89PNG\r\n\x1a\n"
    at, chunks, compressed = 8, [], bytearray()
    while at < len(data):
        size = struct.unpack_from(">I", data, at)[0]
        tag, payload = data[at + 4:at + 8], data[at + 8:at + 8 + size]
        crc = struct.unpack_from(">I", data, at + 8 + size)[0]
        assert zlib.crc32(tag + payload) == crc
        chunks.append(tag.decode())
        if tag == b"IHDR":
            w, h, depth, colour, comp, filt, interlace = struct.unpack(">IIBBBBB", payload)
            assert depth == 8 and colour == 6 and comp == filt == interlace == 0
            assert 0 < w <= 512 and 0 < h <= 512
        if tag == b"IDAT":
            compressed.extend(payload)
        if tag == b"sRGB":
            assert payload == b"\x01"  # relative colorimetric
        at += 12 + size
    assert at == len(data) and chunks[-1] == "IEND"
    raw = zlib.decompress(compressed)
    assert len(raw) == h * (w * 4 + 1)
    previous, result = bytearray(w * 4), bytearray()
    for y in range(h):
        kind = raw[y * (w * 4 + 1)]
        row = bytearray(raw[y * (w * 4 + 1) + 1:(y + 1) * (w * 4 + 1)])
        for x in range(len(row)):
            a, b, c = row[x - 4] if x >= 4 else 0, previous[x], previous[x - 4] if x >= 4 else 0
            if kind == 0:
                prediction = 0
            elif kind == 1:
                prediction = a
            elif kind == 2:
                prediction = b
            elif kind == 3:
                prediction = (a + b) // 2
            else:
                assert kind == 4
                p = a + b - c
                distances = [abs(p - a), abs(p - b), abs(p - c)]
                prediction = [a, b, c][distances.index(min(distances))]
            row[x] = (row[x] + prediction) & 255
        result.extend(row)
        previous = row
    return w, h, bytes(result), chunks


def inspect(path, expected=None):
    raw = path.read_bytes()
    assert raw[:4] == b"PK\x03\x04"
    assert struct.unpack_from("<H", raw, 8)[0] == 0  # first local compression
    n, extra = struct.unpack_from("<HH", raw, 26)
    assert raw[30:30 + n] == b"mimetype"
    with zipfile.ZipFile(path) as archive:
        infos = archive.infolist()
        names = [x.filename for x in infos]
        assert len(names) == len(set(names))
        assert names[:2] == ["mimetype", "manifest.json"]
        assert all(re.fullmatch(r"mimetype|manifest\.json|preview/merged\.png|blobs/sha256/[0-9a-f]{64}", n)
                   for n in names)
        assert archive.read("mimetype") == b"application/x-visualysium-project"
        data = {n: archive.read(n) for n in names}  # stdlib also verifies every CRC
        manifest = json.loads(data["manifest.json"])
        assert canonical(manifest) == data["manifest.json"]
        assert manifest["schema"] == {"major": 1, "minor": 0}
        assert manifest["required_features"] == [
            "committed-project-v1", "rgba-f32-rec2020", "typed-state-v1"]
        zip64_locals = 0
        for info in infos:
            off = info.header_offset
            ln, le = struct.unpack_from("<HH", raw, off + 26)
            assert raw[off + 30:off + 30 + ln].decode() == info.filename
            assert info.compress_type == zipfile.ZIP_STORED
            extras = raw[off + 30 + ln:off + 30 + ln + le]
            while extras:
                tag, length = struct.unpack_from("<HH", extras)
                value, extras = extras[4:4 + length], extras[4 + length:]
                if tag == 1:
                    assert len(value) >= 16
                    assert struct.unpack_from("<QQ", value) == (info.file_size, info.compress_size)
                    zip64_locals += 1
        # The fixed 32-byte first mimetype deliberately uses the minimal ZIP32
        # header. All potentially large entries must carry actual ZIP64 sizes.
        assert extra == 0
        assert zip64_locals == len(infos) - 1, "large-file entries need ZIP64 size fields"
        blobs = {}
        for desc in manifest["blobs"]:
            h, kind = desc["hash"], desc["kind"]
            payload = data["blobs/sha256/" + h]
            assert len(payload) == desc["length"]
            assert h not in blobs
            assert (hashlib.sha256(payload).hexdigest() if kind == "LinearPixels"
                    else typed({"Original": "original-v1", "State": "state-page-v1"}[kind], payload)) == h
            blobs[h] = payload
            if kind == "LinearPixels":
                magic, version, w, hgt, channels, sample = struct.unpack("<8sHHHBB", payload[:16])
                assert (magic, version, sample) == (b"VLYSTILE", 1, 1)
                assert channels in (1, 4) and len(payload) == 16 + w * hgt * channels * 4
                samples = struct.unpack("<" + "f" * (w * hgt * channels), payload[16:])
                assert all(math.isfinite(v) for v in samples)
                if channels == 1:
                    assert all(0 <= v <= 1 for v in samples)
        project = manifest["project"]
        required_names = {"mimetype", "manifest.json"} | {
            "blobs/sha256/" + h for h in blobs}
        if manifest["preview"] == "merged-srgb8-v1":
            required_names.add("preview/merged.png")
        assert set(names) == required_names
        body = {k: v for k, v in project.items() if k != "index_hash"}
        assert typed("project-index-v1", canonical(body)) == project["index_hash"]
        history = [[h["id"], h["label"], h["committed_at_ms"],
                    page_tuple(h["before"]), page_tuple(h["after"])] for h in project["history"]]
        assert typed("project-roots-v1", canonical(
            [page_tuple(project["current"]), history, project["cursor"]])) == project["project_hash"]
        assert project["state_hash"] == project["current"]["root"]["state"]
        pages = []
        source_ids = {s["id"] for s in manifest["sources"]}
        for root in roots(project):
            payload = blobs[root["blob"]]
            assert len(payload) == root["length"]
            assert typed("document-state-v1", payload) == root["state"]
            state = json.loads(payload)
            assert canonical(state) == payload
            referenced_sources = set()
            for profile in state["profiles"].values():
                if profile:
                    assert profile in blobs
            for role, value in state["metadata"].items():
                if role != "fields" and value:
                    assert value in blobs
            for layer in state["layers"].values():
                assert state["layers"][layer["id"]] == layer
                kind, value = next(iter(layer["kind"].items()))
                if kind == "Raster":
                    referenced_sources.add(value["source"])
                    for coord, h in value["edits"]:
                        assert h in blobs
                elif kind == "Text":
                    referenced_sources.add(value["fallback"])
                    assert value["spec"]["fallback_hash"] == value["fallback"]
                elif kind == "Group":
                    assert all(child in state["layers"] for child in value["children"])
                else:
                    assert kind == "Adjustment"
                if kind in ("Raster", "Adjustment"):
                    assert all(op["algorithm_version"] == 1 for op in value["ops"])
                if layer["mask"]:
                    referenced_sources.add(layer["mask"]["source"])
                if layer["clipped_to"]:
                    assert layer["clipped_to"] in state["layers"]
            if state["selection"]:
                referenced_sources.add(state["selection"]["source"])
            assert referenced_sources <= source_ids
            assert sorted(referenced_sources) == root["sources"]
            visited = set()
            def visit(layer):
                assert layer not in visited
                visited.add(layer)
                if "Group" in state["layers"][layer]["kind"]:
                    for child in state["layers"][layer]["kind"]["Group"]["children"]:
                        visit(child)
            for layer in state["roots"]:
                visit(layer)
            assert visited == set(state["layers"])
            pages.append(state)
        for source in manifest["sources"]:
            identity = [source[k] for k in ("original", "width", "height", "channels",
                                          "tiles", "provenance", "identity")]
            assert typed("source-v1", canonical(identity)) == source["id"]
            if source["original"]:
                assert source["original"] in blobs
            if source["identity"]["input_profile"]:
                assert source["identity"]["input_profile"] in blobs
            for tile in source["tiles"]:
                payload = blobs[tile["hash"]]
                assert len(payload) == tile["byte_length"]
                assert struct.unpack("<HHB", payload[10:15]) == (
                    tile["width"], tile["height"], tile["channels"])
        preview = None
        if manifest["preview"] == "merged-srgb8-v1":
            w, h, pixels, chunks = png_pixels(data["preview/merged.png"])
            preview = {"width": w, "height": h, "rgba": list(pixels), "chunks": chunks}
        else:
            assert manifest["preview"] == "unavailable-v1"
            assert "preview/merged.png" not in names
            assert manifest["preview_unavailable"]["kind"] in (
                "UnimplementedOperation", "UnimplementedConfiguration")
        if expected:
            expectation = json.loads(expected.read_bytes())
            assert project == expectation["project"]
            if "preview_rgba" in expectation:
                assert preview["rgba"] == expectation["preview_rgba"], (
                    preview["rgba"], expectation["preview_rgba"])
        return {"archive_sha256": hashlib.sha256(raw).hexdigest(), "entries": len(names),
                "zip64_local_headers": zip64_locals, "blobs": len(blobs),
                "project": project, "preview": preview, "pages": len(pages)}


def write_zip(path, entries, compression=zipfile.ZIP_STORED):
    with zipfile.ZipFile(path, "w", compression=compression, allowZip64=True) as archive:
        for name, value in entries:
            info = zipfile.ZipInfo(name)
            info.create_system = 3
            info.external_attr = 0o100600 << 16
            info.compress_type = zipfile.ZIP_STORED if name == "mimetype" else compression
            with archive.open(info, "w", force_zip64=True) as output:
                output.write(value)


def corpus(source, directory):
    with zipfile.ZipFile(source) as archive:
        entries = [(i.filename, archive.read(i)) for i in archive.infolist()]
    directory.mkdir()
    cases = []

    def add(name, modified, accepted=False, preview=False):
        path = directory / (name + ".vlys")
        write_zip(path, modified)
        cases.append({"name": name, "accepted": accepted, "preview": preview})

    def graph_case(name, change, accepted=False, preview=False):
        """Recompute every integrity layer independently, so graph rejection
        cannot be satisfied merely by an intentionally broken outer hash."""
        modified = copy.deepcopy(entries)
        m = json.loads(modified[1][1])
        assert m["project"]["history"] == [] and m["project"]["current"]["names"] == {}
        old = m["project"]["current"]["root"]["blob"]
        at = next(i for i, e in enumerate(modified) if e[0] == "blobs/sha256/" + old)
        page = json.loads(modified[at][1])
        change(m, page, modified)
        payload = canonical(page)
        blob = typed("state-page-v1", payload)
        state = typed("document-state-v1", payload)
        modified[at] = ("blobs/sha256/" + blob, payload)
        for desc in m["blobs"]:
            if desc["hash"] == old:
                desc.update(hash=blob, length=len(payload))
        root = m["project"]["current"]["root"]
        root.update(blob=blob, state=state, length=len(payload))
        m["project"]["state_hash"] = state
        m["project"]["project_hash"] = typed("project-roots-v1", canonical(
            [page_tuple(m["project"]["current"]), [], 0]))
        m["project"]["index_hash"] = typed("project-index-v1", canonical(
            {k: v for k, v in m["project"].items() if k != "index_hash"}))
        modified[1] = ("manifest.json", canonical(m))
        add(name, modified, accepted, preview)

    def first_layer(page):
        return next(iter(page["layers"].values()))

    def operation(version, kind):
        return lambda m, p, e: first_layer(p)["kind"]["Raster"].update(ops=[{
            "id": "00000000-0000-4000-8000-000000000014",
            "algorithm_version": version, "enabled": True, "kind": kind}])

    graph_case("future-algorithm", operation(2, {"Exposure": {"ev": 1.0}}), preview=True)
    graph_case("future-operation", operation(1, {"FutureT014": {"x": 1}}), preview=True)
    graph_case("graph-root", lambda m, p, e: p.update(roots=["00000000-0000-4000-8000-000000000014"]))
    graph_case("graph-duplicate-root", lambda m, p, e: p["roots"].append(p["roots"][0]))
    graph_case("graph-self-clip", lambda m, p, e: first_layer(p).update(clipped_to=p["roots"][0]))
    graph_case("graph-layer-id", lambda m, p, e: first_layer(p).update(id="00000000-0000-4000-8000-000000000014"))
    graph_case("graph-missing-source", lambda m, p, e: first_layer(p)["kind"]["Raster"].update(source="0" * 64))

    def numeric_tile(m, p, modified, value, component):
        source = m["sources"][0]
        old = source["tiles"][0]["hash"]
        at = next(i for i, e in enumerate(modified) if e[0] == "blobs/sha256/" + old)
        payload = bytearray(modified[at][1])
        struct.pack_into("<f", payload, 16 + component * 4, value)
        h = hashlib.sha256(payload).hexdigest()
        modified[at] = ("blobs/sha256/" + h, bytes(payload))
        for desc in m["blobs"]:
            if desc["hash"] == old:
                desc["hash"] = h
        source["tiles"][0]["hash"] = h
        source["id"] = typed("source-v1", canonical([source[k] for k in (
            "original", "width", "height", "channels", "tiles", "provenance", "identity")]))
        first_layer(p)["kind"]["Raster"]["source"] = source["id"]
        m["project"]["current"]["root"]["sources"] = [source["id"]]

    graph_case("numeric-nan", lambda m, p, e: numeric_tile(m, p, e, float("nan"), 1))
    graph_case("numeric-inf", lambda m, p, e: numeric_tile(m, p, e, float("inf"), 2))
    graph_case("numeric-alpha", lambda m, p, e: numeric_tile(m, p, e, 1.25, 3))

    def mask_tile(m, p, modified, value):
        payload = struct.pack("<8sHHHBBffff", b"VLYSTILE", 1, 4, 1, 1, 1, value, 0., 0.5, 1.)
        h = hashlib.sha256(payload).hexdigest()
        s = {"original": None, "width": 4, "height": 1, "channels": 1,
             "tiles": [{"byte_length": len(payload), "channels": 1, "coord": {"mip": 0, "x": 0, "y": 0},
                        "hash": h, "height": 1, "width": 4}],
             "provenance": "T014 independent selection",
             "identity": {"decode": None, "engine": "core", "engine_version": "1",
                          "input_profile": None, "orientation": 1, "warnings": []}}
        s["id"] = typed("source-v1", canonical([s[k] for k in (
            "original", "width", "height", "channels", "tiles", "provenance", "identity")]))
        m["sources"].append(s)
        m["sources"].sort(key=lambda source: source["id"])
        m["blobs"].append({"hash": h, "kind": "LinearPixels", "length": len(payload)})
        modified.append(("blobs/sha256/" + h, payload))
        m["project"]["current"]["root"]["sources"].append(s["id"])
        m["project"]["current"]["root"]["sources"].sort()
        p["selection"] = {"source": s["id"], "enabled": True,
                          "mask_to_owner": [1., 0, 0, 0, 1., 0, 0, 0, 1.]}

    graph_case("mask-valid", lambda m, p, e: mask_tile(m, p, e, 0.25), accepted=True, preview=True)
    graph_case("mask-negative", lambda m, p, e: mask_tile(m, p, e, -0.25))
    graph_case("mask-over-one", lambda m, p, e: mask_tile(m, p, e, 1.25))

    for i, name in enumerate(["../outside", "/absolute", "C:/drive", "//host/share", "x\\y",
                               "blobs/sha256/" + "A" * 64, "./manifest.json",
                               "blobs//sha256/" + "f" * 64, "méta"]):
        add("name-" + str(i), entries + [(name, b"x")])
    add("duplicate", entries + [entries[1]])
    add("missing-blob", entries[:2] + entries[3:])
    add("wrong-hash", [(n, bytes([v[0] ^ 1]) + v[1:] if i == 2 else v)
                       for i, (n, v) in enumerate(entries)])
    for name, change in [
        ("major", lambda m: m["schema"].update(major=2)),
        ("minor", lambda m: m["schema"].update(minor=1)),
        ("feature", lambda m: m["required_features"].append("unrecognized-v9")),
        ("index", lambda m: m["project"].update(index_hash="0" * 64)),
        ("project", lambda m: m["project"].update(project_hash="0" * 64)),
        ("state", lambda m: m["project"].update(state_hash="0" * 64)),
        ("document", lambda m: m["project"].update(document="00000000-0000-4000-8000-000000000099")),
        ("generation", lambda m: m["project"].update(generation=999)),
        ("length", lambda m: m["blobs"][0].update(length=999)),
        ("optional", lambda m: m.update(vendor_future={"label": "ö", "payload": [1, 2, 3]})),
    ]:
        modified = copy.deepcopy(entries)
        manifest = json.loads(modified[1][1])
        change(manifest)
        modified[1] = ("manifest.json", canonical(manifest))
        add(name, modified, name == "optional", name in ("major", "minor", "feature"))
    base = directory / "valid-python.vlys"
    write_zip(base, entries)
    cases.append({"name": "valid-python", "accepted": True, "preview": True})
    # Actual ZIP64 central fields and footer, not merely force_zip64 local fields.
    raw = base.read_bytes()
    end = raw[-22:]
    count, size, start = struct.unpack_from("<HII", end, 10)
    central = bytearray()
    at = start
    for _ in range(count):
        header = bytearray(raw[at:at + 46])
        nl, el, cl = struct.unpack_from("<HHH", header, 28)
        name = raw[at + 46:at + 46 + nl]
        usize, csize, offset = struct.unpack_from("<I", header, 24)[0], struct.unpack_from("<I", header, 20)[0], struct.unpack_from("<I", header, 42)[0]
        extra = struct.pack("<HHQQQ", 1, 24, usize, csize, offset)
        struct.pack_into("<II", header, 20, 0xffffffff, 0xffffffff)
        struct.pack_into("<H", header, 30, len(extra))
        struct.pack_into("<I", header, 42, 0xffffffff)
        central.extend(header + name + extra)
        at += 46 + nl + el + cl
    zoff = start + len(central)
    z64 = struct.pack("<4sQHHIIQQQQ", b"PK\x06\x06", 44, 45, 45, 0, 0,
                      count, count, len(central), start)
    locator = struct.pack("<4sIQI", b"PK\x06\x07", 0, zoff, 1)
    sentinel = struct.pack("<4sHHHHIIH", b"PK\x05\x06", 0, 0, 65535, 65535,
                           0xffffffff, 0xffffffff, 0)
    valid64 = raw[:start] + central + z64 + locator + sentinel
    (directory / "zip64-large-fields.vlys").write_bytes(valid64)
    cases.append({"name": "zip64-large-fields", "accepted": True, "preview": True})
    with zipfile.ZipFile(io.BytesIO(valid64)) as independent:
        assert independent.read("manifest.json") == entries[1][1]
    mutations = {}
    mutations["truncated"] = raw[:-9]
    b = bytearray(raw)
    b[30] ^= 1
    mutations["local-central-name"] = bytes(b)
    b = bytearray(raw)
    b[start + 5] = 3  # Unix creator
    struct.pack_into("<I", b, start + 38, 0o120777 << 16)
    mutations["symlink"] = bytes(b)
    b = bytearray(raw)
    struct.pack_into("<H", b, start + 8, 1)
    mutations["encryption"] = bytes(b)
    b = bytearray(raw)
    struct.pack_into("<H", b, start + 10, 12)
    mutations["compression"] = bytes(b)
    b = bytearray(raw)
    second = start + 46 + len(entries[0][0])
    struct.pack_into("<I", b, second + 42, 0)
    mutations["overlap"] = bytes(b)
    b = bytearray(raw)
    b[30 + len("mimetype") + 20] ^= 1
    mutations["crc"] = bytes(b)
    b = bytearray(raw)
    b[30:38] = b"mime\0ype"
    b[start + 46:start + 54] = b"mime\0ype"
    mutations["nul"] = bytes(b)
    b = bytearray(valid64)
    struct.pack_into("<Q", b, zoff + 48, 2**64 - 1)
    mutations["zip64-overflow"] = bytes(b)
    for name, value in mutations.items():
        (directory / (name + ".vlys")).write_bytes(value)
        cases.append({"name": name, "accepted": False, "preview": False})
    ratio = entries + [("blobs/sha256/" + "f" * 64, b"\0" * (2 << 20))]
    write_zip(directory / "deflate-ratio.vlys", ratio, zipfile.ZIP_DEFLATED)
    cases.append({"name": "deflate-ratio", "accepted": False, "preview": False})
    write_zip(directory / "deflate-valid.vlys", entries, zipfile.ZIP_DEFLATED)
    cases.append({"name": "deflate-valid", "accepted": True, "preview": True})
    # Local and central advertised lengths agree, but the actual deflate stream
    # has one additional observed byte. This is not a local/central mismatch.
    prepared = copy.deepcopy(entries)
    m = json.loads(prepared[1][1])
    chosen_hash = prepared[2][0].removeprefix("blobs/sha256/")
    for desc in m["blobs"]:
        if desc["hash"] == chosen_hash:
            desc["length"] -= 1
    prepared[1] = ("manifest.json", canonical(m))
    stream = io.BytesIO()
    write_zip(stream, prepared, zipfile.ZIP_DEFLATED)
    data = bytearray(stream.getvalue())
    with zipfile.ZipFile(io.BytesIO(data)) as archive:
        chosen = archive.infolist()[2]
    off = chosen.header_offset
    ln, le = struct.unpack_from("<HH", data, off + 26)
    assert struct.unpack_from("<HH", data, off + 30 + ln) == (1, 16)
    struct.pack_into("<Q", data, off + 30 + ln + 4, chosen.file_size - 1)
    dc = struct.unpack_from("<I", data, len(data) - 22 + 16)[0]
    while True:
        nl, el, cl = struct.unpack_from("<HHH", data, dc + 28)
        if data[dc + 46:dc + 46 + nl].decode() == chosen.filename:
            struct.pack_into("<I", data, dc + 24, chosen.file_size - 1)
            break
        dc += 46 + nl + el + cl
    (directory / "observed-decompression-length.vlys").write_bytes(data)
    cases.append({"name": "observed-decompression-length", "accepted": False, "preview": False})
    (directory / "cases.json").write_bytes(canonical(cases))
    return cases


if __name__ == "__main__":
    if sys.argv[1] == "inspect":
        print(json.dumps(inspect(Path(sys.argv[2]), Path(sys.argv[3]) if len(sys.argv) > 3 else None),
                         sort_keys=True))
    elif sys.argv[1] == "corpus":
        print(json.dumps(corpus(Path(sys.argv[2]), Path(sys.argv[3])), sort_keys=True))
