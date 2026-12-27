//! Passes with a geometry shader, which has no counterpart in the vertex stage.

use super::{
    Declaration, Error, Expr, Index, Instruction, Lower, Module, Opcode, Operation, Place, Program,
    RegisterFile, Result, Scalar, SignatureElement, Stage, StageInput, SystemName, Type,
    check_domain, check_patches, decode, storage, unsupported,
};
use crate::{
    ir::{Layout, Primitive, Spacing, Topology},
    sm5::{InputPrimitive, OutputTopology, TessPartitioning},
};

/// The programs of a pass up to its pixel program.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Pipeline {
    pub vertex: Module,
    /// The hull and domain programs.
    pub patch: Option<(Module, Module)>,
    pub geometry: Module,
}

/// How often a phase can run. Nothing needs more than one run for each factor.
const MAX_INSTANCES: u32 = 16;
/// Rows of values for a whole patch in Direct3D.
const MAX_PATCH_ROWS: u32 = 32;

/// Translates a vertex program and those that follow it. `patch` has the hull
/// and domain programs.
///
/// Only the geometry program has a [`Place::Position`]. The others pass their
/// position on as a value named `SV_POSITION`.
pub fn lower_pipeline(
    vertex: &StageInput,
    patch: Option<(&StageInput, &StageInput)>,
    geometry: &StageInput,
) -> Result<Pipeline> {
    let vertex = lower_stage(vertex, Stage::Vertex)?;
    let patch = match patch {
        Some((hull, domain)) => {
            let (hull, spacing) = lower_hull(hull)?;
            let mut domain = lower_stage(domain, Stage::Domain)?;
            domain.layout = Layout::Domain { spacing };
            Some((hull, domain))
        }
        None => None,
    };
    let geometry = lower_stage(geometry, Stage::Geometry)?;
    let mut pipeline = Pipeline {
        vertex,
        patch,
        geometry,
    };
    // Positions go from one stage to the next, so all have to agree.
    let uses_clip_space = pipeline.modules().any(|module| module.uses_clip_space);
    for module in pipeline.modules() {
        module.uses_clip_space = uses_clip_space;
    }
    Ok(pipeline)
}

impl Pipeline {
    /// Every program, in the order they run.
    pub fn modules(&mut self) -> impl Iterator<Item = &mut Module> {
        let patch = self.patch.iter_mut();
        std::iter::once(&mut self.vertex)
            .chain(patch.flat_map(|(hull, domain)| [hull, domain]))
            .chain(std::iter::once(&mut self.geometry))
    }
}

fn lower_stage(input: &StageInput, stage: Stage) -> Result<Module> {
    let (program, inputs, outputs) = decode(input)?;
    if program.stage != stage {
        return Err(Error::Malformed(format!(
            "a {} program in place of {stage}",
            program.stage
        )));
    }
    let mut module = Module::new(stage);
    match stage {
        Stage::Geometry => module.layout = geometry_layout(&program)?,
        Stage::Domain => check_domain(&program)?,
        _ => {}
    }
    let passes_position = stage != Stage::Geometry;
    let mut lower = Lower::new(&program, input, module, passes_position)?;
    lower.signature_inputs(&inputs)?;
    lower.signature_outputs(&outputs)?;
    lower.instructions()?;
    Ok(lower.module)
}

fn geometry_layout(program: &Program) -> Result<Layout> {
    let (mut input, mut output, mut max_vertices, mut instances) = (None, None, None, None);
    let duplicate = || Error::Malformed("duplicate geometry declaration".into());
    for instruction in &program.instructions {
        let Instruction::Declaration(declaration) = instruction else {
            continue;
        };
        match declaration {
            Declaration::GsInputPrimitive(primitive) => {
                input = Some(match primitive {
                    InputPrimitive::Point => Primitive::Point,
                    InputPrimitive::Line => Primitive::Line,
                    InputPrimitive::Triangle => Primitive::Triangle,
                    InputPrimitive::LineAdjacency => Primitive::LineAdjacency,
                    InputPrimitive::TriangleAdjacency => Primitive::TriangleAdjacency,
                    InputPrimitive::Patch(_) => {
                        return Err(unsupported("a geometry shader that reads patches"));
                    }
                });
            }
            Declaration::GsOutputTopology(topology) => {
                output = Some(match topology {
                    OutputTopology::PointList => Topology::Points,
                    OutputTopology::LineStrip => Topology::LineStrip,
                    OutputTopology::TriangleStrip => Topology::TriangleStrip,
                    other => {
                        return Err(unsupported(format!("{other} geometry shader output")));
                    }
                });
            }
            Declaration::GsMaxOutputVertices(count) => {
                if max_vertices.replace(*count).is_some() {
                    return Err(duplicate());
                }
            }
            Declaration::GsInstances(count) if instances.replace(*count).is_some() => {
                return Err(duplicate());
            }
            _ => {}
        }
    }
    let missing = || Error::Malformed("a geometry shader without its primitives".into());
    let input = input.ok_or_else(missing)?;
    super::geometry::check_stream(program, input)?;
    let invocations = instances.unwrap_or(1);
    // Stereo needs two invocations for each of the authored ones.
    if !(1..=16).contains(&invocations) {
        return Err(unsupported("geometry shader invocation count"));
    }
    Ok(Layout::Geometry {
        input,
        invocations,
        output: output.ok_or_else(missing)?,
        max_vertices: max_vertices.ok_or_else(missing)?,
    })
}

// Hull programs. After the declarations come phases, which are programs of
// their own. Without one for control points, those pass through unchanged.

pub(super) fn lower_hull(input: &StageInput) -> Result<(Module, Spacing)> {
    let (program, inputs, outputs) = decode(input)?;
    check_patches(&program)?;
    let same = |(a, b): (&SignatureElement, &SignatureElement)| {
        a.name.eq_ignore_ascii_case(&b.name)
            && (a.index, a.system, a.component) == (b.index, b.system, b.component)
            && (a.register, a.mask) == (b.register, b.mask)
    };
    if inputs.len() != outputs.len() || !inputs.iter().zip(&outputs).all(same) {
        return Err(unsupported("a hull program that changes control points"));
    }
    let spacing = spacing(&program)?;
    let (shared, phases) = phases(&program)?;
    let mut module = Module::new(Stage::Hull);
    module.layout = Layout::Hull {
        factors: factors(&program)?,
    };
    let mut lower = Lower::new(&shared, input, module, true)?;
    lower.signature_inputs(&inputs)?;
    lower.module.outputs.clone_from(&lower.module.inputs);
    lower.instructions()?;
    for phase in &phases {
        for instance in 0..instances(phase)? {
            lower.program = phase;
            lower.phase_instance = Some(instance);
            lower.storage = storage(phase, input, true)?;
            lower.module.uses_clip_space |= lower.storage.uses_clip_space;
            lower.instructions()?;
        }
    }
    Ok((lower.module, spacing))
}

fn spacing(hull: &Program) -> Result<Spacing> {
    let partitioning = hull.instructions.iter().find_map(|item| match item {
        Instruction::Declaration(Declaration::TessPartitioning(kind)) => Some(*kind),
        _ => None,
    });
    match partitioning {
        Some(TessPartitioning::Integer) => Ok(Spacing::Equal),
        Some(TessPartitioning::FractionalOdd) => Ok(Spacing::FractionalOdd),
        Some(TessPartitioning::FractionalEven) => Ok(Spacing::FractionalEven),
        Some(other) => Err(unsupported(other)),
        None => Err(Error::Malformed("a hull program without a spacing".into())),
    }
}

/// Where the factors of the three edges and the inside are.
fn factors(hull: &Program) -> Result<[(u32, u8); 4]> {
    let mut found = [None; 4];
    for instruction in &hull.instructions {
        let Instruction::Declaration(Declaration::Output { register, system }) = instruction else {
            continue;
        };
        let [u, v, w, inside] = &mut found;
        let factor = match system.as_ref().map(|system| system.name) {
            Some(SystemName::FinalTriUeq0EdgeTessFactor) => u,
            Some(SystemName::FinalTriVeq0EdgeTessFactor) => v,
            Some(SystemName::FinalTriWeq0EdgeTessFactor) => w,
            Some(SystemName::FinalTriInsideTessFactor) => inside,
            _ => return Err(unsupported("hull patch data")),
        };
        let row = super::register_number(register)?;
        let component = super::flow::written(register).first().copied();
        if row >= MAX_PATCH_ROWS {
            return Err(Error::Malformed(format!("o{row} in a hull program")));
        }
        *factor = component.map(|component| (row, component));
    }
    match found {
        [Some(u), Some(v), Some(w), Some(inside)] => Ok([u, v, w, inside]),
        _ => Err(unsupported(
            "a hull program without all tessellation factors",
        )),
    }
}

/// Splits a hull program into what its phases share, and the phases.
fn phases(hull: &Program) -> Result<(Program, Vec<Program>)> {
    let empty = || Program {
        instructions: Vec::new(),
        ..*hull
    };
    let mut shared = empty();
    let mut phases: Vec<Program> = Vec::new();
    for instruction in &hull.instructions {
        if let Instruction::Operation(operation) = instruction {
            match operation.opcode {
                Opcode::HsDecls => continue,
                Opcode::HsControlPointPhase => {
                    return Err(unsupported("a hull program that changes control points"));
                }
                Opcode::HsForkPhase | Opcode::HsJoinPhase => {
                    phases.push(empty());
                    continue;
                }
                _ => {}
            }
        }
        let phase = phases.last_mut().unwrap_or(&mut shared);
        phase.instructions.push(instruction.clone());
    }
    for phase in &mut phases {
        let returns = |item: &Instruction| {
            matches!(item, Instruction::Operation(operation)
                if matches!(operation.opcode, Opcode::Ret | Opcode::Retc))
        };
        if phase.instructions.last().is_some_and(returns) {
            phase.instructions.pop();
        }
        // The next phase runs all the same, so this one cannot just return.
        if phase.instructions.iter().any(returns) {
            return Err(unsupported("a hull phase that returns early"));
        }
    }
    Ok((shared, phases))
}

fn instances(phase: &Program) -> Result<u32> {
    let declared = phase.instructions.iter().find_map(|item| match item {
        Instruction::Declaration(
            Declaration::HsForkInstances(count) | Declaration::HsJoinInstances(count),
        ) => Some(*count),
        _ => None,
    });
    let count = declared.unwrap_or(1);
    if count > MAX_INSTANCES {
        return Err(unsupported("a hull phase with many instances"));
    }
    Ok(count)
}

impl Lower<'_> {
    /// Whether a declaration only says what [`Layout`] holds, or repeats what
    /// other declarations say.
    pub(super) fn is_layout(&self, declaration: &Declaration) -> Result<bool> {
        use Declaration as D;
        Ok(match self.program.stage {
            Stage::Geometry => match declaration {
                D::Stream(register) => {
                    if super::register_number(register)? != 0 {
                        return Err(unsupported("several output streams"));
                    }
                    true
                }
                D::GsInstances(_)
                | D::GsInputPrimitive(_)
                | D::GsOutputTopology(_)
                | D::GsMaxOutputVertices(_) => true,
                D::IndexRange { .. } => true,
                _ => false,
            },
            Stage::Hull | Stage::Domain => matches!(
                declaration,
                D::InputControlPoints(3)
                    | D::OutputControlPoints(3)
                    | D::TessDomain(_)
                    | D::TessPartitioning(_)
                    | D::TessOutput(_)
                    | D::HsForkInstances(_)
                    | D::HsJoinInstances(_)
                    | D::IndexRange { .. }
            ),
            _ => false,
        })
    }

    /// Reads what only the stages between the vertex and pixel ones can.
    pub(super) fn stage_components(
        &mut self,
        file: RegisterFile,
        indices: &[Index],
        components: &[u8],
    ) -> Result<Expr> {
        use RegisterFile as R;
        let refused = || unsupported(format!("reading {file} operands"));
        match (self.program.stage, file, indices) {
            (Stage::Geometry, R::Input, [vertex, Index::Immediate(register)])
            | (
                Stage::Hull | Stage::Domain,
                R::InputControlPoint,
                [vertex, Index::Immediate(register)],
            )
            // They are the same, as nothing changes them.
            | (Stage::Hull, R::OutputControlPoint, [vertex, Index::Immediate(register)]) => {
                if let Index::Immediate(n) = vertex {
                    let count = match self.module.layout {
                        Layout::Geometry { input, .. } => super::geometry::corners(input),
                        _ => 3,
                    };
                    if *n >= count {
                        return Err(Error::Malformed("input vertex outside primitive".into()));
                    }
                }
                let vertex = self.index_value(vertex)?;
                self.input_components(*register, components, Some(&vertex))
            }
            (Stage::Geometry, R::InputPrimitiveId | R::GsInstanceId, []) => {
                let place = match file {
                    R::GsInstanceId => Place::GsInstanceId,
                    _ => Place::PrimitiveId,
                };
                let id = Expr::read(place, Type::new(Scalar::Int, 1));
                Ok(id.splat(components.len()))
            }
            (Stage::Domain, R::InputDomainPoint, []) if components.iter().all(|c| *c < 3) => {
                let point = Expr::read(Place::DomainPoint, Type::new(Scalar::Float, 3));
                Ok(point.swizzle(components))
            }
            (Stage::Hull, R::ForkInstanceId | R::JoinInstanceId, []) => {
                let instance = self.phase_instance.ok_or_else(refused)?;
                Ok(Expr::int(instance as i32).splat(components.len()))
            }
            (Stage::Hull, R::InputPatchConstant, [row]) => {
                let place = self.patch_row(row)?;
                Ok(Expr::read(place, Type::new(Scalar::Float, 4)).swizzle(components))
            }
            _ => Err(refused()),
        }
    }

    /// A row of the values for a whole patch, which are all factors.
    pub(super) fn patch_row(&mut self, row: &Index) -> Result<Place> {
        if let (Index::Immediate(row), Layout::Hull { factors }) = (row, self.module.layout)
            && !factors.iter().any(|(known, _)| known == row)
        {
            return Err(Error::Malformed(format!("o{row} is not an output")));
        }
        Ok(Place::Patch(Box::new(self.index_value(row)?)))
    }

    pub(super) fn emit(&mut self, operation: &Operation) -> Result<()> {
        use Opcode as O;
        if self.program.stage != Stage::Geometry {
            let (opcode, stage) = (operation.opcode, self.program.stage);
            return Err(Error::Malformed(format!("{opcode} in a {stage} program")));
        }
        if let Some(stream) = operation.operands.first()
            && super::register_number(stream)? != 0
        {
            return Err(unsupported("several output streams"));
        }
        let opcode = operation.opcode;
        if !matches!(opcode, O::Cut | O::CutStream) {
            self.push(super::Statement::Emit);
        }
        if !matches!(opcode, O::Emit | O::EmitStream) {
            self.push(super::Statement::EndPrimitive);
        }
        Ok(())
    }
}
