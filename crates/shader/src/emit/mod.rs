//! Shader Model 4 and 5 instruction selection for the typed shader IR.

mod bindings;
mod expression;
mod interface;
mod scan;
#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Result};

use crate::{
    dxbc::{self, Chunk},
    ir::{
        BufferLayout, Expr, ExprKind, MemberLayout, Module, Place, Scalar, Statement, Texture,
        Varying,
    },
    sm5::{
        Component, ComponentMask, Components, Declaration, GlobalFlags, Index, Instruction,
        MinPrecision, Opcode as O, Operand, OperandKind, Operation, Program, RegisterFile as R,
        Stage,
    },
};

use bindings::Bindings;
use interface::Interface;
use scan::Needs;

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Stereo {
    #[default]
    Mono,
    SinglePass,
    Instanced,
}

/// Unity's fixed layout for a shared constant buffer.
#[derive(Debug, Clone)]
pub struct SharedBuffer {
    pub layout: BufferLayout,
    /// Declared byte size of the buffer (a multiple of 16 covering every member).
    pub size: u32,
}

#[derive(Debug, Clone, Default)]
pub struct Options {
    pub stereo: Stereo,
    pub shader_model_5: bool,
    /// Multiview array textures that come from a double-wide screen texture in SP.
    pub screen_textures: Vec<String>,
    /// Exact layouts for shared Unity constant buffers (e.g. `UnityPerDraw`, `UnityPerCamera`).
    /// Uniforms listed in a layout use its exact buffer, offset and size; the rest go to `$Globals`.
    pub layouts: Vec<SharedBuffer>,
}

#[derive(Debug, Clone)]
pub struct EmittedBuffer {
    pub slot: u32,
    pub name: String,
    pub size: u32,
    pub members: Vec<MemberLayout>,
    pub element_rows: Option<u32>,
}

#[derive(Debug, Clone)]
pub struct EmittedTexture {
    pub register: u32,
    pub sampler: Option<u32>,
    pub texture: Texture,
}

#[derive(Debug, Clone)]
pub struct EmittedStage {
    pub container: Vec<u8>,
    pub buffers: Vec<EmittedBuffer>,
    pub textures: Vec<EmittedTexture>,
    pub structured: Vec<(u32, String)>,
    /// Vertex attributes in register order. Empty for pixel shaders.
    pub inputs: Vec<Varying>,
}

#[derive(Debug, Clone)]
pub struct Emitted {
    pub vertex: EmittedStage,
    pub pixel: EmittedStage,
}

/// Links two IR stages and emits the Unity-compatible containers and bindings.
pub fn emit(vertex: &Module, pixel: &Module, options: &Options) -> Result<Emitted> {
    if vertex.stage != Stage::Vertex || pixel.stage != Stage::Pixel {
        return Err(unsupported("expected a vertex and a pixel stage"));
    }
    Ok(Emitted {
        vertex: Code::new(vertex, vertex, options)?.finish()?,
        pixel: Code::new(pixel, vertex, options)?.finish()?,
    })
}

struct Code<'a> {
    module: &'a Module,
    options: &'a Options,
    bindings: Bindings,
    interface: Interface,
    needs: Needs,
    temps: BTreeMap<u32, u32>,
    mirrored: BTreeMap<Option<usize>, u32>,
    scratch: BTreeMap<u32, u32>,
    free: BTreeSet<u32>,
    transient: Vec<u32>,
    count: u32,
    instructions: Vec<Instruction>,
    frames: Vec<Frame>,
    eye: Option<Operand>,
    instance: Option<Operand>,
    front_face: Option<Operand>,
    gl_frag_coord: Option<Operand>,
}

#[derive(PartialEq, Eq)]
enum Frame {
    If(bool),
    Loop,
    Switch { cases: BTreeSet<i32>, default: bool },
}

impl<'a> Code<'a> {
    fn new(module: &'a Module, vertex: &Module, options: &'a Options) -> Result<Self> {
        let mut needs = Needs::scan(module, options.stereo)?;
        if options.stereo == Stereo::SinglePass
            && module.textures.iter().any(|texture| {
                texture.shape == crate::ir::TextureShape::D2Array
                    && options.screen_textures.contains(&texture.name)
            })
        {
            needs.eye = true;
        }
        let bindings = Bindings::new(module, options, &needs)?;
        let sm5 = options.shader_model_5 || !bindings.structured.is_empty();
        let interface = Interface::new(module, vertex, &needs, options.stereo, sm5)?;
        let mut code = Self {
            module,
            options,
            bindings,
            interface,
            needs,
            temps: BTreeMap::new(),
            mirrored: BTreeMap::new(),
            scratch: BTreeMap::new(),
            free: BTreeSet::new(),
            transient: Vec::new(),
            count: 0,
            instructions: Vec::new(),
            frames: Vec::new(),
            eye: None,
            instance: None,
            front_face: None,
            gl_frag_coord: None,
        };
        for register in &code.needs.temps {
            code.temps.insert(*register, code.count);
            code.count += 1;
        }
        for place in &code.needs.mirrored {
            code.mirrored.insert(*place, code.count);
            code.count += 1;
        }
        if code.count > 4096 {
            return Err(unsupported("more than 4096 temporary registers"));
        }
        code.prologue()?;
        Ok(code)
    }

    fn finish(mut self) -> Result<EmittedStage> {
        let mut ends: BTreeMap<usize, Vec<u32>> = BTreeMap::new();
        for (id, end) in &self.needs.scratch_end {
            ends.entry(*end).or_default().push(*id);
        }
        for (index, statement) in self.module.body.iter().enumerate() {
            self.statement(statement)?;
            self.release(0);
            if let Some(ids) = ends.remove(&index) {
                for id in ids {
                    if let Some(temp) = self.scratch.remove(&id) {
                        self.free.insert(temp);
                    }
                }
            }
        }
        if !self.frames.is_empty() {
            return Err(unsupported("unclosed control-flow block"));
        }
        if !matches!(self.module.body.last(), Some(Statement::Return)) {
            self.op(O::Ret, []);
        }

        let sm5 = self.options.shader_model_5 || !self.bindings.structured.is_empty();
        let mut declarations = Vec::new();
        let mut flags = GlobalFlags::REFACTORING_ALLOWED;
        if !self.bindings.structured.is_empty() {
            flags = flags.union(GlobalFlags::RAW_AND_STRUCTURED_BUFFERS);
        }
        declarations.push(Declaration::GlobalFlags(flags));
        declarations.extend(self.bindings.declarations());
        declarations.append(&mut self.interface.declarations);
        if self.count > 0 {
            declarations.push(Declaration::Temps(self.count));
        }
        let mut arrays = BTreeSet::new();
        for (register, count) in &self.module.indexable {
            if *count == 0 || *count > 4096 || *register >= 4096 || !arrays.insert(*register) {
                return Err(unsupported("invalid indexable temporary declaration"));
            }
            declarations.push(Declaration::IndexableTemp {
                register: *register,
                count: *count,
                components: 4,
            });
        }
        let mut instructions: Vec<_> = declarations
            .into_iter()
            .map(Instruction::Declaration)
            .collect();
        if !self.module.immediates.is_empty() {
            if self.module.immediates.len() > 4096 {
                return Err(unsupported("more than 4096 immediate constant buffer rows"));
            }
            instructions.push(Instruction::ImmediateConstantBuffer(
                self.module.immediates.clone(),
            ));
        }
        self.instructions.iter_mut().for_each(fold_modifiers);
        instructions.append(&mut self.instructions);
        let program = Program {
            stage: self.module.stage,
            major: if sm5 { 5 } else { 4 },
            minor: 0,
            instructions,
        }
        .encode()?;
        let input = self.interface.inputs.encode()?;
        let output = self.interface.outputs.encode()?;
        let mut chunks = vec![
            Chunk {
                tag: *b"ISGN",
                data: &input,
            },
            Chunk {
                tag: *b"OSGN",
                data: &output,
            },
            Chunk {
                tag: if sm5 { *b"SHEX" } else { *b"SHDR" },
                data: &program,
            },
        ];
        let features = 0x2000_u64.to_le_bytes();
        if self.module.stage == Stage::Vertex && self.options.stereo == Stereo::Instanced {
            chunks.push(Chunk {
                tag: *b"SFI0",
                data: &features,
            });
        }
        Ok(EmittedStage {
            container: dxbc::build(&chunks)?,
            buffers: self.bindings.buffers,
            textures: self.bindings.textures,
            structured: self.bindings.structured,
            inputs: if self.module.stage == Stage::Vertex {
                self.module.inputs.clone()
            } else {
                Vec::new()
            },
        })
    }

    fn prologue(&mut self) -> Result<()> {
        let vs = self.module.stage == Stage::Vertex;
        match (self.options.stereo, vs) {
            (Stereo::Instanced, true) => {
                let input = self.system(self.interface.instance_id)?;
                let temp = self.allocate()?;
                let eye = temp_src(temp, 1);
                self.op(O::And, [temp_dest(temp, mask(1)), input.clone(), imm(1)]);
                let slice = self
                    .interface
                    .eye
                    .ok_or_else(|| unsupported("missing output slice"))?;
                self.op(
                    O::Mov,
                    [
                        reg(R::Output, [slice], Components::Mask(mask(1))),
                        eye.clone(),
                    ],
                );
                self.eye = Some(eye);
                if self.needs.instance_id {
                    let dest = reg(
                        R::Temp,
                        [temp],
                        Components::Mask(ComponentMask::from_bits(2)),
                    );
                    self.op(O::Ushr, [dest, input, imm(1)]);
                    self.instance = Some(reg(R::Temp, [temp], Components::Select(Component::Y)));
                }
            }
            (Stereo::Instanced, false) if self.needs.eye => {
                self.eye = Some(self.system(self.interface.eye)?);
            }
            (Stereo::SinglePass, _) if self.needs.eye => {
                let slot = self
                    .bindings
                    .eye
                    .ok_or_else(|| unsupported("missing stereo eye buffer"))?;
                let temp = self.allocate()?;
                self.op(
                    O::Mov,
                    [
                        temp_dest(temp, mask(1)),
                        reg(
                            R::ConstantBuffer,
                            [slot, 0],
                            Components::Select(Component::X),
                        ),
                    ],
                );
                self.eye = Some(temp_src(temp, 1));
            }
            _ => {}
        }
        if let Some(register) = self.interface.front_face {
            let value = self.system(Some(register))?;
            let temp = self.allocate()?;
            self.op(O::Ine, [temp_dest(temp, mask(1)), value, imm(0)]);
            self.front_face = Some(temp_src(temp, 1));
        }
        if self.needs.gl_frag_coord {
            // GLSL gl_FragCoord has bottom-up y and clip-space 1/w; D3D11 SV_Position has top-down y and w.
            let slot = self
                .interface
                .frag_coord
                .ok_or_else(|| unsupported("missing pixel position"))?;
            let position = reg(R::Input, [slot], Components::Swizzle(Component::ALL));
            let (buffer, row, component) = self
                .bindings
                .screen_params
                .ok_or_else(|| unsupported("missing _ScreenParams"))?;
            let height = swizzle(
                reg(
                    R::ConstantBuffer,
                    [buffer, row],
                    Components::Swizzle(Component::ALL),
                ),
                &[component],
            )?;
            let temp = self.allocate()?;
            let mut negative = position.clone();
            negative.negate = true;
            self.op(O::Mov, [temp_dest(temp, mask(1)), position.clone()]);
            self.op(
                O::Add,
                [
                    temp_dest(temp, ComponentMask::from_bits(2)),
                    height,
                    negative.clone(),
                ],
            );
            self.op(
                O::Add,
                [
                    temp_dest(temp, ComponentMask::from_bits(4)),
                    float(1.0),
                    negative,
                ],
            );
            self.op(
                O::Div,
                [
                    temp_dest(temp, ComponentMask::from_bits(8)),
                    float(1.0),
                    position,
                ],
            );
            self.gl_frag_coord = Some(temp_src(temp, 4));
        }
        Ok(())
    }

    fn statement(&mut self, statement: &Statement) -> Result<()> {
        let (opcode, operand) = match statement {
            Statement::Let(id, value) => {
                let value_operand = self.eval(value)?;
                let register = self.allocate()?;
                self.scratch.insert(*id, register);
                self.op(
                    O::Mov,
                    [temp_dest(register, mask(value.ty.width)), value_operand],
                );
                return Ok(());
            }
            Statement::Assign {
                place,
                components,
                value,
            } => return self.assign(place, components, value),
            Statement::If(condition) => {
                self.frames.push(Frame::If(false));
                (O::If, Some(self.condition(condition)?))
            }
            Statement::Else => {
                let Some(Frame::If(used @ false)) = self.frames.last_mut() else {
                    return Err(bad_flow());
                };
                *used = true;
                (O::Else, None)
            }
            Statement::EndIf if matches!(self.frames.pop(), Some(Frame::If(_))) => (O::Endif, None),
            Statement::Loop => {
                self.frames.push(Frame::Loop);
                (O::Loop, None)
            }
            Statement::EndLoop if self.frames.pop() == Some(Frame::Loop) => (O::Endloop, None),
            Statement::Switch(value) => {
                self.frames.push(Frame::Switch {
                    cases: BTreeSet::new(),
                    default: false,
                });
                (O::Switch, Some(self.condition(value)?))
            }
            Statement::Case(value) => {
                let Some(Frame::Switch { cases, .. }) = self.frames.last_mut() else {
                    return Err(bad_flow());
                };
                if !cases.insert(*value) {
                    return Err(bad_flow());
                }
                (O::Case, Some(imm(*value as u32)))
            }
            Statement::Default => {
                let Some(Frame::Switch {
                    default: used @ false,
                    ..
                }) = self.frames.last_mut()
                else {
                    return Err(bad_flow());
                };
                *used = true;
                (O::Default, None)
            }
            Statement::EndSwitch if matches!(self.frames.pop(), Some(Frame::Switch { .. })) => {
                (O::Endswitch, None)
            }
            Statement::Break
                if self
                    .frames
                    .iter()
                    .any(|frame| matches!(frame, Frame::Loop | Frame::Switch { .. })) =>
            {
                (O::Break, None)
            }
            Statement::Continue if self.frames.contains(&Frame::Loop) => (O::Continue, None),
            Statement::Discard if self.module.stage == Stage::Pixel => {
                (O::Discard, Some(imm(u32::MAX)))
            }
            Statement::Return => (O::Ret, None),
            _ => return Err(bad_flow()),
        };
        self.op(opcode, operand);
        Ok(())
    }

    fn assign(&mut self, place: &Place, components: &[u8], value: &Expr) -> Result<()> {
        if components.len() != value.width()
            || components
                .windows(2)
                .any(|pair| pair.first() >= pair.last())
        {
            return Err(unsupported("invalid assignment component mask"));
        }
        let limit = match place {
            Place::Output(index) => self
                .module
                .outputs
                .get(*index)
                .map(|output| output.ty.width)
                .ok_or_else(|| unsupported("invalid output ID"))?,
            Place::FragDepth if self.module.stage == Stage::Pixel => {
                if components != [0] || value.ty.scalar != Scalar::Float {
                    return Err(unsupported("invalid depth output"));
                }
                let mut source = self.eval(value)?;
                source.negate = !source.negate;
                self.op(
                    O::Add,
                    [
                        reg(R::OutputDepth, [], Components::Scalar),
                        float(1.0),
                        source,
                    ],
                );
                return Ok(());
            }
            Place::Position if self.module.stage == Stage::Vertex => 4,
            Place::Temp { .. } | Place::Indexable { .. } => 4,
            _ => return Err(unsupported(format!("writing {place:?}"))),
        };
        if components.last().is_none_or(|lane| *lane >= limit) {
            return Err(unsupported("assignment outside the destination"));
        }
        let mut source = self.eval(value)?;
        let mut selected = [0; 4];
        let mut bits = 0;
        for (source, dest) in (0..).zip(components.iter().copied()) {
            bits |= 1 << dest;
            if let Some(lane) = selected.get_mut(usize::from(dest)) {
                *lane = source;
            }
        }
        source = swizzle(source, &selected)?;
        let dest_mask = Components::Mask(ComponentMask::from_bits(bits));
        let target = match place {
            Place::Position => reg(R::Output, [0], dest_mask),
            Place::Output(index) => reg(
                R::Output,
                [lookup(&self.interface.output_regs, *index, "output")?],
                dest_mask,
            ),
            Place::Temp { register, .. } => reg(R::Temp, [self.temp(*register)?], dest_mask),
            Place::Indexable { register, row } => {
                let row = self.indexable(*register, row)?;
                indexed(
                    R::IndexableTemp,
                    vec![Index::Immediate(*register), row],
                    dest_mask,
                )
            }
            _ => return Err(unsupported("invalid assignment destination")),
        };
        if let Some(mirror) = match place {
            Place::Position => self.mirrored.get(&None),
            Place::Output(index) => self.mirrored.get(&Some(*index)),
            _ => None,
        }
        .copied()
        {
            let mirrored = reg(R::Temp, [mirror], dest_mask);
            self.op(O::Mov, [mirrored, source.clone()]);
            source = temp_src(mirror, 4);
        }
        self.op(O::Mov, [target, source]);
        Ok(())
    }

    fn condition(&mut self, expr: &Expr) -> Result<Operand> {
        if expr.ty.width != 1 || expr.ty.scalar == Scalar::Float {
            return Err(unsupported("condition must be a scalar integer"));
        }
        self.eval(expr)
    }

    fn system(&self, slot: Option<u32>) -> Result<Operand> {
        let slot = slot.ok_or_else(|| unsupported("missing system input"))?;
        Ok(reg(R::Input, [slot], Components::Select(Component::X)))
    }

    fn allocate(&mut self) -> Result<u32> {
        if let Some(register) = self.free.pop_first() {
            return Ok(register);
        }
        if self.count >= 4096 {
            return Err(unsupported("more than 4096 live temporary registers"));
        }
        let register = self.count;
        self.count += 1;
        Ok(register)
    }

    fn temporary(&mut self) -> Result<u32> {
        let register = self.allocate()?;
        self.transient.push(register);
        Ok(register)
    }

    fn release(&mut self, mark: usize) {
        self.free.extend(self.transient.drain(mark..));
    }

    fn temp(&self, id: u32) -> Result<u32> {
        self.temps
            .get(&id)
            .copied()
            .ok_or_else(|| unsupported("unknown IR temporary"))
    }

    fn op(&mut self, opcode: O, operands: impl IntoIterator<Item = Operand>) {
        self.instructions
            .push(Instruction::Operation(Operation::new(
                opcode,
                operands.into_iter().collect(),
            )));
    }
}

/// Applies modifiers to immediates, which drivers may otherwise ignore. Only
/// floats have modifiers here.
fn fold_modifiers(instruction: &mut Instruction) {
    let Instruction::Operation(operation) = instruction else {
        return;
    };
    for operand in &mut operation.operands {
        fold_operand_modifiers(operand);
    }
}

pub(super) fn fold_operand_modifiers(operand: &mut Operand) {
    let bits = match &mut operand.kind {
        OperandKind::Immediate(value) => std::slice::from_mut(value),
        OperandKind::Immediate4(values) => values.as_mut_slice(),
        OperandKind::Register { .. } => return,
    };
    for value in bits {
        if operand.absolute {
            *value &= !SIGN;
        }
        if operand.negate {
            *value ^= SIGN;
        }
    }
    operand.absolute = false;
    operand.negate = false;
}

/// The sign bit of a float.
const SIGN: u32 = 1 << 31;

fn bad_flow() -> Error {
    unsupported("invalid structured control flow")
}

fn unsupported(reason: impl Into<String>) -> Error {
    Error::Unsupported(reason.into())
}

fn lookup<T: Copy>(values: &[T], index: usize, what: &str) -> Result<T> {
    values
        .get(index)
        .copied()
        .ok_or_else(|| unsupported(format!("invalid {what} ID")))
}

fn width(width: u8) -> Result<()> {
    if !(1..=4).contains(&width) {
        return Err(unsupported(format!("invalid expression width {width}")));
    }
    Ok(())
}

fn mask(width: u8) -> ComponentMask {
    ComponentMask::from_bits((1 << u32::from(width.min(4))) - 1)
}

fn reg<const N: usize>(file: R, indices: [u32; N], components: Components) -> Operand {
    indexed(
        file,
        indices.into_iter().map(Index::Immediate).collect(),
        components,
    )
}

fn indexed(file: R, indices: Vec<Index>, components: Components) -> Operand {
    Operand {
        kind: OperandKind::Register { file, indices },
        components,
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    }
}

fn imm(bits: u32) -> Operand {
    Operand {
        kind: OperandKind::Immediate(bits),
        components: Components::Scalar,
        ..reg(R::Null, [], Components::None)
    }
}

fn float(number: f32) -> Operand {
    imm(number.to_bits())
}

fn imm4(bits: [u32; 4]) -> Operand {
    Operand {
        kind: OperandKind::Immediate4(bits),
        components: Components::Swizzle(Component::ALL),
        ..reg(R::Null, [], Components::None)
    }
}

fn null() -> Operand {
    reg(R::Null, [], Components::None)
}

fn temp_src(register: u32, width: u8) -> Operand {
    reg(
        R::Temp,
        [register],
        if width == 1 {
            Components::Select(Component::X)
        } else {
            Components::Swizzle(Component::ALL)
        },
    )
}

fn temp_dest(register: u32, mask: ComponentMask) -> Operand {
    reg(R::Temp, [register], Components::Mask(mask))
}

fn swizzle(mut operand: Operand, lanes: &[u8]) -> Result<Operand> {
    let first = lanes
        .first()
        .copied()
        .ok_or_else(|| unsupported("empty swizzle"))?;
    let pick = |lane: u8| usize::from(lane);
    match (&mut operand.kind, operand.components) {
        (OperandKind::Immediate(_), _) | (_, Components::Scalar | Components::Select(_)) => {}
        (OperandKind::Immediate4(bits), _) => {
            let mut picked = [0; 4];
            for (target, source) in picked
                .iter_mut()
                .zip(lanes.iter().copied().chain(std::iter::repeat(first)))
            {
                *target = *bits
                    .get(pick(source))
                    .ok_or_else(|| unsupported("swizzle component"))?;
            }
            *bits = picked;
        }
        (_, Components::Swizzle(old)) => {
            let mut selected = Component::ALL;
            for (lane, source) in selected
                .iter_mut()
                .zip(lanes.iter().copied().chain(std::iter::repeat(first)))
            {
                *lane = *old
                    .get(pick(source))
                    .ok_or_else(|| unsupported("swizzle component"))?;
            }
            operand.components = if lanes.len() == 1 {
                Components::Select(
                    *selected
                        .first()
                        .ok_or_else(|| unsupported("swizzle component"))?,
                )
            } else {
                Components::Swizzle(selected)
            };
        }
        _ => return Err(unsupported("swizzle of a non-source operand")),
    }
    Ok(operand)
}

fn literal(expr: &Expr) -> Option<u32> {
    if let ExprKind::Literal(bits) = &expr.kind
        && let [bit] = bits.as_slice()
    {
        Some(*bit)
    } else {
        None
    }
}
