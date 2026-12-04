"""The Sigma X3F accessors: native sensor planes and the CAMF block. Without X3F files in the
corpus only the behaviour on other formats is checked."""

from __future__ import annotations

import os
from pathlib import Path

import numpy as np
import pytest

import flashraw
from conftest import REPO

X3F = sorted(
    p
    for root in (os.environ.get("FLASHRAW_CORPUS"), str(REPO / "corpus"))
    if root and Path(root).is_dir()
    for p in Path(root).rglob("*")
    if p.suffix.lower() == ".x3f"
)


def test_other_formats_have_neither(mlv_path: Path) -> None:
    with flashraw.open(mlv_path, camf="full") as raw:
        assert raw.camf() is None
        with pytest.raises(flashraw.UnsupportedFormatError):
            raw.foveon_sensor()
    with pytest.raises(ValueError):
        flashraw.open(mlv_path, camf="all")


@pytest.mark.skipif(not X3F, reason="no X3F files in the corpus (set FLASHRAW_CORPUS)")
@pytest.mark.parametrize("path", X3F[:6], ids=lambda p: p.name)
def test_sensor_and_camf(path: Path) -> None:
    with flashraw.open(path, camf="full", strict_camf=True) as raw:
        sensor = raw.foveon_sensor()
        assert [p.layer for p in sensor.planes] == ["bottom", "middle", "top"]
        for p in sensor.planes:
            assert p.array.shape == (p.height, p.stride) and p.array.dtype in (np.uint16, np.int16)
        camf = raw.camf()
        assert camf is not None and not camf.warnings and camf.entries
        assert "CAMMANUF" not in camf and camf.entries[0].name in camf
        matrices = [e.value for e in camf.entries if isinstance(e.value, flashraw.CamfMatrix)]
        assert matrices and all(m.array.size > 0 for m in matrices)
    with flashraw.open(path, camf="none") as raw:
        assert raw.camf() is None
