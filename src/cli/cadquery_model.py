"""Editable Aileron CAD profile in millimetres. Run with CadQuery installed."""

from math import isfinite
from pathlib import Path
from tempfile import TemporaryDirectory

try:
    import cadquery as cq
except ModuleNotFoundError as error:
    if error.name != "cadquery":
        raise
    raise SystemExit("Install CadQuery in the active Python environment") from error

# Set a positive height to build a solid. None keeps the editable wires.
HEIGHT_MM: float | None = None
JOIN_TOL_MM = 0.001  # Allow for rounded line and arc endpoints in drawings.


def build(height_mm: float | None = HEIGHT_MM) -> cq.Workplane:
    edges: list[cq.Edge] = [
        # MODEL_EDGES
    ]
    wires = cq.Wire.combine(edges, tol=JOIN_TOL_MM)
    if not wires or sum(len(w.Edges()) for w in wires) != len(edges):
        raise ValueError("could not join all profile edges")
    profile = cq.Workplane("XY").newObject(wires)
    if height_mm is None:
        return profile
    if not isfinite(height_mm) or height_mm <= 0:
        raise ValueError("height must be positive and finite")
    if any(not w.Closed() for w in wires):
        raise ValueError("open profile: close the gaps or select other layers")
    part = profile.toPending().extrude(height_mm)
    shape = part.val()
    if (
        not isinstance(shape, cq.Shape)
        or not shape.Solids()
        or not shape.isValid()
        or shape.Volume() <= 0
    ):
        raise ValueError("invalid solid: check for crossing or duplicate contours")
    return part


result = build()

if __name__ == "__main__" and HEIGHT_MM is not None:
    script = Path(__file__)
    with TemporaryDirectory(dir=script.parent) as tmp:
        step = Path(tmp) / "part.step"
        stl = Path(tmp) / "part.stl"
        cq.exporters.export(result, str(step))
        cq.exporters.export(result, str(stl))
        if not step.stat().st_size or not stl.stat().st_size:
            raise OSError("empty STEP or STL export")
        step.replace(script.with_suffix(".step"))
        stl.replace(script.with_suffix(".stl"))
