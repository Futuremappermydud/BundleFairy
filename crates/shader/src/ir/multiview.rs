//! Passes over the IR that depend on the target.

use bundle_fairy_core::{Error, Result};

use super::{
    Binary, Expr, ExprKind, Function, Module, Place, SampleMode, Scalar, Statement, TextureShape,
    Type,
};

/// How single-eye camera values are named in stereo.
#[derive(Debug, Clone, Copy)]
pub struct CameraNames<'a> {
    /// Each matrix and its name in `UnityStereoGlobals`.
    pub matrices: &'a [(&'a str, &'static str)],
    pub position: &'a str,
    pub eye: &'a str,
}

/// Makes a program draw the eye that multiview selects. Camera values become
/// those of that eye, and the `screen` textures get a layer for each.
///
/// Returns true if anything changed.
pub fn multiview(
    module: &mut Module,
    names: &CameraNames,
    is_screen: impl Fn(&str) -> bool,
) -> Result<bool> {
    enum Kind {
        Matrix(&'static str),
        Position,
        Eye,
    }
    let kinds: Vec<Option<Kind>> = module
        .uniforms
        .iter()
        .map(|uniform| {
            if uniform.name == names.position {
                return Some(Kind::Position);
            }
            if uniform.name == names.eye {
                return Some(Kind::Eye);
            }
            let mut matrices = names.matrices.iter();
            matrices
                .find(|(mono, _)| *mono == uniform.name)
                .map(|(_, stereo)| Kind::Matrix(stereo))
        })
        .collect();
    for (uniform, kind) in module.uniforms.iter().zip(&kinds) {
        let expected = match kind {
            None => continue,
            Some(Kind::Matrix(_)) => uniform.is_matrix && uniform.columns == 4,
            Some(Kind::Position) => !uniform.is_matrix && uniform.columns == 3,
            Some(Kind::Eye) => !uniform.is_matrix && uniform.columns == 1,
        };
        if !expected || uniform.array_size != 0 {
            let name = &uniform.name;
            return Err(Error::Unsupported(format!("{name} is not a camera value")));
        }
    }
    let screens: Vec<bool> = module
        .textures
        .iter()
        .map(|texture| is_screen(&texture.name) && texture.shape == TextureShape::D2)
        .collect();
    for (texture, screen) in module.textures.iter_mut().zip(&screens) {
        if *screen {
            texture.shape = TextureShape::D2Array;
        }
    }

    let mut changed = false;
    let eye = || Expr::read(Place::Eye, Type::new(Scalar::Int, 1));
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| match &mut expr.kind {
            ExprKind::Read(place) => {
                let Place::Uniform { uniform, row } = place else {
                    return;
                };
                match kinds.get(*uniform) {
                    Some(Some(Kind::Matrix(name))) => {
                        let first = Expr::binary(Binary::Multiply, eye(), Expr::int(4));
                        let row = match row.take() {
                            Some(row) => Expr::binary(Binary::Add, first, *row),
                            None => first,
                        };
                        let row = Box::new(row);
                        *place = Place::StereoMatrix { name, row };
                    }
                    Some(Some(Kind::Position)) => *place = Place::StereoPosition,
                    Some(Some(Kind::Eye)) => {
                        let ty = expr.ty;
                        *expr = eye();
                        if ty.scalar == Scalar::Float {
                            *expr = expr.clone().convert(Scalar::Float);
                        }
                    }
                    _ => return,
                }
                changed = true;
            }
            ExprKind::Sample(sample) if screens.get(sample.texture) == Some(&true) => {
                let mut slice = eye();
                if !matches!(sample.mode, SampleMode::Fetch(_)) {
                    slice = slice.convert(Scalar::Float);
                }
                let position = sample.coordinates.clone();
                sample.coordinates = Expr::vector(vec![position, slice]);
                changed = true;
            }
            ExprKind::TextureSize { texture, .. } if screens.get(*texture) == Some(&true) => {
                let mut size = std::mem::replace(expr, Expr::int(0));
                size.ty = Type::new(Scalar::Int, 3);
                *expr = size.swizzle(&[0, 1]);
                changed = true;
            }
            _ => {}
        });
    }
    // Nothing reads these any more.
    let kept: Vec<bool> = kinds.iter().map(Option::is_none).collect();
    remove_uniforms(module, &kept);
    Ok(changed)
}

/// Turns a program for single-pass stereo, which draws both eyes side by side,
/// into one that draws a single eye into its own image. With `multiview` that is
/// the eye being drawn, and otherwise the only one.
///
/// Such a program picks camera values from arrays by the number of the eye.
/// `scale_offset` is what moves screen positions into the half of an eye.
pub fn from_single_pass(
    module: &mut Module,
    names: &CameraNames,
    (positions, scale_offset): (&str, &str),
    multiview: bool,
) -> Result<()> {
    #[derive(Clone, Copy)]
    enum Kind {
        Matrix(&'static str),
        Position,
        Eye,
        ScaleOffset,
    }
    let refuse = |what: &str| Err(Error::Unsupported(format!("{what} in single-pass stereo")));
    let mut kinds = Vec::new();
    for uniform in &mut module.uniforms {
        let name = uniform.name.as_str();
        let shape = (uniform.is_matrix, uniform.columns, uniform.array_size);
        let mut matrices = names.matrices.iter();
        let (kind, mono) = if name == names.eye && shape == (false, 1, 0) {
            (Kind::Eye, None)
        } else if name == scale_offset && shape == (false, 4, 2) {
            (Kind::ScaleOffset, None)
        } else if name == positions && shape == (false, 3, 2) {
            (Kind::Position, Some(names.position))
        } else if let Some((mono, stereo)) = matrices.find(|(_, stereo)| *stereo == name)
            && shape == (true, 4, 2)
        {
            (Kind::Matrix(stereo), Some(*mono))
        } else if name.starts_with("unity_Stereo") || name == "_ScreenParams" {
            return refuse(name);
        } else {
            kinds.push(None);
            continue;
        };
        kinds.push(Some(kind));
        if let Some(mono) = mono {
            uniform.name = mono.to_owned();
            uniform.array_size = 0;
        }
    }
    let (mut window, mut other_eye) = (false, false);
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            let ExprKind::Read(place) = &mut expr.kind else {
                return;
            };
            // Pixels are counted across both eyes.
            window |= matches!(place, Place::FragCoord | Place::GlFragCoord);
            let Place::Uniform { uniform, row } = place else {
                return;
            };
            let Some(Some(kind)) = kinds.get(*uniform).copied() else {
                return;
            };
            let rows = if matches!(kind, Kind::Matrix(_)) {
                4
            } else {
                1
            };
            other_eye |= row.as_ref().is_some_and(|row| {
                matches!(&row.kind, ExprKind::Literal(bits) if bits.iter().any(|row| *row >= rows))
            });
            let row_or_first =
                |row: &mut Option<Box<Expr>>| row.take().unwrap_or_else(|| Box::new(Expr::int(0)));
            match kind {
                Kind::Eye => {
                    let number = match multiview {
                        true => Expr::read(Place::Eye, Type::new(Scalar::Int, 1)),
                        false => Expr::int(0),
                    };
                    *expr = match expr.ty.scalar {
                        Scalar::Float => number.convert(Scalar::Float),
                        _ => number,
                    };
                }
                Kind::ScaleOffset => {
                    let same = [1.0f32, 1.0, 0.0, 0.0].map(f32::to_bits).to_vec();
                    *expr = Expr::new(Scalar::Float, 4, ExprKind::Literal(same));
                }
                Kind::Matrix(name) if multiview => {
                    let row = row_or_first(row);
                    *place = Place::StereoMatrix { name, row };
                }
                Kind::Position if multiview => *place = Place::StereoPositionAt(row_or_first(row)),
                Kind::Position => *row = None,
                Kind::Matrix(_) => {}
            }
        });
    }
    if window {
        return refuse("window coordinates");
    }
    if other_eye {
        return refuse("the values of a given eye");
    }
    let kept = kinds.iter().map(|kind| match kind {
        None => true,
        Some(Kind::Matrix(_) | Kind::Position) => !multiview,
        Some(Kind::Eye | Kind::ScaleOffset) => false,
    });
    remove_uniforms(module, &kept.collect::<Vec<_>>());
    Ok(())
}

pub(super) fn remove_uniforms(module: &mut Module, kept: &[bool]) {
    let mut next = 0;
    let renumbered: Vec<usize> = kept
        .iter()
        .map(|keep| {
            let index = next;
            next += usize::from(*keep);
            index
        })
        .collect();
    let mut keep = kept.iter();
    module
        .uniforms
        .retain(|_| keep.next().copied().unwrap_or(true));
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::Uniform { uniform, .. }) = &mut expr.kind
                && let Some(index) = renumbered.get(*uniform)
            {
                *uniform = *index;
            }
        });
    }
}

/// Gives a program written for Direct3D the clip space it expects, from
/// OpenGL's matrices.
///
/// Unity gives each graphics API its own projection matrices. For Direct3D,
/// depth goes from 1 at the near plane to 0 at the far one, and when drawing
/// into a texture, as VR always does, the image is upside down. The first part
/// of `projection_parameters` is then -1. All this can be compiled into the way
/// a program finds screen positions.
///
/// A program that only multiplies by the matrices needs no change. Any other
/// gets matrices in Direct3D's form, and its position is converted at the end.
pub fn direct3d_clip_space(module: &mut Module, projections: &[&str], projection_parameters: &str) {
    let uses_clip_space = module.uses_clip_space;
    let names: Vec<(bool, bool)> = module
        .uniforms
        .iter()
        .map(|uniform| {
            let name = uniform.name.as_str();
            let is_vector = !uniform.is_matrix && uniform.columns == 4;
            (
                uses_clip_space && projections.contains(&name),
                name == projection_parameters && is_vector,
            )
        })
        .collect();
    let cubes: Vec<bool> = module
        .textures
        .iter()
        .map(|texture| texture.shape == TextureShape::Cube)
        .collect();
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            // Shadow maps are reversed as well. For spot and directional lights
            // a matrix takes care of that, but for point lights Unity compiles
            // `1 - depth` into the shader.
            if let ExprKind::Sample(sample) = &mut expr.kind
                && cubes.get(sample.texture) == Some(&true)
                && let SampleMode::Compare(depth) | SampleMode::CompareLevelZero(depth) =
                    &mut sample.mode
            {
                *depth = Expr::binary(Binary::Subtract, Expr::float(1.0), depth.clone());
                return;
            }
            let read = expr.clone();
            let uniform = match &expr.kind {
                ExprKind::Read(Place::Uniform { uniform, .. }) => uniform,
                ExprKind::Read(Place::StereoMatrix { name, .. })
                    if uses_clip_space && projections.contains(name) =>
                {
                    *expr = Expr::call(Function::ToDirect3d, vec![read]);
                    return;
                }
                _ => return,
            };
            match names.get(*uniform) {
                Some((true, _)) => *expr = Expr::call(Function::ToDirect3d, vec![read]),
                Some((_, true)) => {
                    let flip = Expr::new(
                        Scalar::Float,
                        4,
                        ExprKind::Literal([-1.0f32, 1.0, 1.0, 1.0].map(f32::to_bits).to_vec()),
                    );
                    *expr = Expr::binary(Binary::Multiply, read, flip);
                }
                _ => {}
            }
        });
    }
    let is_position = |statement: &Statement| {
        let place = match statement {
            Statement::Assign { place, .. } => place,
            _ => return false,
        };
        *place == Place::Position
    };
    module.is_direct3d_position = uses_clip_space && module.body.iter().any(is_position);
}
