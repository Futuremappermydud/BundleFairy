//! Shader Model 4 and 5 programs: the `SHDR` and `SHEX` chunks.
//!
//! The layout follows `D3D12TokenizedProgramFormat.hpp` in Microsoft's
//! DirectX-Headers (MIT). Decoding accepts only what it can write back exactly:
//! an unknown opcode, operand form or reserved bit is `Unsupported`.

mod declaration;
mod opcode;
mod operand;
mod program;
#[cfg(test)]
mod tests;
mod text;
mod tokens;

pub use declaration::{
    Declaration, Dimension, GlobalFlags, InputPrimitive, Interpolation, OutputTopology, ReturnType,
    SamplerMode, System, SystemName, SystemValue, TessDomain, TessOutput, TessPartitioning,
    UavFlags,
};
pub use opcode::Opcode;
pub use operand::{
    Component, ComponentMask, Components, Index, MinPrecision, Operand, OperandKind, RegisterFile,
};
pub use program::{
    Control, CustomDataClass, InfoReturn, Instruction, Operation, Program, ResourceShape, Stage,
    Test,
};
