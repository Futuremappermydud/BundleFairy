//! The default uniform location namespace is shared by every linked stage.
//! Array elements occupy consecutive locations even for dynamically indexed
//! scalars. A uniform block uses a binding instead of individual locations.

use super::*;
use std::cmp::Reverse;
use std::collections::BTreeMap;

// GL_MAX_UNIFORM_LOCATIONS and GL_MAX_UNIFORM_BLOCK_SIZE on Quest (Adreno 740).
const LOCATION_LIMIT: u64 = 1024;
const BLOCK_ROWS: u64 = 65536 / 16;

/// A std140 block with no instance name, so the original accesses still use
/// the uniforms' names. Array strides, including vec3[], are 16-byte rows.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ArrayBlock {
    pub name: String,
    pub members: Vec<Uniform>,
}

fn locations(uniform: &Uniform) -> u64 {
    // The emitter represents each matrix as an array of four vec4s.
    u64::from(uniform.array_size.max(1)) * if uniform.is_matrix { 4 } else { 1 }
}

pub(super) fn plan<'a>(
    stages: impl Iterator<Item = &'a Module> + Clone,
    textures: &[Texture],
) -> Result<Vec<ArrayBlock>> {
    let samplers = textures
        .iter()
        .map(|t| 1 + u64::from(t.shadow))
        .sum::<u64>();
    let fields = stages.clone().flat_map(|stage| &stage.uniforms);
    // Avoid building a name table on the common path.
    if samplers + fields.clone().map(locations).sum::<u64>() <= LOCATION_LIMIT {
        return Ok(Vec::new());
    }
    let mut globals = BTreeMap::new();
    for field in fields {
        if let Some(previous) = globals.insert(uniform_name(field), field)
            && previous != field
        {
            return Err(Error::Unsupported(format!(
                "conflicting uniform {}",
                field.name
            )));
        }
    }
    let mut used = samplers + globals.values().copied().map(locations).sum::<u64>();
    if used <= LOCATION_LIMIT {
        return Ok(Vec::new());
    }
    let mut candidates: Vec<_> = globals
        .values()
        .copied()
        .filter(|u| u.array_size > 0 && locations(u) <= BLOCK_ROWS)
        .collect();
    // Move the fewest declarations possible. The name order breaks ties
    // independently of the order in which stages reference their uniforms.
    candidates.sort_by_key(|u| Reverse(locations(u)));
    let mut blocks = Vec::new();
    let mut remaining = 0;
    let mut suffix = 0;
    for field in candidates {
        let rows = locations(field);
        if rows > remaining {
            let name = loop {
                let name = format!("bf_UniformArrays{suffix}");
                suffix += 1;
                if !globals.contains_key(&name)
                    && !textures.iter().any(|t| t.name == name)
                    && !stages.clone().any(|stage| {
                        stage.blocks.iter().any(|b| b.name == name)
                            || stage.uniforms.iter().any(|u| u.name == name)
                            || stage.buffers.iter().any(|(_, n)| n == &name)
                    })
                {
                    break name;
                }
            };
            blocks.push(ArrayBlock {
                name,
                members: Vec::new(),
            });
            remaining = BLOCK_ROWS;
        }
        if let Some(block) = blocks.last_mut() {
            block.members.push(field.clone());
        }
        remaining -= rows;
        used -= rows;
        if used <= LOCATION_LIMIT {
            return Ok(blocks);
        }
    }
    Err(Error::Unsupported(
        "uniform arrays exceed Quest binding limits".into(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sm5::Stage;

    const OPTIONS: Options = Options {
        es31: true,
        multiview: false,
    };

    fn stage(stage: Stage, uniforms: Vec<Uniform>) -> Module {
        Module {
            stage,
            uniforms,
            inputs: vec![],
            outputs: vec![],
            blocks: vec![],
            textures: vec![],
            buffers: vec![],
            immediates: vec![],
            indexable: vec![],
            body: vec![],
            uses_clip_space: false,
            is_direct3d_position: false,
        }
    }

    fn array(name: &str, array_size: u32) -> Uniform {
        Uniform {
            name: name.into(),
            scalar: Scalar::Float,
            columns: 3,
            is_matrix: false,
            array_size,
        }
    }

    #[test]
    fn counts_shared_arrays_once_and_keeps_the_limit_loose() {
        let uniforms = vec![array("Samples", 1024)];
        let vertex = stage(Stage::Vertex, uniforms.clone());
        let pixel = stage(Stage::Pixel, uniforms.clone());
        let linked = write(&vertex, &pixel, OPTIONS).unwrap();
        assert!(linked.array_blocks.is_empty());
        assert_eq!(linked.vertex_uniforms, uniforms);
        assert_eq!(linked.fragment_uniforms, uniforms);
        assert_eq!(
            linked
                .source
                .matches("uniform \tvec3 Samples[1024];")
                .count(),
            2
        );
    }

    #[test]
    fn moves_the_largest_shared_array_once_after_existing_blocks() {
        let a = array("Samples", 600);
        let b = array("Other", 423);
        let mut vertex = stage(Stage::Vertex, vec![a.clone()]);
        vertex.blocks.push(Block {
            name: "bf_UniformArrays0".into(),
            rows: 1,
        });
        let mut pixel = stage(Stage::Pixel, vec![a.clone(), b.clone()]);
        // A shadow texture declares two sampler uniforms, making 1,025 total.
        pixel.textures.push(Texture {
            name: "Image".into(),
            shape: TextureShape::D2,
            shadow: true,
        });
        pixel.body.push(Statement::Let(
            0,
            Expr::read(
                Place::Uniform {
                    uniform: 0,
                    row: Some(Box::new(Expr::int(599))),
                },
                Type::new(Scalar::Float, 3),
            ),
        ));
        let linked = write(&vertex, &pixel, OPTIONS).unwrap();
        assert_eq!(
            linked.array_blocks,
            [ArrayBlock {
                name: "bf_UniformArrays1".into(),
                members: vec![a]
            }]
        );
        assert!(linked.vertex_uniforms.is_empty());
        assert_eq!(linked.fragment_uniforms, [b]);
        assert_eq!(
            linked
                .source
                .matches("UNITY_BINDING(1) uniform bf_UniformArrays1 {")
                .count(),
            2
        );
        assert_eq!(
            linked
                .source
                .matches("UNITY_UNIFORM vec3 Samples[600];")
                .count(),
            2
        );
        assert!(linked.source.contains("Samples[599]"));
        assert!(!linked.source.contains("uniform \tvec3 Samples"));
    }

    #[test]
    fn splits_full_blocks_and_preserves_flattened_matrices() {
        let vertex = stage(Stage::Vertex, vec![]);
        let mut matrix = array("Matrices", 257);
        matrix.is_matrix = true;
        matrix.columns = 4;
        let pixel = stage(Stage::Pixel, vec![matrix.clone(), array("Large", 4096)]);
        let linked = write(&vertex, &pixel, OPTIONS).unwrap();
        assert_eq!(linked.array_blocks.len(), 2);
        assert_eq!(linked.array_blocks[1].members, [matrix]);
        assert!(
            linked
                .source
                .contains("UNITY_UNIFORM vec4 hlslcc_mtx4x4Matrices[1028];")
        );
        assert_eq!(linked.source.matches("uniform bf_UniformArrays").count(), 2);
        let pixel = stage(Stage::Pixel, vec![array("TooLarge", 4097)]);
        assert!(write(&vertex, &pixel, OPTIONS).is_err());
    }
}
