"""Lens correction through the Python API (synthetic files and, when present, nothing else)."""

import struct

import numpy as np
import pytest

import flashraw


def _dng(warp_k0=None, width=96, height=64, required=False):
    """A tiny CFA DNG with a horizontal ramp, optionally with a WarpRectilinear opcode."""
    data = np.tile((np.arange(width) * 300 + 4000).astype("<u2"), (height, 1)).tobytes()
    entries = [
        (0x00FE, 4, 1, struct.pack("<I", 0)),
        (0x0100, 4, 1, struct.pack("<I", width)),
        (0x0101, 4, 1, struct.pack("<I", height)),
        (0x0102, 3, 1, struct.pack("<H", 16)),
        (0x0103, 3, 1, struct.pack("<H", 1)),
        (0x0106, 3, 1, struct.pack("<H", 32803)),
        (0x010F, 2, 5, b"Test\0"),
        (0x0110, 2, 6, b"Model\0"),
        (0x0111, 4, 1, b""),
        (0x0115, 3, 1, struct.pack("<H", 1)),
        (0x0116, 4, 1, struct.pack("<I", height)),
        (0x0117, 4, 1, struct.pack("<I", width * height * 2)),
        (0x828D, 3, 2, struct.pack("<HH", 2, 2)),
        (0x828E, 1, 4, bytes([0, 1, 1, 2])),
        (0xC612, 1, 4, bytes([1, 4, 0, 0])),
        (0xC61D, 4, 1, struct.pack("<I", 65535)),
    ]
    if warp_k0 is not None:
        body = struct.pack(">I", 1) + struct.pack(">6d2d", warp_k0, 0, 0, 0, 0, 0, 0.5, 0.5)
        flags = 0 if required else 1
        ops = struct.pack(">I", 1) + struct.pack(">4I", 1, 0x01030000, flags, len(body)) + body
        entries.append((0xC74E, 7, len(ops), ops))
    entries.sort()
    end = 8 + 2 + len(entries) * 12 + 4
    extra = sum(len(v) + len(v) % 2 for *_, v in entries if len(v) > 4)
    out = bytearray(b"II*\0\x08\0\0\0" + struct.pack("<H", len(entries)))
    tail = bytearray()
    for tag, typ, count, value in entries:
        if tag == 0x0111:
            value = struct.pack("<I", end + extra)
        out += struct.pack("<HHI", tag, typ, count)
        if len(value) <= 4:
            out += value.ljust(4, b"\0")
        else:
            out += struct.pack("<I", end + len(tail))
            tail += value + b"\0" * (len(value) % 2)
    return bytes(out + struct.pack("<I", 0) + tail + data)


def test_lens_corrections_are_described():
    with flashraw.open(_dng(0.9)) as raw:
        found = raw.lens_corrections()
        assert found.source == "dng"
        assert found.distortion.status == "available"
        assert found.chromatic_aberration.status == "not-present"
    with flashraw.open(_dng()) as raw:
        assert raw.lens_corrections().source is None


def test_decode_with_lens_correction():
    with flashraw.open(_dng(0.9)) as raw:
        flat = raw.decode("linear-rgb", demosaic="bilinear")
        assert flat.lens_correction is None
        out = raw.decode("linear-rgb", demosaic="bilinear", lens_correction=True)
        report = out.lens_correction
        assert report.distortion and report.source == "dng" and report.invalid_pixels == 0
        assert report.area == (0, 0, 96, 64) and out.array.shape == flat.array.shape
        # The ramp is stretched about the centre.
        assert out.array[32, 8, 1] > flat.array[32, 8, 1]
        assert out.array[32, 88, 1] < flat.array[32, 88, 1]
        off = raw.decode("linear-rgb", demosaic="bilinear", lens_correction=flashraw.LensCorrection(distortion=False))
        assert not off.lens_correction.distortion
        np.testing.assert_allclose(off.array, flat.array, atol=1e-6)
        wide = raw.decode("rgb16", lens_correction=flashraw.LensCorrection(crop="expand", resampling="lanczos3"))
        assert wide.array.shape[1] > 96


def test_a_required_warp_needs_no_lens_options():
    with flashraw.open(_dng(0.9)) as raw:
        asked = raw.decode("linear-rgb", lens_correction=True).array
    with flashraw.open(_dng(0.9, required=True)) as raw:
        out = raw.decode("linear-rgb")
        assert out.lens_correction.distortion
        assert [o.state for o in out.opcode_status] == ["applied"]
        np.testing.assert_allclose(out.array, asked, atol=2e-4)
        bypass = raw.decode("linear-rgb", apply_opcodes=False)
        assert bypass.lens_correction is None
        assert [o.state for o in bypass.opcode_status] == ["pending"]


def test_lens_settings_are_checked():
    with flashraw.open(_dng(0.9)) as raw:
        with pytest.raises(flashraw.InvalidArgumentError):
            raw.decode("raw-u16", lens_correction=True)
        for bad in (
            flashraw.LensCorrection(crop="square"),
            flashraw.LensCorrection(resampling="nearest"),
            flashraw.LensCorrection(vignetting_strength=5.0),
        ):
            with pytest.raises(flashraw.InvalidArgumentError):
                raw.decode("rgba8", lens_correction=bad)
