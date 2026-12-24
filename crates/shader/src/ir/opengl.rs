//! Adapts programs written for OpenGL to Direct3D's clip space.

use super::{
    Binary, Expr, ExprKind, Function, Module, Place, SampleMode, Scalar, Statement, TextureShape,
    Type,
};
use crate::sm5::Stage;

const VEC4: Type = Type::new(Scalar::Float, 4);

/// Lets a program from GLSL ES run on Direct3D, where Unity gives it other
/// matrices. This undoes what [`super::direct3d_clip_space`] does.
///
/// A program that only multiplies by the matrices needs no change. One that
/// works with clip space, or that makes its position without a projection, gets
/// matrices in OpenGL's form, and its position is converted at the end.
///
/// Window coordinates need no flip: Unity draws into textures upside down on
/// Direct3D, so the first row is the bottom one with both.
pub fn opengl_clip_space(module: &mut Module, projections: &[&str], projection_parameters: &str) {
    let uniforms = module.uniforms.iter();
    let kinds: Vec<(bool, bool)> = uniforms
        .map(|uniform| {
            let name = uniform.name.as_str();
            (
                uniform.is_matrix && projections.contains(&name),
                !uniform.is_matrix && uniform.columns == 4 && name == projection_parameters,
            )
        })
        .collect();
    let is_projection = |place: &Place| match place {
        Place::Uniform { uniform, .. } => kinds.get(*uniform).is_some_and(|kind| kind.0),
        Place::StereoMatrix { name, .. } => projections.contains(name),
        _ => false,
    };
    let cubes: Vec<bool> = module
        .textures
        .iter()
        .map(|texture| texture.shape == TextureShape::Cube)
        .collect();

    let mut projects = false;
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            projects |= matches!(&expr.kind, ExprKind::Read(place) if is_projection(place));
        });
    }
    let converts = module.uses_clip_space
        || module.is_direct3d_position
        // A vertex program that has no projection makes the position itself, and
        // a pixel program does not have the position to compare with.
        || projects == (module.stage == Stage::Pixel);
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Sample(sample) = &mut expr.kind
                && cubes.get(sample.texture) == Some(&true)
                && let SampleMode::Compare(depth) | SampleMode::CompareLevelZero(depth) =
                    &mut sample.mode
            {
                // Point light shadows. Matrices take care of the other kinds.
                *depth = reversed(depth.clone());
                return;
            }
            if let ExprKind::Call(Function::ToDirect3d, arguments) = &expr.kind
                && let [argument] = arguments.as_slice()
                && let Some(row) = from_opengl(argument)
            {
                // The program undoes the difference itself.
                *expr = row.clone();
                return;
            }
            let ExprKind::Read(place) = &expr.kind else {
                return;
            };
            if converts && is_projection(place) {
                *expr = to_opengl(expr.clone());
            } else if let Place::Uniform { uniform, .. } = place
                && kinds.get(*uniform).is_some_and(|kind| kind.1)
            {
                let flip = Expr::new(Scalar::Float, 4, floats([-1.0, 1.0, 1.0, 1.0]));
                *expr = Expr::binary(Binary::Multiply, expr.clone(), flip);
            } else if *place == Place::GlFragCoord {
                let window = Expr::read(Place::FragCoord, VEC4);
                let depth = reversed(window.clone().swizzle(&[2]));
                let one = Expr::float(1.0);
                let w = Expr::binary(Binary::Divide, one, window.clone().swizzle(&[3]));
                *expr = Expr::vector(vec![window.swizzle(&[0, 1]), depth, w]);
            }
        });
    }
    if module.stage == Stage::Vertex && converts && !module.is_direct3d_position {
        convert_position(module);
    }
    module.uses_clip_space = false;
    module.is_direct3d_position = false;
}

/// Replaces reads of `block`, which holds each eye's number in the first
/// component of its row, with the row's index. Direct3D programs have no such
/// buffer. Outputs that pass the number on are no longer interpolated, because
/// rounding could then turn eye 1 into 0.
///
/// Returns false if other components are read.
pub fn inline_eye_numbers(vertex: &mut Module, pixel: &mut Module, block: &str) -> bool {
    let Some(eyes) = vertex.blocks.iter().position(|item| item.name == block) else {
        return inline_eye_reads(pixel, block);
    };
    // Every write to an output has to be the number for it to be constant.
    let mut passed = vec![None; vertex.outputs.len()];
    for statement in &vertex.body {
        if let Statement::Assign {
            place: Place::Output(output),
            value,
            ..
        } = statement
            && let Some(passed) = passed.get_mut(*output)
        {
            let is_number = matches!(&value.kind, ExprKind::Swizzle(inner, _)
                if matches!(&inner.kind, ExprKind::Read(Place::Block { block, .. })
                    if *block == eyes));
            *passed = Some(is_number && *passed != Some(false));
        }
    }
    for (output, passed) in vertex.outputs.iter_mut().zip(passed) {
        if passed != Some(true) {
            continue;
        }
        output.flat = true;
        for input in &mut pixel.inputs {
            if input.name == output.name && input.index == output.index {
                input.flat = true;
            }
        }
    }
    inline_eye_reads(vertex, block) && inline_eye_reads(pixel, block)
}

fn inline_eye_reads(module: &mut Module, block: &str) -> bool {
    let Some(eyes) = module.blocks.iter().position(|item| item.name == block) else {
        return true;
    };
    let is_eye = |expr: &Expr| matches!(&expr.kind, ExprKind::Read(Place::Block { block, .. }) if *block == eyes);
    let (mut reads, mut numbers) = (0usize, 0usize);
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            reads += usize::from(is_eye(expr));
            if let ExprKind::Swizzle(inner, lanes) = &expr.kind {
                numbers += usize::from(is_eye(inner) && lanes.iter().all(|lane| *lane == 0));
            }
        });
    }
    if reads != numbers {
        return false;
    }
    for statement in &mut module.body {
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Swizzle(inner, lanes) = &expr.kind
                && let ExprKind::Read(Place::Block { block, row }) = &inner.kind
                && *block == eyes
            {
                let number = Expr::new(Scalar::Float, 1, ExprKind::Convert(row.clone()));
                *expr = match lanes.len() {
                    1 => number,
                    _ => number.swizzle(lanes),
                };
            }
        });
        statement.walk_mut(&mut |expr| {
            if let ExprKind::Read(Place::Block { block, .. }) = &mut expr.kind
                && *block > eyes
            {
                *block -= 1;
            }
        });
    }
    module.blocks.remove(eyes);
    true
}

fn floats(values: [f32; 4]) -> ExprKind {
    ExprKind::Literal(values.map(f32::to_bits).to_vec())
}

fn reversed(depth: Expr) -> Expr {
    Expr::binary(Binary::Subtract, Expr::float(1.0), depth)
}

fn part(value: &Expr, component: u8) -> Expr {
    value.clone().swizzle(&[component])
}

/// `(x, -y, w - 2z, w)`, for a row of a matrix or a position.
fn to_opengl(row: Expr) -> Expr {
    let twice = Expr::binary(Binary::Multiply, Expr::float(2.0), part(&row, 2));
    let z = Expr::binary(Binary::Subtract, part(&row, 3), twice);
    Expr::vector(vec![
        part(&row, 0),
        part(&row, 1).negate(),
        z,
        part(&row, 3),
    ])
}

/// The row that [`to_opengl`] was given.
fn from_opengl(value: &Expr) -> Option<&Expr> {
    let ExprKind::Vector(parts) = &value.kind else {
        return None;
    };
    let ExprKind::Swizzle(row, _) = &parts.first()?.kind else {
        return None;
    };
    (to_opengl((**row).clone()) == *value).then_some(row)
}

/// `(x, -y, (w - z) / 2, w)`, the inverse of [`to_opengl`].
fn to_direct3d(row: Expr) -> Expr {
    let depth = Expr::binary(Binary::Subtract, part(&row, 3), part(&row, 2));
    let z = Expr::binary(Binary::Multiply, Expr::float(0.5), depth);
    Expr::vector(vec![
        part(&row, 0),
        part(&row, 1).negate(),
        z,
        part(&row, 3),
    ])
}

/// Converts the position wherever the program can end.
fn convert_position(module: &mut Module) {
    let convert = || Statement::Assign {
        place: Place::Position,
        components: vec![0, 1, 2, 3],
        value: to_direct3d(Expr::read(Place::Position, VEC4)),
    };
    let ends = matches!(module.body.last(), Some(Statement::Return));
    let mut body = Vec::with_capacity(module.body.len() + 1);
    for statement in module.body.drain(..) {
        if statement == Statement::Return {
            body.push(convert());
        }
        body.push(statement);
    }
    if !ends {
        body.push(convert());
    }
    module.body = body;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ir::Uniform;

    fn module(stage: Stage, body: Vec<Statement>, uniforms: &[(&str, bool)]) -> Module {
        let uniforms = uniforms.iter().map(|(name, is_matrix)| Uniform {
            name: (*name).into(),
            scalar: Scalar::Float,
            columns: 4,
            is_matrix: *is_matrix,
            array_size: 0,
        });
        Module {
            stage,
            inputs: Vec::new(),
            outputs: Vec::new(),
            uniforms: uniforms.collect(),
            blocks: Vec::new(),
            textures: Vec::new(),
            buffers: Vec::new(),
            immediates: Vec::new(),
            indexable: Vec::new(),
            body,
            uses_clip_space: false,
            is_direct3d_position: false,
        }
    }

    fn uniform(row: i32) -> Expr {
        let row = Some(Box::new(Expr::int(row)));
        Expr::read(Place::Uniform { uniform: 0, row }, VEC4)
    }

    fn position(value: Expr) -> Statement {
        Statement::Assign {
            place: Place::Position,
            components: vec![0, 1, 2, 3],
            value,
        }
    }

    fn block_row(block: usize) -> Expr {
        let row = Box::new(Expr::int(1));
        Expr::read(Place::Block { block, row }, VEC4)
    }

    #[test]
    fn eye_numbers_become_the_index() {
        let output = |value| Statement::Assign {
            place: Place::Output(0),
            components: vec![0],
            value,
        };
        let eyes = output(block_row(0).swizzle(&[0]));
        let other = output(block_row(1).swizzle(&[0]));
        let mut vertex = module(Stage::Vertex, vec![eyes, other], &[]);
        for name in ["Eyes", "Other"] {
            vertex.blocks.push(crate::ir::Block {
                name: name.into(),
                rows: 1,
            });
        }
        let varying = |stage| {
            let mut module = module(stage, Vec::new(), &[]);
            let ty = Type::new(Scalar::Float, 1);
            let varying = crate::ir::Varying {
                name: "BLENDWEIGHT".into(),
                index: 0,
                ty,
                flat: false,
                centroid: false,
            };
            module.inputs.push(varying);
            module
        };
        let mut pixel = varying(Stage::Pixel);
        assert!(inline_eye_numbers(&mut vertex, &mut pixel, "Eyes"));
        // The other write to the output is not an eye number.
        assert!(!pixel.inputs[0].flat);
        assert_eq!(vertex.blocks.len(), 1);
        let index = Expr::new(Scalar::Float, 1, ExprKind::Convert(Box::new(Expr::int(1))));
        let expected = [output(index), output(block_row(0).swizzle(&[0]))];
        assert_eq!(vertex.body, expected);

        vertex.body = vec![output(block_row(0).swizzle(&[1]))];
        assert!(!inline_eye_numbers(&mut vertex, &mut pixel, "Other"));
        assert_eq!(vertex.blocks.len(), 1);
    }

    #[test]
    fn pixel_programs_get_matrices_for_opengl() {
        let output = |value| Statement::Assign {
            place: Place::Output(0),
            components: vec![0, 1, 2, 3],
            value,
        };
        let body = vec![output(uniform(0))];
        let mut pixel = module(Stage::Pixel, body, &[("VP", true)]);
        opengl_clip_space(&mut pixel, &["VP"], "PP");
        assert_eq!(pixel.body, [output(to_opengl(uniform(0)))]);
    }

    #[test]
    fn undoes_a_conversion_to_direct3d() {
        let call = ExprKind::Call(Function::ToDirect3d, vec![uniform(0)]);
        let row = Expr::new(Scalar::Float, 4, call);
        let mut vertex = module(Stage::Vertex, vec![position(row)], &[("VP", true)]);
        vertex.is_direct3d_position = true;
        opengl_clip_space(&mut vertex, &["VP"], "PP");
        assert_eq!(vertex.body, [position(uniform(0))]);
    }

    #[test]
    fn leaves_a_plain_projection_alone() {
        let body = vec![position(uniform(0)), Statement::Return];
        let mut vertex = module(Stage::Vertex, body.clone(), &[("VP", true)]);
        opengl_clip_space(&mut vertex, &["VP"], "PP");
        assert_eq!(vertex.body, body);
    }

    #[test]
    fn converts_there_and_back_when_clip_space_is_used() {
        let body = vec![position(uniform(0)), Statement::Return];
        let mut vertex = module(Stage::Vertex, body, &[("VP", true)]);
        vertex.uses_clip_space = true;
        opengl_clip_space(&mut vertex, &["VP"], "PP");
        let end = position(to_direct3d(Expr::read(Place::Position, VEC4)));
        let expected = [position(to_opengl(uniform(0))), end, Statement::Return];
        assert_eq!(vertex.body, expected);
    }

    #[test]
    fn converts_a_position_that_is_not_projected() {
        let literal = Expr::new(Scalar::Float, 4, floats([0.0, 0.0, 0.0, 1.0]));
        let mut vertex = module(Stage::Vertex, vec![position(literal)], &[]);
        opengl_clip_space(&mut vertex, &["VP"], "PP");
        assert_eq!(vertex.body.len(), 2);
    }

    #[test]
    fn window_coordinates_only_change_depth_and_w() {
        let read = Expr::read(Place::GlFragCoord, VEC4);
        let mut pixel = module(Stage::Pixel, vec![Statement::Let(0, read)], &[]);
        opengl_clip_space(&mut pixel, &["VP"], "PP");
        let Some(Statement::Let(_, value)) = pixel.body.first() else {
            panic!("no statement")
        };
        let ExprKind::Vector(parts) = &value.kind else {
            panic!("not a vector")
        };
        let window = Expr::read(Place::FragCoord, VEC4);
        assert_eq!(parts.first(), Some(&window.swizzle(&[0, 1])));
        assert_eq!(parts.len(), 3);
    }
}
