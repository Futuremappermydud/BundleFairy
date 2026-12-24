//! Shader translation. See `docs/shaders.md` for the design.
//!
//! D3D11 bytecode can be decoded and re-encoded without loss. The IR, stereo
//! passes and the GLSL ES reader and writer follow in milestones 2 and 3.

pub mod dxbc;
pub mod sm5;
mod token;
