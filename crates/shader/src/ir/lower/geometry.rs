//! Validate adjacent DXBC stages before converting their registers into typed varyings.

use bundle_fairy_core::{Error, Result};

use super::{StageInput, decode, lower_module, unsupported};
use crate::{
    dxbc::{ComponentType, SignatureElement, SignatureSemantic},
    ir::Geometry,
    sm5::{
        ComponentMask, Declaration, Index, InputPrimitive, Instruction, Opcode, Operand,
        OperandKind, OutputTopology, RegisterFile, Stage,
    },
};

/// Geometry must link to both adjacent stages. A missing input cannot be
/// filled with a default, even if the vertex and fragment interfaces agree.
pub fn check_geometry_link(
    vertex: &StageInput,
    geometry: &StageInput,
    fragment: &StageInput,
) -> Result<()> {
    let (vs, _, vertex_outputs) = decode(vertex)?;
    let (gs, inputs, outputs) = decode(geometry)?;
    let (fs, fragment_inputs, _) = decode(fragment)?;
    if (vs.stage, gs.stage, fs.stage) != (Stage::Vertex, Stage::Geometry, Stage::Pixel) {
        return Err(unsupported("expected vertex, geometry and pixel stages"));
    }
    check_interface(&vertex_outputs, &inputs, Stage::Geometry)?;
    check_interface(&outputs, &fragment_inputs, Stage::Pixel)
}

pub(super) fn check_interface(
    outputs: &[SignatureElement],
    inputs: &[SignatureElement],
    consumer: Stage,
) -> Result<()> {
    for input in inputs {
        if matches!(
            (consumer, input.system),
            (Stage::Geometry, SignatureSemantic::PrimitiveId)
                | (Stage::Pixel, SignatureSemantic::IsFrontFace)
        ) {
            continue;
        }
        let mut candidates = outputs
            .iter()
            .filter(|out| out.name.eq_ignore_ascii_case(&input.name) && out.index == input.index);
        // DXBC usage masks mark read lanes on inputs and unwritten lanes on outputs.
        if candidates.next().is_none_or(|out| {
            out.system != input.system
                || out.component != input.component
                || out.mask.bits() & input.mask.bits() != input.mask.bits()
                || out.mask.bits().trailing_zeros() != input.mask.bits().trailing_zeros()
                || out.usage.bits() & input.usage.bits() != 0
                || out.stream != 0
        }) || candidates.next().is_some()
        {
            return Err(unsupported(format!(
                "incompatible {consumer} input {}{}",
                input.name, input.index
            )));
        }
    }
    Ok(())
}

fn set_once<T>(field: &mut Option<T>, value: T) -> Result<()> {
    if field.replace(value).is_some() {
        return Err(Error::Malformed("duplicate geometry declaration".into()));
    }
    Ok(())
}

fn stream_zero(operand: &Operand) -> bool {
    matches!(
        &operand.kind,
        OperandKind::Register { file: RegisterFile::Stream, indices }
            if matches!(indices.as_slice(), [Index::Immediate(0)])
    )
}

/// Lower one stream of points or triangles to a triangle strip. The stereo
/// writer uses two hardware invocations for each source invocation.
pub fn lower_geometry(input: &StageInput) -> Result<Geometry> {
    let (program, inputs, outputs) = decode(input)?;
    if program.stage != Stage::Geometry {
        return Err(unsupported("expected a geometry program"));
    }
    let mut primitive = None;
    let mut topology = None;
    let mut count = None;
    let mut instances = None;
    let mut stream = None;
    for instruction in &program.instructions {
        match instruction {
            Instruction::Declaration(declaration) => match declaration {
                Declaration::GsInputPrimitive(value) => set_once(&mut primitive, *value)?,
                Declaration::GsOutputTopology(value) => set_once(&mut topology, *value)?,
                Declaration::GsMaxOutputVertices(value) => set_once(&mut count, *value)?,
                Declaration::GsInstances(value) => set_once(&mut instances, *value)?,
                Declaration::Stream(operand) if stream_zero(operand) => set_once(&mut stream, ())?,
                Declaration::Stream(_) => return Err(unsupported("multiple geometry streams")),
                _ => {}
            },
            Instruction::Operation(op) => match op.opcode {
                Opcode::EmitStream | Opcode::CutStream | Opcode::EmitthencutStream
                    if stream.is_none() || !op.operands.first().is_some_and(stream_zero) =>
                {
                    return Err(unsupported("undeclared or nonzero geometry stream"));
                }
                Opcode::Discard => return Err(unsupported("discard in a geometry program")),
                _ => {}
            },
            _ => {}
        }
    }
    let (Some(primitive), Some(output), Some(max_vertices)) = (primitive, topology, count) else {
        return Err(Error::Malformed("incomplete geometry declarations".into()));
    };
    let corners = match primitive {
        InputPrimitive::Point => 1,
        InputPrimitive::Triangle => 3,
        _ => return Err(unsupported("geometry input primitive")),
    };
    let invocations = instances.unwrap_or(1);
    if output != OutputTopology::TriangleStrip || !(1..=16).contains(&invocations) {
        return Err(unsupported("geometry topology or invocation count"));
    }
    if outputs.iter().any(|item| item.stream != 0) {
        return Err(unsupported("nonzero geometry output stream"));
    }
    let mut positions = outputs
        .iter()
        .filter(|item| item.system == SignatureSemantic::Position);
    if positions.next().is_none_or(|item| {
        item.component != ComponentType::Float
            || item.mask != ComponentMask::ALL
            || item.usage != ComponentMask::NONE
    }) || positions.next().is_some()
    {
        return Err(unsupported("geometry stage without one complete position"));
    }
    let components: u64 = outputs
        .iter()
        .map(|item| u64::from(item.mask.bits().count_ones()))
        .sum();
    if max_vertices == 0 || components.saturating_mul(max_vertices.into()) > 1024 {
        return Err(unsupported("geometry output component count"));
    }
    for instruction in &program.instructions {
        if let Instruction::Declaration(Declaration::Input { register, .. }) = instruction
            && let OperandKind::Register {
                file: RegisterFile::Input,
                indices,
            } = &register.kind
            && !matches!(indices.as_slice(), [Index::Immediate(n), Index::Immediate(_)] if *n == corners)
        {
            return Err(Error::Malformed(
                "geometry input size differs from primitive".into(),
            ));
        }
    }
    let module = lower_module(input, &program, &inputs, &outputs, corners)?;
    Ok(Geometry {
        module,
        input: primitive,
        output,
        max_vertices,
        invocations,
    })
}
