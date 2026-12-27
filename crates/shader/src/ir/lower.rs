//! Bytecode to IR.

mod geometry;
mod tessellation;

pub use geometry::{check_geometry_link, lower_geometry};
pub use tessellation::{lower_tessellated_geometry, multiview_hull};

use bundle_fairy_core::{Error, Result};

use super::{
    Binary, Block, Comparison, Expr, ExprKind, Function, Module, Place, Sample, SampleMode, Scalar,
    Statement, Texture, TextureShape, Type, Unary, Uniform, Varying,
    flow::{self, Class, Outside, Storage},
};
use crate::{
    dxbc::{self, ComponentType, Signature, SignatureElement, SignatureSemantic},
    sm5::{
        Components, Control, Declaration, Dimension, Index, InfoReturn, Instruction, Interpolation,
        MinPrecision, Opcode, Operand, OperandKind, Operation, Program, RegisterFile, Stage,
        SystemName, SystemValue, TessDomain, TessOutput, Test,
    },
};

/// A program and the names that go with it. Bytecode only has registers, so
/// names come from Unity's metadata.
#[derive(Debug, Clone, Default)]
pub struct StageInput<'a> {
    pub container: &'a [u8],
    pub buffers: Vec<BufferLayout>,
    /// Textures and structured buffers by `t#` register.
    pub resources: Vec<(u32, String)>,
    /// Matrices that project to clip space, whose third column component is a
    /// depth.
    pub projections: &'a [&'a str],
}

#[derive(Debug, Clone, Default)]
pub struct BufferLayout {
    pub slot: u32,
    pub name: String,
    pub members: Vec<MemberLayout>,
    /// The 16-byte rows in each element, if the buffer holds an array of
    /// structures.
    pub element_rows: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct MemberLayout {
    pub name: String,
    /// Bytes from the start of the buffer.
    pub offset: u32,
    pub scalar: Scalar,
    pub columns: u8,
    pub is_matrix: bool,
    /// Zero if not an array.
    pub array_size: u32,
}

impl MemberLayout {
    fn rows(&self) -> u32 {
        let each = if self.is_matrix { 4 } else { 1 };
        self.array_size.max(1).saturating_mul(each)
    }

    /// The row and component at a byte offset.
    fn at(&self, offset: u32) -> Option<(u32, u8)> {
        let relative = offset.checked_sub(self.offset)?;
        // A vector can start in the middle of a row, but an array cannot.
        let (row, rest) = (relative / 16, relative % 16);
        let component = (rest / 4) as u8;
        (row < self.rows() && component < self.columns).then_some((row, component))
    }
}

/// Where a signature element's components are.
struct Slot {
    register: u32,
    /// First component of the register.
    first: u8,
    width: u8,
    place: Place,
    ty: Type,
}

struct Lower<'a> {
    program: &'a Program,
    input: &'a StageInput<'a>,
    storage: Storage,
    inputs: Vec<Slot>,
    outputs: Vec<Slot>,
    module: Module,
    /// `t#` register of each item in the module's textures.
    texture_slots: Vec<u32>,
    /// Register and stride in bytes of each structured buffer.
    buffer_slots: Vec<(u32, u32)>,
    scratch: u32,
    index: usize,
    temp_base: u32,
    /// Number of geometry input corners or tessellation control points.
    corners: u32,
}

type SignatureElements = Vec<SignatureElement>;

fn decode(input: &StageInput) -> Result<(Program, SignatureElements, SignatureElements)> {
    let mut program = None;
    let (mut inputs, mut outputs) = (None, None);
    for chunk in dxbc::chunks(input.container)? {
        match &chunk.tag {
            b"SHDR" | b"SHEX" if program.is_none() => program = Some(Program::decode(chunk.data)?),
            b"ISGN" if inputs.is_none() => inputs = Some(Signature::decode(chunk.tag, chunk.data)?),
            b"OSGN" | b"OSG5" if outputs.is_none() => {
                outputs = Some(Signature::decode(chunk.tag, chunk.data)?)
            }
            b"SHDR" | b"SHEX" | b"ISGN" | b"OSGN" | b"OSG5" => {
                return Err(Error::Malformed(
                    "duplicate shader program or signature".into(),
                ));
            }
            b"ISG1" | b"OSG1" => {
                return Err(unsupported("extended signature"));
            }
            _ => {}
        }
    }
    let program = program.ok_or_else(|| Error::Malformed("no shader program".into()))?;
    if program.stage != Stage::Geometry
        && outputs
            .as_ref()
            .is_some_and(|s| s.layout == dxbc::SignatureLayout::Stream)
    {
        return Err(unsupported("stream signature outside geometry stage"));
    }
    Ok((
        program,
        inputs.map_or_else(Vec::new, |s| s.elements),
        outputs.map_or_else(Vec::new, |s| s.elements),
    ))
}

/// Translates a vertex or pixel program.
pub fn lower(input: &StageInput) -> Result<Module> {
    let (program, inputs, outputs) = decode(input)?;
    if !matches!(program.stage, Stage::Vertex | Stage::Pixel) {
        return Err(unsupported(format!("{} program", program.stage)));
    }
    lower_module(input, &program, &inputs, &outputs, 0)
}

fn lower_module(
    input: &StageInput,
    program: &Program,
    inputs: &[SignatureElement],
    outputs: &[SignatureElement],
    corners: u32,
) -> Result<Module> {
    let module = Module {
        stage: program.stage,
        inputs: Vec::new(),
        outputs: Vec::new(),
        uniforms: Vec::new(),
        blocks: Vec::new(),
        textures: Vec::new(),
        buffers: Vec::new(),
        immediates: Vec::new(),
        indexable: Vec::new(),
        body: Vec::new(),
        uses_clip_space: false,
        is_direct3d_position: false,
    };
    let mut lower = Lower::new(program, input, module)?;
    lower.corners = corners;
    lower.signature_inputs(inputs)?;
    lower.signature_outputs(outputs)?;
    lower.instructions()?;
    Ok(lower.module)
}

impl<'a> Lower<'a> {
    fn new(program: &'a Program, input: &'a StageInput, mut module: Module) -> Result<Self> {
        let clip_axis = |operand: &Operand, lane: u8| clip_axis(input, operand, lane);
        let storage = flow::analyze(
            program,
            Outside {
                clip_axis: &clip_axis,
                position: flow::position_register(program),
            },
        )?;
        module.uses_clip_space |= storage.uses_clip_space;
        Ok(Self {
            program,
            input,
            storage,
            inputs: Vec::new(),
            outputs: Vec::new(),
            module,
            texture_slots: Vec::new(),
            buffer_slots: Vec::new(),
            scratch: 0,
            index: 0,
            temp_base: 0,
            corners: 0,
        })
    }

    fn instructions(&mut self) -> Result<()> {
        for instruction in &self.program.instructions {
            self.declaration(instruction)?;
        }
        for (index, instruction) in self.program.instructions.iter().enumerate() {
            if let Instruction::Operation(operation) = instruction {
                self.index = index;
                self.operation(operation)?;
            }
        }
        Ok(())
    }
}

/// Collapses a triangular hull/domain pair to its exact control-point values.
/// Subdivision and patch culling disappear, so this is a geometric fallback.
pub fn lower_tessellation(
    vertex_input: &StageInput,
    hull_input: &StageInput,
    domain_input: &StageInput,
) -> Result<Module> {
    let (hull, _, _) = decode(hull_input)?;
    check_hull(&hull)?;
    let (mut domain, inputs, outputs) = decode(domain_input)?;
    specialize_domain(&mut domain)?;

    let (_, _, vertex_outputs) = decode(vertex_input)?;
    let mut module = lower(vertex_input)?;
    if module.stage != Stage::Vertex
        || !module.textures.is_empty()
        || !module.buffers.is_empty()
        || !module.indexable.is_empty()
        || !module.immediates.is_empty()
        || !matches!(module.body.pop(), Some(Statement::Return))
    {
        return Err(unsupported("vertex prelude in a tessellated pass"));
    }
    let mut end = 0;
    let mut scratch = 0;
    for statement in &mut module.body {
        match statement {
            Statement::Let(id, _) => scratch = scratch.max(id.saturating_add(1)),
            Statement::Assign {
                place: Place::Temp { register, .. },
                ..
            } => end = end.max(register.saturating_add(1)),
            Statement::Assign {
                place: Place::Output(_),
                ..
            } => {}
            _ => {
                return Err(unsupported(
                    "control flow or system output before tessellation",
                ));
            }
        }
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::Temp { register, .. }) = expr.kind {
                end = end.max(register.saturating_add(1));
            }
        });
    }

    let controls = std::mem::take(&mut module.outputs);
    let writable = |index: usize| -> Result<u32> {
        end.checked_add(u32::try_from(index).map_err(|_| unsupported("many control-point fields"))?)
            .ok_or_else(|| unsupported("large control-point register"))
    };
    let mut written = vec![0u8; controls.len()];
    for statement in &mut module.body {
        if let Statement::Assign {
            place,
            components,
            value,
        } = statement
            && let Place::Output(index) = *place
        {
            let mask = written
                .get_mut(index)
                .ok_or_else(|| unsupported("control-point output"))?;
            for lane in components {
                *mask |= 1 << *lane;
            }
            let ty = controls
                .get(index)
                .ok_or_else(|| unsupported("control-point output"))?
                .ty;
            if ty.scalar == Scalar::Uint {
                let original = std::mem::replace(value, Expr::int(0));
                *value = original.bits(Scalar::Int);
            }
            *place = Place::Temp {
                register: writable(index)?,
                int: ty.scalar != Scalar::Float,
            };
        }
    }

    let mut lower = Lower::new(&domain, domain_input, module)?;
    lower.temp_base = writable(controls.len())?;
    lower.scratch = scratch;
    // Control-point signatures use semantics to link stages. The register
    // numbers can differ, but their packed component counts must agree.
    for element in inputs {
        if element.usage.bits() == 0 {
            continue;
        }
        let vertex_element = vertex_outputs.iter().find(|item| {
            item.name.eq_ignore_ascii_case(&element.name) && item.index == element.index
        });
        let index = controls.iter().position(|item| {
            item.name.eq_ignore_ascii_case(&element.name) && item.index == element.index
        });
        let (Some(index), Some(vertex_element)) = (index, vertex_element) else {
            return Err(unsupported("unlinked control-point input"));
        };
        let ty = controls
            .get(index)
            .ok_or_else(|| unsupported("control-point input"))?
            .ty;
        let (first, width) = extent(&element)?;
        let reads = (element.usage.bits() & element.mask.bits()) >> first;
        if element.component != vertex_element.component
            || ty.width != width
            || written
                .get(index)
                .is_none_or(|mask| u32::from(*mask) & reads != reads)
        {
            return Err(unsupported("incompatible control-point input"));
        }
        let place = Place::Temp {
            register: writable(index)?,
            int: ty.scalar != Scalar::Float,
        };
        let storage_scalar = if ty.scalar == Scalar::Float {
            Scalar::Float
        } else {
            Scalar::Int
        };
        let mut slot = slot(&element, place, storage_scalar)?;
        slot.ty.width = 4;
        lower.inputs.push(slot);
    }
    lower.signature_outputs(&outputs)?;
    lower.instructions()?;
    Ok(lower.module)
}

fn check_hull(hull: &Program) -> Result<()> {
    use Declaration as D;
    let has = |decl| hull.instructions.contains(&Instruction::Declaration(decl));
    if hull.stage != Stage::Hull
        || !has(D::InputControlPoints(3))
        || !has(D::OutputControlPoints(3))
        || !has(D::TessDomain(TessDomain::Tri))
        || !has(D::TessOutput(TessOutput::TriangleCw))
    {
        return Err(unsupported(
            "a hull stage without clockwise triangular patches",
        ));
    }
    // Without a control-point phase the hull stage forwards the inputs. The
    // patch phase may only write tessellation factors or private temporaries.
    let mut factors = Vec::new();
    for instruction in &hull.instructions {
        match instruction {
            Instruction::Declaration(D::Output {
                register,
                system:
                    Some(SystemValue {
                        name:
                            SystemName::FinalTriUeq0EdgeTessFactor
                            | SystemName::FinalTriVeq0EdgeTessFactor
                            | SystemName::FinalTriWeq0EdgeTessFactor
                            | SystemName::FinalTriInsideTessFactor,
                        ..
                    }),
            }) => factors.push(register_number(register)?),
            Instruction::Declaration(D::Output { .. }) => {
                return Err(unsupported("hull patch data"));
            }
            Instruction::Operation(op)
                if matches!(
                    op.opcode,
                    Opcode::HsControlPointPhase
                        | Opcode::Discard
                        | Opcode::Call
                        | Opcode::Callc
                        | Opcode::Sync
                ) || op.operands.iter().take(op.opcode.destinations()).any(
                    |dest| match dest.register() {
                        Some((RegisterFile::Temp | RegisterFile::Null, _)) => false,
                        Some((RegisterFile::Output, Some(reg))) => !factors.contains(&reg),
                        _ => true,
                    },
                ) =>
            {
                return Err(unsupported("hull control-point changes or side effects"));
            }
            _ => {}
        }
    }
    Ok(())
}

fn specialize_domain(program: &mut Program) -> Result<()> {
    use Declaration as D;
    let has = |decl| {
        program
            .instructions
            .contains(&Instruction::Declaration(decl))
    };
    if program.stage != Stage::Domain
        || !has(D::InputControlPoints(3))
        || !has(D::TessDomain(TessDomain::Tri))
    {
        return Err(unsupported("a domain stage without triangular patches"));
    }
    let mut result = Vec::new();
    let mut code = program.instructions.as_slice();
    while let Some((instruction, rest)) = code.split_first() {
        if let [
            Instruction::Operation(mul),
            Instruction::Operation(first),
            Instruction::Operation(last),
            remaining @ ..,
        ] = code
            && let Some(move_point) = corner_interpolation(mul, first, last)
        {
            result.push(Instruction::Operation(move_point));
            code = remaining;
            continue;
        }
        match instruction {
            Instruction::Declaration(D::InputControlPoints(_) | D::TessDomain(_)) => {}
            Instruction::Declaration(D::Input { register, .. })
                if matches!(
                    &register.kind,
                    OperandKind::Register {
                        file: RegisterFile::InputControlPoint | RegisterFile::InputDomainPoint,
                        ..
                    }
                ) => {}
            Instruction::Operation(op) if op.operands.iter().any(reads_patch) => {
                return Err(unsupported(
                    "domain dependency beyond barycentric control-point interpolation",
                ));
            }
            _ => result.push(instruction.clone()),
        }
        code = rest;
    }
    program.stage = Stage::Vertex;
    program.instructions = result;
    Ok(())
}

fn reads_patch(operand: &Operand) -> bool {
    match &operand.kind {
        OperandKind::Register { file, indices } => {
            matches!(
                file,
                RegisterFile::InputControlPoint
                    | RegisterFile::InputDomainPoint
                    | RegisterFile::InputPatchConstant
                    | RegisterFile::InputPrimitiveId
            ) || indices
                .iter()
                .any(|index| matches!(index, Index::Relative { base, .. } if reads_patch(base)))
        }
        _ => false,
    }
}

fn corner_interpolation(mul: &Operation, first: &Operation, last: &Operation) -> Option<Operation> {
    // The sum must use the same register lanes, with each point multiplied
    // by its own domain coordinate. At a corner only that point contributes.
    if [mul, first, last].into_iter().any(|op| {
        op.saturate
            || op.precise.bits() != 0
            || op.control != Control::None
            || op.offsets.is_some()
            || op.shape.is_some()
            || op.return_type.is_some()
    }) || [mul.opcode, first.opcode, last.opcode] != [Opcode::Mul, Opcode::Mad, Opcode::Mad]
    {
        return None;
    }
    let [out, a, b] = mul.operands.as_slice() else {
        return None;
    };
    let [out1, c, d, accum1] = first.operands.as_slice() else {
        return None;
    };
    let [out2, e, f, accum2] = last.operands.as_slice() else {
        return None;
    };
    let lanes = flow::written(out);
    let plain = |operand: &Operand| {
        !operand.absolute && !operand.negate && operand.precision == MinPrecision::Default
    };
    let reg = out.register()?;
    if !matches!(reg, (RegisterFile::Temp, Some(_)))
        || !plain(out)
        || lanes.is_empty()
        || out != out1
        || out != out2
        || [accum1, accum2].into_iter().any(|source| {
            !plain(source)
                || source.register() != Some(reg)
                || lanes.iter().any(|lane| flow::lane(source, *lane) != *lane)
        })
    {
        return None;
    }

    let mut seen = [false; 3];
    let mut input = None;
    for (a, b) in [(a, b), (c, d), (e, f)] {
        let (point, weight) = if matches!(a.register(), Some((RegisterFile::InputControlPoint, _)))
        {
            (a, b)
        } else {
            (b, a)
        };
        let OperandKind::Register {
            file: RegisterFile::InputControlPoint,
            indices,
        } = &point.kind
        else {
            return None;
        };
        let [Index::Immediate(corner), Index::Immediate(register)] = indices.as_slice() else {
            return None;
        };
        let slot = seen.get_mut(*corner as usize)?;
        if *slot
            || !plain(point)
            || !plain(weight)
            || !matches!(&weight.kind, OperandKind::Register { file: RegisterFile::InputDomainPoint, indices } if indices.is_empty())
            || lanes
                .iter()
                .any(|lane| flow::lane(weight, *lane) != *corner as u8)
        {
            return None;
        }
        *slot = true;
        let mut source = point.clone();
        source.kind = OperandKind::Register {
            file: RegisterFile::Input,
            indices: vec![Index::Immediate(*register)],
        };
        if let Some(old) = &input {
            if *old != source {
                return None;
            }
        } else {
            input = Some(source);
        }
    }
    Some(Operation::new(Opcode::Mov, vec![out.clone(), input?]))
}

/// The axis of clip space that this lane of an operand adds to, if it is part of
/// a projection and OpenGL treats that axis differently.
fn clip_axis(input: &StageInput, operand: &Operand, lane: u8) -> Option<u8> {
    let OperandKind::Register {
        file: RegisterFile::ConstantBuffer,
        indices,
    } = &operand.kind
    else {
        return None;
    };
    let [Index::Immediate(slot), row] = indices.as_slice() else {
        return None;
    };
    let row = match row {
        Index::Immediate(row) => *row,
        Index::Relative { offset, .. } => offset.unwrap_or(0),
    };
    let axis = flow::lane(operand, lane);
    let buffers = input.buffers.iter().filter(|buffer| buffer.slot == *slot);
    let mut members = buffers.flat_map(|buffer| &buffer.members);
    let found = matches!(axis, flow::UP | flow::DEPTH)
        && members.any(|member| {
            input.projections.contains(&member.name.as_str())
                && row
                    .checked_mul(16)
                    .is_some_and(|offset| member.at(offset).is_some())
        });
    found.then_some(axis)
}

impl Lower<'_> {
    fn temp(&self, local: u32) -> Result<u32> {
        self.temp_base
            .checked_add(local)
            .ok_or_else(|| unsupported("large temporary register"))
    }

    // Interfaces

    fn signature_inputs(&mut self, elements: &[SignatureElement]) -> Result<()> {
        let vertex = self.program.stage == Stage::Vertex;
        for element in elements {
            let place = match element.system {
                SignatureSemantic::None => {
                    let (flat, centroid) = self.interpolation(element)?;
                    let varying = varying(element, flat, centroid)?;
                    if vertex && varying.ty.scalar != Scalar::Float {
                        return Err(unsupported(format!("integer attribute {}", varying.name)));
                    }
                    self.module.inputs.push(varying);
                    Place::Input(self.module.inputs.len() - 1)
                }
                SignatureSemantic::Position if self.corners != 0 => Place::Position,
                SignatureSemantic::PrimitiveId
                    if self.program.stage == Stage::Geometry && element.register.is_none() =>
                {
                    // vPrim has its own register file.
                    continue;
                }
                SignatureSemantic::Position if self.program.stage == Stage::Pixel => {
                    Place::FragCoord
                }
                SignatureSemantic::IsFrontFace if self.program.stage == Stage::Pixel => {
                    Place::FrontFacing
                }
                SignatureSemantic::InstanceId if vertex => Place::InstanceId,
                SignatureSemantic::VertexId if vertex => Place::VertexId,
                other => return Err(unsupported(format!("input {other}"))),
            };
            let scalar = match place {
                Place::Input(_) => scalar(element.component)?,
                Place::FragCoord | Place::Position => Scalar::Float,
                _ => Scalar::Int,
            };
            self.inputs.push(slot(element, place, scalar)?);
        }
        Ok(())
    }

    fn signature_outputs(&mut self, elements: &[SignatureElement]) -> Result<()> {
        let pixel = self.program.stage == Stage::Pixel;
        for element in elements {
            let place = match element.system {
                SignatureSemantic::Position if !pixel => Place::Position,
                SignatureSemantic::TriEdgeTessFactor | SignatureSemantic::TriInsideTessFactor
                    if self.program.stage == Stage::Hull =>
                {
                    self.output(element)?
                }
                // Pixel shaders name these but give no system value.
                SignatureSemantic::Target if pixel => self.output(element)?,
                SignatureSemantic::None
                    if pixel && element.name.eq_ignore_ascii_case("SV_Depth") =>
                {
                    continue;
                }
                SignatureSemantic::None => self.output(element)?,
                SignatureSemantic::Depth if pixel => continue,
                other => return Err(unsupported(format!("output {other}"))),
            };
            let scalar = scalar(element.component)?;
            self.outputs.push(slot(element, place, scalar)?);
        }
        Ok(())
    }

    fn output(&mut self, element: &SignatureElement) -> Result<Place> {
        self.module.outputs.push(varying(element, false, false)?);
        Ok(Place::Output(self.module.outputs.len() - 1))
    }

    /// Whether an input is flat, and whether it is sampled at the centroid.
    fn interpolation(&self, element: &SignatureElement) -> Result<(bool, bool)> {
        let declared = self.program.instructions.iter().find_map(|item| {
            let Instruction::Declaration(Declaration::Input {
                interpolation: Some(mode),
                register,
                ..
            }) = item
            else {
                return None;
            };
            let Components::Mask(mask) = register.components else {
                return None;
            };
            let same = register.register()?.1 == element.register;
            (same && mask.bits() & element.mask.bits() != 0).then_some(*mode)
        });
        let is_float = element.component == ComponentType::Float;
        match declared {
            None | Some(Interpolation::Undefined) => Ok((!is_float, false)),
            Some(Interpolation::Constant) => Ok((true, false)),
            Some(Interpolation::Linear) => Ok((false, false)),
            Some(Interpolation::LinearCentroid) => Ok((false, true)),
            Some(other) => Err(unsupported(format!("{other} interpolation"))),
        }
    }

    fn resource_name(&self, slot: u32) -> Result<String> {
        let mut resources = self.input.resources.iter();
        let name = resources
            .find(|(register, _)| *register == slot)
            .map(|(_, name)| name.clone())
            .ok_or_else(|| Error::Malformed(format!("t{slot} has no name")))?;
        identifier(&name)?;
        Ok(name)
    }

    fn declaration(&mut self, instruction: &Instruction) -> Result<()> {
        match instruction {
            Instruction::Declaration(Declaration::Resource {
                dimension,
                register,
                return_type,
                ..
            }) => {
                let slot = register_number(register)?;
                use crate::sm5::ReturnType::{Float, Mixed, Snorm, Unorm};
                if !return_type
                    .iter()
                    .all(|kind| matches!(kind, Float | Mixed | Snorm | Unorm))
                {
                    return Err(unsupported("integer texture"));
                }
                let shape = match dimension {
                    Dimension::Texture2d => TextureShape::D2,
                    Dimension::Texture2dArray => TextureShape::D2Array,
                    Dimension::Texture3d => TextureShape::D3,
                    Dimension::TextureCube => TextureShape::Cube,
                    Dimension::TextureCubeArray => TextureShape::CubeArray,
                    other => return Err(unsupported(format!("{other} resource"))),
                };
                let texture = Texture {
                    name: self.resource_name(slot)?,
                    shape,
                    shadow: false,
                };
                self.module.textures.push(texture);
                self.texture_slots.push(slot);
            }
            Instruction::Declaration(Declaration::ResourceStructured { register, stride }) => {
                let slot = register_number(register)?;
                if stride % 4 != 0 {
                    return Err(unsupported(format!("buffer stride {stride}")));
                }
                let name = self.resource_name(slot)?;
                self.module.buffers.push((slot, name));
                self.buffer_slots.push((slot, *stride));
            }
            Instruction::Declaration(Declaration::IndexableTemp {
                register, count, ..
            }) => {
                if *count > 4096 {
                    return Err(unsupported("large indexable temporary"));
                }
                self.module.indexable.push((*register, *count));
            }
            Instruction::ImmediateConstantBuffer(rows) => self.module.immediates.clone_from(rows),
            // Validated together before lowering the geometry body.
            Instruction::Declaration(
                Declaration::GsInputPrimitive(_)
                | Declaration::GsOutputTopology(_)
                | Declaration::GsMaxOutputVertices(_)
                | Declaration::GsInstances(_)
                | Declaration::Stream(_),
            ) if self.program.stage == Stage::Geometry => {}
            Instruction::Declaration(
                Declaration::GlobalFlags(_)
                | Declaration::ConstantBuffer { .. }
                | Declaration::Sampler { .. }
                | Declaration::Input { .. }
                | Declaration::Output { .. }
                | Declaration::Temps(_),
            )
            | Instruction::CustomData { .. }
            | Instruction::Operation(_) => {}
            Instruction::Declaration(other) => {
                return Err(unsupported(format!("declaration {other:?}")));
            }
        }
        Ok(())
    }

    // Sources

    /// Reads lanes of an operand as `scalar`, with its modifiers.
    fn source(&mut self, operand: &Operand, lanes: &[u8], scalar: Scalar) -> Result<Expr> {
        let modified = operand.negate || operand.absolute;
        let components: Vec<u8> = lanes
            .iter()
            .map(|lane| flow::lane(operand, *lane))
            .collect();
        let mut value = self.components(operand, &components)?;
        if !modified {
            return Ok(value.bits(scalar));
        }
        // Integers only have a sign, and copies with a modifier are floats.
        let working = match scalar {
            Scalar::Float => Scalar::Float,
            Scalar::Int | Scalar::Uint => Scalar::Int,
        };
        value = value.bits(working);
        if operand.absolute {
            if working != Scalar::Float {
                return Err(unsupported("absolute value of an integer"));
            }
            value = Expr::call(Function::Abs, vec![value]);
        }
        if operand.negate {
            value = value.negate();
        }
        Ok(value.bits(scalar))
    }

    /// Reads components of a register, or constants, without modifiers. The
    /// scalar type is whatever is convenient.
    fn components(&mut self, operand: &Operand, components: &[u8]) -> Result<Expr> {
        let (file, indices) = match &operand.kind {
            OperandKind::Immediate(value) => {
                return Ok(literal(vec![*value; components.len()]));
            }
            OperandKind::Immediate4(values) => {
                let bits = components
                    .iter()
                    .map(|component| values.get(usize::from(*component)).copied());
                return Ok(literal(bits.map(Option::unwrap_or_default).collect()));
            }
            OperandKind::Register { file, indices } => (*file, indices.as_slice()),
        };
        match (file, indices) {
            (RegisterFile::Temp, [Index::Immediate(register)]) => {
                let index = self.index;
                let global = self.temp(*register)?;
                let parts = runs(components, |component| {
                    self.storage.reads_int(index, *register, component)
                });
                Ok(join(parts.into_iter().map(|(int, components)| {
                    let scalar = if int { Scalar::Int } else { Scalar::Float };
                    let place = Place::Temp {
                        register: global,
                        int,
                    };
                    Expr::read(place, Type::new(scalar, 4)).swizzle(&components)
                })))
            }
            (RegisterFile::Input, [Index::Immediate(register)]) if self.corners == 0 => {
                self.input_components(*register, components, None)
            }
            (RegisterFile::Input, [corner, Index::Immediate(register)])
                if self.program.stage == Stage::Geometry =>
            {
                if matches!(corner, Index::Immediate(n) if *n >= self.corners) {
                    return Err(Error::Malformed(
                        "geometry corner outside input primitive".into(),
                    ));
                }
                let corner = self.index_value(corner)?;
                self.input_components(*register, components, Some(&corner))
            }
            (RegisterFile::InputControlPoint, [corner, Index::Immediate(register)])
                if matches!(self.program.stage, Stage::Hull | Stage::Domain) =>
            {
                if matches!(corner, Index::Immediate(n) if *n >= self.corners) {
                    return Err(Error::Malformed("control point outside patch".into()));
                }
                let corner = self.index_value(corner)?;
                self.input_components(*register, components, Some(&corner))
            }
            (RegisterFile::InputDomainPoint, []) if self.program.stage == Stage::Domain => {
                if components.iter().any(|lane| *lane >= 3) {
                    return Err(unsupported("non-triangular domain coordinate"));
                }
                Ok(Expr::read(Place::TessCoord, Type::new(Scalar::Float, 3)).swizzle(components))
            }
            (RegisterFile::InputPatchConstant, [Index::Immediate(level)])
                if self.program.stage == Stage::Hull
                    && *level < 3
                    && components.iter().all(|c| *c == 0) =>
            {
                let edge = Expr::read(Place::Output(*level as usize), Type::new(Scalar::Float, 1));
                Ok(edge.splat(components.len()))
            }
            (RegisterFile::InputPrimitiveId | RegisterFile::GsInstanceId, [])
                if self.program.stage == Stage::Geometry =>
            {
                let place = if file == RegisterFile::InputPrimitiveId {
                    Place::PrimitiveId
                } else {
                    Place::GsInstanceId
                };
                Ok(Expr::read(place, Type::new(Scalar::Int, 1)).splat(components.len()))
            }
            (RegisterFile::IndexableTemp, [Index::Immediate(register), row]) => {
                let row = Box::new(self.index_value(row)?);
                let place = Place::Indexable {
                    register: *register,
                    row,
                };
                Ok(Expr::read(place, Type::new(Scalar::Int, 4)).swizzle(components))
            }
            (RegisterFile::ImmediateConstantBuffer, [row]) => {
                let place = Place::Immediates(Box::new(self.index_value(row)?));
                Ok(Expr::read(place, Type::new(Scalar::Uint, 4)).swizzle(components))
            }
            (RegisterFile::ConstantBuffer, [Index::Immediate(slot), row]) => {
                self.constant(*slot, row, components)
            }
            _ => Err(unsupported(format!("reading {file} operands"))),
        }
    }

    fn input_components(
        &self,
        register: u32,
        components: &[u8],
        corner: Option<&Expr>,
    ) -> Result<Expr> {
        let mut parts: Vec<(usize, Vec<u8>)> = Vec::new();
        for component in components {
            let (index, slot) = find_slot(&self.inputs, register, *component)
                .ok_or_else(|| Error::Malformed(format!("v{register} is not an input")))?;
            let own = component - slot.first;
            match parts.last_mut() {
                Some((last, list)) if *last == index => list.push(own),
                _ => parts.push((index, vec![own])),
            }
        }
        Ok(join(parts.into_iter().filter_map(|(index, components)| {
            let slot = self.inputs.get(index)?;
            let place = match corner {
                Some(corner) => Place::GeometryInput {
                    input: match slot.place {
                        Place::Input(input) => Some(input),
                        _ => None,
                    },
                    corner: Box::new(corner.clone()),
                },
                None => slot.place.clone(),
            };
            Some(Expr::read(place, slot.ty).swizzle(&components))
        })))
    }

    fn index_value(&mut self, index: &Index) -> Result<Expr> {
        match index {
            Index::Immediate(value) => Ok(Expr::int(*value as i32)),
            Index::Relative { base, offset } => {
                let base = self.source(base, &[0], Scalar::Int)?;
                Ok(add_constant(base, offset.unwrap_or(0) as i32))
            }
        }
    }

    fn constant(&mut self, slot: u32, row: &Index, components: &[u8]) -> Result<Expr> {
        let input = self.input;
        let mut buffers = input.buffers.iter();
        let buffer = buffers
            .find(|buffer| buffer.slot == slot)
            .ok_or_else(|| Error::Malformed(format!("cb{slot} has no name")))?;
        if let Some(rows) = buffer.element_rows {
            identifier(&buffer.name)?;
            let known = self.module.blocks.iter();
            let block = match known.clone().position(|block| block.name == buffer.name) {
                Some(block) => block,
                None => {
                    self.module.blocks.push(Block {
                        name: buffer.name.clone(),
                        rows,
                    });
                    self.module.blocks.len() - 1
                }
            };
            let row = Box::new(self.index_value(row)?);
            let place = Place::Block { block, row };
            return Ok(Expr::read(place, Type::new(Scalar::Float, 4)).swizzle(components));
        }

        let (start, base) = match row {
            Index::Immediate(row) => (*row, None),
            Index::Relative { base, offset } => {
                let base = self.source(base, &[0], Scalar::Int)?;
                (offset.unwrap_or(0), Some(base))
            }
        };
        // Neighbouring components can belong to different variables.
        let mut parts: Vec<(usize, u32, Vec<u8>)> = Vec::new();
        for component in components {
            let offset = start
                .checked_mul(16)
                .and_then(|offset| offset.checked_add(u32::from(*component) * 4));
            let found = offset.and_then(|offset| {
                let mut members = buffer.members.iter().enumerate();
                members.find_map(|(index, member)| {
                    let (row, component) = member.at(offset)?;
                    Some((index, row, component))
                })
            });
            let (member, row, own) = found.ok_or_else(|| {
                Error::Unsupported(format!("{} has no name at row {start}", buffer.name))
            })?;
            match parts.last_mut() {
                Some((last, last_row, list)) if (*last, *last_row) == (member, row) => {
                    list.push(own);
                }
                _ => parts.push((member, row, vec![own])),
            }
        }
        let mut values = Vec::new();
        for (index, row, components) in parts {
            let member = buffer
                .members
                .get(index)
                .ok_or_else(|| Error::Malformed("constant buffer member".into()))?;
            let is_list = member.is_matrix || member.array_size > 0;
            let row = match (&base, is_list) {
                (Some(base), true) => Some(add_constant(base.clone(), row as i32)),
                (Some(_), false) => {
                    return Err(unsupported(format!("computed index near {}", member.name)));
                }
                (None, true) => Some(Expr::int(row as i32)),
                (None, false) => None,
            };
            let uniform = self.uniform(member)?;
            let place = Place::Uniform {
                uniform,
                row: row.map(Box::new),
            };
            let ty = Type::new(member.scalar, member.columns);
            values.push(Expr::read(place, ty).swizzle(&components));
        }
        Ok(join(values.into_iter()))
    }

    fn uniform(&mut self, member: &MemberLayout) -> Result<usize> {
        identifier(&member.name)?;
        let uniform = Uniform {
            name: member.name.clone(),
            scalar: member.scalar,
            columns: member.columns,
            is_matrix: member.is_matrix,
            array_size: member.array_size,
        };
        let uniforms = &mut self.module.uniforms;
        match uniforms.iter().position(|item| item.name == uniform.name) {
            Some(index) if uniforms.get(index) == Some(&uniform) => Ok(index),
            Some(_) => Err(unsupported(format!("two kinds of {}", uniform.name))),
            None => {
                uniforms.push(uniform);
                Ok(uniforms.len() - 1)
            }
        }
    }

    // Results

    /// Writes a value with one component for each lane the operand names.
    fn store(&mut self, operand: &Operand, value: Expr, saturate: bool) -> Result<()> {
        let value = if saturate {
            // `clamp` is miscompiled on some mobile GPUs, so Unity avoids it.
            let width = value.width();
            let low = Expr::call(
                Function::Max,
                vec![value.bits(Scalar::Float), Expr::float(0.0).splat(width)],
            );
            Expr::call(Function::Min, vec![low, Expr::float(1.0).splat(width)])
        } else {
            value
        };
        let OperandKind::Register { file, indices } = &operand.kind else {
            return Err(Error::Malformed("writing to a constant".into()));
        };
        let lanes = flow::written(operand);
        match (file, indices.as_slice()) {
            (RegisterFile::Null, _) => Ok(()),
            (RegisterFile::OutputDepth, _) => {
                // Direct3D measures depth from the far plane here, OpenGL from
                // the near one.
                let value = value.bits(Scalar::Float).swizzle(&[0]);
                let value = Expr::binary(Binary::Subtract, Expr::float(1.0), value);
                self.assign(Place::FragDepth, vec![0], value);
                Ok(())
            }
            (RegisterFile::Temp, [Index::Immediate(register)]) => {
                let index = self.index;
                let register = *register;
                let (ints, floats): (Vec<u8>, Vec<u8>) = lanes
                    .iter()
                    .partition(|lane| self.storage.writes_int(index, register, **lane));
                let mut value = value;
                if !ints.is_empty() && !floats.is_empty() {
                    // Two statements, so the first must not disturb the second.
                    value = self.hold(value);
                }
                for (int, wanted) in [(false, floats), (true, ints)] {
                    if wanted.is_empty() {
                        continue;
                    }
                    let part = pick(&value, &lanes, &wanted);
                    let scalar = if int { Scalar::Int } else { Scalar::Float };
                    let register = self.temp(register)?;
                    self.assign(Place::Temp { register, int }, wanted, part.bits(scalar));
                }
                Ok(())
            }
            (RegisterFile::IndexableTemp, [Index::Immediate(register), row]) => {
                let row = Box::new(self.index_value(row)?);
                let place = Place::Indexable {
                    register: *register,
                    row,
                };
                self.assign(place, lanes, value.bits(Scalar::Int));
                Ok(())
            }
            (RegisterFile::Output, [Index::Immediate(register)]) => {
                let mut parts: Vec<(usize, Vec<u8>)> = Vec::new();
                for lane in &lanes {
                    let (index, _) = find_slot(&self.outputs, *register, *lane)
                        .ok_or_else(|| Error::Malformed(format!("o{register} is not an output")))?;
                    match parts.last_mut() {
                        Some((last, list)) if *last == index => list.push(*lane),
                        _ => parts.push((index, vec![*lane])),
                    }
                }
                for (index, wanted) in parts {
                    let Some(slot) = self.outputs.get(index) else {
                        continue;
                    };
                    let (place, first, scalar) = (slot.place.clone(), slot.first, slot.ty.scalar);
                    let part = pick(&value, &lanes, &wanted).bits(scalar);
                    let own = wanted.iter().map(|lane| lane - first).collect();
                    self.assign(place, own, part);
                }
                Ok(())
            }
            _ => Err(unsupported(format!("writing {file} operands"))),
        }
    }

    fn assign(&mut self, place: Place, components: Vec<u8>, value: Expr) {
        self.module.body.push(Statement::Assign {
            place,
            components,
            value,
        });
    }

    /// Computes a value now, whatever is written afterwards.
    fn hold(&mut self, value: Expr) -> Expr {
        let (id, ty) = (self.scratch, value.ty);
        self.scratch += 1;
        self.module.body.push(Statement::Let(id, value));
        Expr::read(Place::Scratch(id), ty)
    }

    // Operations

    fn operation(&mut self, operation: &Operation) -> Result<()> {
        use Opcode as O;
        let opcode = operation.opcode;
        match opcode {
            O::Nop => return Ok(()),
            O::Emit
            | O::Cut
            | O::Emitthencut
            | O::EmitStream
            | O::CutStream
            | O::EmitthencutStream => {
                if self.program.stage != Stage::Geometry {
                    return Err(unsupported("geometry instruction outside geometry stage"));
                }
                if !matches!(opcode, O::Cut | O::CutStream) {
                    self.push(Statement::Emit);
                }
                if !matches!(opcode, O::Emit | O::EmitStream) {
                    self.push(Statement::Cut);
                }
            }
            O::Ret => self.push(Statement::Return),
            O::Else => self.push(Statement::Else),
            O::Endif => self.push(Statement::EndIf),
            O::Loop => self.push(Statement::Loop),
            O::Endloop => self.push(Statement::EndLoop),
            O::Break => self.push(Statement::Break),
            O::Continue => self.push(Statement::Continue),
            O::Default => self.push(Statement::Default),
            O::Endswitch => self.push(Statement::EndSwitch),
            O::If | O::Breakc | O::Continuec | O::Retc | O::Discard => {
                let value = self.argument(operation, 0, &[0], Scalar::Int)?;
                let test = match operation.control {
                    Control::Test(Test::Zero) => Comparison::Equal,
                    _ => Comparison::NotEqual,
                };
                self.push(Statement::If(compare(test, value, Expr::int(0))));
                let inner = match opcode {
                    O::Breakc => Statement::Break,
                    O::Continuec => Statement::Continue,
                    O::Retc => Statement::Return,
                    O::Discard => Statement::Discard,
                    _ => return Ok(()),
                };
                self.push(inner);
                self.push(Statement::EndIf);
            }
            O::Switch => {
                let value = self.argument(operation, 0, &[0], Scalar::Int)?;
                self.push(Statement::Switch(value));
            }
            O::Case => match operation.operands.first().map(|operand| &operand.kind) {
                Some(OperandKind::Immediate(value)) => {
                    self.push(Statement::Case(*value as i32));
                }
                _ => return Err(unsupported("computed switch case")),
            },
            O::Sincos => {
                let targets = [(0, Function::Sin), (1, Function::Cos)];
                let mut values = Vec::new();
                for (number, function) in targets {
                    let target = destination(operation, number)?;
                    if is_null(target) {
                        continue;
                    }
                    let lanes = flow::written(target);
                    let angle = self.argument(operation, 0, &lanes, Scalar::Float)?;
                    let value = self.hold(Expr::call(function, vec![angle]));
                    values.push((target, value));
                }
                for (target, value) in values {
                    self.store(target, value, operation.saturate)?;
                }
            }
            O::Imul | O::Umul | O::Udiv => self.wide(operation)?,
            _ => {
                let target = destination(operation, 0)?;
                // DXBC can request all four dimensions but consume only width.
                // Narrow the destination before applying the resource swizzle,
                // keeping every live mip-count query subject to the GLES check.
                let mut narrowed;
                let target = if operation.opcode == O::Resinfo
                    && let Components::Mask(mask) = target.components
                    && let Some(unused) = self.storage.unused_query_lanes.get(&self.index)
                {
                    narrowed = target.clone();
                    narrowed.components = Components::Mask(crate::sm5::ComponentMask::from_bits(
                        mask.bits() & !unused,
                    ));
                    &narrowed
                } else {
                    target
                };
                let lanes = flow::written(target);
                if lanes.is_empty() {
                    return Ok(());
                }
                let value = self.value(operation, &lanes)?;
                self.store(target, value, operation.saturate)?;
            }
        }
        Ok(())
    }

    fn push(&mut self, statement: Statement) {
        self.module.body.push(statement);
    }

    /// Instructions with two results.
    fn wide(&mut self, operation: &Operation) -> Result<()> {
        let mut values = Vec::new();
        for number in 0..2 {
            let target = destination(operation, number)?;
            if is_null(target) {
                continue;
            }
            let operator = match (operation.opcode, number) {
                (Opcode::Udiv, 0) => Binary::Divide,
                (Opcode::Udiv, _) => Binary::Remainder,
                (_, 1) => Binary::Multiply,
                _ => return Err(unsupported("high half of a product")),
            };
            let lanes = flow::written(target);
            let a = self.argument(operation, 0, &lanes, Scalar::Uint)?;
            let b = self.argument(operation, 1, &lanes, Scalar::Uint)?;
            let value = self.hold(Expr::binary(operator, a, b));
            values.push((target, value));
        }
        for (target, value) in values {
            self.store(target, value, false)?;
        }
        Ok(())
    }

    /// Reads one source for the given result lanes.
    fn argument(
        &mut self,
        operation: &Operation,
        source: usize,
        lanes: &[u8],
        scalar: Scalar,
    ) -> Result<Expr> {
        let operand = operand(operation, source)?;
        self.source(operand, lanes, scalar)
    }

    /// The result of an instruction, one component for each of `lanes`.
    fn value(&mut self, operation: &Operation, lanes: &[u8]) -> Result<Expr> {
        use Opcode as O;
        let opcode = operation.opcode;
        let shape = flow::shape(operation)?;
        // What `argument` should return for operands of each class.
        let scalar = |class: Class| match class {
            Class::Int => Scalar::Int,
            _ => Scalar::Float,
        };
        let unary = |function: Function, argument: Expr| Expr::call(function, vec![argument]);
        let function = match opcode {
            O::Exp => Some(Function::Exp2),
            O::Log => Some(Function::Log2),
            O::Frc => Some(Function::Fract),
            O::Rsq => Some(Function::InverseSqrt),
            O::Sqrt => Some(Function::Sqrt),
            O::RoundNe => Some(Function::RoundEven),
            O::RoundNi => Some(Function::Floor),
            O::RoundPi => Some(Function::Ceil),
            O::RoundZ => Some(Function::Truncate),
            O::DerivRtx | O::DerivRtxCoarse | O::DerivRtxFine => Some(Function::DerivativeX),
            O::DerivRty | O::DerivRtyCoarse | O::DerivRtyFine => Some(Function::DerivativeY),
            _ => None,
        };
        if let Some(function) = function {
            let input = self.argument(operation, 0, lanes, Scalar::Float)?;
            if matches!(opcode, O::Log) && negative_bias(self.module.body.last(), &input) {
                // SM4 log returns NaN for negative inputs. GLES leaves this
                // undefined and Adreno can silently take the absolute value.
                // Preserve zero (log2(0) = -inf) and propagate the NaN through
                // any subsequent power calculation until the actual saturate.
                let test = compare(Comparison::Less, input.clone(), Expr::float(0.0));
                let kind = ExprKind::Select(
                    Box::new(test),
                    Box::new(Expr::float(f32::NAN)),
                    Box::new(unary(function, input)),
                );
                return Ok(Expr::new(Scalar::Float, 1, kind));
            }
            return Ok(unary(function, input));
        }
        let comparison = match opcode {
            O::Eq | O::Ieq => Some(Comparison::Equal),
            O::Ne | O::Ine => Some(Comparison::NotEqual),
            O::Lt | O::Ilt | O::Ult => Some(Comparison::Less),
            O::Ge | O::Ige | O::Uge => Some(Comparison::GreaterEqual),
            _ => None,
        };
        if let Some(comparison) = comparison {
            let scalar = match opcode {
                O::Ult | O::Uge => Scalar::Uint,
                _ => scalar(shape.sources.first().copied().unwrap_or(Class::Float)),
            };
            // One at a time: some mobile compilers mishandle vectors of bools.
            let mut parts = Vec::new();
            for lane in lanes {
                let a = self.argument(operation, 0, &[*lane], scalar)?;
                let b = self.argument(operation, 1, &[*lane], scalar)?;
                parts.push(compare(comparison, a, b));
            }
            return Ok(Expr::vector(parts));
        }
        let binary = match opcode {
            O::Add => Some((Binary::Add, Scalar::Float)),
            O::Mul => Some((Binary::Multiply, Scalar::Float)),
            O::Div => Some((Binary::Divide, Scalar::Float)),
            O::Iadd => Some((Binary::Add, Scalar::Int)),
            O::And => Some((Binary::And, Scalar::Int)),
            O::Or => Some((Binary::Or, Scalar::Int)),
            O::Xor => Some((Binary::Xor, Scalar::Int)),
            _ => None,
        };
        if let Some((operator, scalar)) = binary {
            let a = self.argument(operation, 0, lanes, scalar)?;
            let b = self.argument(operation, 1, lanes, scalar)?;
            return Ok(Expr::binary(operator, a, b));
        }
        let extreme = match opcode {
            O::Min => Some((Function::Min, Scalar::Float)),
            O::Max => Some((Function::Max, Scalar::Float)),
            O::Imin => Some((Function::Min, Scalar::Int)),
            O::Imax => Some((Function::Max, Scalar::Int)),
            O::Umin => Some((Function::Min, Scalar::Uint)),
            O::Umax => Some((Function::Max, Scalar::Uint)),
            _ => None,
        };
        if let Some((function, scalar)) = extreme {
            let a = self.argument(operation, 0, lanes, scalar)?;
            let b = self.argument(operation, 1, lanes, scalar)?;
            return Ok(Expr::call(function, vec![a, b]));
        }
        match opcode {
            O::Mov => {
                // Keep the bits as they are unless a modifier needs a float.
                let source = operand(operation, 0)?;
                if source.negate || source.absolute {
                    return self.source(source, lanes, Scalar::Float);
                }
                let components: Vec<u8> =
                    lanes.iter().map(|lane| flow::lane(source, *lane)).collect();
                self.components(source, &components)
            }
            O::Movc => self.conditional_move(operation, lanes),
            O::Mad | O::Imad | O::Umad => {
                let scalar = scalar(shape.destination);
                let a = self.argument(operation, 0, lanes, scalar)?;
                let b = self.argument(operation, 1, lanes, scalar)?;
                let c = self.argument(operation, 2, lanes, scalar)?;
                let product = Expr::binary(Binary::Multiply, a, b);
                Ok(Expr::binary(Binary::Add, product, c))
            }
            O::Rcp => {
                let value = self.argument(operation, 0, lanes, Scalar::Float)?;
                let one = Expr::float(1.0).splat(lanes.len());
                Ok(Expr::binary(Binary::Divide, one, value))
            }
            O::Dp2 | O::Dp3 | O::Dp4 => {
                let read = flow::read_lanes(operation, 0)?;
                let a = self.argument(operation, 0, &read, Scalar::Float)?;
                let b = self.argument(operation, 1, &read, Scalar::Float)?;
                Ok(Expr::call(Function::Dot, vec![a, b]).splat(lanes.len()))
            }
            O::Not | O::Ineg => {
                let value = self.argument(operation, 0, lanes, Scalar::Int)?;
                if opcode == O::Ineg {
                    return Ok(value.negate());
                }
                let ty = value.ty;
                let kind = ExprKind::Unary(Unary::Not, Box::new(value));
                Ok(Expr { ty, kind })
            }
            O::Ishl | O::Ishr | O::Ushr => {
                let signed = opcode == O::Ishr;
                let scalar = if signed { Scalar::Int } else { Scalar::Uint };
                let value = self.argument(operation, 0, lanes, scalar)?;
                let amount = self.shift(operation, 1, lanes)?;
                let operator = match opcode {
                    O::Ishl => Binary::ShiftLeft,
                    _ => Binary::ShiftRight,
                };
                Ok(Expr::binary(operator, value, amount))
            }
            O::Ubfe | O::Bfi => {
                let width = self.shift(operation, 0, lanes)?;
                let offset = self.shift(operation, 1, lanes)?;
                let value = self.argument(operation, 2, lanes, Scalar::Uint)?;
                let one = literal(vec![1; lanes.len()]).bits(Scalar::Uint);
                let mask = Expr::binary(
                    Binary::Subtract,
                    Expr::binary(Binary::ShiftLeft, one.clone(), width),
                    one,
                );
                if opcode == O::Ubfe {
                    let shifted = Expr::binary(Binary::ShiftRight, value, offset);
                    return Ok(Expr::binary(Binary::And, shifted, mask));
                }
                // GLES 3.0 lacks bitfieldInsert. Unsigned shifts also truncate
                // overflowing fields at bit 31 as required by DXBC.
                let base = self.argument(operation, 3, lanes, Scalar::Uint)?;
                let mask = Expr::binary(Binary::ShiftLeft, mask, offset.clone());
                let insert = Expr::binary(Binary::ShiftLeft, value, offset);
                let different = Expr::binary(Binary::Xor, base.clone(), insert);
                let changed = Expr::binary(Binary::And, different, mask);
                Ok(Expr::binary(Binary::Xor, base, changed))
            }
            O::Itof => {
                let value = self.argument(operation, 0, lanes, Scalar::Int)?;
                Ok(value.convert(Scalar::Float))
            }
            O::Utof => {
                let value = self.argument(operation, 0, lanes, Scalar::Uint)?;
                Ok(value.convert(Scalar::Float))
            }
            O::Ftoi | O::Ftou => {
                let value = self.argument(operation, 0, lanes, Scalar::Float)?;
                let signed = opcode == O::Ftoi;
                Ok(value.convert(if signed { Scalar::Int } else { Scalar::Uint }))
            }
            O::Sample
            | O::SampleB
            | O::SampleL
            | O::SampleD
            | O::SampleC
            | O::SampleCLz
            | O::Ld => self.sample(operation, lanes),
            O::Resinfo => self.texture_size(operation, lanes),
            O::LdStructured => self.structured(operation, lanes),
            other => Err(unsupported(format!("translating {other} to GLSL"))),
        }
    }

    /// Shift counts use only their low five bits.
    fn shift(&mut self, operation: &Operation, source: usize, lanes: &[u8]) -> Result<Expr> {
        let value = self.argument(operation, source, lanes, Scalar::Uint)?;
        if let ExprKind::Literal(bits) = &value.kind {
            let bits = bits.iter().map(|value| value & 31).collect();
            return Ok(literal(bits).bits(Scalar::Uint));
        }
        let mask = literal(vec![31; lanes.len()]).bits(Scalar::Uint);
        Ok(Expr::binary(Binary::And, value, mask))
    }

    fn conditional_move(&mut self, operation: &Operation, lanes: &[u8]) -> Result<Expr> {
        let condition = operand(operation, 0)?;
        let tested: Vec<u8> = lanes
            .iter()
            .map(|lane| flow::lane(condition, *lane))
            .collect();
        let same = tested.windows(2).all(|pair| pair.first() == pair.last());
        let groups: Vec<Vec<u8>> = if same {
            vec![lanes.to_vec()]
        } else {
            lanes.iter().map(|lane| vec![*lane]).collect()
        };
        let mut parts = Vec::new();
        for group in groups {
            let first = group.first().copied().unwrap_or(0);
            let test = self.argument(operation, 0, &[first], Scalar::Int)?;
            let test = compare(Comparison::NotEqual, test, Expr::int(0));
            let a = self.argument(operation, 1, &group, Scalar::Float)?;
            let b = self.argument(operation, 2, &group, Scalar::Float)?;
            // Integers must not pass through floats.
            let (a, b) = match (&a.kind, &b.kind) {
                (ExprKind::Bits(_), _) | (_, ExprKind::Bits(_)) => {
                    (a.bits(Scalar::Int), b.bits(Scalar::Int))
                }
                _ => (a, b),
            };
            let kind = ExprKind::Select(Box::new(test), Box::new(a.clone()), Box::new(b));
            parts.push(Expr { ty: a.ty, kind });
        }
        Ok(join(parts.into_iter()))
    }

    // Resources

    fn texture(&self, operand: &Operand) -> Result<(usize, TextureShape)> {
        let slot = register_number(operand)?;
        let index = self.texture_slots.iter().position(|known| *known == slot);
        index
            .and_then(|index| Some((index, self.module.textures.get(index)?.shape)))
            .ok_or_else(|| Error::Malformed(format!("t{slot} is not a texture")))
    }

    fn sample(&mut self, operation: &Operation, lanes: &[u8]) -> Result<Expr> {
        use Opcode as O;
        let opcode = operation.opcode;
        let resource = operand(operation, 1)?;
        let (texture, shape) = self.texture(resource)?;
        let size: &[u8] = match shape {
            TextureShape::D2 => &[0, 1],
            TextureShape::CubeArray => &[0, 1, 2, 3],
            _ => &[0, 1, 2],
        };
        let mode = match opcode {
            O::Sample => SampleMode::Implicit,
            O::SampleB => SampleMode::Bias(self.argument(operation, 3, &[0], Scalar::Float)?),
            O::SampleL => SampleMode::Level(self.argument(operation, 3, &[0], Scalar::Float)?),
            O::SampleD => {
                let size: &[u8] = match shape {
                    TextureShape::D2 | TextureShape::D2Array => &[0, 1],
                    _ => &[0, 1, 2],
                };
                SampleMode::Gradient(
                    self.argument(operation, 3, size, Scalar::Float)?,
                    self.argument(operation, 4, size, Scalar::Float)?,
                )
            }
            O::SampleC => SampleMode::Compare(self.argument(operation, 3, &[0], Scalar::Float)?),
            O::SampleCLz => {
                SampleMode::CompareLevelZero(self.argument(operation, 3, &[0], Scalar::Float)?)
            }
            O::Ld => {
                let level = operand(operation, 0)?;
                let level = self.source(level, &[3], Scalar::Int)?;
                SampleMode::Fetch(level)
            }
            _ => return Err(unsupported(format!("sampling with {opcode}"))),
        };
        let compared = matches!(
            mode,
            SampleMode::Compare(_) | SampleMode::CompareLevelZero(_)
        );
        if let Some(texture) = self.module.textures.get_mut(texture) {
            texture.shadow |= compared;
        }
        let scalar = match opcode {
            O::Ld => Scalar::Int,
            _ => Scalar::Float,
        };
        let sample = Sample {
            texture,
            coordinates: self.argument(operation, 0, size, scalar)?,
            mode,
            offset: operation.offsets.filter(|offsets| *offsets != [0; 3]),
        };
        let width = if compared { 1 } else { 4 };
        let value = Expr::new(Scalar::Float, width, ExprKind::Sample(Box::new(sample)));
        if compared {
            return Ok(value.splat(lanes.len()));
        }
        let picked: Vec<u8> = lanes
            .iter()
            .map(|lane| flow::lane(resource, *lane))
            .collect();
        Ok(value.swizzle(&picked))
    }

    fn texture_size(&mut self, operation: &Operation, lanes: &[u8]) -> Result<Expr> {
        let resource = operand(operation, 1)?;
        let (texture, shape) = self.texture(resource)?;
        let width = match shape {
            TextureShape::D2 | TextureShape::Cube => 2,
            _ => 3,
        };
        let level = Box::new(self.argument(operation, 0, &[0], Scalar::Int)?);
        let size = Expr::new(Scalar::Int, width, ExprKind::TextureSize { texture, level });
        let picked: Vec<u8> = lanes
            .iter()
            .map(|lane| flow::lane(resource, *lane))
            .collect();
        // OpenGL ES cannot ask for the number of mip levels.
        if picked.iter().any(|lane| usize::from(*lane) >= width) {
            return Err(unsupported("counting mip levels"));
        }
        let size = size.swizzle(&picked);
        match operation.control {
            Control::ResourceInfo(InfoReturn::Float) => Ok(size.convert(Scalar::Float)),
            Control::ResourceInfo(InfoReturn::Uint) => Ok(size),
            _ => Err(unsupported("reciprocal texture size")),
        }
    }

    fn structured(&mut self, operation: &Operation, lanes: &[u8]) -> Result<Expr> {
        let resource = operand(operation, 2)?;
        let slot = register_number(resource)?;
        let mut known = self.buffer_slots.iter().enumerate();
        let (buffer, stride) = known
            .find(|(_, (register, _))| *register == slot)
            .map(|(index, (_, stride))| (index, *stride))
            .ok_or_else(|| Error::Malformed(format!("t{slot} is not a structured buffer")))?;
        let element = self.argument(operation, 0, &[0], Scalar::Int)?;
        let start = Expr::binary(Binary::Multiply, element, Expr::int((stride / 4) as i32));
        let offset = self.argument(operation, 1, &[0], Scalar::Int)?;
        let mut parts = Vec::new();
        for lane in lanes {
            let word = i32::from(flow::lane(resource, *lane));
            let index = match &offset.kind {
                ExprKind::Literal(bits) => {
                    let offset = bits.first().copied().unwrap_or(0) / 4;
                    add_constant(start.clone(), offset as i32 + word)
                }
                _ => {
                    let offset = Expr::binary(Binary::ShiftRight, offset.clone(), Expr::int(2));
                    let offset = add_constant(offset, word);
                    Expr::binary(Binary::Add, start.clone(), offset)
                }
            };
            let place = Place::Word {
                buffer,
                index: Box::new(index),
            };
            parts.push(Expr::read(place, Type::new(Scalar::Uint, 1)));
        }
        Ok(Expr::vector(parts))
    }
}

// Helpers

/// Recognize a scalar add or multiply-add with a negative bias feeding
/// log directly. Leave clamped, absolute and unrelated inputs alone.
fn negative_bias(previous: Option<&Statement>, input: &Expr) -> bool {
    let ExprKind::Swizzle(base, lanes) = &input.kind else {
        return false;
    };
    let ExprKind::Read(Place::Temp {
        register,
        int: false,
    }) = &base.kind
    else {
        return false;
    };
    let Some(Statement::Assign {
        place: Place::Temp {
            register: written,
            int: false,
        },
        components,
        value,
    }) = previous
    else {
        return false;
    };
    if register != written || lanes.len() != 1 || lanes != components {
        return false;
    }
    let negative = |expr: &Expr| matches!(&expr.kind, ExprKind::Literal(words) if matches!(words.as_slice(), [bits] if f32::from_bits(*bits) < 0.0));
    matches!(&value.kind, ExprKind::Binary(Binary::Add, a, b) if negative(a) || negative(b))
}

fn compare(comparison: Comparison, a: Expr, b: Expr) -> Expr {
    let kind = ExprKind::Compare(comparison, Box::new(a), Box::new(b));
    Expr::new(Scalar::Int, 1, kind)
}

fn literal(bits: Vec<u32>) -> Expr {
    Expr::new(Scalar::Float, bits.len(), ExprKind::Literal(bits))
}

fn add_constant(value: Expr, constant: i32) -> Expr {
    match constant {
        0 => value,
        _ => Expr::binary(Binary::Add, value, Expr::int(constant)),
    }
}

/// Joins parts that may differ in type.
fn join(parts: impl Iterator<Item = Expr>) -> Expr {
    let parts: Vec<_> = parts.collect();
    let first = parts.first().map(|part| part.ty.scalar);
    let same = parts.iter().all(|part| Some(part.ty.scalar) == first);
    if same {
        return Expr::vector(parts);
    }
    // Integers hold any bits.
    Expr::vector(
        parts
            .into_iter()
            .map(|part| part.bits(Scalar::Int))
            .collect(),
    )
}

/// Splits components into runs with the same key.
fn runs(components: &[u8], key: impl Fn(u8) -> bool) -> Vec<(bool, Vec<u8>)> {
    let mut found: Vec<(bool, Vec<u8>)> = Vec::new();
    for component in components {
        let key = key(*component);
        match found.last_mut() {
            Some((last, list)) if *last == key => list.push(*component),
            _ => found.push((key, vec![*component])),
        }
    }
    found
}

/// From a value with one component for each of `lanes`, takes those in
/// `wanted`.
fn pick(value: &Expr, lanes: &[u8], wanted: &[u8]) -> Expr {
    let positions: Vec<u8> = wanted
        .iter()
        .filter_map(|lane| lanes.iter().position(|known| known == lane))
        .map(|position| position as u8)
        .collect();
    value.clone().swizzle(&positions)
}

fn find_slot(slots: &[Slot], register: u32, component: u8) -> Option<(usize, &Slot)> {
    slots.iter().enumerate().find(|(_, slot)| {
        let range = slot.first..slot.first + slot.width;
        slot.register == register && range.contains(&component)
    })
}

fn slot(element: &SignatureElement, place: Place, scalar: Scalar) -> Result<Slot> {
    let register = element
        .register
        .ok_or_else(|| unsupported(format!("{} without a register", element.name)))?;
    let (first, width) = extent(element)?;
    let width = match place {
        Place::Position | Place::FragCoord => 4,
        _ => width,
    };
    Ok(Slot {
        register,
        first,
        width,
        place,
        ty: Type::new(scalar, width),
    })
}

/// The first component of an element, and how many it has.
fn extent(element: &SignatureElement) -> Result<(u8, u8)> {
    let mut components = element.mask.components().map(flow::number);
    let first = components
        .next()
        .ok_or_else(|| Error::Malformed("empty signature element".into()))?;
    let last = components.last().unwrap_or(first);
    Ok((first, last - first + 1))
}

fn varying(element: &SignatureElement, flat: bool, centroid: bool) -> Result<Varying> {
    identifier(&element.name)?;
    let (_, width) = extent(element)?;
    Ok(Varying {
        name: element.name.to_ascii_uppercase(),
        index: element.index,
        ty: Type::new(scalar(element.component)?, width),
        flat,
        centroid,
    })
}

fn scalar(component: ComponentType) -> Result<Scalar> {
    match component {
        ComponentType::Float => Ok(Scalar::Float),
        ComponentType::Int => Ok(Scalar::Int),
        ComponentType::Uint => Ok(Scalar::Uint),
        ComponentType::Unknown => Err(unsupported("signature element of unknown type")),
    }
}

/// Names go into the source as they are, so nothing else may pass.
fn identifier(name: &str) -> Result<()> {
    let valid = name
        .chars()
        .all(|character| character.is_ascii_alphanumeric() || character == '_');
    let starts = name.starts_with(|first: char| first.is_ascii_alphabetic() || first == '_');
    if valid && starts && !name.starts_with("gl_") && !name.starts_with("bf_") {
        return Ok(());
    }
    Err(unsupported(format!("the shader name {name:?}")))
}

fn register_number(operand: &Operand) -> Result<u32> {
    operand
        .register()
        .and_then(|(_, number)| number)
        .ok_or_else(|| unsupported("computed resource register"))
}

fn operand(operation: &Operation, source: usize) -> Result<&Operand> {
    operation
        .operands
        .get(operation.opcode.destinations() + source)
        .ok_or_else(|| Error::Malformed(format!("missing operand of {}", operation.opcode)))
}

fn destination(operation: &Operation, number: usize) -> Result<&Operand> {
    operation
        .operands
        .get(number)
        .ok_or_else(|| Error::Malformed(format!("missing operand of {}", operation.opcode)))
}

fn is_null(operand: &Operand) -> bool {
    matches!(operand.register(), Some((RegisterFile::Null, _)))
}

fn unsupported(what: impl std::fmt::Display) -> Error {
    Error::Unsupported(what.to_string())
}
