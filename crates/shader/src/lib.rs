//! Shader translation. See `docs/shaders.md` for the design.
//!
//! D3D11 bytecode can be decoded and re-encoded without loss, and rewritten for
//! single-pass instanced stereo. Vertex and pixel programs can also be lowered to
//! a typed IR and written as GLSL ES.

pub mod dxbc;
pub mod emit;
pub mod glsl;
pub mod hlsl;
pub mod ir;
pub mod sm5;
pub mod stereo;
mod token;
pub mod urp;
