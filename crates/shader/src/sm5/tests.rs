use bundle_fairy_core::Error;

use super::*;

/// Every group is one instruction. The version and length are added.
fn program(version: u32, instructions: &[&[u32]]) -> Vec<u8> {
    let body = instructions.concat();
    let header = [version, body.len() as u32 + 2];
    let words = header.iter().chain(&body);
    words.flat_map(|word| word.to_le_bytes()).collect()
}

const VS_4_0: u32 = 1 << 16 | 0x40;
const PS_5_0: u32 = 0x50;
const HS_5_0: u32 = 3 << 16 | 0x50;
const CS_5_0: u32 = 5 << 16 | 0x50;

const fn op(opcode: u32, length: u32) -> u32 {
    opcode | length << 24
}

/// Checks the text, the exact bytes, and truncation at every length.
fn check(version: u32, instructions: &[&[u32]], expected: &str) {
    let data = program(version, instructions);
    let decoded = Program::decode(&data).unwrap();
    let text = decoded.to_string();
    let lines: Vec<&str> = text.lines().skip(1).collect();
    let expected: Vec<&str> = expected.trim().lines().map(str::trim_start).collect();
    let trimmed: Vec<&str> = lines.iter().map(|line| line.trim_start()).collect();
    assert_eq!(trimmed, expected);
    assert_eq!(decoded.encode().unwrap(), data);
    for len in 0..data.len() {
        assert!(Program::decode(&data[..len]).is_err());
        if len >= 8 && len % 4 == 0 {
            // Fix the length so the cut reaches the instruction decoder. The
            // result must be an error or a shorter program, never a panic.
            let mut cut = data[..len].to_vec();
            cut[4..8].copy_from_slice(&(len as u32 / 4).to_le_bytes());
            if let Ok(shorter) = Program::decode(&cut) {
                assert!(shorter.instructions.len() < decoded.instructions.len());
                assert_eq!(shorter.encode().unwrap(), cut);
            }
        }
    }
}

fn unsupported(version: u32, instruction: &[u32]) {
    let result = Program::decode(&program(version, &[instruction]));
    assert!(matches!(result, Err(Error::Unsupported(_))), "{result:?}");
}

#[test]
#[rustfmt::skip]
fn vertex_program() {
    check(
        VS_4_0,
        &[
            &[op(106, 1) | 1 << 11],
            &[op(89, 4) | 1 << 11, 0x0020_8e46, 0, 4],
            &[op(95, 3), 0x0010_1072, 0],
            &[op(96, 4), 0x0010_1012, 1, 8],
            &[op(103, 4), 0x0010_20f2, 0, 1],
            &[op(104, 2), 2],
            &[op(105, 4), 0, 3, 4],
            &[53 | 3 << 11, 10, 0, 1, 2, 3, 0x3f80_0000, 0, 0, u32::MAX],
            // The offset of a relative index comes before its register.
            &[
                op(56, 11) | 1 << 13, 0x0010_00f2, 0, 0x8010_0556, 0x41, 1,
                0x0620_8e46, 0, 2, 0x0010_000a, 1,
            ],
            // The other relative form has no offset.
            &[op(54, 6), 0x0010_0012, 0, 0x0090_900a, 0x0010_001a, 0],
            &[op(62, 1)],
        ],
        "dcl_globalFlags refactoringAllowed
        dcl_constantbuffer cb0[4].xyzw, dynamicIndexed
        dcl_input v0.xyz
        dcl_input_sgv v1.x, instance_id
        dcl_output_siv o0.xyzw, position
        dcl_temps 2
        dcl_indexableTemp x0[3], 4
        dcl_immediateConstantBuffer { { 0, 1, 2, 3 }, { 1.0, 0, 0, -1 } }
        mul_sat r0.xyzw, -r1.yyyy, cb0[r1.x + 2].xyzw
        mov r0.x, icb[r0.y].x
        ret",
    );
}

#[test]
#[rustfmt::skip]
fn pixel_program() {
    check(
        PS_5_0,
        &[
            &[op(98, 3) | 2 << 11, 0x0010_1032, 0],
            &[op(88, 4) | 3 << 11, 0x0010_7000, 0, 0x5555],
            &[op(90, 3), 0x0010_6000, 0],
            &[op(101, 3), 0x0010_20f2, 0],
            &[
                1 << 31 | op(69, 12), 1 << 31 | 0xf << 13 | 1 << 9 | 1, 1 << 31 | 3 << 6 | 2,
                0x5555 << 6 | 3, 0x0010_00f2, 0, 0x0010_1046, 0, 0x0010_7e46, 0, 0x0010_6000, 0,
            ],
            &[op(31, 3) | 1 << 18, 0x0010_000a, 0],
            &[
                op(0, 11) | 3 << 19, 0x0010_00f2, 0, 0x8010_0e46, 0x81, 0,
                0x4002, 0x3f80_0000, 0, 0x3f00_0000, 0xc000_0000,
            ],
            &[op(18, 1)],
            &[op(13, 3), 0x0010_000a, 0],
            &[op(21, 1)],
            &[op(54, 4), 0xc001, 0x4001, 0x3e80_0000],
        ],
        "dcl_input_ps linear v0.xy
        dcl_resource_texture2d (float,float,float,float) t0
        dcl_sampler s0, mode_default
        dcl_output o0.xyzw
        sample_indexable(1,-1,0)(texture2d)(float,float,float,float) r0.xyzw, v0.xyxx, t0.xyzw, s0
        if_nz r0.x
        add [precise(xy)] r0.xyzw, |r0.xyzw|, l(1.0, 0, 0.5, -2.0)
        else
        discard_z r0.x
        endif
        mov oDepth, l(0.25)",
    );
}

#[test]
#[rustfmt::skip]
fn hull_and_geometry_declarations() {
    check(
        HS_5_0,
        &[
            &[op(113, 1)],
            &[op(147, 1) | 3 << 11],
            &[op(148, 1) | 3 << 11],
            &[op(149, 1) | 2 << 11],
            &[op(150, 1) | 3 << 11],
            &[op(151, 1) | 3 << 11],
            &[op(152, 2), 0x4280_0000],
            &[op(115, 1)],
            &[op(153, 2), 3],
            &[op(95, 4), 0x0021_90f2, 3, 1],
            &[op(91, 4), 0x0010_2012, 0, 3],
        ],
        "hs_decls
        dcl_input_control_point_count 3
        dcl_output_control_point_count 3
        dcl_tessellator_domain domain_tri
        dcl_tessellator_partitioning partitioning_fractional_odd
        dcl_tessellator_output_primitive output_triangle_cw
        dcl_hs_max_tessfactor l(64.0)
        hs_fork_phase
        dcl_hs_fork_phase_instance_count 3
        dcl_input vicp[3][1].xyzw
        dcl_indexRange o0.x, 3",
    );
    check(
        2 << 16 | 0x50,
        &[
            &[op(93, 1) | 3 << 11],
            &[op(143, 3), 0x0011_0000, 0],
            &[op(92, 1) | 5 << 11],
            &[op(94, 2), 6],
            &[op(206, 2), 2],
        ],
        "dcl_inputprimitive triangle
        dcl_stream m0
        dcl_outputtopology trianglestrip
        dcl_maxout 6
        dcl_gsinstances 2",
    );
}

#[test]
#[rustfmt::skip]
fn compute_program() {
    check(
        CS_5_0,
        &[
            &[op(155, 4), 8, 8, 1],
            &[op(156, 4) | 3 << 11 | 1 << 16, 0x0011_e000, 0, 0x4444],
            &[op(157, 3), 0x0011_e000, 1],
            &[op(158, 4) | 1 << 23, 0x0011_e000, 2, 16],
            &[op(159, 4), 0x0011_f000, 0, 64],
            &[op(160, 5), 0x0011_f000, 1, 4, 8],
            &[op(161, 3), 0x0010_7000, 0],
            &[op(162, 4), 0x0010_7000, 1, 32],
            &[op(190, 1) | 0b0011 << 11],
            &[
                1 << 31 | op(61, 8) | 2 << 11, 3 << 6 | 2, 0x0010_0032, 0, 0x4001, 0,
                0x0010_7e46, 0,
            ],
        ],
        "dcl_thread_group 8, 8, 1
        dcl_uav_typed_texture2d_glc (uint,uint,uint,uint) u0
        dcl_uav_raw u1
        dcl_uav_structured_opc u2, 16
        dcl_tgsm_raw g0, 64
        dcl_tgsm_structured g1, 4, 8
        dcl_resource_raw t0
        dcl_resource_structured t1, 32
        sync_g_t
        resinfo_indexable_uint(texture2d) r0.xy, l(0), t0.xyzw",
    );
}

#[test]
fn unknown_forms_are_unsupported() {
    // Reserved, interface and tiled-resource opcodes, and one past the table.
    for opcode in [107, 112, 120, 144, 219, 236, 2047] {
        unsupported(PS_5_0, &[op(opcode, 1)]);
    }
    unsupported(PS_5_0, &[62]); // No length.
    unsupported(PS_5_0, &[op(62, 1) | 1 << 11]); // Reserved control bit.
    unsupported(0x51, &[op(62, 1)]); // Shader Model 5.1.
    unsupported(6 << 16 | 0x50, &[op(62, 1)]); // Unknown stage.
    unsupported(PS_5_0, &[53 | 9 << 11, 2]); // Custom data class.
    unsupported(PS_5_0, &[1 << 31 | op(62, 2), 4]); // Extended opcode.
    unsupported(PS_5_0, &[1 << 31 | op(62, 3), 1 << 31 | 2, 1]); // Order.
    for operand in [
        0x0000_0003, // Component count.
        0x0000_000e, // Selection mode.
        0x0000_0100, // Reserved bit.
        0x0002_b000, // Register file.
        0x0040_0000, // Index form without an index.
        0x0050_0000, // 64-bit index.
        0x0000_5001, // 64-bit immediate.
        0x0000_4000, // Immediate without components.
    ] {
        unsupported(PS_5_0, &[op(4, 4), operand, 0, 0]);
    }
    for extension in [0, 2, 1 << 8 | 1, 3 << 14 | 1, 1 << 31 | 1] {
        unsupported(PS_5_0, &[op(4, 3), 1 << 31, extension]);
    }
    // An index whose register is itself indexed, without end.
    let mut nested = vec![op(4, 40)];
    nested.extend([0x0090_000a; 39]);
    unsupported(PS_5_0, &nested);
    // Operands left over, and custom data shorter than its own header.
    for instruction in [&[op(62, 2), 0][..], &[53, 1]] {
        let result = Program::decode(&program(PS_5_0, &[instruction]));
        assert!(matches!(result, Err(Error::Malformed(_))));
    }
}

#[test]
fn drops_operand_extensions_that_change_nothing() {
    let read = |tokens: &[u32]| Program::decode(&program(PS_5_0, &[tokens])).unwrap();
    let plain = read(&[op(4, 2), 0]);
    assert_eq!(read(&[op(4, 3), 1 << 31, 1]), plain);
}

#[test]
fn refuses_to_encode_invalid_programs() {
    let register = |indices| Operand {
        kind: OperandKind::Register {
            file: RegisterFile::Temp,
            indices,
        },
        components: Components::Mask(ComponentMask::ALL),
        negate: false,
        absolute: false,
        precision: MinPrecision::Default,
    };
    let encode = |operation| {
        Program {
            stage: Stage::Pixel,
            major: 5,
            minor: 0,
            instructions: vec![Instruction::Operation(operation)],
        }
        .encode()
    };
    let r0 = register(vec![Index::Immediate(0)]);
    let good = Operation::new(Opcode::Mov, vec![r0.clone(), r0.clone()]);
    assert!(encode(good.clone()).is_ok());
    let wide = register(vec![Index::Immediate(0); 4]);
    let scalar = Operand {
        kind: OperandKind::Immediate(0),
        ..r0.clone()
    };
    for bad in [
        Operation::new(Opcode::Mov, vec![r0.clone()]),
        Operation::new(Opcode::Mov, vec![r0.clone(), wide]),
        Operation::new(Opcode::Mov, vec![r0, scalar]),
        Operation {
            offsets: Some([8, 0, 0]),
            ..good.clone()
        },
        Operation {
            control: Control::Test(Test::Zero),
            ..good
        },
    ] {
        assert!(encode(bad).is_err());
    }
}
