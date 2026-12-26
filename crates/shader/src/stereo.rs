//! Rewrites D3D11 programs for single-pass instanced (SPI) stereo.
//!
//! In SPI every draw has twice the instances. The low bit of the instance id is
//! the eye, and the last stage before the rasteriser writes it as the slice to
//! draw into. The result matches what Unity compiles for `STEREO_INSTANCING_ON`.

use bundle_fairy_core::{Error, Result};

mod single_pass;
pub use single_pass::{SinglePassInput, SinglePassOutput, single_pass};

use crate::{
    dxbc::{
        self, Chunk, ComponentType, Signature, SignatureElement, SignatureLayout, SignatureSemantic,
    },
    sm5::{
        Component, ComponentMask, Components, Declaration, Dimension, Index, Instruction,
        Interpolation, MinPrecision, Opcode, Operand, OperandKind, Operation, Program,
        RegisterFile, Stage, System, SystemName, SystemValue,
    },
};

/// Rows in Unity's `UnityStereoGlobals` buffer.
pub const GLOBALS_ROWS: u32 = 68;
/// First row of `unity_StereoScaleOffset`, which maps an eye's UVs into a
/// double-wide target. With one slice for each eye it is the identity.
const SCALE_OFFSET_ROW: u32 = 66;
const IDENTITY_SCALE_OFFSET: [f32; 4] = [1.0, 1.0, 0.0, 0.0];

/// Maximum number of temporary registers allowed in SM4/SM5 bytecode.
const MAX_TEMPS: u32 = 4096;
/// Set in `SFI0` by shaders that choose a slice outside a geometry shader.
const ARRAY_INDEX_FROM_ANY_STAGE: u64 = 0x2000;
/// Carries the eye between tessellation stages.
const EYE_SEMANTIC: &str = "STEREOEYE";

/// What the pass needs to know about one program. Registers come from Unity's
/// metadata, because the bytecode has no names.
#[derive(Debug, Clone, Default)]
pub struct StereoInput {
    /// Interstage register for the eye. It must be free in every stage of the
    /// pass; see [`highest_varying`].
    pub eye_register: u32,
    /// True if the pass has hull and domain stages.
    pub tessellated: bool,
    /// The slot of `UnityStereoEyeIndex`. Its slot is removed, and higher
    /// slots move down by one.
    pub eye_buffer: Option<u32>,
    /// The slot of `UnityStereoGlobals`, if the program has it already.
    pub globals: Option<u32>,
    /// Single-eye camera values to read from `UnityStereoGlobals` instead.
    pub camera: Vec<CameraValue>,
    /// `t#` registers whose texture has a slice for each eye in SPI.
    pub screen_textures: Vec<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CameraValue {
    pub slot: u32,
    pub row: u32,
    pub source: StereoSource,
}

/// Where a camera value lives in stereo. Rows are in `UnityStereoGlobals`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StereoSource {
    EyeIndex,
    /// The first of two consecutive 4x4 matrices.
    Matrix(u32),
    /// The first of two consecutive vectors.
    Vector(u32),
}

impl StereoSource {
    fn rows(self) -> u32 {
        match self {
            Self::Matrix(_) => 4,
            Self::EyeIndex | Self::Vector(_) => 1,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StereoOutput {
    pub container: Vec<u8>,
    /// The slot given to `UnityStereoGlobals`, if it had to be added.
    pub added_globals: Option<u32>,
}

/// The highest register that a program shares with another stage.
pub fn highest_varying(container: &[u8]) -> Result<Option<u32>> {
    let chunks = dxbc::chunks(container)?;
    let stage = decode_program(&chunks)?.stage;
    let mut highest = None;
    for chunk in chunks {
        let relevant = match SignatureDirection::of(chunk.tag) {
            Some(SignatureDirection::Input) => stage != Stage::Vertex,
            Some(SignatureDirection::Output) => stage != Stage::Pixel,
            None => false,
        };
        if relevant {
            let signature = Signature::decode(chunk.tag, chunk.data)?;
            let registers = signature.elements.iter().filter_map(|item| item.register);
            highest = highest.max(registers.max());
        }
    }
    Ok(highest)
}

/// Rewrites one program. It comes back unchanged if stereo does not affect it.
pub fn instance(container: &[u8], input: &StereoInput) -> Result<StereoOutput> {
    let chunks = dxbc::chunks(container)?;
    let mut program = decode_program(&chunks)?;
    if matches!(program.stage, Stage::Geometry | Stage::Compute) {
        return Err(unsupported(format!(
            "stereo for {} programs",
            program.stage
        )));
    }
    let limit = if program.major >= 5 { 32 } else { 16 };
    if input.eye_register >= limit {
        return Err(unsupported("no free register to pass the eye"));
    }

    let mut signatures = Vec::new();
    for chunk in &chunks {
        if let Some(direction) = SignatureDirection::of(chunk.tag) {
            let signature = Signature::decode(chunk.tag, chunk.data)?;
            signatures.push((chunk.tag, direction, signature));
        }
    }
    let mut pass = Pass {
        input,
        stage: program.stage,
        vertex_input: None,
        control_points: control_points(&program),
        added_globals: None,
        next_slot: next_slot(&program),
        reads_eye: false,
    };
    if pass.stage == Stage::Vertex {
        pass.vertex_input = Some(instance_input(&mut signatures)?);
    }
    let changed = pass.program(&mut program)?;
    if !changed {
        return Ok(StereoOutput {
            container: container.to_vec(),
            added_globals: None,
        });
    }
    pass.signatures(&mut signatures)?;

    let features = if pass.selects_slice() {
        FeatureEdit::SetArrayIndex
    } else {
        FeatureEdit::Keep
    };
    Ok(StereoOutput {
        container: rebuild_container(&chunks, &program, &signatures, features)?,
        added_globals: pass.added_globals,
    })
}

pub(crate) enum FeatureEdit {
    /// Set `ARRAY_INDEX_FROM_ANY_STAGE`, creating `SFI0` if absent.
    SetArrayIndex,
    /// Clear `ARRAY_INDEX_FROM_ANY_STAGE`, dropping `SFI0` if it becomes empty.
    ClearArrayIndex,
    /// Leave `SFI0` unchanged.
    Keep,
}

pub(crate) fn rebuild_container(
    chunks: &[Chunk],
    program: &Program,
    signatures: &Signatures,
    features: FeatureEdit,
) -> Result<Vec<u8>> {
    let mut rebuilt = Vec::new();
    let mut has_features = false;
    for chunk in chunks {
        let data = if matches!(&chunk.tag, b"SHDR" | b"SHEX") {
            program.encode()?
        } else if let Some((_, _, signature)) = signatures.iter().find(|item| item.0 == chunk.tag) {
            signature.encode()?
        } else if &chunk.tag == b"SFI0" && !matches!(features, FeatureEdit::Keep) {
            has_features = true;
            let flags = chunk
                .data
                .first_chunk()
                .ok_or_else(|| Error::Malformed("short shader feature flags".into()))?;
            let flags = match features {
                FeatureEdit::SetArrayIndex => {
                    u64::from_le_bytes(*flags) | ARRAY_INDEX_FROM_ANY_STAGE
                }
                FeatureEdit::ClearArrayIndex => {
                    u64::from_le_bytes(*flags) & !ARRAY_INDEX_FROM_ANY_STAGE
                }
                FeatureEdit::Keep => u64::from_le_bytes(*flags),
            };
            if matches!(features, FeatureEdit::ClearArrayIndex)
                && flags == 0
                && chunk.data.len() == 8
            {
                continue;
            }
            let mut bytes = chunk.data.to_vec();
            if let Some(head) = bytes.first_chunk_mut() {
                *head = flags.to_le_bytes();
            }
            bytes
        } else if matches!(&chunk.tag, b"RDEF" | b"STAT" | b"SDBG") {
            // Optional, and no longer true of this program.
            continue;
        } else {
            chunk.data.to_vec()
        };
        rebuilt.push((chunk.tag, data));
    }
    if matches!(features, FeatureEdit::SetArrayIndex) && !has_features {
        rebuilt.push((*b"SFI0", ARRAY_INDEX_FROM_ANY_STAGE.to_le_bytes().to_vec()));
    }
    let rebuilt: Vec<Chunk> = rebuilt
        .iter()
        .map(|(tag, data)| Chunk { tag: *tag, data })
        .collect();
    dxbc::build(&rebuilt)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SignatureDirection {
    Input,
    Output,
}

impl SignatureDirection {
    /// `None` for patch constants, which never carry the eye.
    fn of(tag: [u8; 4]) -> Option<Self> {
        SignatureLayout::from_tag(tag)?;
        match tag.first() {
            Some(b'I') => Some(Self::Input),
            Some(b'O') => Some(Self::Output),
            _ => None,
        }
    }
}

pub(crate) type Signatures = Vec<([u8; 4], SignatureDirection, Signature)>;

struct Pass<'a> {
    input: &'a StereoInput,
    stage: Stage,
    /// The register holding the instance id, in vertex shaders.
    vertex_input: Option<InstanceInput>,
    /// Points in the input patch, for hull and domain shaders.
    control_points: u32,
    added_globals: Option<u32>,
    next_slot: u32,
    reads_eye: bool,
}

#[derive(Debug, Clone, Copy)]
struct InstanceInput {
    register: u32,
    /// True if the original program reads it too.
    declared: bool,
}

/// What one body of code needs worked out before it runs.
#[derive(Default)]
struct Needs {
    eye: bool,
    matrix_row: bool,
    instance: bool,
    eye_float: bool,
    changed: bool,
}

// Components of the temporary that `Needs` describes.
const EYE: Component = Component::X;
const MATRIX_ROW: Component = Component::Y;
const INSTANCE: Component = Component::Z;
const EYE_FLOAT: Component = Component::W;

impl Pass<'_> {
    fn selects_slice(&self) -> bool {
        match self.stage {
            Stage::Vertex => !self.input.tessellated,
            Stage::Domain => true,
            _ => false,
        }
    }

    /// Returns false if nothing had to change.
    fn program(&mut self, program: &mut Program) -> Result<bool> {
        let mut changed = self.declarations(program)?;
        // Hull shaders hold several phases, each with its own temporaries.
        let mut bodies: Vec<Vec<Instruction>> = vec![Vec::new()];
        for instruction in program.instructions.drain(..) {
            if let Instruction::Operation(operation) = &instruction {
                match operation.opcode {
                    Opcode::HsControlPointPhase => {
                        return Err(unsupported("stereo for a hull control point phase"));
                    }
                    Opcode::HsForkPhase | Opcode::HsJoinPhase => bodies.push(Vec::new()),
                    _ => {}
                }
            }
            if let Some(body) = bodies.last_mut() {
                body.push(instruction);
            }
        }
        for body in &mut bodies {
            changed |= self.body(body)?;
        }
        program.instructions = bodies.into_iter().flatten().collect();
        if let Some(slot) = self.added_globals {
            let declaration = Declaration::ConstantBuffer {
                register: register(
                    RegisterFile::ConstantBuffer,
                    vec![Index::Immediate(slot), Index::Immediate(GLOBALS_ROWS)],
                    Components::Swizzle(Component::ALL),
                ),
                dynamic: true,
            };
            let at = program
                .instructions
                .iter()
                .rposition(|item| {
                    matches!(
                        item,
                        Instruction::Declaration(Declaration::ConstantBuffer { .. })
                    )
                })
                .map_or(0, |index| index + 1);
            program
                .instructions
                .insert(at, Instruction::Declaration(declaration));
        }
        // Hull shaders always pass the eye on, through their signatures.
        Ok(changed || self.stage == Stage::Hull)
    }

    /// Applies slot and texture changes to declarations.
    fn declarations(&mut self, program: &mut Program) -> Result<bool> {
        let mut changed = false;
        let eye_buffer = self.input.eye_buffer;
        let mut error = None;
        program.instructions.retain_mut(|instruction| {
            let Instruction::Declaration(declaration) = instruction else {
                return true;
            };
            match declaration {
                Declaration::ConstantBuffer { register, .. } => {
                    let slot = register.register().and_then(|(_, slot)| slot);
                    if eye_buffer.is_some() && slot == eye_buffer {
                        changed = true;
                        return false;
                    }
                    changed |= self.renumber(register);
                }
                Declaration::Resource {
                    dimension,
                    register,
                    ..
                } => {
                    let slot = register.register().and_then(|(_, slot)| slot);
                    if slot.is_some_and(|slot| self.input.screen_textures.contains(&slot)) {
                        if *dimension != Dimension::Texture2d {
                            error = Some(unsupported(format!("{dimension} screen texture")));
                        }
                        *dimension = Dimension::Texture2dArray;
                        changed = true;
                    }
                }
                Declaration::Output {
                    system:
                        Some(SystemValue {
                            name: SystemName::RenderTargetArrayIndex,
                            ..
                        }),
                    ..
                }
                | Declaration::Input {
                    system:
                        Some(SystemValue {
                            name: SystemName::RenderTargetArrayIndex,
                            ..
                        }),
                    ..
                } => error = Some(unsupported("shader already uses render target slices")),
                _ => {}
            }
            true
        });
        error.map_or(Ok(changed), Err)
    }

    /// Closes the gap left by the eye buffer.
    fn renumber(&self, operand: &mut Operand) -> bool {
        let OperandKind::Register { file, indices } = &mut operand.kind else {
            return false;
        };
        if let (RegisterFile::ConstantBuffer, Some(Index::Immediate(slot)), Some(removed)) =
            (*file, indices.first_mut(), self.input.eye_buffer)
            && *slot > removed
        {
            *slot -= 1;
            return true;
        }
        false
    }

    fn body(&mut self, body: &mut Vec<Instruction>) -> Result<bool> {
        let temp = body
            .iter()
            .find_map(|item| match item {
                Instruction::Declaration(Declaration::Temps(count)) => Some(*count),
                _ => None,
            })
            .unwrap_or(0);
        let coordinates = temp
            .checked_add(1)
            .filter(|count| *count <= MAX_TEMPS)
            .ok_or_else(|| unsupported("no free temporary register for stereo"))?;
        let mut needs = Needs::default();
        let mut code = Vec::new();
        for mut instruction in body.drain(..) {
            if let Instruction::Operation(operation) = &mut instruction {
                for operand in &mut operation.operands {
                    self.operand(operand, temp, &mut needs)?;
                }
                if let Some(moves) = self.sample(operation, temp, coordinates, &mut needs)? {
                    code.extend(moves.map(Instruction::Operation));
                }
            }
            code.push(instruction);
        }
        let writes_eye = matches!(self.stage, Stage::Vertex | Stage::Domain);
        needs.eye |= writes_eye || needs.matrix_row || needs.eye_float;
        *body = code;
        if !needs.eye && !needs.instance {
            return Ok(needs.changed);
        }
        self.reads_eye |= needs.eye;
        self.prologue(body, temp, &needs)?;
        Ok(true)
    }

    /// Declares what the body needs and computes it before the first operation.
    fn prologue(&self, body: &mut Vec<Instruction>, temp: u32, needs: &Needs) -> Result<()> {
        let eye = self.input.eye_register;
        let mut declarations = Vec::new();
        let source = match (self.stage, self.vertex_input) {
            (Stage::Vertex, Some(instance)) => {
                if !instance.declared {
                    declarations.push(Declaration::Input {
                        interpolation: None,
                        register: write(RegisterFile::Input, instance.register, Component::X),
                        system: Some(SystemValue {
                            system: System::Generated,
                            name: SystemName::InstanceId,
                        }),
                    });
                }
                vec![Index::Immediate(instance.register)]
            }
            (Stage::Pixel, _) => {
                declarations.push(Declaration::Input {
                    interpolation: Some(Interpolation::Constant),
                    register: write(RegisterFile::Input, eye, Component::X),
                    system: Some(SystemValue {
                        system: System::Interpreted,
                        name: SystemName::RenderTargetArrayIndex,
                    }),
                });
                vec![Index::Immediate(eye)]
            }
            _ => {
                declarations.push(Declaration::Input {
                    interpolation: None,
                    register: register(
                        RegisterFile::InputControlPoint,
                        vec![Index::Immediate(self.control_points), Index::Immediate(eye)],
                        Components::Mask(mask(Component::X)),
                    ),
                    system: None,
                });
                vec![Index::Immediate(0), Index::Immediate(eye)]
            }
        };
        let file = match self.stage {
            Stage::Vertex | Stage::Pixel => RegisterFile::Input,
            _ => RegisterFile::InputControlPoint,
        };
        let source = register(file, source, Components::Select(Component::X));
        let mut code = Vec::new();
        let mut set = |opcode, component, mut sources: Vec<Operand>| {
            sources.insert(0, write(RegisterFile::Temp, temp, component));
            code.push(Operation::new(opcode, sources));
        };
        let temp_read = |component| read(RegisterFile::Temp, temp, component);
        if self.stage == Stage::Vertex {
            set(Opcode::And, EYE, vec![source.clone(), scalar(1)]);
            if needs.instance {
                set(Opcode::Ushr, INSTANCE, vec![source, scalar(1)]);
            }
        } else {
            set(Opcode::Mov, EYE, vec![source]);
        }
        if needs.matrix_row {
            set(Opcode::Ishl, MATRIX_ROW, vec![temp_read(EYE), scalar(2)]);
        }
        if needs.eye_float {
            set(Opcode::Utof, EYE_FLOAT, vec![temp_read(EYE)]);
        }
        if matches!(self.stage, Stage::Vertex | Stage::Domain) {
            declarations.push(Declaration::Output {
                register: write(RegisterFile::Output, eye, Component::X),
                system: self.selects_slice().then_some(SystemValue {
                    system: System::Interpreted,
                    name: SystemName::RenderTargetArrayIndex,
                }),
            });
            code.push(Operation::new(
                Opcode::Mov,
                vec![
                    write(RegisterFile::Output, eye, Component::X),
                    temp_read(EYE),
                ],
            ));
        }

        // One more temporary if texture coordinates are rebuilt.
        let count = temp
            .checked_add(1)
            .and_then(|count| count.checked_add(u32::from(needs.eye_float)))
            .filter(|count| *count <= MAX_TEMPS)
            .ok_or_else(|| unsupported("no free temporary register for stereo"))?;
        let mut has_temps = false;
        for item in body.iter_mut() {
            if let Instruction::Declaration(Declaration::Temps(temps)) = item {
                *temps = count;
                has_temps = true;
            }
        }
        if !has_temps {
            declarations.push(Declaration::Temps(count));
        }
        let is_code = |item: &Instruction| {
            matches!(item, Instruction::Operation(operation) if !matches!(
                operation.opcode,
                Opcode::HsDecls | Opcode::HsForkPhase | Opcode::HsJoinPhase
            ))
        };
        let start = body.iter().position(is_code).unwrap_or(body.len());
        body.splice(start..start, code.into_iter().map(Instruction::Operation));
        let before = |item: &Instruction| {
            is_code(item)
                || matches!(
                    item,
                    Instruction::Declaration(
                        Declaration::Temps(_) | Declaration::IndexableTemp { .. }
                    )
                )
        };
        let at = body.iter().position(before).unwrap_or(body.len());
        body.splice(
            at..at,
            declarations.into_iter().map(Instruction::Declaration),
        );
        Ok(())
    }

    /// Replaces reads of anything that depends on the eye or the instance.
    fn operand(&mut self, operand: &mut Operand, temp: u32, needs: &mut Needs) -> Result<()> {
        let OperandKind::Register { file, indices } = &mut operand.kind else {
            return Ok(());
        };
        let file = *file;
        for index in indices.iter_mut() {
            if let Index::Relative { base, .. } = index {
                self.operand(base, temp, needs)?;
            }
        }
        let slot = match indices.first() {
            Some(Index::Immediate(slot)) => *slot,
            _ => return Ok(()),
        };
        if let (RegisterFile::Input, Some(instance)) = (file, self.vertex_input)
            && instance.declared
            && slot == instance.register
        {
            needs.instance = true;
            return use_temp(operand, temp, INSTANCE);
        }
        if file != RegisterFile::ConstantBuffer {
            return Ok(());
        }
        let (row, relative) = match indices.get(1) {
            Some(Index::Immediate(row)) => (*row, false),
            Some(Index::Relative { offset, .. }) => (offset.unwrap_or(0), true),
            None => return Err(Error::Malformed("constant buffer without a row".into())),
        };
        if Some(slot) == self.input.eye_buffer {
            if relative || row != 0 {
                return Err(unsupported("indexed read of the eye index"));
            }
            needs.eye = true;
            return use_temp(operand, temp, EYE);
        }
        if Some(slot) == self.input.globals && row >= SCALE_OFFSET_ROW {
            needs.changed = true;
            return constant(operand, IDENTITY_SCALE_OFFSET);
        }
        for value in self.input.camera.iter().filter(|value| value.slot == slot) {
            let end = value.row + value.source.rows();
            if relative && row < end {
                return Err(unsupported("computed index near a camera value"));
            }
            if relative || !(value.row..end).contains(&row) {
                continue;
            }
            let (component, first) = match value.source {
                StereoSource::EyeIndex => {
                    needs.eye = true;
                    return use_temp(operand, temp, EYE);
                }
                StereoSource::Matrix(first) => {
                    needs.matrix_row = true;
                    (MATRIX_ROW, first)
                }
                StereoSource::Vector(first) => {
                    needs.eye = true;
                    (EYE, first)
                }
            };
            let globals = *self.added_globals.get_or_insert(self.next_slot);
            if globals >= 14 {
                return Err(unsupported("no free constant buffer for stereo matrices"));
            }
            operand.kind = OperandKind::Register {
                file,
                indices: vec![
                    Index::Immediate(globals),
                    Index::Relative {
                        base: Box::new(read(RegisterFile::Temp, temp, component)),
                        offset: Some(first + row - value.row),
                    },
                ],
            };
            return Ok(());
        }
        needs.changed |= self.renumber(operand);
        Ok(())
    }

    /// Makes a read of a screen texture pick the slice of the current eye, and
    /// returns the operations that must come before it.
    fn sample(
        &self,
        operation: &mut Operation,
        temp: u32,
        coordinates: u32,
        needs: &mut Needs,
    ) -> Result<Option<[Operation; 2]>> {
        let is_screen = |operand: &Operand| {
            matches!(operand.register(), Some((RegisterFile::Resource, Some(slot)))
                if self.input.screen_textures.contains(&slot))
        };
        if !operation.operands.iter().any(is_screen) {
            return Ok(None);
        }
        // Loads take integers, with the mip level in W.
        let (used, slice) = match operation.opcode {
            Opcode::Ld => (0b1011, EYE),
            Opcode::Sample
            | Opcode::SampleL
            | Opcode::SampleB
            | Opcode::SampleD
            | Opcode::SampleC
            | Opcode::SampleCLz
            | Opcode::Gather4 => (0b0011, EYE_FLOAT),
            opcode => return Err(unsupported(format!("{opcode} on a screen texture"))),
        };
        needs.eye_float = true;
        if let Some(shape) = &mut operation.shape {
            shape.dimension = Dimension::Texture2dArray;
        }
        let address = operation
            .operands
            .get_mut(1)
            .ok_or_else(|| Error::Malformed("sample without coordinates".into()))?;
        let copied = register(
            RegisterFile::Temp,
            vec![Index::Immediate(coordinates)],
            Components::Mask(ComponentMask::from_bits(used)),
        );
        let replacement = register(
            RegisterFile::Temp,
            vec![Index::Immediate(coordinates)],
            Components::Swizzle(Component::ALL),
        );
        let original = std::mem::replace(address, replacement);
        Ok(Some([
            Operation::new(Opcode::Mov, vec![copied, original]),
            Operation::new(
                Opcode::Mov,
                vec![
                    write(RegisterFile::Temp, coordinates, Component::Z),
                    read(RegisterFile::Temp, temp, slice),
                ],
            ),
        ]))
    }

    /// Adds the eye to the signatures it crosses.
    fn signatures(&self, signatures: &mut Signatures) -> Result<()> {
        for (_, direction, signature) in signatures {
            let input = *direction == SignatureDirection::Input;
            // The rest carry it as an ordinary value.
            let is_slice = match (self.stage, input) {
                (Stage::Vertex, true) | (Stage::Pixel, false) => continue,
                (Stage::Pixel, true) if !self.reads_eye => continue,
                (Stage::Pixel, true) => true,
                (Stage::Vertex | Stage::Domain, false) => self.selects_slice(),
                _ => false,
            };
            let register = self.input.eye_register;
            if signature
                .elements
                .iter()
                .any(|item| item.register == Some(register) || item.name == EYE_SEMANTIC)
            {
                return Err(unsupported("the eye register is already in use"));
            }
            let usage = match (input, self.reads_eye) {
                (true, true) => 0b0001,
                (true, false) => 0,
                (false, _) => 0b1110,
            };
            let (name, system) = if is_slice {
                (
                    "SV_RenderTargetArrayIndex",
                    SignatureSemantic::RenderTargetArrayIndex,
                )
            } else {
                (EYE_SEMANTIC, SignatureSemantic::None)
            };
            signature
                .elements
                .push(element(name, system, register, usage));
        }
        Ok(())
    }
}

/// Finds the instance id input of a vertex shader, or adds one.
fn instance_input(signatures: &mut Signatures) -> Result<InstanceInput> {
    let signature = signatures
        .iter_mut()
        .find(|item| item.1 == SignatureDirection::Input)
        .map(|item| &mut item.2)
        .ok_or_else(|| Error::Malformed("vertex shader without an input signature".into()))?;
    if let Some(found) = signature
        .elements
        .iter_mut()
        .find(|item| item.system == SignatureSemantic::InstanceId)
    {
        if found.mask != mask(Component::X) {
            return Err(unsupported("instance id outside the X component"));
        }
        let declared = found.usage != ComponentMask::NONE;
        found.usage = mask(Component::X);
        let register = found
            .register
            .ok_or_else(|| Error::Malformed("instance id without a register".into()))?;
        return Ok(InstanceInput { register, declared });
    }
    let used = signature.elements.iter().filter_map(|item| item.register);
    let register = used.max().map_or(0, |highest| highest.saturating_add(1));
    if register >= 16 {
        return Err(unsupported("no free vertex input for the instance id"));
    }
    signature.elements.push(element(
        "SV_InstanceID",
        SignatureSemantic::InstanceId,
        register,
        0b0001,
    ));
    Ok(InstanceInput {
        register,
        declared: false,
    })
}

fn decode_program(chunks: &[Chunk]) -> Result<Program> {
    let chunk = chunks
        .iter()
        .find(|chunk| matches!(&chunk.tag, b"SHDR" | b"SHEX"))
        .ok_or_else(|| Error::Malformed("shader container without a program".into()))?;
    Program::decode(chunk.data)
}

fn control_points(program: &Program) -> u32 {
    let count = |item: &Instruction| match item {
        Instruction::Declaration(Declaration::InputControlPoints(count)) => Some(*count),
        _ => None,
    };
    program.instructions.iter().find_map(count).unwrap_or(0)
}

/// The slot after every declared constant buffer.
fn next_slot(program: &Program) -> u32 {
    let slot = |item: &Instruction| match item {
        Instruction::Declaration(Declaration::ConstantBuffer { register, .. }) => {
            register.register()?.1
        }
        _ => None,
    };
    let highest = program.instructions.iter().filter_map(slot).max();
    highest.map_or(0, |slot| slot.saturating_add(1))
}

fn element(name: &str, system: SignatureSemantic, register: u32, usage: u32) -> SignatureElement {
    SignatureElement {
        name: name.into(),
        index: 0,
        system,
        component: ComponentType::Uint,
        register: Some(register),
        mask: mask(Component::X),
        usage: ComponentMask::from_bits(usage),
        stream: 0,
        precision: MinPrecision::Default,
    }
}

/// Points an operand that reads only X at a component of `temp`.
fn use_temp(operand: &mut Operand, temp: u32, component: Component) -> Result<()> {
    operand.components = match operand.components {
        Components::Select(Component::X) => Components::Select(component),
        Components::Swizzle([Component::X, Component::X, Component::X, Component::X]) => {
            Components::Swizzle([component; 4])
        }
        _ => return Err(unsupported("eye or instance id read as a vector")),
    };
    operand.kind = OperandKind::Register {
        file: RegisterFile::Temp,
        indices: vec![Index::Immediate(temp)],
    };
    Ok(())
}

/// Turns an operand into a constant, applying its swizzle and modifiers.
fn constant(operand: &mut Operand, row: [f32; 4]) -> Result<()> {
    let [x, y, z, w] = row;
    let value = |component| {
        let mut value = match component {
            Component::X => x,
            Component::Y => y,
            Component::Z => z,
            Component::W => w,
        };
        if operand.absolute {
            value = value.abs();
        }
        if operand.negate {
            value = -value;
        }
        value.to_bits()
    };
    let (kind, components) = match operand.components {
        Components::Select(component) => {
            (OperandKind::Immediate(value(component)), Components::Scalar)
        }
        Components::Swizzle(swizzle) => (
            OperandKind::Immediate4(swizzle.map(value)),
            Components::Swizzle(Component::ALL),
        ),
        _ => return Err(unsupported("constant read without a swizzle")),
    };
    *operand = Operand {
        kind,
        components,
        negate: false,
        absolute: false,
        precision: operand.precision,
    };
    Ok(())
}

fn register(file: RegisterFile, indices: Vec<Index>, components: Components) -> Operand {
    Operand {
        kind: OperandKind::Register { file, indices },
        components,
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    }
}

fn read(file: RegisterFile, number: u32, component: Component) -> Operand {
    let components = Components::Select(component);
    register(file, vec![Index::Immediate(number)], components)
}

fn write(file: RegisterFile, number: u32, component: Component) -> Operand {
    let components = Components::Mask(mask(component));
    register(file, vec![Index::Immediate(number)], components)
}

fn scalar(value: u32) -> Operand {
    Operand {
        kind: OperandKind::Immediate(value),
        components: Components::Scalar,
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    }
}

fn mask(component: Component) -> ComponentMask {
    ComponentMask::from_bits(1 << component as u32)
}

fn unsupported(what: impl Into<String>) -> Error {
    Error::Unsupported(what.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn swizzle(file: RegisterFile, indices: Vec<Index>) -> Operand {
        register(file, indices, Components::Swizzle(Component::ALL))
    }

    fn buffer(slot: u32, row: Index) -> Operand {
        let indices = vec![Index::Immediate(slot), row];
        swizzle(RegisterFile::ConstantBuffer, indices)
    }

    fn eye_index(slot: u32) -> Operand {
        Operand {
            components: Components::Select(Component::X),
            ..buffer(slot, Index::Immediate(0))
        }
    }

    fn relative(row: u32) -> Index {
        Index::Relative {
            base: Box::new(read(RegisterFile::Temp, 0, Component::X)),
            offset: Some(row),
        }
    }

    fn output(number: u32) -> Operand {
        let all = Components::Mask(ComponentMask::ALL);
        register(RegisterFile::Output, vec![Index::Immediate(number)], all)
    }

    fn declare_buffer(slot: u32, rows: u32) -> Instruction {
        Instruction::Declaration(Declaration::ConstantBuffer {
            register: buffer(slot, Index::Immediate(rows)),
            dynamic: false,
        })
    }

    fn texture(slot: u32) -> Operand {
        swizzle(RegisterFile::Resource, vec![Index::Immediate(slot)])
    }

    /// One float4 input and one output, both in register 0.
    fn container(stage: Stage, mut code: Vec<Instruction>) -> Vec<u8> {
        code.push(Instruction::Operation(Operation::new(Opcode::Ret, vec![])));
        let program = Program {
            stage,
            major: 4,
            minor: 0,
            instructions: code,
        };
        let signature = Signature {
            layout: SignatureLayout::Basic,
            elements: vec![SignatureElement {
                component: ComponentType::Float,
                mask: ComponentMask::ALL,
                ..element("DATA", SignatureSemantic::None, 0, 0)
            }],
        }
        .encode()
        .unwrap();
        let chunk = |tag: &[u8; 4], data| Chunk { tag: *tag, data };
        dxbc::build(&[
            chunk(b"ISGN", &signature),
            chunk(b"OSGN", &signature),
            chunk(b"SHDR", &program.encode().unwrap()),
        ])
        .unwrap()
    }

    fn operation(opcode: Opcode, operands: Vec<Operand>) -> Instruction {
        Instruction::Operation(Operation::new(opcode, operands))
    }

    fn text(container: &[u8]) -> String {
        let chunks = dxbc::chunks(container).unwrap();
        decode_program(&chunks).unwrap().to_string()
    }

    fn check(output: &StereoOutput, expected: &[&str]) {
        let text = text(&output.container);
        let lines: Vec<&str> = text.lines().skip(1).map(str::trim).collect();
        assert_eq!(lines, expected);
        assert_eq!(
            dxbc::checksum(&output.container).unwrap(),
            dxbc::stored_checksum(&output.container).unwrap()
        );
    }

    #[test]
    fn takes_the_round_trip_eye_from_a_constant_buffer() {
        let original = container(
            Stage::Vertex,
            vec![
                declare_buffer(0, 1),
                operation(Opcode::Mov, vec![output(0), eye_index(0)]),
            ],
        );
        let spi = instance(
            &original,
            &StereoInput {
                eye_register: 1,
                eye_buffer: Some(0),
                ..Default::default()
            },
        )
        .unwrap();
        let sp = single_pass(&spi.container, &SinglePassInput::default()).unwrap();
        assert_eq!(sp.added_eye, Some(0));
        let assembly = text(&sp.container);
        assert!(assembly.contains("mov r0.x, cb0[0].x"));
        assert!(assembly.contains("mov o0.xyzw, r0.x"));
        assert!(!assembly.contains("instance_id"));
        let chunks = dxbc::chunks(&sp.container).unwrap();
        assert!(!chunks.iter().any(|chunk| chunk.tag == *b"SFI0"));
    }

    #[test]
    fn rewrites_shifted_and_bfi_eye_patterns_and_drops_direct_eye_write() {
        let vertex = container(
            Stage::Vertex,
            vec![
                Instruction::Declaration(Declaration::Input {
                    interpolation: None,
                    register: write(RegisterFile::Input, 1, Component::X),
                    system: Some(SystemValue {
                        system: System::Generated,
                        name: SystemName::InstanceId,
                    }),
                }),
                Instruction::Declaration(Declaration::Output {
                    register: write(RegisterFile::Output, 1, Component::X),
                    system: Some(SystemValue {
                        system: System::Interpreted,
                        name: SystemName::RenderTargetArrayIndex,
                    }),
                }),
                Instruction::Declaration(Declaration::Temps(1)),
                operation(
                    Opcode::Ishl,
                    vec![
                        write(RegisterFile::Temp, 0, Component::X),
                        read(RegisterFile::Input, 1, Component::X),
                        scalar(2),
                    ],
                ),
                operation(
                    Opcode::And,
                    vec![
                        write(RegisterFile::Temp, 0, Component::X),
                        read(RegisterFile::Temp, 0, Component::X),
                        scalar(4),
                    ],
                ),
                operation(
                    Opcode::Bfi,
                    vec![
                        write(RegisterFile::Temp, 0, Component::W),
                        scalar(1),
                        scalar(2),
                        read(RegisterFile::Input, 1, Component::X),
                        scalar(0),
                    ],
                ),
                operation(
                    Opcode::And,
                    vec![
                        write(RegisterFile::Output, 1, Component::X),
                        read(RegisterFile::Input, 1, Component::X),
                        scalar(1),
                    ],
                ),
                operation(
                    Opcode::Mov,
                    vec![output(0), read(RegisterFile::Temp, 0, Component::X)],
                ),
            ],
        );
        let chunks = dxbc::chunks(&vertex).unwrap();
        let mut isgn = Signature::decode(
            *b"ISGN",
            chunks.iter().find(|c| c.tag == *b"ISGN").unwrap().data,
        )
        .unwrap();
        isgn.elements.push(element(
            "SV_InstanceID",
            SignatureSemantic::InstanceId,
            1,
            0b0001,
        ));
        let mut osgn = Signature::decode(
            *b"OSGN",
            chunks.iter().find(|c| c.tag == *b"OSGN").unwrap().data,
        )
        .unwrap();
        osgn.elements.push(element(
            "SV_RenderTargetArrayIndex",
            SignatureSemantic::RenderTargetArrayIndex,
            1,
            0b1110,
        ));
        let isgn = isgn.encode().unwrap();
        let osgn = osgn.encode().unwrap();
        let shdr = chunks.iter().find(|c| c.tag == *b"SHDR").unwrap().data;
        let vertex = dxbc::build(&[
            Chunk {
                tag: *b"ISGN",
                data: &isgn,
            },
            Chunk {
                tag: *b"OSGN",
                data: &osgn,
            },
            Chunk {
                tag: *b"SHDR",
                data: shdr,
            },
        ])
        .unwrap();

        let sp = single_pass(&vertex, &SinglePassInput::default()).unwrap();
        assert_eq!(sp.added_eye, Some(0));
        let assembly = text(&sp.container);
        assert!(assembly.contains("ishl r0.x, cb0[0].x, l(2)"));
        assert!(assembly.contains("ishl r0.w, cb0[0].x, l(2)"));
        assert!(!assembly.contains("instance_id"));
        assert!(!assembly.contains("rendertarget_array_index"));
    }

    #[test]
    fn takes_the_eye_from_the_instance() {
        // The eye buffer sits between two others, so the last one moves.
        let vertex = container(
            Stage::Vertex,
            vec![
                declare_buffer(0, 68),
                declare_buffer(1, 1),
                declare_buffer(2, 1),
                Instruction::Declaration(Declaration::Temps(1)),
                operation(
                    Opcode::Ishl,
                    vec![
                        write(RegisterFile::Temp, 0, Component::X),
                        eye_index(1),
                        scalar(2),
                    ],
                ),
                operation(
                    Opcode::Mad,
                    vec![
                        output(0),
                        buffer(0, relative(24)),
                        buffer(0, relative(66)),
                        buffer(2, Index::Immediate(0)),
                    ],
                ),
            ],
        );
        let input = StereoInput {
            eye_register: 1,
            eye_buffer: Some(1),
            globals: Some(0),
            ..Default::default()
        };
        let output = instance(&vertex, &input).unwrap();
        assert_eq!(output.added_globals, None);
        check(
            &output,
            &[
                "dcl_constantbuffer cb0[68].xyzw, immediateIndexed",
                "dcl_constantbuffer cb1[1].xyzw, immediateIndexed",
                "dcl_input_sgv v1.x, instance_id",
                "dcl_output_siv o1.x, rendertarget_array_index",
                "dcl_temps 2",
                "and r1.x, v1.x, l(1)",
                "mov o1.x, r1.x",
                "ishl r0.x, r1.x, l(2)",
                "mad o0.xyzw, cb0[r0.x + 24].xyzw, l(1.0, 1.0, 0, 0), cb1[0].xyzw",
                "ret",
            ],
        );
        let chunks = dxbc::chunks(&output.container).unwrap();
        let features = chunks.iter().find(|chunk| &chunk.tag == b"SFI0").unwrap();
        assert_eq!(features.data, [0, 0x20, 0, 0, 0, 0, 0, 0]);
        assert_eq!(highest_varying(&output.container).unwrap(), Some(1));
        // It must not be converted twice.
        let twice = StereoInput {
            eye_register: 2,
            ..Default::default()
        };
        assert!(instance(&output.container, &twice).is_err());
    }

    #[test]
    fn adds_stereo_to_single_eye_programs() {
        let vertex = |row| {
            container(
                Stage::Vertex,
                vec![
                    declare_buffer(0, 21),
                    operation(Opcode::Mov, vec![output(0), buffer(0, row)]),
                ],
            )
        };
        let input = StereoInput {
            eye_register: 1,
            camera: vec![CameraValue {
                slot: 0,
                row: 17,
                source: StereoSource::Matrix(24),
            }],
            ..Default::default()
        };
        let output = instance(&vertex(Index::Immediate(18)), &input).unwrap();
        assert_eq!(output.added_globals, Some(1));
        check(
            &output,
            &[
                "dcl_constantbuffer cb0[21].xyzw, immediateIndexed",
                "dcl_constantbuffer cb1[68].xyzw, dynamicIndexed",
                "dcl_input_sgv v1.x, instance_id",
                "dcl_output_siv o1.x, rendertarget_array_index",
                "dcl_temps 1",
                "and r0.x, v1.x, l(1)",
                "ishl r0.y, r0.x, l(2)",
                "mov o1.x, r0.x",
                "mov o0.xyzw, cb1[r0.y + 25].xyzw",
                "ret",
            ],
        );
        let computed = instance(&vertex(relative(2)), &input);
        assert!(matches!(computed, Err(Error::Unsupported(_))));
    }

    #[test]
    fn pixel_programs_read_the_slice_only_if_needed() {
        let sample = |slot| {
            container(
                Stage::Pixel,
                vec![
                    Instruction::Declaration(Declaration::Resource {
                        dimension: Dimension::Texture2d,
                        samples: 0,
                        register: register(
                            RegisterFile::Resource,
                            vec![Index::Immediate(slot)],
                            Components::None,
                        ),
                        return_type: [crate::sm5::ReturnType::Float; 4],
                    }),
                    operation(
                        Opcode::Sample,
                        vec![
                            output(0),
                            swizzle(RegisterFile::Input, vec![Index::Immediate(0)]),
                            texture(slot),
                            register(
                                RegisterFile::Sampler,
                                vec![Index::Immediate(0)],
                                Components::None,
                            ),
                        ],
                    ),
                ],
            )
        };
        let input = StereoInput {
            eye_register: 1,
            screen_textures: vec![3],
            ..Default::default()
        };
        let plain = sample(0);
        assert_eq!(instance(&plain, &input).unwrap().container, plain);
        check(
            &instance(&sample(3), &input).unwrap(),
            &[
                "dcl_resource_texture2darray (float,float,float,float) t3",
                "dcl_input_ps_siv constant v1.x, rendertarget_array_index",
                "dcl_temps 2",
                "mov r0.x, v1.x",
                "utof r0.w, r0.x",
                "mov r1.xy, v0.xyzw",
                "mov r1.z, r0.w",
                "sample o0.xyzw, r1.xyzw, t3.xyzw, s0",
                "ret",
            ],
        );
    }

    #[test]
    fn rejects_temp_count_overflow_and_over_limit() {
        let input = StereoInput {
            eye_register: 1,
            ..Default::default()
        };
        for temps in [u32::MAX, MAX_TEMPS] {
            let vertex = container(
                Stage::Vertex,
                vec![
                    Instruction::Declaration(Declaration::Temps(temps)),
                    operation(
                        Opcode::Mov,
                        vec![
                            output(0),
                            swizzle(RegisterFile::Input, vec![Index::Immediate(0)]),
                        ],
                    ),
                ],
            );
            assert!(matches!(
                instance(&vertex, &input),
                Err(Error::Unsupported(_) | Error::Malformed(_))
            ));
        }
    }

    #[test]
    fn synthesizes_instance_id_for_unshifted_spi_reads() {
        let vertex = container(
            Stage::Vertex,
            vec![
                Instruction::Declaration(Declaration::Input {
                    interpolation: None,
                    register: write(RegisterFile::Input, 1, Component::X),
                    system: Some(SystemValue {
                        system: System::Generated,
                        name: SystemName::InstanceId,
                    }),
                }),
                Instruction::Declaration(Declaration::Output {
                    register: write(RegisterFile::Output, 1, Component::X),
                    system: Some(SystemValue {
                        system: System::Interpreted,
                        name: SystemName::RenderTargetArrayIndex,
                    }),
                }),
                Instruction::Declaration(Declaration::Temps(1)),
                operation(
                    Opcode::Iadd,
                    vec![
                        write(RegisterFile::Temp, 0, Component::X),
                        read(RegisterFile::Input, 1, Component::X),
                        scalar(3),
                    ],
                ),
                operation(
                    Opcode::And,
                    vec![
                        write(RegisterFile::Output, 1, Component::X),
                        read(RegisterFile::Input, 1, Component::X),
                        scalar(1),
                    ],
                ),
                operation(
                    Opcode::Mov,
                    vec![output(0), read(RegisterFile::Temp, 0, Component::X)],
                ),
            ],
        );
        let chunks = dxbc::chunks(&vertex).unwrap();
        let mut isgn = Signature::decode(
            *b"ISGN",
            chunks.iter().find(|c| c.tag == *b"ISGN").unwrap().data,
        )
        .unwrap();
        isgn.elements.push(element(
            "SV_InstanceID",
            SignatureSemantic::InstanceId,
            1,
            0b0001,
        ));
        let mut osgn = Signature::decode(
            *b"OSGN",
            chunks.iter().find(|c| c.tag == *b"OSGN").unwrap().data,
        )
        .unwrap();
        osgn.elements.push(element(
            "SV_RenderTargetArrayIndex",
            SignatureSemantic::RenderTargetArrayIndex,
            1,
            0b1110,
        ));
        let isgn = isgn.encode().unwrap();
        let osgn = osgn.encode().unwrap();
        let shdr = chunks.iter().find(|c| c.tag == *b"SHDR").unwrap().data;
        let vertex = dxbc::build(&[
            Chunk {
                tag: *b"ISGN",
                data: &isgn,
            },
            Chunk {
                tag: *b"OSGN",
                data: &osgn,
            },
            Chunk {
                tag: *b"SHDR",
                data: shdr,
            },
        ])
        .unwrap();

        let sp = single_pass(&vertex, &SinglePassInput::default()).unwrap();
        assert_eq!(sp.added_eye, Some(0));
        let assembly = text(&sp.container);
        assert!(assembly.contains("dcl_temps 2"), "{assembly}");
        assert!(assembly.contains("ishl r1.x, v1.x, l(1)"), "{assembly}");
        assert!(assembly.contains("or r1.x, r1.x, cb0[0].x"), "{assembly}");
        assert!(assembly.contains("iadd r0.x, r1.x, l(3)"), "{assembly}");
        assert!(assembly.contains("instance_id"), "{assembly}");
        assert!(!assembly.contains("rendertarget_array_index"), "{assembly}");

        // Over-limit temps with unshifted instance ID must fail cleanly.
        let full = container(
            Stage::Vertex,
            vec![
                Instruction::Declaration(Declaration::Input {
                    interpolation: None,
                    register: write(RegisterFile::Input, 1, Component::X),
                    system: Some(SystemValue {
                        system: System::Generated,
                        name: SystemName::InstanceId,
                    }),
                }),
                Instruction::Declaration(Declaration::Temps(MAX_TEMPS)),
                operation(
                    Opcode::Iadd,
                    vec![
                        write(RegisterFile::Temp, 0, Component::X),
                        read(RegisterFile::Input, 1, Component::X),
                        scalar(3),
                    ],
                ),
            ],
        );
        let chunks = dxbc::chunks(&full).unwrap();
        let mut isgn = Signature::decode(
            *b"ISGN",
            chunks.iter().find(|c| c.tag == *b"ISGN").unwrap().data,
        )
        .unwrap();
        isgn.elements.push(element(
            "SV_InstanceID",
            SignatureSemantic::InstanceId,
            1,
            0b0001,
        ));
        let isgn = isgn.encode().unwrap();
        let osgn = chunks.iter().find(|c| c.tag == *b"OSGN").unwrap().data;
        let shdr = chunks.iter().find(|c| c.tag == *b"SHDR").unwrap().data;
        let full = dxbc::build(&[
            Chunk {
                tag: *b"ISGN",
                data: &isgn,
            },
            Chunk {
                tag: *b"OSGN",
                data: osgn,
            },
            Chunk {
                tag: *b"SHDR",
                data: shdr,
            },
        ])
        .unwrap();
        assert!(matches!(
            single_pass(&full, &SinglePassInput::default()),
            Err(Error::Unsupported(_))
        ));
    }

    #[test]
    fn never_panics_on_damaged_input() {
        let good = container(Stage::Vertex, vec![declare_buffer(0, 1)]);
        for index in 0..good.len() {
            let mut bad = good.clone();
            bad[index] ^= 0xff;
            let _ = instance(&bad, &StereoInput::default());
            let _ = instance(&good[..index], &StereoInput::default());
        }
    }
}
