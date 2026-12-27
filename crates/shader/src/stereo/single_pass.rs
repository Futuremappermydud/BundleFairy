//! Replaces Unity's instanced eye selection with the eye of the current draw.

use std::collections::BTreeSet;

use super::*;

/// Unity's vertex shaders pass the eye to geometry shaders by this name. It stays
/// there as an ordinary value.
const VERTEX_EYE: &str = "BLENDINDICES";

#[derive(Debug, Clone, Default)]
pub struct SinglePassInput {
    /// Binding of UnityStereoGlobals, when it is present.
    pub globals: Option<u32>,
    /// Bindings of Unity screen textures that have one slice per eye.
    pub screen_textures: Vec<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SinglePassOutput {
    pub container: Vec<u8>,
    /// Binding of a newly declared UnityStereoEyeIndex.
    pub added_eye: Option<u32>,
    /// Binding of a newly declared UnityStereoGlobals.
    pub added_globals: Option<u32>,
}

/// Rewrites one Unity SPI program for a per-eye draw on a double-wide target.
pub fn single_pass(container: &[u8], input: &SinglePassInput) -> Result<SinglePassOutput> {
    let chunks = dxbc::chunks(container)?;
    let mut program = decode_program(&chunks)?;
    match program.stage {
        Stage::Compute => return Err(unsupported("single-pass stereo for cs")),
        Stage::Geometry => {
            check_geometry(&program)?;
        }
        _ => {}
    }
    let mut signatures = Vec::new();
    let mut input_eye = None;
    let mut vertex_eye = None;
    let mut output_eye = None;
    let mut instance = None;
    let mut instance_output = None;
    let mut keep_feature = false;
    for chunk in &chunks {
        let Some(direction) = SignatureDirection::of(chunk.tag) else {
            continue;
        };
        let mut signature = Signature::decode(chunk.tag, chunk.data)?;
        let mut elements = Vec::new();
        for item in signature.elements {
            if item.system == SignatureSemantic::RenderTargetArrayIndex
                || item.name.eq_ignore_ascii_case("SV_RenderTargetArrayIndex")
                || item.name.eq_ignore_ascii_case(EYE_SEMANTIC)
            {
                let lane = if direction == SignatureDirection::Input {
                    &mut input_eye
                } else {
                    &mut output_eye
                };
                if lane.replace(Lane::from_element(&item)?).is_some() {
                    return Err(unsupported("several interstage eye values"));
                }
                continue;
            }
            if item.system == SignatureSemantic::InstanceId
                || item.name.eq_ignore_ascii_case("SV_InstanceID")
            {
                match (program.stage, direction) {
                    (_, SignatureDirection::Input) => instance = Some(Lane::from_element(&item)?),
                    (
                        Stage::Vertex | Stage::Domain | Stage::Geometry,
                        SignatureDirection::Output,
                    ) => instance_output = Some(Lane::from_element(&item)?),
                    _ => {}
                }
            }
            if direction == SignatureDirection::Input && item.name.eq_ignore_ascii_case(VERTEX_EYE)
            {
                vertex_eye = Lane::from_element(&item).ok();
            }
            keep_feature |= item.system == SignatureSemantic::ViewportArrayIndex;
            elements.push(item);
        }
        signature.elements = elements;
        signatures.push((chunk.tag, direction, signature));
    }
    // Outside of the control point phase, which is refused, a hull shader's
    // outputs belong to the patch.
    let output_eye = output_eye.filter(|_| program.stage != Stage::Hull);
    check_computed(
        &program,
        [input_eye, instance],
        [output_eye, instance_output],
    )?;
    let input_file = input_file(program.stage);
    let first_slot = next_slot(&program);
    let mut rewrite = Rewrite {
        input_eye,
        output_eye,
        instance,
        instance_output,
        input_file,
        eye: None,
        globals: input.globals,
        first_slot,
    };
    let mut used_instance = false;
    let mut temps = 0;
    let mut next_temp = 0;
    let mut coord_temp = None;
    let mut inst_temp = None;
    let mut code = Vec::new();
    // Temporary components that hold the instance id as it came in.
    let mut copies = BTreeSet::new();
    let mut instructions = program.instructions.drain(..).peekable();
    while let Some(mut instruction) = instructions.next() {
        let mut pass_on = None;
        match &mut instruction {
            Instruction::Declaration(Declaration::Temps(count)) => {
                if coord_temp.is_some() || inst_temp.is_some() {
                    return Err(Error::Malformed("dcl_temps after shader operations".into()));
                }
                temps = *count;
                next_temp = *count;
            }
            Instruction::Declaration(Declaration::Input { register, .. })
                if remove_lane(input_eye, register, input_file)? =>
            {
                continue;
            }
            Instruction::Declaration(Declaration::Output { register, .. })
                if remove_lane(output_eye, register, RegisterFile::Output)? =>
            {
                continue;
            }
            Instruction::Declaration(Declaration::Resource {
                dimension,
                register,
                ..
            }) if screen_resource(input, register) => {
                if *dimension != Dimension::Texture2dArray {
                    return Err(unsupported("screen texture is not a 2D array"));
                }
                *dimension = Dimension::Texture2d;
            }
            Instruction::Operation(operation) => {
                // It reads its inputs from another register file.
                if operation.opcode == Opcode::HsControlPointPhase {
                    return Err(unsupported(
                        "single-pass stereo for a hull control point phase",
                    ));
                }
                if let Some(lane) = output_eye
                    && operation
                        .operands
                        .iter()
                        .take(operation.opcode.destinations())
                        .any(|operand| lane.overlaps(operand, RegisterFile::Output))
                {
                    if matches!(
                        operation.opcode,
                        Opcode::Mov
                            | Opcode::And
                            | Opcode::Ushr
                            | Opcode::Ishr
                            | Opcode::Ishl
                            | Opcode::Or
                            | Opcode::Xor
                    ) && operation
                        .operands
                        .first()
                        .is_some_and(|operand| operand.components == Components::Mask(mask(lane.1)))
                    {
                        // A temporary is taken to hold the eye.
                        let is_eye = |source: &Operand| {
                            matches!(source.register(), Some((RegisterFile::Temp, _)))
                                || [input_eye, instance, vertex_eye]
                                    .iter()
                                    .flatten()
                                    .any(|lane| lane.is(source, input_file))
                        };
                        if !writes_zero(operation) && !operation.operands.iter().skip(1).any(is_eye)
                        {
                            return Err(unsupported("output slice other than the eye"));
                        }
                        continue;
                    }
                    return Err(unsupported("combined output write of the stereo eye"));
                }
                let mut alloc = || -> Result<u32> {
                    let reg = next_temp;
                    next_temp = next_temp
                        .checked_add(1)
                        .filter(|count| *count <= MAX_TEMPS)
                        .ok_or_else(|| {
                            unsupported("no free temporary register for single-pass stereo")
                        })?;
                    Ok(reg)
                };
                if let (Some(lane), Some(out)) = (instance, instance_output)
                    && program.stage == Stage::Vertex
                {
                    pass_on = copied_instance(&mut copies, operation, lane, out, input_file);
                }
                if pass_on.is_some() {
                    used_instance = true;
                    for operand in &mut operation.operands {
                        rewrite.eye_operand(operand)?;
                    }
                } else if let Some(lane) = instance
                    && rewrite.shifted_eye(operation, lane, instructions.peek())?
                {
                    instructions.next();
                } else {
                    used_instance |= rewrite.operation(operation, &mut inst_temp, &mut alloc)?;
                }
                if operation
                    .operands
                    .iter()
                    .any(|operand| screen_resource(input, operand))
                {
                    if matches!(program.stage, Stage::Hull) {
                        return Err(unsupported("screen texture in a hull shader"));
                    }
                    let temp = match coord_temp {
                        Some(temp) => temp,
                        None => {
                            let temp = alloc()?;
                            coord_temp = Some(temp);
                            temp
                        }
                    };
                    code.extend(
                        rewrite
                            .pack_coordinates(operation, temp)?
                            .map(Instruction::Operation),
                    );
                }
            }
            _ => {}
        }
        code.push(instruction);
        code.extend(pass_on.map(Instruction::Operation));
    }
    drop(instructions);
    // The other stages have to keep matching the one before them.
    if !used_instance
        && matches!(program.stage, Stage::Vertex | Stage::Pixel)
        && let Some(lane) = instance
    {
        code.retain(|instruction| {
            !matches!(instruction, Instruction::Declaration(Declaration::Input { register, .. })
                if register.components == Components::Mask(mask(lane.1))
                    && lane.overlaps(register, RegisterFile::Input))
        });
        for (_, direction, signature) in &mut signatures {
            if *direction == SignatureDirection::Input {
                signature.elements.retain(|item| {
                    item.system != SignatureSemantic::InstanceId
                        && !(program.stage == Stage::Pixel
                            && item.name.eq_ignore_ascii_case("SV_InstanceID"))
                });
            }
        }
    }
    if let (Some(temp), Some(lane)) = (inst_temp, instance) {
        // Each of its phases has temporaries of its own.
        if program.stage == Stage::Hull {
            return Err(unsupported(
                "computing with the instance id in a hull shader",
            ));
        }
        let eye = eye_index(rewrite.eye_slot()?, Components::Select(Component::X));
        let dst_write = write(RegisterFile::Temp, temp, Component::X);
        let dst_read = read(RegisterFile::Temp, temp, Component::X);
        let src = lane.read(program.stage);
        let start = code
            .iter()
            .position(|item| matches!(item, Instruction::Operation(_)))
            .unwrap_or(code.len());
        code.splice(
            start..start,
            [
                Instruction::Operation(Operation::new(
                    Opcode::Ishl,
                    vec![dst_write.clone(), src, scalar(1)],
                )),
                Instruction::Operation(Operation::new(Opcode::Or, vec![dst_write, dst_read, eye])),
            ],
        );
    }

    let added_globals = rewrite.globals.filter(|_| input.globals.is_none());
    let buffers = [(rewrite.eye, 1, false), (added_globals, GLOBALS_ROWS, true)];
    for (slot, rows, dynamic) in buffers {
        if let Some(slot) = slot {
            let declaration = Declaration::ConstantBuffer {
                register: register(
                    RegisterFile::ConstantBuffer,
                    vec![Index::Immediate(slot), Index::Immediate(rows)],
                    Components::Swizzle(Component::ALL),
                ),
                dynamic,
            };
            let at = code
                .iter()
                .rposition(|item| {
                    matches!(
                        item,
                        Instruction::Declaration(
                            Declaration::ConstantBuffer { .. } | Declaration::GlobalFlags(_)
                        )
                    )
                })
                .map_or(0, |index| index + 1);
            code.insert(at, Instruction::Declaration(declaration));
        }
    }
    if !input.screen_textures.is_empty()
        && let Some(slot) = input.globals
    {
        let Some((register, dynamic)) = code.iter_mut().find_map(|item| match item {
            Instruction::Declaration(Declaration::ConstantBuffer { register, dynamic })
                if register.register() == Some((RegisterFile::ConstantBuffer, Some(slot))) =>
            {
                Some((register, dynamic))
            }
            _ => None,
        }) else {
            return Err(unsupported("missing UnityStereoGlobals declaration"));
        };
        let OperandKind::Register { indices, .. } = &mut register.kind else {
            return Err(unsupported("invalid UnityStereoGlobals declaration"));
        };
        let Some(Index::Immediate(rows)) = indices.get_mut(1) else {
            return Err(unsupported("invalid UnityStereoGlobals size"));
        };
        *rows = (*rows).max(GLOBALS_ROWS);
        *dynamic = true;
    }
    if next_temp > temps {
        if let Some(old) = code.iter_mut().find_map(|item| match item {
            Instruction::Declaration(Declaration::Temps(old)) => Some(old),
            _ => None,
        }) {
            *old = next_temp;
        } else {
            let at = code
                .iter()
                .position(|item| matches!(item, Instruction::Operation(_)))
                .unwrap_or(code.len());
            code.insert(at, Instruction::Declaration(Declaration::Temps(next_temp)));
        }
    }
    program.instructions = code;
    let features = if keep_feature {
        FeatureEdit::Keep
    } else {
        FeatureEdit::ClearArrayIndex
    };
    Ok(SinglePassOutput {
        container: rebuild_container(&chunks, &program, &signatures, features)?,
        added_eye: rewrite.eye,
        added_globals,
    })
}

/// Follows copies of the instance id into temporaries. Compilers pass it on from
/// one, along with other values, so this returns a move that gives the output its
/// plain value again.
fn copied_instance(
    copies: &mut BTreeSet<(u32, Component)>,
    operation: &Operation,
    instance: Lane,
    output: Lane,
    file: RegisterFile,
) -> Option<Operation> {
    let destinations = operation.opcode.destinations();
    // Without a destination it may be control flow, where a copy need not hold.
    if destinations == 0 {
        copies.clear();
        return None;
    }
    let [dest, source] = operation.operands.as_slice() else {
        forget(copies, operation);
        return None;
    };
    // The component of `source` that the move puts into `component`.
    let selected = |component: Component| match source.components {
        Components::Select(component) => Some(component),
        Components::Swizzle(swizzle) => Component::ALL
            .iter()
            .zip(swizzle)
            .find(|(from, _)| **from == component)
            .map(|(_, to)| to),
        _ => None,
    };
    let plain = operation.opcode == Opcode::Mov && !source.negate && !source.absolute;
    if plain
        && output.overlaps(dest, RegisterFile::Output)
        && let Some((RegisterFile::Temp, Some(temp))) = source.register()
        && selected(output.1).is_some_and(|component| copies.contains(&(temp, component)))
    {
        return Some(Operation::new(
            Opcode::Mov,
            vec![
                write(RegisterFile::Output, output.0, output.1),
                read(file, instance.0, instance.1),
            ],
        ));
    }
    forget(copies, operation);
    if plain
        && instance.is(source, file)
        && let Some((RegisterFile::Temp, Some(temp))) = dest.register()
        && let Components::Mask(mask) = dest.components
    {
        copies.extend(mask.components().map(|component| (temp, component)));
    }
    None
}

/// Drops the copies that `operation` overwrites.
fn forget(copies: &mut BTreeSet<(u32, Component)>, operation: &Operation) {
    for dest in operation
        .operands
        .iter()
        .take(operation.opcode.destinations())
    {
        if let Some((RegisterFile::Temp, Some(temp))) = dest.register() {
            copies.retain(|&(register, component)| {
                register != temp
                    || matches!(dest.components, Components::Mask(mask) if !mask.contains(component))
            });
        }
    }
}

fn remove_lane(lane: Option<Lane>, operand: &Operand, file: RegisterFile) -> Result<bool> {
    let Some(lane) = lane.filter(|lane| lane.overlaps(operand, file)) else {
        return Ok(false);
    };
    if operand.components != Components::Mask(mask(lane.1)) {
        return Err(unsupported("combined declaration of the stereo eye"));
    }
    Ok(true)
}

struct Rewrite {
    input_eye: Option<Lane>,
    output_eye: Option<Lane>,
    instance: Option<Lane>,
    instance_output: Option<Lane>,
    input_file: RegisterFile,
    eye: Option<u32>,
    globals: Option<u32>,
    first_slot: u32,
}

impl Rewrite {
    fn eye_slot(&mut self) -> Result<u32> {
        let slot = *self
            .eye
            .get_or_insert(self.first_slot + u32::from(self.globals == Some(self.first_slot)));
        if slot >= 14 {
            return Err(unsupported("no free constant buffer for the stereo eye"));
        }
        Ok(slot)
    }

    /// Rewrites `ishl dst, v_inst, l(k); and dst, dst, l(1 << k)` into `ishl dst, eye, l(k)`.
    fn shifted_eye(
        &mut self,
        operation: &mut Operation,
        instance: Lane,
        next: Option<&Instruction>,
    ) -> Result<bool> {
        if operation.opcode != Opcode::Ishl {
            return Ok(false);
        }
        let [dest, source, amount] = operation.operands.as_mut_slice() else {
            return Ok(false);
        };
        let OperandKind::Immediate(shift) = amount.kind else {
            return Ok(false);
        };
        if shift == 0 || shift >= 32 || !instance.is(source, self.input_file) {
            return Ok(false);
        }
        let Some((RegisterFile::Temp, Some(temp))) = dest.register() else {
            return Ok(false);
        };
        let Components::Mask(dest_mask) = dest.components else {
            return Ok(false);
        };
        let mut components = dest_mask.components();
        let (Some(component), None) = (components.next(), components.next()) else {
            return Ok(false);
        };
        let Some(Instruction::Operation(and_op)) = next else {
            return Ok(false);
        };
        let temp_read = read(RegisterFile::Temp, temp, component);
        let temp_write = write(RegisterFile::Temp, temp, component);
        let expected_mask = scalar(1u32 << shift);
        if and_op.opcode != Opcode::And
            || and_op.operands.as_slice() != [temp_write, temp_read, expected_mask]
        {
            return Ok(false);
        }
        *source = eye_index(self.eye_slot()?, Components::Select(Component::X));
        Ok(true)
    }

    fn operation(
        &mut self,
        operation: &mut Operation,
        inst_temp: &mut Option<u32>,
        alloc: &mut impl FnMut() -> Result<u32>,
    ) -> Result<bool> {
        let mut used_instance = false;
        let mut matched_fast = false;
        if let Some(lane) = self.instance {
            let (opcode, file) = (operation.opcode, self.input_file);
            // Unity also writes `and dst, l(1), id`.
            if opcode == Opcode::And
                && let [_, one, operand] = operation.operands.as_mut_slice()
                && *one == scalar(1)
                && lane.is(operand, file)
            {
                std::mem::swap(one, operand);
            }
            match operation.operands.as_mut_slice() {
                [_, operand, bit]
                    if lane.is(operand, file)
                        && *bit == scalar(1)
                        && matches!(opcode, Opcode::And | Opcode::Ushr) =>
                {
                    if opcode == Opcode::And {
                        *operand = eye_index(self.eye_slot()?, Components::Select(Component::X));
                    } else {
                        used_instance = true;
                    }
                    operation.opcode = Opcode::Mov;
                    operation.operands.pop();
                    matched_fast = true;
                }
                [dest, width, offset, source, base]
                    if opcode == Opcode::Bfi
                        && *width == scalar(1)
                        && lane.is(source, file)
                        && *base == scalar(0)
                        && matches!(offset.kind, OperandKind::Immediate(shift) if shift < 32) =>
                {
                    let eye = eye_index(self.eye_slot()?, Components::Select(Component::X));
                    let shift = match offset.kind {
                        OperandKind::Immediate(shift) => shift,
                        _ => 0,
                    };
                    let dest = dest.clone();
                    if shift == 0 {
                        operation.opcode = Opcode::Mov;
                        operation.operands = vec![dest, eye];
                    } else {
                        operation.opcode = Opcode::Ishl;
                        operation.operands = vec![dest, eye, scalar(shift)];
                    }
                    matched_fast = true;
                }
                [dest, source]
                    if self
                        .instance_output
                        .is_some_and(|out| lane.passes_to(out, opcode, dest, source, file)) =>
                {
                    used_instance = true;
                    matched_fast = true;
                }
                _ => {}
            }
            if !matched_fast {
                let dests = operation.opcode.destinations();
                for (index, operand) in operation.operands.iter_mut().enumerate() {
                    let is_dest = index < dests;
                    if is_dest {
                        if let OperandKind::Register { indices, .. } = &mut operand.kind {
                            for idx in indices {
                                if let Index::Relative { base, .. } = idx {
                                    used_instance |= replace_instance_operand(
                                        base, lane, file, inst_temp, alloc,
                                    )?;
                                }
                            }
                        }
                        if lane.overlaps(operand, file) {
                            return Err(unsupported("write to the instance ID input"));
                        }
                    } else {
                        used_instance |=
                            replace_instance_operand(operand, lane, file, inst_temp, alloc)?;
                    }
                }
            }
        }
        if !matched_fast && let Some(lane) = self.instance_output {
            lane.check_made_up(operation)?;
        }
        for operand in &mut operation.operands {
            self.eye_operand(operand)?;
        }
        Ok(used_instance)
    }

    fn eye_operand(&mut self, operand: &mut Operand) -> Result<()> {
        if let OperandKind::Register { indices, .. } = &mut operand.kind {
            for index in indices {
                if let Index::Relative { base, .. } = index {
                    self.eye_operand(base)?;
                }
            }
        }
        if let Some(lane) = self.output_eye
            && lane.overlaps(operand, RegisterFile::Output)
        {
            return Err(unsupported("read of the stereo eye output"));
        }
        let Some(lane) = self
            .input_eye
            .filter(|lane| lane.overlaps(operand, self.input_file))
        else {
            return Ok(());
        };
        let components = match operand.components {
            Components::Select(component) if component == lane.1 => {
                Components::Select(Component::X)
            }
            Components::Swizzle(components) if components == [lane.1; 4] => {
                Components::Swizzle([Component::X; 4])
            }
            _ => return Err(unsupported("mixed operand with the stereo eye")),
        };
        operand.kind = eye_index(self.eye_slot()?, components).kind;
        operand.components = components;
        Ok(())
    }

    /// Converts normalised UVs to the viewport in the packed source texture.
    fn pack_coordinates(&mut self, operation: &mut Operation, temp: u32) -> Result<[Operation; 2]> {
        if !matches!(
            operation.opcode,
            Opcode::Sample
                | Opcode::SampleB
                | Opcode::SampleL
                | Opcode::SampleC
                | Opcode::SampleCLz
        ) {
            return Err(unsupported(format!(
                "{} on a packed screen texture",
                operation.opcode
            )));
        }
        if operation.offsets.is_some_and(|[_, _, z]| z != 0) {
            return Err(unsupported("slice offset on a packed screen texture"));
        }
        let eye = self.eye_slot()?;
        let slot = *self.globals.get_or_insert(self.first_slot.max(eye + 1));
        if slot >= 14 {
            return Err(unsupported(
                "no free constant buffer for stereo screen scale",
            ));
        }
        if let Some(shape) = &mut operation.shape {
            shape.dimension = Dimension::Texture2d;
        }
        let address = operation
            .operands
            .get_mut(1)
            .ok_or_else(|| Error::Malformed("sample without coordinates".into()))?;
        let xy = register(
            RegisterFile::Temp,
            vec![Index::Immediate(temp)],
            Components::Mask(ComponentMask::from_bits(3)),
        );
        let original = std::mem::replace(
            address,
            register(
                RegisterFile::Temp,
                vec![Index::Immediate(temp)],
                Components::Swizzle([Component::X, Component::Y, Component::X, Component::X]),
            ),
        );
        let scale = |swizzle| {
            register(
                RegisterFile::ConstantBuffer,
                vec![
                    Index::Immediate(slot),
                    Index::Relative {
                        base: Box::new(read(RegisterFile::Temp, temp, Component::Z)),
                        offset: Some(SCALE_OFFSET_ROW),
                    },
                ],
                Components::Swizzle(swizzle),
            )
        };
        Ok([
            Operation::new(
                Opcode::Mov,
                vec![
                    write(RegisterFile::Temp, temp, Component::Z),
                    eye_index(eye, Components::Select(Component::X)),
                ],
            ),
            Operation::new(
                Opcode::Mad,
                vec![
                    xy,
                    original,
                    scale([Component::X, Component::Y, Component::X, Component::X]),
                    scale([Component::Z, Component::W, Component::Z, Component::Z]),
                ],
            ),
        ])
    }
}

fn eye_index(slot: u32, components: Components) -> Operand {
    register(
        RegisterFile::ConstantBuffer,
        vec![Index::Immediate(slot), Index::Immediate(0)],
        components,
    )
}

fn screen_resource(input: &SinglePassInput, operand: &Operand) -> bool {
    matches!(operand.register(), Some((RegisterFile::Resource, Some(slot))) if input.screen_textures.contains(&slot))
}

fn replace_instance_operand(
    operand: &mut Operand,
    lane: Lane,
    file: RegisterFile,
    temp: &mut Option<u32>,
    alloc: &mut impl FnMut() -> Result<u32>,
) -> Result<bool> {
    let mut replaced = false;
    if let OperandKind::Register { indices, .. } = &mut operand.kind {
        for index in indices {
            if let Index::Relative { base, .. } = index {
                replaced |= replace_instance_operand(base, lane, file, temp, alloc)?;
            }
        }
    }
    if !lane.overlaps(operand, file) {
        return Ok(replaced);
    }
    let components = match operand.components {
        Components::Select(component) if component == lane.1 => Components::Select(Component::X),
        Components::Swizzle(components) if components == [lane.1; 4] => {
            Components::Swizzle([Component::X; 4])
        }
        _ => return Err(unsupported("mixed operand with the instance ID")),
    };
    let reg = match *temp {
        Some(reg) => reg,
        None => {
            let reg = alloc()?;
            *temp = Some(reg);
            reg
        }
    };
    operand.kind = OperandKind::Register {
        file: RegisterFile::Temp,
        indices: vec![Index::Immediate(reg)],
    };
    operand.components = components;
    Ok(true)
}
