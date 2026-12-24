//! Disassembly close to Direct3D assembly text, for debugging and tests.

use std::fmt::{Display, Formatter, Result};

use super::{
    declaration::{
        Declaration, GlobalFlags, InputPrimitive, ReturnType, System, SystemValue, UavFlags,
    },
    opcode::Opcode,
    operand::{ComponentMask, Components, Index, MinPrecision, Operand, OperandKind, RegisterFile},
    program::{Control, Instruction, Operation, Program},
};

impl Display for Program {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        writeln!(f, "{}_{}_{}", self.stage, self.major, self.minor)?;
        let mut depth = 0usize;
        for instruction in &self.instructions {
            let opcode = match instruction {
                Instruction::Operation(operation) => Some(operation.opcode),
                _ => None,
            };
            let closes = matches!(
                opcode,
                Some(Opcode::Else | Opcode::Endif | Opcode::Endloop | Opcode::Endswitch)
            );
            let opens = matches!(
                opcode,
                Some(Opcode::Else | Opcode::If | Opcode::Loop | Opcode::Switch)
            );
            depth = depth.saturating_sub(closes.into());
            // Hostile programs can nest without end, so indentation stops.
            writeln!(f, "{:width$}{instruction}", "", width = depth.min(32) * 2)?;
            depth += usize::from(opens);
        }
        Ok(())
    }
}

impl Display for Instruction {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Declaration(declaration) => declaration.fmt(f),
            Self::Operation(operation) => operation.fmt(f),
            Self::ImmediateConstantBuffer(rows) => {
                write!(f, "dcl_immediateConstantBuffer {{ ")?;
                for (index, row) in rows.iter().enumerate() {
                    write!(f, "{}{{ ", if index > 0 { ", " } else { "" })?;
                    values(f, row)?;
                    write!(f, " }}")?;
                }
                write!(f, " }}")
            }
            Self::CustomData { class, data } => {
                write!(f, "// {class}, {} tokens", data.len())
            }
        }
    }
}

impl Display for Operation {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        write!(f, "{}", self.opcode)?;
        if self.shape.is_some() {
            write!(f, "_indexable")?;
        }
        match self.control {
            Control::None => {}
            Control::Test(test) => write!(f, "{test}")?,
            Control::ResourceInfo(info) => write!(f, "{info}")?,
            Control::SampleInfo { uint } => write!(f, "{}", if uint { "_uint" } else { "" })?,
            Control::Sync {
                threads,
                shared_memory,
                uav_group,
                uav_global,
            } => {
                for (set, name) in [
                    (uav_global, "_uglobal"),
                    (uav_group, "_ugroup"),
                    (shared_memory, "_g"),
                    (threads, "_t"),
                ] {
                    write!(f, "{}", if set { name } else { "" })?;
                }
            }
        }
        if self.saturate {
            write!(f, "_sat")?;
        }
        if let Some([u, v, w]) = self.offsets {
            write!(f, "({u},{v},{w})")?;
        }
        if let Some(shape) = self.shape {
            write!(f, "({}", shape.dimension)?;
            if shape.stride != 0 {
                write!(f, ", stride={}", shape.stride)?;
            }
            write!(f, ")")?;
        }
        if let Some(types) = &self.return_type {
            return_type(f, types)?;
        }
        if self.precise != ComponentMask::NONE {
            write!(f, " [precise({})]", self.precise)?;
        }
        for (index, operand) in self.operands.iter().enumerate() {
            write!(f, "{}{operand}", if index > 0 { ", " } else { " " })?;
        }
        Ok(())
    }
}

impl Display for Operand {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        if self.negate {
            write!(f, "-")?;
        }
        if self.absolute {
            write!(f, "|")?;
        }
        match &self.kind {
            OperandKind::Immediate(value) => {
                write!(f, "l(")?;
                values(f, &[*value])?;
                write!(f, ")")?;
            }
            OperandKind::Immediate4(row) => {
                write!(f, "l(")?;
                values(f, row)?;
                write!(f, ")")?;
            }
            OperandKind::Register { file, indices } => {
                write!(f, "{file}")?;
                // The register number follows the letter. Other indices, and
                // files that are themselves arrays, use brackets.
                let array = match file {
                    RegisterFile::ImmediateConstantBuffer
                    | RegisterFile::InputControlPoint
                    | RegisterFile::OutputControlPoint => true,
                    RegisterFile::Input => indices.len() > 1,
                    _ => false,
                };
                for (position, index) in indices.iter().enumerate() {
                    match index {
                        Index::Immediate(value) if position == 0 && !array => {
                            write!(f, "{value}")?;
                        }
                        _ => write!(f, "[{index}]")?,
                    }
                }
                match self.components {
                    Components::Mask(mask) if mask != ComponentMask::NONE => write!(f, ".{mask}")?,
                    Components::Swizzle(swizzle) => {
                        write!(f, ".")?;
                        for component in swizzle {
                            write!(f, "{component}")?;
                        }
                    }
                    Components::Select(component) => write!(f, ".{component}")?,
                    _ => {}
                }
            }
        }
        if self.absolute {
            write!(f, "|")?;
        }
        if self.precision != MinPrecision::Default {
            write!(f, " {{{}}}", self.precision)?;
        }
        Ok(())
    }
}

impl Display for Index {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::Immediate(value) => write!(f, "{value}"),
            Self::Relative { base, offset } => {
                write!(f, "{base}")?;
                match offset {
                    Some(offset) => write!(f, " + {offset}"),
                    None => Ok(()),
                }
            }
        }
    }
}

impl Display for ComponentMask {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        for component in self.components() {
            write!(f, "{component}")?;
        }
        Ok(())
    }
}

impl Display for Declaration {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        match self {
            Self::GlobalFlags(flags) => write!(f, "dcl_globalFlags {flags}"),
            Self::Resource {
                dimension,
                samples,
                register,
                return_type: types,
            } => {
                write!(f, "dcl_resource_{dimension}")?;
                if *samples != 0 {
                    write!(f, "({samples})")?;
                }
                write!(f, " ")?;
                return_type(f, types)?;
                write!(f, " {register}")
            }
            Self::ResourceRaw(register) => write!(f, "dcl_resource_raw {register}"),
            Self::ResourceStructured { register, stride } => {
                write!(f, "dcl_resource_structured {register}, {stride}")
            }
            Self::ConstantBuffer { register, dynamic } => {
                let access = if *dynamic {
                    "dynamicIndexed"
                } else {
                    "immediateIndexed"
                };
                write!(f, "dcl_constantbuffer {register}, {access}")
            }
            Self::Sampler { mode, register } => write!(f, "dcl_sampler {register}, {mode}"),
            Self::IndexRange { register, count } => write!(f, "dcl_indexRange {register}, {count}"),
            Self::Input {
                interpolation,
                register,
                system,
            } => {
                write!(f, "dcl_input")?;
                if interpolation.is_some() {
                    write!(f, "_ps")?;
                }
                system_suffix(f, *system)?;
                if let Some(interpolation) = interpolation {
                    write!(f, " {interpolation}")?;
                }
                write!(f, " {register}")?;
                system_name(f, *system)
            }
            Self::Output { register, system } => {
                write!(f, "dcl_output")?;
                system_suffix(f, *system)?;
                write!(f, " {register}")?;
                system_name(f, *system)
            }
            Self::Temps(count) => write!(f, "dcl_temps {count}"),
            Self::IndexableTemp {
                register,
                count,
                components,
            } => write!(f, "dcl_indexableTemp x{register}[{count}], {components}"),
            Self::GsInputPrimitive(primitive) => {
                write!(f, "dcl_inputprimitive ")?;
                match primitive {
                    InputPrimitive::Point => write!(f, "point"),
                    InputPrimitive::Line => write!(f, "line"),
                    InputPrimitive::Triangle => write!(f, "triangle"),
                    InputPrimitive::LineAdjacency => write!(f, "lineadj"),
                    InputPrimitive::TriangleAdjacency => write!(f, "triangleadj"),
                    InputPrimitive::Patch(points) => write!(f, "patch{points}"),
                }
            }
            Self::GsOutputTopology(topology) => write!(f, "dcl_outputtopology {topology}"),
            Self::GsMaxOutputVertices(count) => write!(f, "dcl_maxout {count}"),
            Self::GsInstances(count) => write!(f, "dcl_gsinstances {count}"),
            Self::Stream(register) => write!(f, "dcl_stream {register}"),
            Self::InputControlPoints(count) => write!(f, "dcl_input_control_point_count {count}"),
            Self::OutputControlPoints(count) => {
                write!(f, "dcl_output_control_point_count {count}")
            }
            Self::TessDomain(domain) => write!(f, "dcl_tessellator_domain {domain}"),
            Self::TessPartitioning(partitioning) => {
                write!(f, "dcl_tessellator_partitioning {partitioning}")
            }
            Self::TessOutput(primitive) => {
                write!(f, "dcl_tessellator_output_primitive {primitive}")
            }
            Self::HsMaxTessFactor(bits) => {
                write!(f, "dcl_hs_max_tessfactor l({:?})", f32::from_bits(*bits))
            }
            Self::HsForkInstances(count) => {
                write!(f, "dcl_hs_fork_phase_instance_count {count}")
            }
            Self::HsJoinInstances(count) => {
                write!(f, "dcl_hs_join_phase_instance_count {count}")
            }
            Self::ThreadGroup([x, y, z]) => write!(f, "dcl_thread_group {x}, {y}, {z}"),
            Self::UavTyped {
                dimension,
                flags,
                register,
                return_type: types,
            } => {
                write!(f, "dcl_uav_typed_{dimension}{flags} ")?;
                return_type(f, types)?;
                write!(f, " {register}")
            }
            Self::UavRaw { flags, register } => write!(f, "dcl_uav_raw{flags} {register}"),
            Self::UavStructured {
                flags,
                counter,
                register,
                stride,
            } => {
                let counter = if *counter { "_opc" } else { "" };
                write!(f, "dcl_uav_structured{flags}{counter} {register}, {stride}")
            }
            Self::SharedMemoryRaw { register, bytes } => {
                write!(f, "dcl_tgsm_raw {register}, {bytes}")
            }
            Self::SharedMemoryStructured {
                register,
                stride,
                count,
            } => write!(f, "dcl_tgsm_structured {register}, {stride}, {count}"),
        }
    }
}

impl Display for GlobalFlags {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        let mut separator = "";
        for (flag, name) in [
            (Self::REFACTORING_ALLOWED, "refactoringAllowed"),
            (Self::DOUBLE_PRECISION, "enableDoublePrecisionFloatOps"),
            (Self::EARLY_DEPTH_STENCIL, "forceEarlyDepthStencil"),
            (
                Self::RAW_AND_STRUCTURED_BUFFERS,
                "enableRawAndStructuredBuffers",
            ),
            (Self::SKIP_OPTIMIZATION, "skipOptimization"),
            (Self::MINIMUM_PRECISION, "enableMinimumPrecision"),
            (Self::DOUBLE_EXTENSIONS, "enable11_1DoubleExtensions"),
            (Self::SHADER_EXTENSIONS, "enable11_1ShaderExtensions"),
        ] {
            if self.contains(flag) {
                write!(f, "{separator}{name}")?;
                separator = " | ";
            }
        }
        Ok(())
    }
}

impl Display for UavFlags {
    fn fmt(&self, f: &mut Formatter<'_>) -> Result {
        if self.globally_coherent {
            write!(f, "_glc")?;
        }
        if self.rasterizer_ordered {
            write!(f, "_rov")?;
        }
        Ok(())
    }
}

fn system_suffix(f: &mut Formatter<'_>, system: Option<SystemValue>) -> Result {
    f.write_str(match system.map(|value| value.system) {
        None => "",
        Some(System::Generated) => "_sgv",
        Some(System::Interpreted) => "_siv",
    })
}

fn system_name(f: &mut Formatter<'_>, system: Option<SystemValue>) -> Result {
    match system {
        Some(value) => write!(f, ", {}", value.name),
        None => Ok(()),
    }
}

fn return_type(f: &mut Formatter<'_>, [x, y, z, w]: &[ReturnType; 4]) -> Result {
    write!(f, "({x},{y},{z},{w})")
}

/// Prints raw values. Their type is unknown, so small integers print as
/// integers, ordinary floats as floats, and anything else in hexadecimal.
fn values(f: &mut Formatter<'_>, bits: &[u32]) -> Result {
    for (index, bits) in bits.iter().enumerate() {
        if index > 0 {
            write!(f, ", ")?;
        }
        let signed = *bits as i32;
        let float = f32::from_bits(*bits);
        if (-0xffff..=0xffff).contains(&signed) {
            write!(f, "{signed}")?;
        } else if float.is_normal() && (1e-9..1e15).contains(&float.abs()) {
            write!(f, "{float:?}")?;
        } else {
            write!(f, "{bits:#010x}")?;
        }
    }
    Ok(())
}
