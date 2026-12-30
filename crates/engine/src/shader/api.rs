//! Translates shaders from one graphics API to another.

use std::collections::BTreeSet;

use bundle_fairy_core::{Error, Result};
use bundle_fairy_shader::ir::{BufferLayout, ElementLayout, MemberLayout, Scalar, StageInput};
use bundle_fairy_unity::{
    ConstantBufferInfo, ShaderBinding, ShaderBindingKind, ShaderParameter, ShaderProgram,
};

use super::object::*;

pub mod to_d3d11;
pub mod to_gles3;

/// Unity scales screen positions by this, whose sign is that of the platform.
pub const PROJECTION_PARAMETERS: &str = "_ProjectionParams";

/// Matrices whose depth and height Unity adapts to the graphics API. The
/// `unity_CameraProjection` pair always follows OpenGL.
pub const PROJECTIONS: [&str; 4] = [
    "glstate_matrix_projection",
    "unity_MatrixVP",
    "unity_StereoMatrixP",
    "unity_StereoMatrixVP",
];

/// Everything in a program that its translation depends on, so not its
/// keywords.
pub type Contents<'a> = (
    [i32; 2],
    &'a [u8],
    &'a [[i32; 2]],
    &'a [ConstantBufferInfo],
    &'a [ShaderBinding],
);

pub fn contents(variant: &Variant) -> Contents<'_> {
    let program = &variant.program;
    (
        [program.version, program.kind],
        program.code.as_slice(),
        program.channels.as_slice(),
        program.buffers.as_slice(),
        program.bindings.as_slice(),
    )
}

/// The variant that differs only in not having shadows from the main light.
///
/// Unity does not build some keywords without these shadows, such as
/// `LIGHTMAP_SHADOW_MIXING` without a lightmap. The closest variant is only taken
/// if the keywords that it lacks change nothing with shadows.
pub fn without_shadows<'a>(vertex: &Variant, vertices: &'a [Variant]) -> Result<&'a Variant> {
    let missing = || Error::Unsupported("a shader that always has screen shadows".into());
    let mut wanted = vertex.keywords.clone();
    wanted.retain(|word| word != SCREEN_SHADOWS);
    if let Some(exact) = vertices.iter().find(|variant| variant.keywords == wanted) {
        return Ok(exact);
    }
    let known: BTreeSet<_> = wanted.iter().collect();
    let fitting = vertices
        .iter()
        .filter(|variant| variant.keywords.iter().all(|word| known.contains(word)));
    let closest = fitting
        .max_by_key(|variant| variant.keywords.len())
        .ok_or_else(missing)?;
    let mut shadowed = closest.keywords.clone();
    shadowed.push(SCREEN_SHADOWS.into());
    shadowed.sort_unstable();
    // If two have the same keywords, the last one counts.
    let mut others = vertices.iter().rev();
    others
        .find(|variant| variant.keywords == shadowed)
        .filter(|variant| contents(variant) == contents(vertex))
        .map(|_| closest)
        .ok_or_else(missing)
}

/// The keywords that `variants` have and none of `others` do.
pub fn only_in<'a, T>(
    variants: &'a [T],
    others: &[T],
    words: fn(&T) -> &[String],
) -> BTreeSet<&'a str> {
    let known: BTreeSet<_> = others.iter().flat_map(words).collect();
    let all = variants.iter().flat_map(words);
    all.filter(|word| !known.contains(word))
        .map(String::as_str)
        .collect()
}

/// Reads a program with the names from its metadata.
pub fn stage_input(program: &ShaderProgram) -> Result<StageInput<'_>> {
    let (_, container) = split(program)?;
    let (mut buffers, mut resources) = (Vec::new(), Vec::new());
    for binding in &program.bindings {
        let register = unsigned(binding.register)?;
        match binding.kind {
            ShaderBindingKind::Texture { .. } | ShaderBindingKind::Other { kind: 2, .. } => {
                resources.push((register, binding.name.clone()));
            }
            ShaderBindingKind::Other { .. } => {}
            ShaderBindingKind::ConstantBuffer(_) => {
                let mut known = program.buffers.iter();
                let buffer = known
                    .find(|buffer| buffer.name == binding.name)
                    .ok_or_else(|| Error::Malformed(format!("no buffer {}", binding.name)))?;
                buffers.push(layout(buffer, register)?);
            }
        }
    }
    Ok(StageInput {
        container,
        buffers,
        resources,
        projections: &PROJECTIONS,
    })
}

fn layout(buffer: &ConstantBufferInfo, slot: u32) -> Result<BufferLayout> {
    let element = match buffer.structs.as_slice() {
        [] => None,
        [only] if only.offset == 0 && buffer.parameters.is_empty() && only.size % 16 == 0 => {
            Some(ElementLayout {
                name: only.name.clone(),
                rows: unsigned(only.size)? / 16,
                members: members(&only.members)?,
            })
        }
        _ => {
            return Err(Error::Unsupported(format!(
                "structures in buffer {}",
                buffer.name
            )));
        }
    };
    Ok(BufferLayout {
        slot,
        name: buffer.name.clone(),
        members: members(&buffer.parameters)?,
        element,
    })
}

fn members(parameters: &[ShaderParameter]) -> Result<Vec<MemberLayout>> {
    let members = parameters.iter().map(|item| {
        let is_matrix = item.is_matrix != 0;
        if is_matrix && (item.rows, item.columns) != (4, 4) || !(1..=4).contains(&item.columns) {
            return Err(Error::Unsupported(format!("the shape of {}", item.name)));
        }
        Ok(MemberLayout {
            name: item.name.clone(),
            offset: unsigned(item.offset)?,
            scalar: match item.component {
                0 => Scalar::Float,
                // Booleans are stored as integers too.
                1 | 2 => Scalar::Int,
                other => {
                    let name = &item.name;
                    return Err(Error::Unsupported(format!("type {other} of {name}")));
                }
            },
            columns: item.columns as u8,
            is_matrix,
            array_size: unsigned(item.array_size)?,
        })
    });
    members.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_keywords_that_only_one_stage_has() {
        let variants = |words: &[&str]| vec![words.iter().map(|word| (*word).into()).collect()];
        let (vertex, domain): (Vec<Vec<String>>, _) = (variants(&["A"]), variants(&["A", "D"]));
        let only = only_in(&domain, &vertex, Vec::as_slice);
        assert_eq!(only, BTreeSet::from(["D"]));
    }
}
