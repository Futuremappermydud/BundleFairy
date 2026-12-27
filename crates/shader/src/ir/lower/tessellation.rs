//! Verify an authored shared tessellation factor calculation against its mono sibling.

use bundle_fairy_core::Result;

use super::{StageInput, stages::lower_hull, unsupported};
use crate::ir::{CameraNames, Expr, ExprKind, Layout, Pipeline, Place, Scalar, multiview};

/// Both eyes share the same subdivision. Only use a camera for patch levels
/// when the authored stereo program proves a fixed camera array index and
/// computes exactly the same levels with that substitution.
pub fn multiview_hull(
    pipeline: &mut Pipeline,
    authored: Option<&StageInput>,
    names: &CameraNames,
) -> Result<bool> {
    let Some((hull, domain)) = &mut pipeline.patch else {
        return Ok(false);
    };
    let mut expected = hull.clone();
    if !multiview(&mut expected, names, |_| false)? {
        return Ok(false);
    }
    let mismatch = || unsupported("view-dependent tessellation without matching stereo hull");
    let input = authored.ok_or_else(mismatch)?;
    let (mut stereo, spacing) = lower_hull(input)?;
    if domain.layout != (Layout::Domain { spacing }) {
        return Err(mismatch());
    }
    // The pipeline propagates this flag across all stages after lowering.
    stereo.uses_clip_space |= expected.uses_clip_space;
    const POSITIONS: &str = "unity_StereoWorldSpaceCameraPos";
    let mut members = input.buffers.iter().flat_map(|b| {
        b.members
            .iter()
            .filter(|m| m.name == POSITIONS)
            .map(|m| (&b.name, m))
    });
    if !matches!(members.next(), Some((block, m)) if block == "UnityStereoGlobals"
        && m.array_size == 2 && m.columns == 3 && !m.is_matrix && m.scalar == Scalar::Float)
        || members.next().is_some()
    {
        return Err(mismatch());
    }
    let camera = stereo
        .uniforms
        .iter()
        .position(|u| u.name == POSITIONS)
        .ok_or_else(mismatch)?;
    let mut eye = None;
    let mut invalid = false;
    for statement in &mut stereo.body {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::Uniform { uniform, row }) = &expr.kind
                && *uniform == camera
            {
                let Some(index) = row.as_deref() else {
                    invalid = true;
                    return;
                };
                if (*index != Expr::int(0) && *index != Expr::int(1))
                    || eye.as_ref().is_some_and(|known| known != index)
                {
                    invalid = true;
                    return;
                }
                eye = Some(index.clone());
                expr.kind = ExprKind::Read(Place::StereoPosition);
            }
        });
    }
    let eye = eye.ok_or_else(mismatch)?;
    let kept: Vec<_> = (0..stereo.uniforms.len()).map(|i| i != camera).collect();
    multiview::remove_uniforms(&mut stereo, &kept);
    // An unused trailing instance ID in the stereo signature need not cross
    // the mono interface. Any use of an extra input fails the body comparison.
    stereo.inputs.truncate(expected.inputs.len());
    // A pass-through hull copies its input signature to its outputs.
    stereo.outputs.truncate(expected.outputs.len());
    if invalid || stereo != expected {
        return Err(mismatch());
    }
    for statement in &mut expected.body {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::StereoPosition) = expr.kind {
                expr.kind = ExprKind::Read(Place::StereoPositionAt(Box::new(eye.clone())));
            }
        });
    }
    *hull = expected;
    Ok(true)
}
