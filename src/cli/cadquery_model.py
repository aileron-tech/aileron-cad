"""Editable Aileron CAD profile in millimetres. Run with CadQuery installed."""

from itertools import groupby
from math import isfinite
from pathlib import Path
from tempfile import TemporaryDirectory

try:
    import cadquery as cq
    from ezdxf.math import fit_points_to_cad_cv
    from OCP.BRepAdaptor import BRepAdaptor_Curve
    from OCP.BRepBuilderAPI import BRepBuilderAPI_MakeEdge
    from OCP.Geom import Geom_BSplineCurve
    from OCP.Geom2dAPI import Geom2dAPI_InterCurveCurve
    from OCP.GeomAPI import GeomAPI
    from OCP.gp import gp_Dir, gp_Pln, gp_Pnt
    from OCP.TColgp import TColgp_Array1OfPnt
    from OCP.TColStd import TColStd_Array1OfInteger, TColStd_Array1OfReal
except ModuleNotFoundError as error:
    if error.name != "cadquery":
        raise
    raise SystemExit("Install CadQuery in the active Python environment") from error

# Set a positive height to build a solid. None keeps the editable wires.
HEIGHT_MM: float | None = None
JOIN_TOL_MM = 0.001  # Allow for rounded line and arc endpoints in drawings.


def bspline(
    degree: int,
    points: list[tuple[float, float, float]],
    knots: list[float],
    weights: list[float],
    periodic: bool,
) -> cq.Edge:
    """Keep the original poles, rational weights and knot multiplicities."""
    poles = TColgp_Array1OfPnt(1, len(points))
    factors = TColStd_Array1OfReal(1, len(points))
    for i, point in enumerate(points, 1):
        poles.SetValue(i, gp_Pnt(*point))
        factors.SetValue(i, weights[i - 1] if weights else 1.0)
    groups = [(u, len(list(group))) for u, group in groupby(knots)]
    values = TColStd_Array1OfReal(1, len(groups))
    counts = TColStd_Array1OfInteger(1, len(groups))
    for i, (knot, count) in enumerate(groups, 1):
        values.SetValue(i, knot)
        counts.SetValue(i, count)
    curve = Geom_BSplineCurve(poles, factors, values, counts, degree, periodic)
    return cq.Edge(BRepBuilderAPI_MakeEdge(curve).Edge())


def fit_spline(points: list[tuple[float, float, float]]) -> cq.Edge:
    curve = fit_points_to_cad_cv(points)
    poles = [(p.x, p.y, p.z) for p in curve.control_points]
    return bspline(curve.degree, poles, list(curve.knots()), [], periodic=False)


def crosses_itself(edge: cq.Edge) -> bool:
    curve = BRepAdaptor_Curve(edge.wrapped).Curve().Curve()
    plane = gp_Pln(gp_Pnt(0, 0, 0), gp_Dir(0, 0, 1))
    flat = GeomAPI.To2d_s(curve, plane)
    hits = Geom2dAPI_InterCurveCurve(flat, 1e-7)
    # A periodic spline also meets itself at the seam.
    seam = flat.Value(flat.FirstParameter())
    return hits.NbSegments() > 0 or any(
        not flat.IsClosed() or hits.Point(i).Distance(seam) > 1e-7
        for i in range(1, hits.NbPoints() + 1)
    )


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
    if any(e.geomType() == "BSPLINE" and crosses_itself(e) for e in edges):
        raise ValueError("self-intersecting spline: edit the profile before extrusion")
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
