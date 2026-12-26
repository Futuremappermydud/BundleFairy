use bundle_fairy_core::Result;

use crate::{
    ir::{
        Binary as B, Comparison as C, Expr, ExprKind as E, Function as F, Place, Sample,
        SampleMode, Scalar as S, TextureShape, Unary,
    },
    sm5::{
        Component, Components, Control, Dimension, Index, InfoReturn, Instruction, Opcode as O,
        Operand, OperandKind, Operation, RegisterFile as R, ResourceShape, ReturnType, Stage,
    },
};

use super::{
    Code, Stereo,
    bindings::{CAMERA_POSITION, SCALE_OFFSET, dimension, stereo_row},
    float, fold_operand_modifiers, imm, imm4, indexed, literal, lookup, mask, null, reg,
    scan::address,
    swizzle, temp_dest, temp_src, unsupported,
};

impl Code<'_> {
    pub(super) fn eval(&mut self, expr: &Expr) -> Result<Operand> {
        match &expr.kind {
            E::Literal(bits) if bits.len() == expr.width() => {
                if let [bit] = bits.as_slice() {
                    return Ok(imm(*bit));
                }
                let mut values = [0; 4];
                for (value, bit) in values.iter_mut().zip(bits) {
                    *value = *bit;
                }
                return Ok(imm4(values));
            }
            E::Read(place) => return self.read(place, expr.ty.width),
            E::Swizzle(inner, lanes) => {
                if lanes.len() != expr.width() || lanes.iter().any(|lane| *lane >= inner.ty.width) {
                    return Err(unsupported("invalid IR swizzle"));
                }
                return swizzle(self.eval(inner)?, lanes);
            }
            E::Bits(inner) if inner.width() == expr.width() => {
                let operand = self.eval(inner)?;
                return self.materialize(operand, expr.ty.width);
            }
            E::Convert(inner) if inner.ty == expr.ty => return self.eval(inner),
            E::Unary(Unary::Negate, inner) if expr.ty.scalar == S::Float => {
                let mut source = self.eval(inner)?;
                source.negate = !source.negate;
                return Ok(source);
            }
            _ => {}
        }
        let register = self.temporary()?;
        let mark = self.transient.len();
        let dest = temp_dest(register, mask(expr.ty.width));
        let result = temp_src(register, expr.ty.width);
        match &expr.kind {
            E::Vector(parts) => {
                let mut next = 0;
                for part in parts {
                    let end = next + part.ty.width;
                    if end > expr.ty.width {
                        return Err(unsupported("invalid vector constructor"));
                    }
                    let source = self.eval(part)?;
                    let lanes: Vec<_> = (0_u8..4)
                        .map(|lane| lane.saturating_sub(next).min(part.ty.width - 1))
                        .collect();
                    let dest = temp_dest(
                        register,
                        crate::sm5::ComponentMask::from_bits(mask(end).bits() & !mask(next).bits()),
                    );
                    self.op(O::Mov, [dest, swizzle(source, &lanes)?]);
                    next = end;
                    self.release(mark);
                }
                if next != expr.ty.width {
                    return Err(unsupported("incomplete vector constructor"));
                }
            }
            E::Convert(inner) if inner.width() == expr.width() => {
                // Float-to-int: D3D11 ftoi/ftou truncate, map NaN to 0 and clamp overflow (GLSL is undefined).
                let op = match (inner.ty.scalar, expr.ty.scalar) {
                    (S::Float, S::Int) => O::Ftoi,
                    (S::Float, S::Uint) => O::Ftou,
                    (S::Int, S::Float) => O::Itof,
                    (S::Uint, S::Float) => O::Utof,
                    _ => O::Mov,
                };
                let source = self.eval(inner)?;
                self.op(op, [dest, source]);
            }
            E::Unary(unary, inner) => {
                let source = self.eval(inner)?;
                self.op(
                    match unary {
                        Unary::Negate => O::Ineg,
                        Unary::Not => O::Not,
                    },
                    [dest, source],
                );
            }
            E::Binary(binary, left, right) => {
                self.binary(*binary, expr.ty.scalar, expr.ty.width, dest, left, right)?
            }
            E::Call(function, arguments) => {
                self.function(*function, dest, expr.ty.width, arguments)?
            }
            E::Compare(compare, left, right) => {
                let op = match (left.ty.scalar, compare) {
                    (S::Float, C::Equal) => O::Eq,
                    (S::Float, C::NotEqual) => O::Ne,
                    (S::Float, C::Less) => O::Lt,
                    (S::Float, C::GreaterEqual) => O::Ge,
                    (_, C::Equal) => O::Ieq,
                    (_, C::NotEqual) => O::Ine,
                    (S::Int, C::Less) => O::Ilt,
                    (S::Int, C::GreaterEqual) => O::Ige,
                    (S::Uint, C::Less) => O::Ult,
                    (S::Uint, C::GreaterEqual) => O::Uge,
                };
                let left = self.eval(left)?;
                let right = self.eval(right)?;
                self.op(op, [dest, left, right]);
            }
            E::Select(condition, yes, no) => {
                let cond = self.condition(condition)?;
                let yes = self.eval(yes)?;
                let no = self.eval(no)?;
                self.op(O::Movc, [dest, cond, yes, no]);
            }
            E::Sample(sample) => self.sample(dest, sample)?,
            E::TextureSize { texture, level } => {
                self.texture_size(register, expr.ty.width, *texture, level)?
            }
            _ => return Err(unsupported("malformed IR expression")),
        }
        self.release(mark);
        Ok(result)
    }

    fn binary(
        &mut self,
        binary: B,
        scalar: S,
        width: u8,
        dest: Operand,
        left: &Expr,
        right: &Expr,
    ) -> Result<()> {
        let a = self.eval(left)?;
        let mut b = self.eval(right)?;
        let opcode = match (binary, scalar) {
            (B::Add, S::Float) => O::Add,
            (B::Subtract, S::Float) => {
                b.negate = !b.negate;
                O::Add
            }
            (B::Multiply, S::Float) => O::Mul,
            (B::Divide, S::Float) => O::Div,
            (B::Add, _) => O::Iadd,
            (B::Subtract, _) => {
                let temp = self.temporary()?;
                self.op(O::Ineg, [temp_dest(temp, mask(width)), b]);
                b = temp_src(temp, width);
                O::Iadd
            }
            (B::Multiply, _) => {
                self.op(O::Imul, [null(), dest, a, b]);
                return Ok(());
            }
            (B::Divide | B::Remainder, S::Uint) => {
                // Integer division by zero: D3D11 udiv yields 0xFFFFFFFF and dividend (GLSL leaves it undefined).
                let targets = if binary == B::Divide {
                    [dest, null()]
                } else {
                    [null(), dest]
                };
                self.op(O::Udiv, targets.into_iter().chain([a, b]));
                return Ok(());
            }
            (B::Divide | B::Remainder, S::Int) => {
                return self.signed_divide(binary == B::Remainder, width, dest, a, b);
            }
            (B::Remainder, S::Float) => {
                // Float `%`: match GLSL mod(a, b) = a - floor(a / b) * b for negative values.
                let quotient = self.temporary()?;
                let target = temp_dest(quotient, mask(width));
                let value = temp_src(quotient, width);
                self.op(O::Div, [target.clone(), a.clone(), b.clone()]);
                self.op(O::RoundNi, [target.clone(), value.clone()]);
                self.op(O::Mul, [target, value.clone(), b]);
                let mut minus = value;
                minus.negate = true;
                self.op(O::Add, [dest, a, minus]);
                return Ok(());
            }
            (B::And, S::Int | S::Uint) => O::And,
            (B::Or, S::Int | S::Uint) => O::Or,
            (B::Xor, S::Int | S::Uint) => O::Xor,
            // Shifts: D3D11 masks shift counts to 0..31; GLSL shifts outside 0..31 are undefined.
            (B::ShiftLeft, S::Int | S::Uint) => O::Ishl,
            (B::ShiftRight, S::Int) => O::Ishr,
            (B::ShiftRight, S::Uint) => O::Ushr,
            _ => return Err(unsupported("bitwise arithmetic on floats")),
        };
        self.op(opcode, [dest, a, b]);
        Ok(())
    }

    fn signed_divide(
        &mut self,
        remainder: bool,
        width: u8,
        dest: Operand,
        a: Operand,
        b: Operand,
    ) -> Result<()> {
        // Unsigned magnitudes cover INT_MIN too. The remainder takes the dividend's sign.
        let mut magnitude = |value: Operand| -> Result<(Operand, Operand)> {
            let sign = self.temporary()?;
            let absolute = self.temporary()?;
            let sign_value = temp_src(sign, width);
            let absolute_value = temp_src(absolute, width);
            self.op(
                O::Ishr,
                [temp_dest(sign, mask(width)), value.clone(), imm(31)],
            );
            self.op(O::Ineg, [temp_dest(absolute, mask(width)), value.clone()]);
            self.op(
                O::Movc,
                [
                    temp_dest(absolute, mask(width)),
                    sign_value.clone(),
                    absolute_value.clone(),
                    value,
                ],
            );
            Ok((sign_value, absolute_value))
        };
        let (sign_a, a) = magnitude(a)?;
        let (sign_b, b) = magnitude(b)?;
        let quotient = self.temporary()?;
        let quotient_dest = temp_dest(quotient, mask(width));
        let quotient = temp_src(quotient, width);
        let negative = self.temporary()?;
        let negative_dest = temp_dest(negative, mask(width));
        let negative = temp_src(negative, width);
        let sign = if remainder {
            self.op(O::Udiv, [null(), quotient_dest, a, b]);
            sign_a
        } else {
            self.op(O::Udiv, [quotient_dest, null(), a, b]);
            let sign = self.temporary()?;
            self.op(O::Xor, [temp_dest(sign, mask(width)), sign_a, sign_b]);
            temp_src(sign, width)
        };
        self.op(O::Ineg, [negative_dest, quotient.clone()]);
        self.op(O::Movc, [dest, sign, negative, quotient]);
        Ok(())
    }

    fn function(&mut self, function: F, dest: Operand, width: u8, args: &[Expr]) -> Result<()> {
        match (function, args) {
            (F::Dot, [a, b]) => {
                let op = match a.ty.width {
                    1 => O::Mul,
                    2 => O::Dp2,
                    3 => O::Dp3,
                    4 => O::Dp4,
                    _ => return Err(unsupported("dot product width")),
                };
                let a = self.eval(a)?;
                let b = self.eval(b)?;
                self.op(op, [dest, a, b]);
            }
            (F::Min | F::Max, [a, b]) => {
                // NaN in min/max: D3D11 returns the non-NaN operand (GLSL leaves NaN unspecified).
                let opcode = match (function, a.ty.scalar) {
                    (F::Min, S::Float) => O::Min,
                    (F::Max, S::Float) => O::Max,
                    (F::Min, S::Int) => O::Imin,
                    (F::Max, S::Int) => O::Imax,
                    (F::Min, S::Uint) => O::Umin,
                    _ => O::Umax,
                };
                let left = self.eval(a)?;
                let right = self.eval(b)?;
                self.op(opcode, [dest, left, right]);
            }
            (F::Sin | F::Cos, [angle]) => {
                let angle = self.eval(angle)?;
                let targets = if function == F::Sin {
                    [dest, null()]
                } else {
                    [null(), dest]
                };
                self.op(O::Sincos, targets.into_iter().chain([angle]));
            }
            (F::Abs, [value]) => {
                let mut source = self.eval(value)?;
                if value.ty.scalar == S::Int {
                    let temp = self.temporary()?;
                    self.op(O::Ineg, [temp_dest(temp, mask(width)), source.clone()]);
                    self.op(O::Imax, [dest, source, temp_src(temp, width)]);
                } else {
                    if value.ty.scalar == S::Float {
                        source.absolute = true;
                        source.negate = false;
                    }
                    self.op(O::Mov, [dest, source]);
                }
            }
            (F::ToDirect3d, [value]) if width == 4 => {
                let source = self.eval(value)?;
                let xyz = self.temporary()?;
                let mut minus_z = swizzle(source.clone(), &[2])?;
                minus_z.negate = !minus_z.negate;
                self.op(
                    O::Add,
                    [
                        temp_dest(xyz, mask(1)),
                        swizzle(source.clone(), &[3])?,
                        minus_z,
                    ],
                );
                self.op(
                    O::Mul,
                    [temp_dest(xyz, mask(1)), temp_src(xyz, 1), float(0.5)],
                );
                let vector = self.temporary()?;
                self.op(
                    O::Mul,
                    [
                        temp_dest(vector, mask(4)),
                        source,
                        imm4([
                            1.0_f32.to_bits(),
                            (-1.0_f32).to_bits(),
                            1.0_f32.to_bits(),
                            1.0_f32.to_bits(),
                        ]),
                    ],
                );
                self.op(
                    O::Mov,
                    [
                        temp_dest(vector, crate::sm5::ComponentMask::from_bits(4)),
                        temp_src(xyz, 1),
                    ],
                );
                self.op(O::Mov, [dest, temp_src(vector, 4)]);
            }
            (function, [value]) => {
                let opcode = match function {
                    F::Ceil => O::RoundPi,
                    F::DerivativeX if self.module.stage == Stage::Pixel => O::DerivRtx,
                    F::DerivativeY if self.module.stage == Stage::Pixel => O::DerivRty,
                    F::Exp2 => O::Exp,
                    F::Floor => O::RoundNi,
                    F::Fract => O::Frc,
                    F::InverseSqrt => O::Rsq,
                    F::Log2 => O::Log,
                    F::RoundEven => O::RoundNe,
                    F::Sqrt => O::Sqrt,
                    F::Truncate => O::RoundZ,
                    _ => return Err(unsupported(format!("invalid arguments to {function:?}"))),
                };
                let source = self.eval(value)?;
                self.op(opcode, [dest, source]);
            }
            _ => return Err(unsupported(format!("invalid arguments to {function:?}"))),
        }
        Ok(())
    }

    fn read(&mut self, place: &Place, width: u8) -> Result<Operand> {
        let components = if width == 1 {
            Components::Select(Component::X)
        } else {
            Components::Swizzle(Component::ALL)
        };
        match place {
            Place::Temp { register, .. } => Ok(temp_src(self.temp(*register)?, width)),
            Place::Scratch(id) => self
                .scratch
                .get(id)
                .map(|temp| temp_src(*temp, width))
                .ok_or_else(|| unsupported("scratch read without a live value")),
            Place::Indexable { register, row } => {
                let row = self.indexable(*register, row)?;
                Ok(indexed(
                    R::IndexableTemp,
                    vec![Index::Immediate(*register), row],
                    components,
                ))
            }
            Place::Immediates(row) => {
                let row = self.index(row, 0, self.module.immediates.len() as u32)?;
                Ok(indexed(R::ImmediateConstantBuffer, vec![row], components))
            }
            Place::Input(index) => Ok(reg(
                R::Input,
                [lookup(&self.interface.input_regs, *index, "input")?],
                components,
            )),
            Place::Output(index) => self.mirror(Some(*index), width),
            Place::Position => self.mirror(None, width),
            Place::FragCoord => {
                let slot = self
                    .interface
                    .frag_coord
                    .ok_or_else(|| unsupported("missing pixel position"))?;
                Ok(reg(R::Input, [slot], components))
            }
            Place::GlFragCoord => {
                let source = self
                    .gl_frag_coord
                    .clone()
                    .ok_or_else(|| unsupported("missing GL pixel position"))?;
                if width == 1 {
                    swizzle(source, &[0])
                } else {
                    Ok(source)
                }
            }
            Place::FrontFacing => self
                .front_face
                .clone()
                .ok_or_else(|| unsupported("missing front face input")),
            Place::VertexId => self.system(self.interface.vertex_id),
            Place::InstanceId => match &self.instance {
                Some(value) => Ok(value.clone()),
                None => self.system(self.interface.instance_id),
            },
            Place::Eye => self.eye(),
            Place::Uniform { uniform, row } => {
                let (slot, member) = self
                    .bindings
                    .uniforms
                    .get(*uniform)
                    .ok_or_else(|| unsupported("invalid uniform ID"))?;
                let (slot, offset) = (*slot, member.offset);
                let lanes = u32::from(member.columns);
                if u32::from(width) > lanes {
                    return Err(unsupported("read beyond a uniform's width"));
                }
                let rows = member.array_size.max(1) * if member.is_matrix { 4 } else { 1 };
                if self.options.stereo == Stereo::Instanced && member.name == SCALE_OFFSET {
                    return Ok(imm4([1.0_f32.to_bits(), 1.0_f32.to_bits(), 0, 0]));
                }
                let index = match row {
                    Some(row) => self.index(row, offset / 16, rows)?,
                    None => Index::Immediate(offset / 16),
                };
                let offset = ((offset % 16) / 4) as u8;
                let operand = self.constant(slot, index, Components::Swizzle(Component::ALL));
                swizzle(operand, &(offset..offset + width).collect::<Vec<_>>())
            }
            Place::Block { block, row } => {
                let slot = lookup(&self.bindings.blocks, *block, "instancing buffer")?;
                let rows = self
                    .bindings
                    .buffers
                    .get(slot as usize)
                    .ok_or_else(|| unsupported("invalid instancing slot"))?
                    .size
                    / 16;
                let row = self.index(row, 0, rows)?;
                Ok(self.constant(slot, row, components))
            }
            Place::StereoMatrix { name, row } => {
                let start = stereo_row(name)
                    .ok_or_else(|| unsupported(format!("invalid stereo matrix {name}")))?;
                let index = self.index(row, start, 8)?;
                self.globals(index, components)
            }
            Place::StereoPosition => {
                let eye = self.eye()?;
                let row = self.relative(eye, stereo_row(CAMERA_POSITION).unwrap_or_default())?;
                self.globals(row, components)
            }
            Place::StereoPositionAt(eye) => {
                let row = self.index(eye, stereo_row(CAMERA_POSITION).unwrap_or_default(), 2)?;
                self.globals(row, components)
            }
            Place::Word { buffer, index } if width == 1 => self.structured(*buffer, index),
            _ => Err(unsupported(format!("reading {place:?}"))),
        }
    }

    fn mirror(&self, place: Option<usize>, width: u8) -> Result<Operand> {
        self.mirrored
            .get(&place)
            .map(|temp| temp_src(*temp, width))
            .ok_or_else(|| unsupported("no readable copy of shader output"))
    }

    fn eye(&self) -> Result<Operand> {
        self.eye
            .clone()
            .ok_or_else(|| unsupported("missing stereo eye"))
    }

    fn constant(&mut self, slot: u32, row: Index, components: Components) -> Operand {
        if matches!(row, Index::Relative { .. }) {
            self.bindings.dynamic.insert(slot);
        }
        indexed(
            R::ConstantBuffer,
            vec![Index::Immediate(slot), row],
            components,
        )
    }

    fn globals(&mut self, row: Index, components: Components) -> Result<Operand> {
        let slot = self
            .bindings
            .globals
            .ok_or_else(|| unsupported("missing UnityStereoGlobals"))?;
        Ok(self.constant(slot, row, components))
    }

    pub(super) fn indexable(&mut self, register: u32, row: &Expr) -> Result<Index> {
        let rows = self
            .module
            .indexable
            .iter()
            .find(|(known, _)| *known == register)
            .map(|(_, rows)| *rows)
            .ok_or_else(|| unsupported("undeclared indexable temporary"))?;
        self.index(row, 0, rows)
    }

    fn index(&mut self, value: &Expr, start: u32, rows: u32) -> Result<Index> {
        if value.ty.width != 1 || value.ty.scalar == S::Float || rows == 0 {
            return Err(unsupported("invalid register index"));
        }
        if let Some(row) = literal(value) {
            if row >= rows {
                return Err(unsupported("constant register index out of range"));
            }
            return Ok(Index::Immediate(start + row));
        }
        let (base, offset) = match &value.kind {
            E::Binary(B::Add, base, offset) if literal(offset).is_some() => (
                base.as_ref(),
                start.wrapping_add(literal(offset).unwrap_or_default()),
            ),
            _ => (value, start),
        };
        let source = self.eval(base)?;
        self.relative(source, offset)
    }

    fn relative(&mut self, mut source: Operand, offset: u32) -> Result<Index> {
        if !matches!(source.register(), Some((R::Temp, Some(_))))
            || !matches!(source.components, Components::Select(_))
            || source.negate
            || source.absolute
        {
            let temp = self.temporary()?;
            self.op(O::Mov, [temp_dest(temp, mask(1)), source]);
            source = temp_src(temp, 1);
        }
        Ok(Index::Relative {
            base: Box::new(source),
            offset: (offset != 0).then_some(offset),
        })
    }

    fn materialize(&mut self, mut operand: Operand, width: u8) -> Result<Operand> {
        if !operand.negate && !operand.absolute {
            return Ok(operand);
        }
        if matches!(operand.kind, OperandKind::Register { .. }) {
            let temp = self.temporary()?;
            self.op(O::Mov, [temp_dest(temp, mask(width)), operand]);
            Ok(temp_src(temp, width))
        } else {
            fold_operand_modifiers(&mut operand);
            Ok(operand)
        }
    }

    fn resource(&self, index: usize) -> Result<(Operand, TextureShape)> {
        let binding = self
            .bindings
            .textures
            .get(index)
            .ok_or_else(|| unsupported("invalid texture ID"))?;
        Ok((
            reg(
                R::Resource,
                [binding.register],
                Components::Swizzle(Component::ALL),
            ),
            binding.texture.shape,
        ))
    }

    fn sample(&mut self, dest: Operand, sample: &Sample) -> Result<()> {
        let (resource, shape) = self.resource(sample.texture)?;
        let screen = lookup(&self.bindings.screen, sample.texture, "texture")?;
        let fetch = matches!(sample.mode, SampleMode::Fetch(_));
        let comparison = matches!(
            sample.mode,
            SampleMode::Compare(_) | SampleMode::CompareLevelZero(_)
        );
        let vs = self.module.stage == Stage::Vertex;
        let expected = if screen { 3 } else { coordinates(shape) };
        if sample.coordinates.ty.width != expected {
            return Err(unsupported("texture coordinate width"));
        }
        if (fetch
            && (matches!(shape, TextureShape::Cube | TextureShape::CubeArray)
                || sample.coordinates.ty.scalar == S::Float))
            || (!fetch && sample.coordinates.ty.scalar != S::Float)
            || (comparison && shape == TextureShape::D3)
        {
            return Err(unsupported(
                "texture operation is incompatible with its coordinates or dimension",
            ));
        }
        let mut coord = self.eval(&sample.coordinates)?;
        coord = self.materialize(coord, expected)?;
        let mut scale = None;
        if screen {
            let layer = swizzle(coord.clone(), &[2])?;
            let eye = if fetch {
                layer
            } else {
                let temp = self.temporary()?;
                self.op(O::RoundNe, [temp_dest(temp, mask(1)), layer]);
                self.op(O::Ftou, [temp_dest(temp, mask(1)), temp_src(temp, 1)]);
                temp_src(temp, 1)
            };
            let row = self.relative(eye, stereo_row(SCALE_OFFSET).unwrap_or_default())?;
            let xy_zw = self.globals(row, Components::Swizzle(Component::ALL))?;
            scale = Some(xy_zw.clone());
            if let SampleMode::Fetch(level) = &sample.mode {
                let level_operand = self.eval(level)?;
                let level = self.materialize(level_operand, level.ty.width)?;
                let dims = self.temporary()?;
                self.resinfo(
                    temp_dest(dims, mask(2)),
                    level,
                    resource.clone(),
                    shape,
                    InfoReturn::Float,
                );
                let origin = self.temporary()?;
                self.op(
                    O::Mul,
                    [
                        temp_dest(origin, mask(2)),
                        temp_src(dims, 2),
                        swizzle(xy_zw, &[2, 3])?,
                    ],
                );
                self.op(O::Ftou, [temp_dest(origin, mask(2)), temp_src(origin, 2)]);
                self.op(
                    O::Iadd,
                    [temp_dest(origin, mask(2)), coord, temp_src(origin, 2)],
                );
                coord = temp_src(origin, 2);
            } else {
                let packed = self.temporary()?;
                self.op(
                    O::Mad,
                    [
                        temp_dest(packed, mask(2)),
                        coord,
                        xy_zw.clone(),
                        swizzle(xy_zw, &[2, 3])?,
                    ],
                );
                coord = temp_src(packed, 2);
            }
        }
        let mut more = Vec::new();
        let opcode = match &sample.mode {
            SampleMode::Fetch(level) => {
                let temp = self.temporary()?;
                let width = coordinates(shape);
                self.op(O::Mov, [temp_dest(temp, mask(width)), coord]);
                if width == 2 {
                    self.op(
                        O::Mov,
                        [
                            temp_dest(temp, crate::sm5::ComponentMask::from_bits(4)),
                            imm(0),
                        ],
                    );
                }
                let level = self.eval(level)?;
                self.op(
                    O::Mov,
                    [
                        temp_dest(temp, crate::sm5::ComponentMask::from_bits(8)),
                        level,
                    ],
                );
                coord = temp_src(temp, 4);
                O::Ld
            }
            SampleMode::Implicit if vs => {
                more.push(float(0.0));
                O::SampleL
            }
            SampleMode::Implicit => O::Sample,
            SampleMode::Bias(bias) if !vs => {
                let operand = self.eval(bias)?;
                more.push(self.materialize(operand, bias.ty.width)?);
                O::SampleB
            }
            SampleMode::Level(level) => {
                let operand = self.eval(level)?;
                more.push(self.materialize(operand, level.ty.width)?);
                O::SampleL
            }
            SampleMode::Gradient(x, y) => {
                for gradient in [x, y] {
                    let width = if matches!(shape, TextureShape::D2 | TextureShape::D2Array) {
                        2
                    } else {
                        3
                    };
                    if gradient.ty.width != width {
                        return Err(unsupported("texture gradient width"));
                    }
                    let mut value = self.eval(gradient)?;
                    if let Some(scale) = &scale {
                        let temp = self.temporary()?;
                        self.op(O::Mul, [temp_dest(temp, mask(width)), value, scale.clone()]);
                        value = temp_src(temp, width);
                    }
                    more.push(self.materialize(value, width)?);
                }
                O::SampleD
            }
            SampleMode::Compare(value) if !vs => {
                let operand = self.eval(value)?;
                more.push(self.materialize(operand, value.ty.width)?);
                O::SampleC
            }
            SampleMode::Compare(value) | SampleMode::CompareLevelZero(value) => {
                let operand = self.eval(value)?;
                more.push(self.materialize(operand, value.ty.width)?);
                O::SampleCLz
            }
            _ => return Err(unsupported("texture bias outside the pixel stage")),
        };
        let mut operands = vec![dest, coord, resource];
        if !fetch {
            let sampler = self.bindings.sampler(sample.texture, comparison)?;
            operands.push(reg(R::Sampler, [sampler], Components::None));
        }
        operands.extend(more);
        let mut op = Operation::new(opcode, operands);
        op.offsets = sample.offset;
        self.instructions.push(Instruction::Operation(op));
        Ok(())
    }

    fn texture_size(&mut self, result: u32, width: u8, texture: usize, level: &Expr) -> Result<()> {
        let (resource, shape) = self.resource(texture)?;
        let screen = lookup(&self.bindings.screen, texture, "texture")?;
        let dimensions = match shape {
            TextureShape::D2 | TextureShape::Cube if !screen => 2,
            _ => 3,
        };
        if width > dimensions + 1 {
            return Err(unsupported("texture size result width"));
        }
        let level = self.eval(level)?;
        let temp = self.temporary()?;
        self.resinfo(
            temp_dest(temp, mask(4)),
            level,
            resource,
            shape,
            InfoReturn::Uint,
        );
        let source = temp_src(temp, 4);
        if screen {
            let eye = self.eye()?;
            let row = self.relative(eye, stereo_row(SCALE_OFFSET).unwrap_or_default())?;
            let scale = self.globals(row, Components::Swizzle(Component::ALL))?;
            self.op(O::Utof, [temp_dest(temp, mask(2)), source.clone()]);
            self.op(O::Mul, [temp_dest(temp, mask(2)), source.clone(), scale]);
            self.op(O::Ftou, [temp_dest(temp, mask(2)), source.clone()]);
            self.op(
                O::Mov,
                [
                    temp_dest(temp, crate::sm5::ComponentMask::from_bits(4)),
                    imm(2),
                ],
            );
        }
        let source = if width > dimensions && dimensions == 2 {
            swizzle(source, &[0, 1, 3])?
        } else {
            source
        };
        self.op(O::Mov, [temp_dest(result, mask(width)), source]);
        Ok(())
    }

    fn resinfo(
        &mut self,
        dest: Operand,
        level: Operand,
        resource: Operand,
        shape: TextureShape,
        kind: InfoReturn,
    ) {
        let mut op = Operation::new(O::Resinfo, vec![dest, level, resource]);
        op.control = Control::ResourceInfo(kind);
        if self.options.shader_model_5 || !self.bindings.structured.is_empty() {
            op.shape = Some(ResourceShape {
                dimension: dimension(shape),
                stride: 0,
            });
            op.return_type = Some([ReturnType::Float; 4]);
        }
        self.instructions.push(Instruction::Operation(op));
    }

    fn structured(&mut self, buffer: usize, index: &Expr) -> Result<Operand> {
        let (register, _) = self
            .bindings
            .structured
            .get(buffer)
            .ok_or_else(|| unsupported("invalid structured buffer ID"))?;
        let register = *register;
        let stride = lookup(&self.bindings.strides, buffer, "structured buffer")?;
        let result = self.temporary()?;
        let mark = self.transient.len();
        let (element, byte) = if let Some((element, _, words)) =
            address(index).filter(|(_, known, _)| *known == stride)
        {
            let element = self.eval(element)?;
            let byte = match words {
                Some(words) if literal(words).is_none() => {
                    let value = self.eval(words)?;
                    let temp = self.temporary()?;
                    self.op(O::Ishl, [temp_dest(temp, mask(1)), value, imm(2)]);
                    temp_src(temp, 1)
                }
                Some(words) => imm(literal(words).unwrap_or_default().wrapping_mul(4)),
                None => imm(0),
            };
            (element, byte)
        } else if stride == 4 {
            (self.eval(index)?, imm(0))
        } else {
            let value = self.eval(index)?;
            let element = self.temporary()?;
            let offset = self.temporary()?;
            let target = temp_dest(offset, mask(1));
            let byte = temp_src(offset, 1);
            self.op(
                O::Udiv,
                [
                    temp_dest(element, mask(1)),
                    target.clone(),
                    value,
                    imm(stride / 4),
                ],
            );
            self.op(O::Ishl, [target, byte.clone(), imm(2)]);
            (temp_src(element, 1), byte)
        };
        let resource = reg(R::Resource, [register], Components::Swizzle(Component::ALL));
        let mut op = Operation::new(
            O::LdStructured,
            vec![temp_dest(result, mask(1)), element, byte, resource],
        );
        op.shape = Some(ResourceShape {
            dimension: Dimension::StructuredBuffer,
            stride,
        });
        op.return_type = Some([ReturnType::Mixed; 4]);
        self.instructions.push(Instruction::Operation(op));
        self.release(mark);
        Ok(temp_src(result, 1))
    }
}

fn coordinates(shape: TextureShape) -> u8 {
    match shape {
        TextureShape::D2 => 2,
        TextureShape::CubeArray => 4,
        _ => 3,
    }
}
