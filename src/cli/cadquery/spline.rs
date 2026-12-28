use super::blocks::Placement;
use acadrust::entities::Spline;

pub(super) fn code(
    s: &Spline,
    at: Placement,
    scale: f64,
    elevation: &mut Option<f64>,
) -> Result<String, &'static str> {
    let fit = s.control_points.is_empty();
    let points = if fit {
        &s.fit_points
    } else {
        &s.control_points
    };
    let mut coords = Vec::with_capacity(points.len());
    for p in points {
        let p = if fit {
            acadrust::types::Vector3::new(p.x, p.y, at.z(p.z))
        } else {
            at.point(*p)
        };
        if *elevation.get_or_insert(p.z) != p.z {
            return Err("profile must lie in a single plane parallel to XY");
        }
        let q = (p.x * scale, p.y * scale, p.z * scale);
        if !q.0.is_finite() || !q.1.is_finite() || !q.2.is_finite() {
            return Err("non-finite spline point");
        }
        coords.push(q);
    }
    if fit {
        let closed = s.flags.closed || s.flags.periodic || coords.first() == coords.last();
        if closed && coords.first() == coords.last() {
            coords.pop();
        }
        if coords.len() < if closed { 3 } else { 2 } {
            return Err("too few spline fit points");
        }
        // Fit before stretching. Non-uniform scale changes chord parameters.
        let call = if closed {
            format!("cq.Edge.makeSpline([cq.Vector(*p) for p in {coords:?}], periodic=True)")
        } else {
            format!("fit_spline({coords:?})")
        };
        return super::placed_curve(call, at, scale);
    }
    let degree = usize::try_from(s.degree).map_err(|_| "invalid spline degree")?;
    let n = coords.len();
    if !(1..=25).contains(&degree) || degree >= n {
        return Err("invalid spline degree");
    }
    let knots = &s.knots;
    // Some writers store compact periodic knots. Others repeat the first
    // degree poles and write the full knot vector of an ordinary B-spline.
    let compact = s.flags.periodic && knots.len() == n + 1;
    if (!compact && knots.len() != n + degree + 1)
        || knots.iter().any(|k| !k.is_finite())
        || knots.windows(2).any(|p| p[1] < p[0])
        || knots.first() == knots.last()
        || (!compact && knots[degree] >= knots[n])
    {
        return Err("invalid spline knots");
    }
    let weights = &s.weights;
    if (!weights.is_empty() && weights.len() != n)
        || weights.iter().any(|w| !w.is_finite() || *w <= 0.)
    {
        return Err("invalid spline weights");
    }
    let periodic = if compact { "True" } else { "False" };
    Ok(format!(
        "bspline({degree}, {coords:?}, {knots:?}, {weights:?}, periodic={periodic})"
    ))
}
