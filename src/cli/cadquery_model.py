"""Editable Aileron CAD profile in millimetres. Run with CadQuery installed."""

from collections import Counter
from functools import cache
from itertools import groupby
from math import degrees, fsum, isfinite
from pathlib import Path
from tempfile import TemporaryDirectory

try:
    import cadquery as cq
    from ezdxf.acis.const import Tags
    from ezdxf.acis.sab import SabEntity, parse_sab
    from ezdxf.math import Matrix44, fit_points_to_cad_cv
    from OCP.BRepAdaptor import BRepAdaptor_Curve
    from OCP.BRepBuilderAPI import BRepBuilderAPI_MakeEdge
    from OCP.GCPnts import GCPnts_AbscissaPoint
    from OCP.Geom import Geom_BSplineCurve
    from OCP.Geom2dAPI import Geom2dAPI_InterCurveCurve
    from OCP.GeomAPI import GeomAPI
    from OCP.gp import gp_Dir, gp_Pln, gp_Pnt, gp_Trsf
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


# Embedded native ACIS data, indexed by DWG handle.
bodies: dict[int, bytes] = {
    # SAB_DATA
}
omissions: Counter[str] = Counter()


def solid_spline(curve: SabEntity, start: float, end: float) -> cq.Edge:
    data = [t.value for t in curve.data]
    if data[6] not in ("nubs", "nurbs") or data[8] not in (0, 2):
        raise ValueError("unsupported ACIS spline")
    degree, count = data[7], data[9]
    if not 1 <= degree <= 25 or not 2 <= count <= len(data) // 2:
        raise ValueError("invalid ACIS spline")
    offset = 10 + 2 * count
    # ACIS stores one fewer copy of each endpoint knot.
    knots = [float(data[10])]
    for i in range(10, offset, 2):
        multiplicity = data[i + 1]
        if not 1 <= multiplicity <= degree + 1:
            raise ValueError("invalid ACIS knot")
        knots.extend([float(data[i])] * multiplicity)
    knots.append(knots[-1])
    stride = 4 if data[6] == "nurbs" else 3
    poles = []
    weights = []
    for i in range(offset, offset + stride * (len(knots) - degree - 1), stride):
        poles.append((float(data[i]), float(data[i + 1]), float(data[i + 2])))
        if stride == 4:
            weights.append(float(data[i + 3]))
    edge = bspline(degree, poles, knots, weights, False)
    if data[8] == 2:
        # The closed curve is stored clamped. A trim can cross its seam.
        raw = BRepAdaptor_Curve(edge.wrapped).BSpline()
        raw.SetPeriodic()
        return cq.Edge(BRepBuilderAPI_MakeEdge(raw, start, end).Edge())
    return edge.trim(start, end)


def solid_edge(record: SabEntity, subtypes: list[SabEntity]) -> cq.Edge:
    data = record.data
    curve: SabEntity = data[6].value
    start, end = float(data[2].value), float(data[4].value)
    if data[7].value:
        start, end = -end, -start
    if curve.name == "straight-curve":
        line = cq.Edge.makeLine
        return line(*(data[i].value.data[3].value.data[-1].value for i in (1, 3)))
    if curve.name == "ellipse-curve":
        center, normal, major, ratio = (t.value for t in curve.data[1:5])
        radius = cq.Vector(major).Length
        return cq.Edge.makeEllipse(
            radius,
            radius * ratio,
            center,
            dir=normal,
            xdir=major,
            angle1=degrees(start),
            angle2=degrees(end),
        )
    if curve.name == "intcurve-curve":
        if curve.data[3].value == "ref":
            curve = subtypes[curve.data[4].value]
            if curve.name != "intcurve-curve":
                raise ValueError("invalid ACIS spline reference")
        return solid_spline(curve, start, end)
    raise ValueError(f"unsupported ACIS curve {curve.name}")


@cache
def body_edges(handle: int) -> tuple[list[cq.Edge], Matrix44]:
    entities = parse_sab(bodies[handle]).entities
    body = next(e for e in entities if e.name == "body")
    placement: SabEntity = body.data[3].value
    matrix = Matrix44()
    if placement.name == "transform":
        for i in range(4):
            matrix.set_row(i, (*placement.data[i].value, float(i == 3)))
    subtypes = [
        entity
        for entity in entities
        for i, token in enumerate(entity.data[:-1])
        if token.tag == Tags.SUBTYPE_START and entity.data[i + 1].value != "ref"
    ]
    edges = []
    for e in entities:
        if e.name in ("edge", "tedge-edge"):
            try:
                edges.append(solid_edge(e, subtypes))
            except (ValueError, IndexError, TypeError, RuntimeError) as error:
                omissions[f"body {handle}: {error}"] += 1
    return edges, matrix


def solid_edges(handle: int, rows: list[list[float]]) -> list[cq.Edge]:
    edges, local = body_edges(handle)
    parent = Matrix44(rows[0], rows[1], rows[2], [0.0, 0.0, 0.0, 1.0])
    parent.transpose()
    transform = local @ parent
    transform.transpose()
    values = [list(transform.get_row(i)) for i in range(3)]
    result = []
    # Keep analytic curves when the placement is a similarity.
    axes = [cq.Vector(*row[:3]) for row in values]
    length = axes[0].Length
    uniform = all(abs(v.Length - length) <= length * 1e-12 for v in axes) and all(
        abs(axes[i].dot(axes[i - 1])) <= 1e-12 * length**2 for i in range(3)
    )
    if uniform:
        rigid = gp_Trsf()
        rigid.SetValues(*[v for row in values for v in row])
        matrix = cq.Matrix(rigid)
    else:
        matrix = cq.Matrix(values)
    for edge in edges:
        placed = (
            edge.transformShape(matrix) if uniform else edge.transformGeometry(matrix)
        )
        if not isinstance(placed, cq.Edge):
            raise ValueError("invalid ACIS edge transform")
        result.append(placed)
    return result


INCLUDE_HIDDEN = False
hidden_edges: list[cq.Edge] = [
    # HIDDEN_EDGES
]
visible_edges: list[cq.Edge] = [
    # MODEL_EDGES
]


def build(height_mm: float | None = HEIGHT_MM) -> cq.Workplane:
    edges = visible_edges + (
        hidden_edges if height_mm is None or INCLUDE_HIDDEN else []
    )
    if not edges:
        raise ValueError("no visible profile edges")
    if height_mm is None:
        # Never snap, join or move coincident lines from unrelated views.
        return cq.Workplane("XY").newObject([cq.Wire.assembleEdges([e]) for e in edges])
    z = edges[0].BoundingBox().center.z
    if any(
        abs(b.zmin - z) > 1e-6 or abs(b.zmax - z) > 1e-6
        for b in (e.BoundingBox() for e in edges)
    ):
        raise ValueError("profile must lie in a single plane parallel to XY")
    wires = cq.Wire.combine(edges, tol=JOIN_TOL_MM)
    if not wires or sum(len(w.Edges()) for w in wires) != len(edges):
        raise ValueError("could not join all profile edges")
    profile = cq.Workplane("XY").newObject(wires)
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


def length_mm(edges: list[cq.Edge]) -> float:
    return fsum(
        GCPnts_AbscissaPoint.Length_s(BRepAdaptor_Curve(e.wrapped)) for e in edges
    )


if omissions:
    print("Skipped ACIS edges", omissions)
result = build()

if __name__ == "__main__":
    print(f"Visible: {len(visible_edges)} edges, {length_mm(visible_edges):.6f} mm")
    print(f"Hidden: {len(hidden_edges)} edges, {length_mm(hidden_edges):.6f} mm")

if __name__ == "__main__" and HEIGHT_MM is not None:
    solid = result.val()
    if not isinstance(solid, cq.Shape):
        raise ValueError("expected a solid")
    print(f"Volume: {solid.Volume():.6f} mm^3")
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
