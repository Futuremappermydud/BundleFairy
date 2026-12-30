//! Rewrites D3D11 URP bytecode for the built-in render pipeline (BiRP).
//!
//! Remaps URP's `UnityStereoViewBuffer` rows into BiRP's `UnityStereoGlobals`
//! layout, and folds URP-only constant uniforms (`_GlobalMipBias`,
//! `_RTHandleScale`, `_ScaleBiasRt`, `_ScaleBias`) to their BiRP fallback
//! constants so they are not read as zero in the built-in pipeline.
//!
//! In both directions, it turns the sign of constants that the pipelines give
//! opposite signs.

use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Result};

use crate::{
    dxbc,
    sm5::{
        Component, ComponentMask, Components, Declaration, Index, Instruction, MinPrecision,
        Opcode, Operand, OperandKind, Operation, Program, RegisterFile, Stage,
    },
    stereo::{
        FeatureEdit, GLOBALS_ROWS, MAX_TEMPS, constant, decode_program, prepend, rebuild_container,
        temps,
    },
};

/// A URP-only uniform in a constant buffer whose reads are replaced by fixed
/// constants in BiRP.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ConstantOverride {
    pub slot: u32,
    pub row: u32,
    /// Bitmask of components within the 16-byte row (`bit 0 = X .. bit 3 = W`).
    pub mask: u8,
    /// Constant values placed in their own component lanes of the 16-byte row.
    pub values: [f32; 4],
}

/// Some of the four numbers in one row of a constant buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ConstantLanes {
    pub slot: u32,
    pub row: u32,
    /// Bitmask of components within the 16-byte row (`bit 0 = X .. bit 3 = W`).
    pub mask: u8,
}

/// Constant-buffer edits to apply to one D3D11 program when moving from URP to
/// BiRP.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct BuiltInInput {
    /// Constant-buffer slot of URP's `UnityStereoViewBuffer`, if bound.
    pub stereo_view_buffer: Option<u32>,
    /// URP-only scalar/vector uniforms to fold to constants.
    pub constants: Vec<ConstantOverride>,
    /// Numbers that have the opposite sign in BiRP.
    pub negated: Vec<ConstantLanes>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BuiltInOutput {
    pub container: Vec<u8>,
    pub changed: bool,
    pub remapped_stereo_view: bool,
    pub folded_constants: bool,
}

/// Maps a row in URP's `UnityStereoViewBuffer` (66 rows, measured in Unity
/// 6000.4.7f1 / URP 17.4.0) to its matching row in BiRP's `UnityStereoGlobals`
/// (68 rows).
pub fn stereo_view_row(row: u32) -> Result<u32> {
    match row {
        // unity_StereoMatrixP: rows 0..8 -> 0..8
        0..8 => Ok(row),
        // unity_StereoMatrixInvP: rows 8..16 (absent in BiRP)
        8..16 => Err(Error::Unsupported(
            "unity_StereoMatrixInvP is not available in the built-in pipeline".into(),
        )),
        // unity_StereoMatrixV: 16..24 -> 8..16
        // unity_StereoMatrixInvV: 24..32 -> 16..24
        // unity_StereoMatrixVP: 32..40 -> 24..32
        16..40 => Ok(row - 8),
        // unity_StereoMatrixInvVP: rows 40..48 (absent in BiRP)
        40..48 => Err(Error::Unsupported(
            "unity_StereoMatrixInvVP is not available in the built-in pipeline".into(),
        )),
        // unity_StereoCameraProjection: 48..56 -> 32..40
        // unity_StereoCameraInvProjection: 56..64 -> 40..48
        48..64 => Ok(row - 16),
        // unity_StereoWorldSpaceCameraPos: 64..66 -> 64..66
        64..66 => Ok(row),
        _ => Err(Error::Unsupported(format!(
            "unknown row {row} in UnityStereoViewBuffer"
        ))),
    }
}

/// Rewrites one D3D11 DXBC container for BiRP. Returns `changed: false` and the
/// original bytes if no instruction or declaration had to change.
pub fn to_built_in(container: &[u8], input: &BuiltInInput) -> Result<BuiltInOutput> {
    if *input == BuiltInInput::default() {
        return Ok(BuiltInOutput {
            container: container.to_vec(),
            changed: false,
            remapped_stereo_view: false,
            folded_constants: false,
        });
    }

    let chunks = dxbc::chunks(container)?;
    let mut program = decode_program(&chunks)?;

    // Merge overrides that share a (slot, row) so vector reads spanning two
    // adjacent URP uniforms in the same 16-byte row still fold cleanly.
    let mut merged: BTreeMap<(u32, u32), (u8, [f32; 4])> = BTreeMap::new();
    for item in &input.constants {
        let entry = merged.entry((item.slot, item.row)).or_insert((0, [0.0; 4]));
        for (bit, value) in item.values.into_iter().enumerate() {
            if item.mask & (1 << bit) != 0 {
                entry.0 |= 1 << bit;
                if let Some(slot) = entry.1.get_mut(bit) {
                    *slot = value;
                }
            }
        }
    }

    let mut state = Rewrite {
        stereo_view_buffer: input.stereo_view_buffer,
        constants: merged,
        remapped_stereo_view: false,
        folded_constants: false,
    };

    for instruction in &mut program.instructions {
        match instruction {
            Instruction::Declaration(Declaration::ConstantBuffer { register, .. }) => {
                if let Some(slot) = state.stereo_view_buffer
                    && let OperandKind::Register {
                        file: RegisterFile::ConstantBuffer,
                        indices,
                    } = &mut register.kind
                    && indices.first() == Some(&Index::Immediate(slot))
                    && let Some(Index::Immediate(rows)) = indices.get_mut(1)
                    && *rows > GLOBALS_ROWS
                {
                    *rows = GLOBALS_ROWS;
                    state.remapped_stereo_view = true;
                }
            }
            Instruction::Operation(operation) => {
                for operand in &mut operation.operands {
                    state.operand(operand)?;
                }
            }
            _ => {}
        }
    }

    let is_negated = negate(&mut program, &input.negated)?;
    let changed = state.remapped_stereo_view || state.folded_constants || is_negated;
    if !changed {
        return Ok(BuiltInOutput {
            container: container.to_vec(),
            changed: false,
            remapped_stereo_view: false,
            folded_constants: false,
        });
    }

    let rebuilt = rebuild_container(&chunks, &program, &Vec::new(), FeatureEdit::Keep)?;
    Ok(BuiltInOutput {
        container: rebuilt,
        changed: true,
        remapped_stereo_view: state.remapped_stereo_view,
        folded_constants: state.folded_constants,
    })
}

/// Has one D3D11 program read these constants with the opposite sign. Returns
/// `None` if it reads none of them.
pub fn negate_constants(container: &[u8], lanes: &[ConstantLanes]) -> Result<Option<Vec<u8>>> {
    if lanes.is_empty() {
        return Ok(None);
    }
    let chunks = dxbc::chunks(container)?;
    let mut program = decode_program(&chunks)?;
    if !negate(&mut program, lanes)? {
        return Ok(None);
    }
    rebuild_container(&chunks, &program, &Vec::new(), FeatureEdit::Keep).map(Some)
}

/// A row of a constant buffer that a program reads from a register instead.
struct RowCopy {
    slot: u32,
    row: u32,
    /// The numbers whose sign changes.
    mask: u8,
    /// `None` as long as nothing reads it.
    temp: Option<u32>,
}

/// Copies each row into a register of its own, turns the signs there, and has the
/// program read that. One read can need other numbers of the row as they are.
fn negate(program: &mut Program, lanes: &[ConstantLanes]) -> Result<bool> {
    let mut copies: Vec<RowCopy> = Vec::new();
    for &ConstantLanes { slot, row, mask } in lanes {
        let mut known = copies.iter_mut();
        match known.find(|copy| (copy.slot, copy.row) == (slot, row)) {
            Some(copy) => copy.mask |= mask,
            None => copies.push(RowCopy {
                slot,
                row,
                mask,
                temp: None,
            }),
        }
    }
    let first = temps(&program.instructions);
    let mut count = first;
    for instruction in &mut program.instructions {
        if let Instruction::Operation(operation) = instruction {
            for operand in &mut operation.operands {
                read_copy(operand, &mut copies, &mut count)?;
            }
        }
    }
    if count == first {
        return Ok(false);
    }
    // Each phase of a hull shader has registers of its own.
    if program.stage == Stage::Hull {
        return Err(Error::Unsupported(
            "a hull shader that reads the size of the screen texture".into(),
        ));
    }
    let register = |file, indices, components, negate| Operand {
        kind: OperandKind::Register { file, indices },
        components,
        negate,
        absolute: false,
        precision: MinPrecision::Default,
    };
    let mut code = Vec::new();
    for copy in &copies {
        let Some(temp) = copy.temp else {
            continue;
        };
        let turned = ComponentMask::from_bits(copy.mask.into());
        for (mask, negate) in [(ComponentMask::ALL, false), (turned, true)] {
            let to = vec![Index::Immediate(temp)];
            let from = vec![Index::Immediate(copy.slot), Index::Immediate(copy.row)];
            let all = Components::Swizzle(Component::ALL);
            let operands = vec![
                register(RegisterFile::Temp, to, Components::Mask(mask), false),
                register(RegisterFile::ConstantBuffer, from, all, negate),
            ];
            code.push(Operation::new(Opcode::Mov, operands));
        }
    }
    prepend(&mut program.instructions, count, Vec::new(), code);
    Ok(true)
}

/// Has an operand read the copy of a row if it uses a number that has another sign
/// there. `count` is how many registers the program needs by now.
fn read_copy(operand: &mut Operand, copies: &mut [RowCopy], count: &mut u32) -> Result<()> {
    let OperandKind::Register { file, indices } = &mut operand.kind else {
        return Ok(());
    };
    for index in indices.iter_mut() {
        if let Index::Relative { base, .. } = index {
            read_copy(base, copies, count)?;
        }
    }
    // A computed row belongs to an array, and none of these are in one.
    let (RegisterFile::ConstantBuffer, [Index::Immediate(slot), Index::Immediate(row)]) =
        (*file, &indices[..])
    else {
        return Ok(());
    };
    let mut copies = copies.iter_mut();
    let Some(copy) = copies.find(|copy| (copy.slot, copy.row) == (*slot, *row)) else {
        return Ok(());
    };
    if used_components(operand.components)? & copy.mask == 0 {
        return Ok(());
    }
    let temp = match copy.temp {
        Some(temp) => temp,
        None => {
            let temp = *count;
            *count = temp
                .checked_add(1)
                .filter(|count| *count <= MAX_TEMPS)
                .ok_or_else(|| Error::Unsupported("no free temporary register".into()))?;
            copy.temp = Some(temp);
            temp
        }
    };
    operand.kind = OperandKind::Register {
        file: RegisterFile::Temp,
        indices: vec![Index::Immediate(temp)],
    };
    Ok(())
}

struct Rewrite {
    stereo_view_buffer: Option<u32>,
    constants: BTreeMap<(u32, u32), (u8, [f32; 4])>,
    remapped_stereo_view: bool,
    folded_constants: bool,
}

impl Rewrite {
    fn operand(&mut self, operand: &mut Operand) -> Result<()> {
        let OperandKind::Register { file, indices } = &mut operand.kind else {
            return Ok(());
        };
        let file = *file;
        for index in indices.iter_mut() {
            if let Index::Relative { base, .. } = index {
                self.operand(base)?;
            }
        }
        if file != RegisterFile::ConstantBuffer {
            return Ok(());
        }
        let Some(&Index::Immediate(slot)) = indices.first() else {
            return Ok(());
        };

        if Some(slot) == self.stereo_view_buffer {
            match indices.get_mut(1) {
                Some(Index::Immediate(row)) => {
                    let mapped = stereo_view_row(*row)?;
                    if mapped != *row {
                        *row = mapped;
                        self.remapped_stereo_view = true;
                    }
                }
                Some(Index::Relative { offset, .. }) => {
                    let old = offset.unwrap_or(0);
                    let mapped = stereo_view_row(old)?;
                    if mapped != old {
                        *offset = Some(mapped);
                        self.remapped_stereo_view = true;
                    }
                }
                None => return Err(Error::Malformed("constant buffer without a row".into())),
            }
            return Ok(());
        }

        if let Some(&Index::Immediate(row)) = indices.get(1)
            && let Some(&(mask, values)) = self.constants.get(&(slot, row))
        {
            let used = used_components(operand.components)?;
            if used & mask == 0 {
                return Ok(());
            }
            if used & !mask != 0 {
                return Err(Error::Unsupported(
                    "URP uniform read together with another constant".into(),
                ));
            }
            constant(operand, values)?;
            self.folded_constants = true;
        }
        Ok(())
    }
}

fn used_components(components: Components) -> Result<u8> {
    match components {
        Components::Select(component) => Ok(1 << component as u8),
        Components::Swizzle(swizzle) => {
            let mut mask = 0u8;
            for component in swizzle {
                mask |= 1 << component as u8;
            }
            Ok(mask)
        }
        _ => Err(Error::Unsupported(
            "URP constant read without a swizzle".into(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dxbc::Chunk;

    fn reg(file: RegisterFile, indices: Vec<Index>, components: Components) -> Operand {
        Operand {
            kind: OperandKind::Register { file, indices },
            components,
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        }
    }

    fn cb_rel(slot: u32, base_reg: u32, base_comp: Component, offset: Option<u32>) -> Operand {
        let base = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(base_reg)],
            Components::Select(base_comp),
        );
        reg(
            RegisterFile::ConstantBuffer,
            vec![
                Index::Immediate(slot),
                Index::Relative {
                    base: Box::new(base),
                    offset,
                },
            ],
            Components::Swizzle(Component::ALL),
        )
    }

    fn cb_imm(slot: u32, row: u32, components: Components) -> Operand {
        reg(
            RegisterFile::ConstantBuffer,
            vec![Index::Immediate(slot), Index::Immediate(row)],
            components,
        )
    }

    fn build_dxbc(stage: Stage, instructions: Vec<Instruction>) -> Vec<u8> {
        let program = Program {
            stage,
            major: 4,
            minor: 0,
            instructions,
        };
        let code = program.encode().unwrap();
        dxbc::build(&[Chunk {
            tag: *b"SHDR",
            data: &code,
        }])
        .unwrap()
    }

    fn decode(container: &[u8]) -> Program {
        let chunks = dxbc::chunks(container).unwrap();
        decode_program(&chunks).unwrap()
    }

    #[test]
    fn remaps_unity_stereo_view_buffer_rows_to_stereo_globals() {
        let dst = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::from_bits(0b1111)),
        );
        let container = build_dxbc(
            Stage::Vertex,
            vec![
                Instruction::Declaration(Declaration::ConstantBuffer {
                    register: cb_imm(1, 66, Components::Swizzle(Component::ALL)),
                    dynamic: true,
                }),
                // unity_StereoMatrixP (row 0 -> 0)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst.clone(), cb_rel(1, 1, Component::Y, None)],
                )),
                // unity_StereoMatrixV (row 16 -> 8)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst.clone(), cb_rel(1, 1, Component::Y, Some(16))],
                )),
                // unity_StereoMatrixVP (row 32..35 -> 24..27)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst.clone(), cb_rel(1, 1, Component::Y, Some(33))],
                )),
                // unity_StereoCameraProjection (row 48 -> 32)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst.clone(), cb_rel(1, 1, Component::Y, Some(48))],
                )),
                // unity_StereoWorldSpaceCameraPos (row 64 -> 64)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst, cb_rel(1, 1, Component::X, Some(64))],
                )),
            ],
        );

        let out = to_built_in(
            &container,
            &BuiltInInput {
                stereo_view_buffer: Some(1),
                ..BuiltInInput::default()
            },
        )
        .unwrap();
        assert!(out.changed);
        assert!(out.remapped_stereo_view);
        assert!(!out.folded_constants);

        let text = decode(&out.container).to_string();
        assert!(text.contains("cb1[r1.y].xyzw"), "{text}");
        assert!(text.contains("cb1[r1.y + 8].xyzw"), "{text}");
        assert!(text.contains("cb1[r1.y + 25].xyzw"), "{text}");
        assert!(text.contains("cb1[r1.y + 32].xyzw"), "{text}");
        assert!(text.contains("cb1[r1.x + 64].xyzw"), "{text}");
    }

    #[test]
    fn refuses_stereo_inverse_matrices_absent_in_birp() {
        let dst = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::from_bits(0b1111)),
        );
        for (row, expected) in [
            (8, "unity_StereoMatrixInvP"),
            (40, "unity_StereoMatrixInvVP"),
        ] {
            let container = build_dxbc(
                Stage::Vertex,
                vec![Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst.clone(), cb_rel(1, 1, Component::Y, Some(row))],
                ))],
            );
            let err = to_built_in(
                &container,
                &BuiltInInput {
                    stereo_view_buffer: Some(1),
                    ..BuiltInInput::default()
                },
            )
            .unwrap_err();
            assert!(
                matches!(err, Error::Unsupported(why) if why.contains(expected)),
                "row {row}"
            );
        }
    }

    #[test]
    fn folds_urp_only_constants_respecting_component_masks() {
        let dst_xy = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::from_bits(0b0011)),
        );
        let dst_x = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::from_bits(0b0001)),
        );
        let dst_z = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::from_bits(0b0100)),
        );
        let container = build_dxbc(
            Stage::Pixel,
            vec![
                // _GlobalMipBias.x at cb0[4].x (mask 0b0011) -> l(0.0)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![
                        dst_x.clone(),
                        cb_imm(0, 4, Components::Select(Component::X)),
                    ],
                )),
                // Unrelated uniform in cb0[4].z stays untouched!
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst_z, cb_imm(0, 4, Components::Select(Component::Z))],
                )),
                // _RTHandleScale.xy at cb0[27].xyxx -> l(1.0, 1.0, 1.0, 1.0)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![
                        dst_xy,
                        cb_imm(
                            0,
                            27,
                            Components::Swizzle([
                                Component::X,
                                Component::Y,
                                Component::X,
                                Component::X,
                            ]),
                        ),
                    ],
                )),
                // _ScaleBiasRt.x at cb0[26].x -> l(-1.0)
                Instruction::Operation(Operation::new(
                    Opcode::Mov,
                    vec![dst_x, cb_imm(0, 26, Components::Select(Component::X))],
                )),
            ],
        );

        let out = to_built_in(
            &container,
            &BuiltInInput {
                stereo_view_buffer: None,
                negated: Vec::new(),
                constants: vec![
                    ConstantOverride {
                        slot: 0,
                        row: 4,
                        mask: 0b0011,
                        values: [0.0, 1.0, 0.0, 0.0],
                    },
                    ConstantOverride {
                        slot: 0,
                        row: 26,
                        mask: 0b1111,
                        values: [-1.0, 1.0, 0.0, 0.0],
                    },
                    ConstantOverride {
                        slot: 0,
                        row: 27,
                        mask: 0b1111,
                        values: [1.0, 1.0, 1.0, 1.0],
                    },
                ],
            },
        )
        .unwrap();
        assert!(out.changed);
        assert!(out.folded_constants);

        let text = decode(&out.container).to_string();
        assert!(text.contains("mov r0.x, l(0)"), "{text}");
        assert!(text.contains("mov r0.z, cb0[4].z"), "{text}");
        assert!(text.contains("mov r0.xy, l(1.0, 1.0, 1.0, 1.0)"), "{text}");
        assert!(text.contains("mov r0.x, l(-1.0)"), "{text}");
    }

    #[test]
    fn refuses_mixed_read_of_urp_constant_and_other_uniform() {
        let dst_xz = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::from_bits(0b0101)),
        );
        let container = build_dxbc(
            Stage::Pixel,
            vec![Instruction::Operation(Operation::new(
                Opcode::Mov,
                vec![
                    dst_xz,
                    cb_imm(
                        0,
                        4,
                        Components::Swizzle([
                            Component::X,
                            Component::X,
                            Component::Z,
                            Component::X,
                        ]),
                    ),
                ],
            ))],
        );
        let err = to_built_in(
            &container,
            &BuiltInInput {
                stereo_view_buffer: None,
                negated: Vec::new(),
                constants: vec![ConstantOverride {
                    slot: 0,
                    row: 4,
                    mask: 0b0011,
                    values: [0.0, 1.0, 0.0, 0.0],
                }],
            },
        )
        .unwrap_err();
        assert!(matches!(err, Error::Unsupported(_)));
    }

    /// As in `uv + normal * _GrabTexture_TexelSize.xy`, with the size in `cb0[3]`.
    fn bends(stage: Stage, declarations: Vec<Declaration>, reads: Vec<Operand>) -> Vec<u8> {
        let to = reg(
            RegisterFile::Temp,
            vec![Index::Immediate(0)],
            Components::Mask(ComponentMask::ALL),
        );
        let declarations = declarations.into_iter().map(Instruction::Declaration);
        let reads = reads.into_iter().map(|read| {
            let operands = vec![to.clone(), read];
            Instruction::Operation(Operation::new(Opcode::Mov, operands))
        });
        build_dxbc(stage, declarations.chain(reads).collect())
    }

    const HEIGHT: ConstantLanes = ConstantLanes {
        slot: 0,
        row: 3,
        mask: 0b0010,
    };

    #[test]
    fn turns_the_sign_of_one_number_and_leaves_its_row() {
        use Component::{W, X, Y, Z};
        let mut minus = cb_imm(0, 3, Components::Select(Y));
        minus.negate = true;
        let container = bends(
            Stage::Pixel,
            vec![Declaration::Temps(5)],
            vec![
                cb_imm(0, 3, Components::Swizzle([X, Y, X, Y])),
                minus,
                // Neither of these reads it.
                cb_imm(0, 3, Components::Swizzle([Z, W, Z, W])),
                cb_imm(0, 2, Components::Swizzle(Component::ALL)),
                cb_imm(1, 3, Components::Swizzle(Component::ALL)),
                cb_rel(0, 1, X, Some(3)),
            ],
        );
        let changed = negate_constants(&container, &[HEIGHT]).unwrap().unwrap();
        let text = decode(&changed).to_string();
        let lines: Vec<_> = text.lines().map(str::trim).collect();
        let expected = [
            "dcl_temps 6",
            "mov r5.xyzw, cb0[3].xyzw",
            "mov r5.y, -cb0[3].xyzw",
            "mov r0.xyzw, r5.xyxy",
            "mov r0.xyzw, -r5.y",
            "mov r0.xyzw, cb0[3].zwzw",
            "mov r0.xyzw, cb0[2].xyzw",
            "mov r0.xyzw, cb1[3].xyzw",
            "mov r0.xyzw, cb0[r1.x + 3].xyzw",
        ];
        assert!(lines.ends_with(&expected), "{text}");

        // The way to BiRP does the same.
        let input = BuiltInInput {
            negated: vec![HEIGHT],
            ..BuiltInInput::default()
        };
        let built_in = to_built_in(&container, &input).unwrap();
        assert!(built_in.changed);
        assert_eq!(built_in.container, changed);
    }

    #[test]
    fn numbers_that_share_a_row_share_a_register() {
        let all = || cb_imm(0, 3, Components::Swizzle(Component::ALL));
        let container = bends(Stage::Vertex, Vec::new(), vec![all(), all()]);
        let last = ConstantLanes {
            mask: 0b1000,
            ..HEIGHT
        };
        let changed = negate_constants(&container, &[HEIGHT, last]).unwrap();
        let text = decode(&changed.unwrap()).to_string();
        assert!(text.contains("dcl_temps 1"), "{text}");
        assert!(text.contains("mov r0.yw, -cb0[3].xyzw"), "{text}");
    }

    #[test]
    fn leaves_programs_that_do_not_read_the_number() {
        let width = cb_imm(0, 3, Components::Select(Component::X));
        let container = bends(Stage::Pixel, Vec::new(), vec![width]);
        assert_eq!(negate_constants(&container, &[HEIGHT]).unwrap(), None);
        assert_eq!(negate_constants(&container, &[]).unwrap(), None);
        // Nothing has to be a program if nothing changes.
        assert_eq!(negate_constants(b"", &[]).unwrap(), None);
    }

    #[test]
    fn refuses_a_sign_that_it_cannot_turn() {
        let height = || vec![cb_imm(0, 3, Components::Select(Component::Y))];
        let full = vec![Declaration::Temps(MAX_TEMPS)];
        for container in [
            bends(Stage::Hull, Vec::new(), height()),
            bends(Stage::Pixel, full, height()),
        ] {
            let result = negate_constants(&container, &[HEIGHT]);
            assert!(matches!(result, Err(Error::Unsupported(_))));
        }
    }
}
