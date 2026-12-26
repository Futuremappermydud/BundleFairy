//! True triangular tessellation before a geometry stage. Control points pass
//! through the hull intact. Its patch outputs are separate from those points.

use bundle_fairy_core::{Error, Result};

use super::{StageInput, decode, flow, geometry::check_interface, lower_module, unsupported};
use crate::{
    dxbc::{self, ComponentType, Signature, SignatureElement, SignatureSemantic},
    ir::{CameraNames, Expr, ExprKind, Place, Scalar, Tessellation, multiview},
    sm5::{
        Declaration as D, Index, Instruction as I, MinPrecision, Opcode as O, Operand, OperandKind,
        Operation, Program, RegisterFile as R, Stage, System, SystemName, SystemValue, TessDomain,
        TessOutput, TessPartitioning,
    },
};

/// Both eyes share the same subdivision. Only use a camera for patch levels
/// when the authored stereo program proves a fixed camera array index and
/// computes exactly the same levels with that substitution.
pub fn multiview_hull(
    tess: &mut Tessellation,
    authored: Option<&StageInput>,
    names: &CameraNames,
) -> Result<bool> {
    let mut expected = tess.hull.clone();
    if !multiview(&mut expected, names, |_| false)? {
        return Ok(false);
    }
    let mismatch = || unsupported("view-dependent tessellation without matching stereo hull");
    let input = authored.ok_or_else(mismatch)?;
    let (mut hs, inputs, outputs) = decode(input)?;
    if hs.stage != Stage::Hull || !same_points(&inputs, &outputs) {
        return Err(mismatch());
    }
    let factors = patch_signature(input)?;
    if specialize_hull(&mut hs)? != tess.partitioning {
        return Err(mismatch());
    }
    let mut stereo = lower_module(input, &hs, &inputs, &factors, 3)?;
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
    tess.hull = expected;
    Ok(true)
}

/// Check all five stages and lower the two tessellator programs. Vertex,
/// geometry and fragment stages use their usual lowering paths.
pub fn lower_tessellated_geometry(
    vertex: &StageInput,
    hull: &StageInput,
    domain: &StageInput,
    geometry: &StageInput,
    fragment: &StageInput,
) -> Result<Tessellation> {
    let (vs, _, vo) = decode(vertex)?;
    let (mut hs, hi, ho) = decode(hull)?;
    let (mut ds, di, do_) = decode(domain)?;
    let (gs, gi, go) = decode(geometry)?;
    let (fs, fi, _) = decode(fragment)?;
    if (vs.stage, hs.stage, ds.stage, gs.stage, fs.stage)
        != (
            Stage::Vertex,
            Stage::Hull,
            Stage::Domain,
            Stage::Geometry,
            Stage::Pixel,
        )
    {
        return Err(unsupported("tessellated geometry stage sequence"));
    }
    check_interface(&vo, &hi, Stage::Hull)?;
    check_interface(&ho, &di, Stage::Domain)?;
    check_interface(&do_, &gi, Stage::Geometry)?;
    check_interface(&go, &fi, Stage::Pixel)?;
    // The hull has no control-point phase. Require an identical interface
    // through to the domain so no remapping or conversion is lost.
    if !same_points(&hi, &ho) || !same_points(&hi, &di) {
        return Err(unsupported("tessellation changes control-point layout"));
    }
    let factors = patch_signature(hull)?;
    let patch_inputs = patch_signature(domain)?;
    check_interface(&factors, &patch_inputs, Stage::Domain)?;
    if patch_inputs.iter().any(|e| e.usage.bits() != 0) {
        return Err(unsupported("domain reads patch constants"));
    }
    let partitioning = specialize_hull(&mut hs)?;
    let hull = lower_module(hull, &hs, &hi, &factors, 3)?;
    let mut layout = Vec::new();
    ds.instructions.retain(|instruction| match instruction {
        I::Declaration(d @ (D::InputControlPoints(_) | D::TessDomain(_))) => {
            layout.push(d.clone());
            false
        }
        _ => true,
    });
    if layout != [D::InputControlPoints(3), D::TessDomain(TessDomain::Tri)] {
        return Err(unsupported("non-triangular tessellation domain"));
    }
    let domain = lower_module(domain, &ds, &di, &do_, 3)?;
    Ok(Tessellation {
        hull,
        domain,
        partitioning,
        output: TessOutput::TriangleCw,
    })
}

fn same_points(a: &[SignatureElement], b: &[SignatureElement]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(x, y)| {
            x.name.eq_ignore_ascii_case(&y.name)
                && x.index == y.index
                && x.system == y.system
                && x.component == y.component
                && x.register == y.register
                && x.mask == y.mask
        })
}

/// PCSG and OSGN are distinct output register spaces in a hull program.
fn patch_signature(input: &StageInput) -> Result<Vec<SignatureElement>> {
    let chunks = dxbc::chunks(input.container)?;
    let mut patches = chunks
        .iter()
        .filter(|c| matches!(&c.tag, b"PCSG" | b"PSG1"));
    let Some(chunk) = patches.next() else {
        return Err(Error::Malformed("missing patch signature".into()));
    };
    if patches.next().is_some() || &chunk.tag != b"PCSG" {
        return Err(unsupported("ambiguous or extended patch signature"));
    }
    let elements = Signature::decode(chunk.tag, chunk.data)?.elements;
    if elements.len() != 4
        || elements.iter().zip(0..).any(|(e, i)| {
            let expected = if i == 3 {
                (SignatureSemantic::TriInsideTessFactor, 0)
            } else {
                (SignatureSemantic::TriEdgeTessFactor, i)
            };
            (e.system, e.index) != expected
                || e.component != ComponentType::Float
                || e.register != Some(i)
                || e.mask.bits() != 1
        })
    {
        return Err(unsupported(
            "expected three outer and one inner patch level",
        ));
    }
    Ok(elements)
}

fn plain(operand: &Operand) -> bool {
    !operand.absolute && !operand.negate && operand.precision == MinPrecision::Default
}

fn constant(operand: &Operand) -> bool {
    match &operand.kind {
        OperandKind::Immediate(_) | OperandKind::Immediate4(_) => true,
        OperandKind::Register {
            file: R::ConstantBuffer,
            indices,
        } => {
            matches!(
                indices.as_slice(),
                [Index::Immediate(_), Index::Immediate(_)]
            )
        }
        _ => false,
    }
}

/// The fork ID selects one of three outputs. Prove the index is a direct
/// copy before unrolling the instances into three scalar writes.
fn indexed_level(copy: &Operation, store: &Operation) -> bool {
    let ([temp, id], [out, value]) = (copy.operands.as_slice(), store.operands.as_slice()) else {
        return false;
    };
    let OperandKind::Register {
        file: R::Output,
        indices,
    } = &out.kind
    else {
        return false;
    };
    let [
        Index::Relative {
            base,
            offset: None | Some(0),
        },
    ] = indices.as_slice()
    else {
        return false;
    };
    !copy.saturate
        && plain(id)
        && plain(base)
        && id.register() == Some((R::ForkInstanceId, None))
        && matches!(temp.register(), Some((R::Temp, Some(_))))
        && base.register() == temp.register()
        && flow::written(temp) == [flow::lane(base, 0)]
        && flow::written(out) == [0]
        && (constant(value) || matches!(value.register(), Some((R::Temp, Some(_)))))
}

/// Execute each fork instance as a straight-line block. Only the join phase
/// may consume the outer levels, after all three writes have completed.
fn patch_math(op: &Operation, fork: Option<u32>, final_output: bool) -> Result<I> {
    if !matches!(
        op.opcode,
        O::Mov
            | O::Add
            | O::Mul
            | O::Mad
            | O::Iadd
            | O::Udiv
            | O::Dp3
            | O::Div
            | O::Min
            | O::Max
            | O::Sqrt
    ) {
        return Err(unsupported(format!("hull patch instruction {}", op.opcode)));
    }
    let mut op = op.clone();
    let (destinations, sources) = op.operands.split_at_mut(op.opcode.destinations());
    if final_output {
        if !matches!(destinations, [out] if out.register() == Some((R::Output, Some(3))) && flow::written(out) == [0])
        {
            return Err(unsupported("hull inner factor destination"));
        }
    } else if destinations
        .iter()
        .any(|out| !matches!(out.register(), Some((R::Temp | R::Null, _))))
    {
        return Err(unsupported("extra hull phase output"));
    }
    for src in sources {
        match src.register() {
            Some((R::ForkInstanceId, None)) if fork.is_some() => {
                src.kind = OperandKind::Immediate(fork.unwrap_or_default());
                src.components = crate::sm5::Components::Scalar;
            }
            Some((R::InputPatchConstant, Some(0..=2))) if fork.is_none() => {}
            Some((R::InputControlPoint, _)) if fork.is_some() => {}
            Some((R::Temp, Some(_))) => {}
            _ if constant(src) => {}
            _ => return Err(unsupported("hull phase input")),
        }
    }
    Ok(I::Operation(op))
}

fn specialize_hull(hs: &mut Program) -> Result<TessPartitioning> {
    let mut layout = Vec::new();
    let mut factors = Vec::new();
    let mut ops = Vec::new();
    for instruction in &hs.instructions {
        match instruction {
            I::Declaration(D::GlobalFlags(_) | D::ConstantBuffer { .. } | D::Temps(_)) => {}
            I::Declaration(D::Input { register, .. })
                if matches!(
                    register.register(),
                    Some(
                        (R::ForkInstanceId, None)
                            | (R::InputControlPoint, Some(3))
                            | (R::InputPatchConstant, Some(0..=2))
                    )
                ) => {}
            I::Declaration(D::IndexRange { register, count: 3 })
                if register.register() == Some((R::Output, Some(0)))
                    && flow::written(register) == [0] => {}
            I::Declaration(D::Output {
                register,
                system:
                    Some(SystemValue {
                        system: System::Interpreted,
                        name,
                    }),
            }) if register.register() == Some((R::Output, Some(factors.len() as u32)))
                && flow::written(register) == [0] =>
            {
                factors.push(*name)
            }
            I::Declaration(d) => layout.push(d.clone()),
            I::Operation(op) => ops.push(op),
            _ => return Err(unsupported("unhandled hull data")),
        }
    }
    let [
        D::InputControlPoints(3),
        D::OutputControlPoints(3),
        D::TessDomain(TessDomain::Tri),
        D::TessPartitioning(
            partitioning @ (TessPartitioning::Integer | TessPartitioning::FractionalOdd),
        ),
        D::TessOutput(TessOutput::TriangleCw),
        D::HsForkInstances(3),
    ] = layout.as_slice()
    else {
        return Err(unsupported("hull layout"));
    };
    if factors
        != [
            SystemName::FinalTriUeq0EdgeTessFactor,
            SystemName::FinalTriVeq0EdgeTessFactor,
            SystemName::FinalTriWeq0EdgeTessFactor,
            SystemName::FinalTriInsideTessFactor,
        ]
    {
        return Err(unsupported("hull layout or tessellation factors"));
    }
    let mut phases = ops.split(|op| op.opcode == O::Ret);
    let (
        Some([decls, first, fork @ .., copy, outer]),
        Some([second, join @ .., inner]),
        Some([]),
        None,
    ) = (phases.next(), phases.next(), phases.next(), phases.next())
    else {
        return Err(unsupported("hull phase sequence"));
    };
    if [decls, first, copy, outer].map(|op| op.opcode)
        != [O::HsDecls, O::HsForkPhase, O::Mov, O::Mov]
        || !indexed_level(copy, outer)
        || !(second.opcode == O::HsJoinPhase
            || (second.opcode == O::HsForkPhase
                && join.is_empty()
                && inner.opcode == O::Mov
                && inner.operands.get(1).is_some_and(constant)))
    {
        return Err(unsupported("hull edge or inner phase"));
    }
    let mut instructions = Vec::new();
    for edge in 0..3 {
        for op in fork {
            instructions.push(patch_math(op, Some(edge), false)?);
        }
        if !outer.operands.get(1).is_some_and(constant) {
            instructions.push(patch_math(copy, Some(edge), false)?);
        }
        let mut op = (*outer).clone();
        let Some(out) = op.operands.first_mut() else {
            return Err(Error::Malformed("missing edge destination".into()));
        };
        out.kind = OperandKind::Register {
            file: R::Output,
            indices: vec![Index::Immediate(edge)],
        };
        instructions.push(I::Operation(op));
    }
    for op in join {
        instructions.push(patch_math(op, None, false)?);
    }
    instructions.push(patch_math(inner, None, true)?);
    instructions.push(I::Operation(Operation::new(O::Ret, vec![])));
    hs.instructions = instructions;
    Ok(*partitioning)
}
