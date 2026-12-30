//! What Unity has to know to bind values to a linked GLES3 program.

use bundle_fairy_core::{Error, Result};
use bundle_fairy_shader::{
    glsl::{Linked, STEREO_MATRICES},
    ir::{Block, Scalar, TextureShape, Uniform},
};
use bundle_fairy_unity::{
    ConstantBufferInfo, ShaderBinding, ShaderBindingKind, ShaderParameter, ShaderProgram,
    StructParameter,
};

use crate::shader::object::*;

const LOOSE: &str = "$Globals";

/// Fills in what a linked program needs bound to it.
pub(super) fn describe(
    program: &mut ShaderProgram,
    linked: &Linked,
    sources: &[&ShaderProgram],
) -> Result<()> {
    // Unity's order.
    let first = [&linked.fragment_uniforms, &linked.vertex_uniforms];
    for uniforms in first.into_iter().chain(&linked.other_uniforms) {
        if !uniforms.is_empty() {
            program.buffers.push(loose_uniforms(uniforms)?);
        }
    }
    for (index, texture) in linked.textures.iter().enumerate() {
        let index = signed(u32::try_from(index).unwrap_or(u32::MAX))?;
        let dimension = match texture.shape {
            TextureShape::D2 => TEXTURE_2D,
            TextureShape::D3 => 3,
            TextureShape::Cube => 4,
            TextureShape::D2Array => TEXTURE_2D_ARRAY,
            TextureShape::CubeArray => 6,
        };
        program.bindings.push(ShaderBinding {
            name: texture.name.clone(),
            register: index,
            kind: ShaderBindingKind::Texture {
                dimension,
                sampler: index,
                multisampled: false,
            },
        });
    }
    for (index, block) in linked.blocks.iter().enumerate() {
        let info = match block {
            None => stereo_globals(),
            Some(block) => {
                let mut buffers = sources.iter().flat_map(|source| &source.buffers);
                let source = buffers
                    .find(|buffer| buffer.name == block.name)
                    .ok_or_else(|| Error::Malformed(format!("no buffer {}", block.name)))?;
                instanced(source, block)?
            }
        };
        program.bindings.push(ShaderBinding {
            name: info.name.clone(),
            register: signed(u32::try_from(index).unwrap_or(u32::MAX))?,
            kind: ShaderBindingKind::ConstantBuffer(0),
        });
        program.buffers.push(info);
    }
    for (slot, name) in &linked.buffers {
        program.bindings.push(ShaderBinding {
            name: name.clone(),
            register: signed(*slot)?,
            kind: ShaderBindingKind::Other { kind: 2, value: 0 },
        });
    }
    Ok(())
}

/// Lays out the uniforms of one stage as Unity does: like a constant buffer,
/// although OpenGL binds each by name.
fn loose_uniforms(uniforms: &[Uniform]) -> Result<ConstantBufferInfo> {
    let too_large = || Error::Unsupported("too many uniforms".into());
    let (mut parameters, mut end) = (Vec::new(), 0u32);
    for uniform in uniforms {
        let columns = u32::from(uniform.columns);
        let is_list = uniform.is_matrix || uniform.array_size > 0;
        let (align, size) = if is_list {
            let rows = if uniform.is_matrix { 4 } else { 1 };
            let size = uniform.array_size.max(1).checked_mul(16 * rows);
            (16, size.ok_or_else(too_large)?)
        } else {
            let align = match columns {
                1 => 4,
                2 => 8,
                _ => 16,
            };
            (align, 4 * columns)
        };
        let offset = end.checked_next_multiple_of(align).ok_or_else(too_large)?;
        end = offset.checked_add(size).ok_or_else(too_large)?;
        parameters.push(ShaderParameter {
            name: uniform.name.clone(),
            component: match uniform.name.as_str() {
                // Unity's own type for its only integer on Android.
                "unity_BaseInstanceID" => 5,
                _ => i32::from(uniform.scalar != Scalar::Float),
            },
            rows: if uniform.is_matrix { 4 } else { 1 },
            columns: columns as i32,
            is_matrix: uniform.is_matrix.into(),
            array_size: signed(uniform.array_size)?,
            offset: signed(offset)?,
        });
    }
    // The parsed form keeps vectors and matrices apart, so the order must not
    // depend on how they are mixed.
    parameters.sort_by_key(|parameter| parameter.is_matrix);
    Ok(ConstantBufferInfo {
        name: LOOSE.into(),
        size: signed(end)?,
        parameters,
        structs: Vec::new(),
    })
}

fn stereo_globals() -> ConstantBufferInfo {
    let parameter = |name: &str, columns, is_matrix: bool, offset| ShaderParameter {
        name: name.into(),
        component: 0,
        rows: if is_matrix { 4 } else { 1 },
        columns,
        is_matrix: is_matrix.into(),
        array_size: 2,
        offset,
    };
    let mut parameters = vec![
        parameter("unity_StereoWorldSpaceCameraPos", 3, false, 1024),
        parameter("unity_StereoScaleOffset", 4, false, 1056),
    ];
    let matrices = STEREO_MATRICES.iter().zip((0..).step_by(128));
    parameters.extend(matrices.map(|(name, offset)| parameter(name, 4, true, offset)));
    ConstantBufferInfo {
        name: STEREO_GLOBALS.into(),
        size: STEREO_GLOBALS_SIZE,
        parameters,
        structs: Vec::new(),
    }
}

/// A buffer with one structure for each instance. Unity declares two and lets
/// the player raise that.
fn instanced(source: &ConstantBufferInfo, block: &Block) -> Result<ConstantBufferInfo> {
    const DECLARED: i32 = 2;
    let (offsets, end) = block.opengl_layout();
    let mut structs: Vec<StructParameter> = source
        .structs
        .iter()
        .map(|item| StructParameter {
            array_size: DECLARED,
            ..item.clone()
        })
        .collect();
    for item in &mut structs {
        item.size = item.size.max(signed(end.next_multiple_of(16))?);
        for member in &mut item.members {
            let mut places = block.members.iter().zip(&offsets);
            if let Some((_, offset)) = places.find(|(known, _)| known.name == member.name) {
                member.offset = signed(*offset)?;
            }
        }
    }
    let size = structs.iter().try_fold(0i32, |size, item| {
        size.checked_add(item.size.checked_mul(DECLARED)?)
    });
    Ok(ConstantBufferInfo {
        name: source.name.clone(),
        size: size.ok_or_else(|| Error::Unsupported("large instance buffer".into()))?,
        parameters: Vec::new(),
        structs,
    })
}
