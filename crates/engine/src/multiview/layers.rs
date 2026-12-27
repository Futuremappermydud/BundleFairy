//! Share a sampler between compatible, immutable 2D images. The asset pass
//! supplies the array property and the exact layer order for every material.
use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_shader::ir::{
    Expr, ExprKind, Module, Sample, SampleMode, Scalar, Texture, TextureShape, Type,
};

use super::samplers::MAX as LIMIT;

fn compatible(sample: &Sample) -> bool {
    let uv = Type::new(Scalar::Float, 2);
    sample.coordinates.ty == uv
        && match &sample.mode {
            SampleMode::Implicit => true,
            SampleMode::Bias(value) | SampleMode::Level(value) => {
                value.ty == Type::new(Scalar::Float, 1)
            }
            SampleMode::Gradient(x, y) => x.ty == uv && y.ty == uv,
            SampleMode::Compare(_) | SampleMode::CompareLevelZero(_) | SampleMode::Fetch(_) => {
                false
            }
        }
}

fn occupied(module: &Module, name: &str) -> bool {
    module.textures.iter().any(|t| t.name == name)
        || module.uniforms.iter().any(|u| u.name == name)
        || module.blocks.iter().any(|b| b.name == name)
        || module.buffers.iter().any(|(_, n)| n == name)
}

/// Resolve the budget before making any changes. Variants can omit sources,
/// but layer numbers always refer to the complete serialized array.
pub(super) fn lower(
    vertex: &Module,
    fragment: &mut Module,
    groups: &BTreeMap<String, Vec<String>>,
) -> bool {
    let count = fragment.textures.len();
    if count <= LIMIT || groups.is_empty() {
        return false;
    }
    let mut excluded = BTreeSet::new();
    let mut invalid = false;
    for stmt in &mut fragment.body {
        stmt.walk_mut(&mut |expr| {
            let (index, valid) = match &expr.kind {
                ExprKind::TextureSize { texture, .. } => (*texture, false),
                ExprKind::Sample(s) => (s.texture, compatible(s)),
                _ => return,
            };
            invalid |= index >= count;
            if !valid {
                excluded.insert(index);
            }
        });
    }
    if invalid {
        return false;
    }
    let mut slots = BTreeSet::new();
    let mut available = BTreeSet::new();
    for (i, tex) in fragment.textures.iter().enumerate() {
        if !slots.insert(&tex.name) {
            return false;
        }
        if tex.shape == TextureShape::D2
            && !tex.shadow
            && !excluded.contains(&i)
            && !vertex.textures.iter().any(|v| v.name == tex.name)
        {
            available.insert(&tex.name);
        }
    }

    let mut packing = BTreeMap::new();
    let mut remaining = count;
    for (array, sources) in groups {
        let present: Vec<_> = sources
            .iter()
            .enumerate()
            .filter(|(_, name)| slots.contains(*name))
            .collect();
        if present.len() < 2 || present.iter().any(|(_, name)| !available.contains(*name)) {
            continue;
        }
        if occupied(vertex, array)
            || occupied(fragment, array)
            || !array.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
            || array.starts_with("gl_")
            || array.starts_with("bf_")
            || !array.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return false;
        }
        let saved = present.len() - 1;
        for (layer, name) in present {
            let Ok(layer) = u16::try_from(layer) else {
                return false;
            };
            if packing.insert(name, (array, layer)).is_some() {
                return false;
            }
        }
        remaining -= saved;
        if remaining <= LIMIT {
            break;
        }
    }
    if remaining > LIMIT {
        return false;
    }

    // Put each array in its first source slot. Keep the relative order of
    // unaffected textures and remap their references, including size queries.
    let mut textures = Vec::with_capacity(remaining);
    let mut arrays = BTreeMap::new();
    let mut remap = Vec::with_capacity(count);
    for tex in &fragment.textures {
        if let Some(&(name, layer)) = packing.get(&tex.name) {
            let slot = arrays.entry(name).or_insert_with(|| {
                let index = textures.len();
                textures.push(Texture {
                    name: name.clone(),
                    shape: TextureShape::D2Array,
                    shadow: false,
                });
                index
            });
            remap.push((*slot, Some(layer)));
        } else {
            remap.push((textures.len(), None));
            textures.push(tex.clone());
        }
    }
    for stmt in &mut fragment.body {
        stmt.walk_mut(&mut |expr| match &mut expr.kind {
            ExprKind::Sample(s) => {
                if let Some(&(slot, layer)) = remap.get(s.texture) {
                    s.texture = slot;
                    if let Some(layer) = layer {
                        // Array gradients and integer offsets still address only U and V.
                        let uv = std::mem::replace(&mut s.coordinates, Expr::float(0.0));
                        s.coordinates = Expr::vector(vec![uv, Expr::float(f32::from(layer))]);
                    }
                }
            }
            ExprKind::TextureSize { texture, .. } => {
                if let Some(&(slot, _)) = remap.get(*texture) {
                    *texture = slot;
                }
            }
            _ => {}
        });
    }
    fragment.textures = textures;
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use bundle_fairy_shader::{ir::Statement, sm5::Stage};

    fn stage(count: usize) -> Module {
        Module {
            layout: Default::default(),
            stage: if count == 0 {
                Stage::Vertex
            } else {
                Stage::Pixel
            },
            inputs: vec![],
            outputs: vec![],
            uniforms: vec![],
            blocks: vec![],
            textures: (0..count)
                .map(|i| Texture {
                    name: format!("tex{i}"),
                    shape: TextureShape::D2,
                    shadow: false,
                })
                .collect(),
            buffers: vec![],
            immediates: vec![],
            indexable: vec![],
            body: (0..count)
                .map(|texture| {
                    let coordinates =
                        Expr::vector(vec![Expr::float(texture as f32), Expr::float(0.5)]);
                    let mode = match texture % 4 {
                        0 => SampleMode::Implicit,
                        1 => SampleMode::Bias(Expr::float(-0.5)),
                        2 => SampleMode::Level(Expr::float(2.0)),
                        _ => SampleMode::Gradient(
                            Expr::float(0.1).splat(2),
                            Expr::float(0.2).splat(2),
                        ),
                    };
                    Statement::Let(
                        0,
                        Expr::new(
                            Scalar::Float,
                            4,
                            ExprKind::Sample(Box::new(Sample {
                                texture,
                                coordinates,
                                mode,
                                offset: Some([1, -2, 0]),
                            })),
                        ),
                    )
                })
                .collect(),
            uses_clip_space: false,
            is_direct3d_position: false,
            preserve_sine_hashes: false,
        }
    }

    fn sample(stmt: &mut Statement) -> &mut Sample {
        let Statement::Let(
            _,
            Expr {
                kind: ExprKind::Sample(s),
                ..
            },
        ) = stmt
        else {
            panic!()
        };
        s
    }

    fn size_query(texture: usize) -> Statement {
        Statement::Let(
            0,
            Expr::new(
                Scalar::Int,
                4,
                ExprKind::TextureSize {
                    texture,
                    level: Box::new(Expr::int(1)),
                },
            ),
        )
    }

    #[test]
    fn sparse_layers_preserve_uv_offsets_lod_bias_gradients_and_other_queries() {
        let mut f = stage(19);
        f.body.push(size_query(18));
        let mut expected = f.clone();
        let groups = BTreeMap::from([
            (
                "_A".into(),
                vec![
                    "omitted".into(),
                    "tex3".into(),
                    "tex0".into(),
                    "tex1".into(),
                ],
            ),
            (
                "_B".into(),
                vec!["tex10".into(), "unused".into(), "tex2".into()],
            ),
        ]);
        assert!(lower(&stage(0), &mut f, &groups));
        assert_eq!(f.textures.len(), 16);
        for (i, name) in ["_A", "_B"].iter().enumerate() {
            assert_eq!(
                f.textures[i],
                Texture {
                    name: name.to_string(),
                    shape: TextureShape::D2Array,
                    shadow: false,
                }
            );
        }
        for i in 0..19 {
            let s = sample(&mut expected.body[i]);
            let packed = match i {
                0 => Some((0, 2.0)),
                1 => Some((0, 3.0)),
                2 => Some((1, 2.0)),
                3 => Some((0, 1.0)),
                10 => Some((1, 0.0)),
                _ => None,
            };
            if let Some((slot, layer)) = packed {
                s.texture = slot;
                s.coordinates = Expr::vector(vec![s.coordinates.clone(), Expr::float(layer)]);
            } else {
                s.texture = if i < 10 { i - 2 } else { i - 3 };
                assert_eq!(f.textures[s.texture].name, format!("tex{i}"));
            }
        }
        expected.body[19] = size_query(15);
        assert_eq!(f.body, expected.body);
    }

    #[test]
    fn leaves_in_budget_or_unrepresentable_variants_unchanged() {
        let groups = BTreeMap::from([("_A".into(), vec!["tex0".into(), "tex2".into()])]);
        let vertex = stage(0);
        let unchanged = |mut f: Module, v: &Module, g: &BTreeMap<String, Vec<String>>| {
            let original = f.clone();
            assert!(!lower(v, &mut f, g));
            assert_eq!(f, original);
        };
        for count in [16, 18] {
            unchanged(stage(count), &vertex, &groups);
        }
        for mode in [
            SampleMode::Fetch(Expr::int(0)),
            SampleMode::Compare(Expr::float(0.5)),
            SampleMode::CompareLevelZero(Expr::float(0.5)),
        ] {
            let mut f = stage(17);
            sample(&mut f.body[2]).mode = mode;
            unchanged(f, &vertex, &groups);
        }
        let mut f = stage(17);
        f.body.push(size_query(0));
        unchanged(f, &vertex, &groups);
        let mut f = stage(17);
        f.textures[0].shape = TextureShape::D2Array;
        unchanged(f, &vertex, &groups);
        let mut f = stage(17);
        f.textures[0].shadow = true;
        unchanged(f, &vertex, &groups);
        let mut f = stage(17);
        sample(&mut f.body[2]).coordinates = Expr::float(0.0);
        unchanged(f, &vertex, &groups);
        let mut v = stage(1);
        v.stage = Stage::Vertex;
        unchanged(stage(17), &v, &groups);
        v.textures[0].name = "_A".into();
        unchanged(stage(17), &v, &groups);
        let mut f = stage(17);
        f.textures[16].name = "_A".into();
        unchanged(f, &vertex, &groups);
        let duplicate = BTreeMap::from([("_A".into(), vec!["tex0".into(), "tex0".into()])]);
        unchanged(stage(17), &vertex, &duplicate);
    }
}
