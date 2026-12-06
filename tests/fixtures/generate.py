"""Generate interoperability fixtures with the historical Python implementation.

Run this script from source revision 920b0c08484c881cc0efac82497e9a607cc219b4.
It uses local test doubles and a temporary library.
"""
import base64
import hashlib
import io
import json
import struct
import sys
import tempfile
import uuid
import zlib
from dataclasses import asdict
from datetime import datetime
from pathlib import Path
from unittest.mock import patch

from PIL import Image, ImageDraw

HERE = Path(__file__).resolve().parent
sys.path.insert(0, str(HERE.parents[1]))

from eagle_client import EagleItem, LibraryInfo
from nai_client import BackendStatus, FULL, MEDIUM, InpaintRequest, NovelAIV5Backend, anlas_calculator
from nai_service import PreparedImage, _crop_box, encode_png
from replacer import InpaintReplacer, _sanitize_name, overwrite_preserving_timestamps


def write_json(name, value):
    (HERE / name).write_text(json.dumps(value, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")


def png_request(image):
    return base64.b64encode(encode_png(image)).decode()


def images():
    size = (64, 64)
    source = Image.new("RGBA", size, (10, 50, 170, 196))
    metadata = "\u65e5\u672c\u8a9e\u306e\u30d7\u30ed\u30f3\u30d7\u30c8 ☀"
    source.info["parameters"] = metadata
    source.info["icc_profile"] = b"synthetic profile fixture"
    (HERE / "source.png").write_bytes(encode_png(source, metadata, icc_profile=source.info["icc_profile"]))
    mask = Image.new("RGBA", size, (100, 100, 100, 0))
    draw = ImageDraw.Draw(mask)
    draw.rectangle((8, 16, 46, 58), fill=(12, 34, 56, 128))
    draw.rectangle((18, 22, 23, 38), fill=(255, 255, 255, 0))
    mask.putpixel((63, 0), (255, 255, 255, 127))
    mask.putpixel((63, 63), (0, 0, 0, 128))
    (HERE / "mask.png").write_bytes(encode_png(mask))
    paint = Image.new("RGBA", size, (0, 0, 0, 0))
    draw = ImageDraw.Draw(paint)
    draw.rectangle((4, 5, 34, 36), fill=(210, 3, 64, 75))
    draw.rectangle((55, 54, 60, 63), fill=(255, 12, 27, 255))
    (HERE / "underpaint.png").write_bytes(encode_png(paint))
    generated = Image.new("RGB", size, (232, 225, 20))
    (HERE / "generated.png").write_bytes(encode_png(generated))

    payload = {"mask_png": png_request(mask)}
    clean = PreparedImage.from_payload(source, payload)
    candidate = clean.composite(encode_png(generated))
    (HERE / "composite.png").write_bytes(candidate)
    (HERE / "grid.png").write_bytes(clean.request_images()["mask"])
    (HERE / "guide_no_paint.png").write_bytes(clean.request_images()["image"])
    for name, base in (("guide_painted.png", source),
                       ("guide_candidate_painted.png", Image.open(io.BytesIO(candidate)))):
        prepared = PreparedImage.from_payload(base, dict(payload, underpaint_png=png_request(paint)))
        (HERE / name).write_bytes(prepared.request_images()["image"])

    rows = []
    for size, bounds in [
        ((1536, 1024), (25, 430, 40, 470)), ((1536, 1024), (1500, 995, 1536, 1024)),
        ((1400, 1040), (1375, 500, 1398, 530)), ((64, 64), (48, 48, 64, 64)),
        ((127, 127), (126, 126, 127, 127)), ((1536, 1024), (5, 5, 1500, 1000)),
        ((1536, 1024), (641, 499, 749, 573)),
    ]:
        mask = Image.new("L", size)
        mask.paste(255, bounds)
        try:
            x0, y0, x1, y1 = _crop_box(size, mask)
            crop = [x0, y0, x1 - x0, y1 - y0]
        except ValueError:
            crop = None
        rows.append(dict(size=size, bounds=bounds, expected=crop))
    write_json("crops.json", rows)


def costs_and_transport():
    rows = []
    for width, height, steps, n, strength, model, opus, usage, exhausted in [
        (64, 64, 14, 1, 0.1, FULL, False, 0, False),
        (1024, 1024, 14, 4, 0.65, FULL, True, 50, False),
        (1024, 1024, 14, 1, 1, FULL, True, 50, False),
        (1024, 1024, 50, 4, 1, MEDIUM, True, 50, False),
        (1024, 1024, 29, 1, 0.65, FULL, True, 50, False),
        (1024, 1024, 28, 1, 0.65, FULL, True, 50, False),
        (1024, 1024, 14, 1, 0.65, FULL, True, 50, True),
        (1024, 1024, 14, 1, 0.65, FULL, True, 0, False),
        (1024, 1088, 14, 1, 0.65, FULL, True, 50, False),
        (1024, 1088, 14, 2, 0.65, FULL, True, 50, False),
        (1536, 2048, 50, 1, 1, FULL, False, 0, False),
        (1025, 1024, 14, 1, 0.65, FULL, False, 0, False),
        (1024, 1024, 0, 1, 0.65, FULL, False, 0, False),
    ]:
        request = InpaintRequest((width, height), steps, n, strength, model)
        status = BackendStatus(True, 1000, usage, opus, exhausted)
        try:
            expected = asdict(anlas_calculator(request, status))
        except ValueError:
            expected = None
        rows.append({"request": {k: v for k, v in asdict(request).items() if k not in ("image", "mask")},
                     "status": asdict(status), "expected": expected})
    write_json("costs.json", rows)

    class FakeBackend(NovelAIV5Backend):
        def _request(self, url, limit, data=None, content_type=""):
            if data is not None:
                assert content_type == "multipart/form-data; boundary=12345678123456781234567812345678"
                (HERE / "multipart.bin").write_bytes(data)
                return (HERE / "generated.png").read_bytes()
            return json.dumps(self.payload).encode()

    backend = FakeBackend("fixture-token", image_url="http://127.0.0.1:1", subscription_url="http://127.0.0.1:1")
    with patch("nai_client.uuid.uuid4", return_value=uuid.UUID("12345678123456781234567812345678")), \
         patch("nai_client.os.urandom", return_value=b"\0\0\0\x2a"):
        backend.generate(InpaintRequest(
            (64, 64), model=MEDIUM, prompt="\u96ea😀", negative_prompt="ignored",
            image=(HERE / "guide_painted.png").read_bytes(), mask=(HERE / "grid.png").read_bytes(),
        ))
    cases = [
        {"trainingStepsLeft": {"fixedTrainingStepsLeft": 20, "purchasedTrainingSteps": 3},
         "tier": 3, "accountType": 2, "usage": {"percent": 40, "isNegative": False, "purchasedPercent": None}},
        {"trainingStepsLeft": 20, "tier": 3, "expiresAt": 123, "usage": -7},
        {"trainingStepsLeft": 0, "tier": 3, "active": True, "usage": {"percent": "ignored", "isNegative": True, "purchasedPercent": 7}},
        {"trainingStepsLeft": 10000.0}, {"trainingStepsLeft": True}, {"trainingStepsLeft": {}},
        {"trainingStepsLeft": -5}, {"trainingStepsLeft": 100, "usage": "9"},
    ]
    rows = []
    with patch("nai_client.time.time", return_value=124):
        for payload in cases:
            backend.payload = payload
            try:
                expected = asdict(backend.get_status())
            except Exception as error:
                assert error.status == 502
                expected = None
            rows.append(dict(payload=payload, expected=expected))
    write_json("subscriptions.json", rows)


def image_format_boundaries():
    profile = b"synthetic profile fixture"
    mask = base64.b64encode((HERE / "mask.png").read_bytes()).decode()
    generated = (HERE / "generated.png").read_bytes()

    def chunk(kind, data):
        return struct.pack("!I", len(data)) + kind + data + struct.pack("!I", zlib.crc32(kind + data))

    rgb = io.BytesIO()
    Image.new("RGB", (64, 64), (10, 50, 170)).save(
        rgb, format="PNG", transparency=(10, 50, 170), icc_profile=profile,
    )
    variants = {"rgb_trns": rgb.getvalue()}
    for depth, row in ((1, b"\x55" * 8), (2, b"\x1b" * 16), (4, b"\x37" * 32)):
        variants[f"gray{depth}"] = (
            b"\x89PNG\r\n\x1a\n"
            + chunk(b"IHDR", struct.pack("!IIBBBBB", 64, 64, depth, 0, 0, 0, 0))
            + chunk(b"iCCP", b"Fixture\0\0" + zlib.compress(profile))
            + chunk(b"IDAT", zlib.compress((b"\0" + row) * 64))
            + chunk(b"IEND", b"")
        )
    for name, data in variants.items():
        with Image.open(io.BytesIO(data)) as image:
            result = PreparedImage.from_payload(image, {"mask_png": mask}).composite(generated)
        (HERE / f"{name}.png").write_bytes(data)
        (HERE / f"{name}_composite.png").write_bytes(result)

    with tempfile.TemporaryDirectory() as directory:
        source = Path(directory) / "candidate.png"
        source.write_bytes((HERE / "source.png").read_bytes())
        for extension, fmt in (("jpg", "JPEG"), ("webp", "WEBP")):
            target = Path(directory) / f"target.{extension}"
            Image.new("RGB", (64, 64)).save(target, format=fmt)
            overwrite_preserving_timestamps(source, target)
            (HERE / f"replace.{extension}").write_bytes(target.read_bytes())


def backups():
    class FakeEagle:
        def refresh_thumbnail(self, _):
            pass

    with tempfile.TemporaryDirectory() as directory:
        root = Path(directory)
        library = root / "temp.library"
        target = library / "images" / "item1.info" / "Fixture.png"
        target.parent.mkdir(parents=True)
        target.write_bytes((HERE / "source.png").read_bytes())
        item = EagleItem("item1", "Fixture", "png", ["folder"], target)
        replacer = InpaintReplacer(FakeEagle(), "folder", root, root / "backups")
        replacer.library_info = LibraryInfo(library, "fixture")
        replacer._items[item.id] = item
        fixed = replacer._history_backup_path
        with patch.object(replacer, "_history_backup_path", side_effect=lambda item: fixed(item, datetime(2026, 1, 2, 3, 4, 5))):
            for name in ("composite.png", "generated.png"):
                replacer.replace_direct(item.id, (HERE / name).read_bytes(),
                                        expected_sha256=hashlib.sha256(target.read_bytes()).hexdigest())
        out = HERE / "legacy_backups"
        out.mkdir(exist_ok=True)
        for path in (root / "backups" / "folder").iterdir():
            output = out / path.name
            if path.suffix == ".json":
                data = json.loads(path.read_bytes())
                assert data["path"] == str(target.resolve())
                data["path"] = "$TARGET"
                output.write_text(json.dumps(data, indent=2) + "\n", encoding="utf-8")
            else:
                output.write_bytes(path.read_bytes())
    write_json("names.json", [[name, _sanitize_name(name)] for name in
                             ["safe", "  ", '\t<>"?*:/\\|\x00\x1f  ', "   \u65e5\u672c\u8a9e  ", "trail. "]])


if __name__ == "__main__":
    images()
    costs_and_transport()
    image_format_boundaries()
    backups()
