"""DNG gain table maps: metadata, ``gain_table_map()`` and ``apply_gain_table_map``."""

from __future__ import annotations

import struct
from typing import List, Tuple

import numpy as np
import pytest

import flashraw
from conftest import fixture_path


def with_tags(data: bytes, tags: List[Tuple[int, int, int, bytes]]) -> bytes:
    """A little-endian TIFF with ``(tag, type, count, bytes)`` entries added to its first IFD."""
    assert data[:2] == b"II"
    ifd = struct.unpack_from("<I", data, 4)[0]
    count = struct.unpack_from("<H", data, ifd)[0]
    entries = [data[ifd + 2 + 12 * i : ifd + 14 + 12 * i] for i in range(count)]
    out = bytearray(data)
    for tag, kind, n, value in tags:
        out += b"\0" * (len(out) % 2)
        entries.append(struct.pack("<HHII", tag, kind, n, len(out)))
        out += value
    entries.sort(key=lambda e: struct.unpack_from("<H", e)[0])
    out += b"\0" * (len(out) % 2)
    struct.pack_into("<I", out, 4, len(out))
    out += struct.pack("<H", len(entries)) + b"".join(entries) + struct.pack("<I", 0)
    return bytes(out)


# One table of two entries, both 2: every pixel doubles.
MAP = struct.pack("<II4dI5f2f", 1, 1, 1, 1, 0, 0, 2, 0, 1, 0, 0, 0, 2, 2)


@pytest.fixture(scope="module")
def plain() -> bytes:
    return fixture_path("canon-5d3-mlv.dng").read_bytes()


@pytest.fixture(scope="module")
def doubled(plain: bytes) -> bytes:
    curve = struct.pack("<4f", 0, 0, 1, 1)
    return with_tags(plain, [(0xCD2D, 7, len(MAP), MAP), (50940, 11, 4, curve)])


def test_metadata_and_gains(plain: bytes, doubled: bytes) -> None:
    with flashraw.open(doubled) as raw:
        dng = raw.metadata.dng
        assert dng is not None
        info = dng.gain_table_map
        assert isinstance(info, flashraw.GainTableMapInfo)
        assert (info.points_v, info.points_h, info.points_n, info.version) == (1, 1, 2, 1)
        assert info.input_weights == (0, 1, 0, 0, 0)
        assert dng.profile.tone_curve_points == ((0, 0), (1, 1))
        gains = raw.gain_table_map()
        assert gains is not None and gains.dtype == np.float32 and gains.shape == (1, 1, 2)
        assert np.all(gains == 2)
    with flashraw.open(plain) as raw:
        assert raw.metadata.dng is not None and raw.metadata.dng.gain_table_map is None
        assert raw.metadata.dng.profile.tone_curve_points is None
        assert raw.gain_table_map() is None


def test_apply_on_linear_output(doubled: bytes) -> None:
    with flashraw.open(doubled) as raw:
        without = raw.decode("linear-rgb", demosaic="half-size").array
        with_map = raw.decode("linear-rgb", demosaic="half-size", apply_gain_table_map=True).array
        np.testing.assert_allclose(with_map, 2 * without, atol=1e-3)
        assert not np.array_equal(with_map, without)
        with pytest.raises(flashraw.InvalidArgumentError):
            raw.decode("linear-rgb16", apply_gain_table_map=True)
