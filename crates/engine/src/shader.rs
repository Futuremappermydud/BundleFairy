//! Converts Unity's `Shader` objects. Each kind of change has a module, and
//! `plan.rs` decides which ones a bundle needs.

pub mod api;
pub mod object;
pub mod pipeline;
pub mod stereo;
