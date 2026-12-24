//! Shader translation. See `docs/shaders.md` for the design.
//!
//! Only the DXBC container is implemented. Instruction decoding, the IR,
//! stereo passes and the GLSL ES and DXBC writers follow in milestones 2 and 3.

pub mod dxbc;
