//! Validate adjacent DXBC stages before converting their registers into typed varyings.

use bundle_fairy_core::{Error, Result};

use super::{StageInput, decode, unsupported};
use crate::{
    dxbc::{SignatureElement, SignatureSemantic},
    ir::Primitive,
    sm5::{
        Declaration, Index, Instruction, Opcode, Operand, OperandKind, Program, RegisterFile, Stage,
    },
};

/// Geometry must link to both adjacent stages. A missing input cannot be
/// filled with a default, even if the vertex and fragment interfaces agree.
pub fn check_geometry_link(
    preceding: &StageInput,
    geometry: &StageInput,
    fragment: &StageInput,
) -> Result<()> {
    let (vs, _, vertex_outputs) = decode(preceding)?;
    let (gs, inputs, outputs) = decode(geometry)?;
    let (fs, fragment_inputs, _) = decode(fragment)?;
    if !matches!(vs.stage, Stage::Vertex | Stage::Domain)
        || gs.stage != Stage::Geometry
        || fs.stage != Stage::Pixel
    {
        return Err(unsupported(
            "expected vertex or domain, geometry and pixel stages",
        ));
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

fn stream_zero(operand: &Operand) -> bool {
    matches!(
        &operand.kind,
        OperandKind::Register { file: RegisterFile::Stream, indices }
            if matches!(indices.as_slice(), [Index::Immediate(0)])
    )
}

pub(super) fn corners(input: Primitive) -> u32 {
    match input {
        Primitive::Point => 1,
        Primitive::Line => 2,
        Primitive::Triangle => 3,
        Primitive::LineAdjacency => 4,
        Primitive::TriangleAdjacency => 6,
    }
}

/// Validate explicit stream operations and the declared geometry input size.
pub(super) fn check_stream(program: &Program, input: Primitive) -> Result<()> {
    let mut declared = false;
    for instruction in &program.instructions {
        match instruction {
            Instruction::Declaration(Declaration::Stream(operand)) => {
                if !stream_zero(operand) {
                    return Err(unsupported("several output streams"));
                }
                if declared {
                    return Err(Error::Malformed("duplicate geometry stream".into()));
                }
                declared = true;
            }
            Instruction::Declaration(Declaration::Input { register, .. })
                if let OperandKind::Register {
                    file: RegisterFile::Input,
                    indices,
                } = &register.kind
                    && !matches!(indices.as_slice(), [Index::Immediate(n), Index::Immediate(_)] if *n == corners(input)) =>
            {
                return Err(Error::Malformed(
                    "geometry input size differs from primitive".into(),
                ));
            }
            Instruction::Operation(op) => match op.opcode {
                Opcode::EmitStream | Opcode::CutStream | Opcode::EmitthencutStream
                    if !declared || !op.operands.first().is_some_and(stream_zero) =>
                {
                    return Err(unsupported("several output streams"));
                }
                Opcode::Discard => return Err(unsupported("discard in a geometry program")),
                _ => {}
            },
            _ => {}
        }
    }
    Ok(())
}
