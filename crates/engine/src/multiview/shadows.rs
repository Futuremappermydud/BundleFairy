//! Reconstruct Unity mobile forward directional shadows only from the desktop
//! shadow-fade calculation and its single screen attenuation lookup.
use super::*;
use ir::{Binary, Expr, ExprKind, Module, Place, Sample, SampleMode, Type};

const MAP: &str = "_ShadowMapTexture";
pub(super) const NOTE: &str = "directional shadows use the mobile single-map depth comparison";
const MATRIX: &str = "unity_WorldToShadow";
const FADE: &str = "unity_ShadowFadeCenterAndType";
const LIGHT: &str = "_LightShadowData";

type Translation = (ShaderProgram, BTreeSet<&'static str>);

pub(super) fn pair(
    out: &mut Output<'_>,
    vertex: &Variant,
    fragments: &[Variant],
    stereo: &StereoTextures,
) -> Option<[Translation; 2]> {
    let fragment = matching(vertex, fragments).ok()?;
    let mut bindings = fragment.program.bindings.iter().filter(|b| b.name == MAP);
    if vertex.keywords != fragment.keywords
        || vertex.group != fragment.group
        || !vertex.keywords.iter().any(|word| word == "DIRECTIONAL")
        || vertex.program.bindings.iter().any(|b| b.name == MAP)
        || vertex
            .program
            .buffers
            .iter()
            .any(|b| b.parameters.iter().any(|p| p.name == MATRIX))
        || !matches!(
            bindings.next()?.kind,
            ShaderBindingKind::Texture {
                dimension: TEXTURE_2D,
                multisampled: false,
                ..
            }
        )
        || bindings.next().is_some()
    {
        return None;
    }
    let mut screens = stereo.screens(
        fragment.group,
        &fragment.keywords,
        &fragment.program.bindings,
    );
    // The PC screen-space texture can itself be a stereo array. The light
    // depth texture on Android is shared by both eyes.
    screens.remove(MAP);
    let mut translate = |mv| {
        out.translate(vertex, fragment, None, false, mv, &screens)
            .ok()
    };
    Some([translate(false)?, translate(true)?])
}

fn vector(module: &Module, name: &str) -> Option<usize> {
    let i = module.uniforms.iter().position(|u| u.name == name)?;
    let v = module.uniforms.get(i)?;
    (v.scalar == Scalar::Float && v.columns == 4 && !v.is_matrix && v.array_size == 0).then_some(i)
}

fn uniform(uniform: usize, row: Option<i32>) -> Expr {
    Expr::read(
        Place::Uniform {
            uniform,
            row: row.map(|i| Box::new(Expr::int(i))),
        },
        Type::new(Scalar::Float, 4),
    )
}

// The desktop fade is computed from length(worldPos - shadowFadeCenter).
// Match its world position input by use, never by a fixed TEXCOORD index.
fn fade_position(e: &Expr, center: &Expr) -> Option<Expr> {
    let ExprKind::Binary(Binary::Add, a, b) = &e.kind else {
        return None;
    };
    let input = if **b == *center {
        a
    } else if **a == *center {
        b
    } else {
        return None;
    };
    let pos = match &input.kind {
        ExprKind::Swizzle(v, components) if components == &[0, 1, 2] => v,
        _ => input,
    };
    (input.ty == Type::new(Scalar::Float, 3) && matches!(pos.kind, ExprKind::Read(Place::Input(_))))
        .then(|| (**input).clone())
}

// Unity supplies an API-correct world-to-shadow matrix. Its mobile forward
// shader projects directly through the first matrix. This is a light-space
// depth lookup, independent of the stereo camera and its screen-space flip.
fn attenuation(world: Expr, light: usize, matrix: usize, texture: usize) -> Expr {
    let xyz = |i| uniform(matrix, Some(i)).swizzle(&[0, 1, 2]);
    let term = |i: u8| {
        Expr::binary(
            Binary::Multiply,
            world.clone().swizzle(&[i]).splat(3),
            xyz(i.into()),
        )
    };
    let xy = Expr::binary(Binary::Add, term(1), term(0));
    let xyz_pos = Expr::binary(Binary::Add, xy, term(2));
    let location = Expr::binary(Binary::Add, xyz_pos, xyz(3));
    let compare = Expr::new(
        Scalar::Float,
        1,
        ExprKind::Sample(Box::new(Sample {
            texture,
            coordinates: location.clone().swizzle(&[0, 1]),
            mode: SampleMode::CompareLevelZero(location.swizzle(&[2])),
            offset: None,
        })),
    );
    let min = uniform(light, None).swizzle(&[0]);
    let strength = Expr::binary(Binary::Subtract, Expr::float(1.), min.clone());
    Expr::binary(
        Binary::Add,
        Expr::binary(Binary::Multiply, compare, strength),
        min,
    )
}

// Unity's projected screen lookup immediately follows uv.xy / uv.ww.
// Reject arbitrary texture reads even if they use Unity's shadow name.
fn projected(previous: &ir::Statement, coordinates: &Expr) -> bool {
    let ir::Statement::Assign {
        place: temp @ Place::Temp { int: false, .. },
        components,
        value,
    } = previous
    else {
        return false;
    };
    let ExprKind::Binary(Binary::Divide, xy, ww) = &value.kind else {
        return false;
    };
    let (ExprKind::Swizzle(uv, pair), ExprKind::Swizzle(denom, w)) = (&xy.kind, &ww.kind) else {
        return false;
    };
    components.len() == 2
        && pair == &[0, 1]
        && w == &[3, 3]
        && uv == denom
        && matches!(uv.kind, ExprKind::Read(Place::Input(_)))
        && coordinates == &Expr::read(temp.clone(), Type::new(Scalar::Float, 4)).swizzle(components)
}

pub(super) fn lower(module: &mut Module) -> Option<()> {
    let fade = vector(module, FADE)?;
    let light = vector(module, LIGHT)?;
    let texture = module.textures.iter().position(|tex| tex.name == MAP)?;
    let t = module.textures.get(texture)?;
    if module.textures.len() > samplers::MAX
        || t.shadow
        || t.shape != TextureShape::D2
        || module.uniforms.iter().any(|u| u.name == MATRIX)
    {
        return None;
    }
    let center = uniform(fade, None).swizzle(&[0, 1, 2]).negate();
    let mut source = None;
    let mut reads = 0;
    let mut unsupported = false;
    let mut read = None;
    for (i, statement) in module.body.iter_mut().enumerate() {
        statement.walk_mut(&mut |e| {
            if let Some(world) = fade_position(e, &center) {
                unsupported |= source.as_ref().is_some_and(|prior| prior != &world);
                source = Some(world);
            }
            match &e.kind {
                ExprKind::TextureSize { texture: t, .. } if *t == texture => unsupported = true,
                ExprKind::Sample(s) if s.texture == texture => reads += 1,
                _ => {}
            }
        });
        if let ir::Statement::Assign { value, .. } = statement
            && let ExprKind::Swizzle(inner, components) = &value.kind
            && components == &[0]
            && let ExprKind::Sample(s) = &inner.kind
            && s.texture == texture
            && matches!(s.mode, SampleMode::Implicit)
            && s.offset.is_none()
            && value.ty == Type::new(Scalar::Float, 1)
        {
            read = Some((i, s.coordinates.clone()));
        }
    }
    if unsupported || reads != 1 {
        return None;
    }
    let world = source?;
    let (index, at) = read?;
    if !projected(module.body.get(index.checked_sub(1)?)?, &at) {
        return None;
    }

    let ir::Statement::Assign { value, .. } = module.body.get_mut(index)? else {
        return None;
    };
    *value = attenuation(world, light, module.uniforms.len(), texture);
    module.uniforms.push(Uniform {
        name: MATRIX.to_owned(),
        scalar: Scalar::Float,
        columns: 4,
        is_matrix: true,
        array_size: 4,
    });
    module.textures.get_mut(texture)?.shadow = true;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use bundle_fairy_shader::sm5::Stage;
    use ir::{Statement, Texture};

    fn fixture() -> Module {
        let input = |i| Expr::read(Place::Input(i), Type::new(Scalar::Float, 4));
        let vector = |name: &str| Uniform {
            name: name.into(),
            scalar: Scalar::Float,
            columns: 4,
            is_matrix: false,
            array_size: 0,
        };
        let uv = Place::Temp {
            register: 8,
            int: false,
        };
        let screen = input(1);
        let sample = Expr::new(
            Scalar::Float,
            4,
            ExprKind::Sample(Box::new(Sample {
                texture: 0,
                coordinates: Expr::read(uv.clone(), Type::new(Scalar::Float, 4)).swizzle(&[0, 1]),
                mode: SampleMode::Implicit,
                offset: None,
            })),
        );
        Module {
            stage: Stage::Pixel,
            inputs: vec![],
            outputs: vec![],
            textures: vec![Texture {
                name: MAP.into(),
                shape: TextureShape::D2,
                shadow: false,
            }],
            uniforms: vec![vector(FADE), vector(LIGHT)],
            blocks: vec![],
            buffers: vec![],
            immediates: vec![],
            indexable: vec![],
            uses_clip_space: false,
            is_direct3d_position: false,
            body: vec![
                Statement::Let(
                    0,
                    Expr::binary(
                        Binary::Add,
                        input(0).swizzle(&[0, 1, 2]),
                        uniform(0, None).swizzle(&[0, 1, 2]).negate(),
                    ),
                ),
                Statement::Assign {
                    place: uv,
                    components: vec![0, 1],
                    value: Expr::binary(
                        Binary::Divide,
                        screen.clone().swizzle(&[0, 1]),
                        screen.swizzle(&[3, 3]),
                    ),
                },
                Statement::Assign {
                    place: Place::Temp {
                        register: 1,
                        int: false,
                    },
                    components: vec![2],
                    value: sample.swizzle(&[0]),
                },
            ],
        }
    }
    #[test]
    fn shadow_depth_comparison_uses_world_position_and_keeps_fade() {
        let mut module = fixture();
        let original = module.clone();
        assert_eq!(lower(&mut module), Some(()));
        assert_eq!(original.body[0..2], module.body[0..2]);
        assert!(module.textures[0].shadow);
        assert_eq!(module.textures[0].shape, TextureShape::D2);
        let matrix = &module.uniforms[2];
        assert!(matrix.is_matrix && matrix.name == MATRIX && matrix.array_size == 4);
        let mut comparisons = 0;
        module.body[2].walk_mut(&mut |e| {
            if let ExprKind::Sample(s) = &e.kind {
                assert!(matches!(s.mode, SampleMode::CompareLevelZero(_)));
                comparisons += 1;
            }
        });
        assert_eq!(comparisons, 1);
    }
    #[test]
    fn unrelated_or_ambiguous_reads_keep_the_existing_fallback() {
        for i in 0..10 {
            let mut m = fixture();
            match i {
                0 => m.textures[0].shadow = true,
                1 => m.textures[0].shape = TextureShape::D2Array,
                2 => m.uniforms[0].name = "_Other".into(),
                3 => m.body.extend_from_within(2..),
                4 => m.uniforms[1].columns = 3,
                5 => {
                    m.body.remove(1);
                }
                6 => m.body.push(Statement::Let(
                    1,
                    Expr::binary(
                        Binary::Add,
                        Expr::read(Place::Input(2), Type::new(Scalar::Float, 3)),
                        uniform(0, None).swizzle(&[0, 1, 2]).negate(),
                    ),
                )),
                7 => m.body[2].walk_mut(&mut |e| {
                    if let ExprKind::Sample(s) = &mut e.kind {
                        s.offset = Some([1, 0, 0]);
                    }
                }),
                8 => m.body[2].walk_mut(&mut |e| {
                    if let ExprKind::Sample(s) = &mut e.kind {
                        s.mode = SampleMode::Level(Expr::float(0.));
                    }
                }),
                _ => m.body[1].walk_mut(&mut |e| {
                    if let ExprKind::Binary(op, ..) = &mut e.kind {
                        *op = Binary::Multiply;
                    }
                }),
            }
            let original = m.clone();
            assert!(lower(&mut m).is_none(), "{i}");
            assert_eq!(m, original);
        }
    }
}
