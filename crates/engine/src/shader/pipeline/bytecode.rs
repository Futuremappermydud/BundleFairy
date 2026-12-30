//! Edits the D3D11 programs of a shader. Bytecode has no names, so this goes by the
//! metadata and has to come before anything is renamed there.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Result};
use bundle_fairy_shader::urp::ConstantLanes;
use bundle_fairy_unity::{ShaderBindingKind, ShaderEntry, ShaderParameter, ShaderProgram, Value};

use crate::shader::object::{
    Blob, PlayerBlob, STAGES, array_mut, blob_index, passes, set_integer, split, stage_variants,
    unsigned,
};

/// Edits each program that a pass uses. `plan` says what has to change, going by the
/// names, and `edit` returns the new container if it differs. Programs with an empty
/// plan are not even read.
///
/// Variants can share a program. If their plans differ, each plan gets a copy.
pub fn edit_player<P: Default + PartialEq>(
    shader: &mut Value,
    blob: &mut PlayerBlob,
    plan: impl Fn(&ShaderProgram) -> Result<P>,
    mut edit: impl FnMut(&[u8], &P) -> Result<Option<Vec<u8>>>,
) -> Result<()> {
    let mut plans: Vec<P> = Vec::new();
    // The entry of each variant, and the place of its plan.
    let mut variants = Vec::new();
    let mut plans_of: BTreeMap<usize, BTreeSet<usize>> = BTreeMap::new();
    for pass in passes(shader.field("m_ParsedForm")?)? {
        for stage in STAGES {
            for variant in stage_variants(pass, stage)? {
                let entry = blob_index(variant.record)?;
                let plan = plan(&blob.resolve(pass, stage, &variant)?)?;
                let known = plans.iter().position(|known| *known == plan);
                let place = known.unwrap_or_else(|| {
                    plans.push(plan);
                    plans.len() - 1
                });
                plans_of.entry(entry).or_default().insert(place);
                variants.push((entry, place));
            }
        }
    }

    let mut edited = BTreeMap::new();
    for &(entry, place) in &variants {
        if edited.contains_key(&(entry, place)) {
            continue;
        }
        let plan = plans
            .get(place)
            .ok_or_else(|| Error::Malformed("missing shader edit".into()))?;
        let program = blob.programs.program(entry)?;
        let mut new = entry;
        if let Some(program) = apply(program, plan, &mut edit)? {
            let program = ShaderEntry::Program(program);
            let is_shared = plans_of.get(&entry).is_some_and(|plans| plans.len() > 1);
            match blob.programs.programs.get_mut(entry) {
                Some(slot) if !is_shared => *slot = program,
                _ => {
                    new = blob.programs.programs.len();
                    blob.programs.programs.push(program);
                }
            }
        }
        edited.insert((entry, place), new);
    }

    let mut entries = variants
        .iter()
        .map(|variant| edited.get(variant).copied().unwrap_or(variant.0));
    let mut point_to = |records: &mut Value| -> Result<()> {
        for (record, entry) in array_mut(records)?.iter_mut().zip(&mut entries) {
            let entry = i64::try_from(entry)
                .map_err(|_| Error::Unsupported("too many blob entries".into()))?;
            set_integer(record.field_mut("m_BlobIndex")?, entry)?;
        }
        Ok(())
    };
    let form = shader.field_mut("m_ParsedForm")?;
    for sub in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub.field_mut("m_Passes")?)? {
            for stage in STAGES {
                let Some(stage) = pass.get_mut(stage) else {
                    continue;
                };
                if let Some(records) = stage.get_mut("m_SubPrograms") {
                    point_to(records)?;
                }
                if let Some(groups) = stage.get_mut("m_PlayerSubPrograms") {
                    array_mut(groups)?.iter_mut().try_for_each(&mut point_to)?;
                }
            }
        }
    }
    Ok(())
}

/// The same for shaders whose programs have their metadata with them.
pub fn edit_legacy<P: Default + PartialEq>(
    shader: &Value,
    blob: &mut Blob,
    plan: impl Fn(&ShaderProgram) -> Result<P>,
    mut edit: impl FnMut(&[u8], &P) -> Result<Option<Vec<u8>>>,
) -> Result<()> {
    let mut visited = BTreeSet::new();
    for pass in passes(shader.field("m_ParsedForm")?)? {
        for stage in STAGES {
            for variant in stage_variants(pass, stage)? {
                let entry = blob_index(variant.record)?;
                if !visited.insert(entry) {
                    continue;
                }
                let program = blob
                    .programs
                    .programs
                    .get_mut(entry)
                    .ok_or_else(|| Error::Malformed(format!("no shader program {entry}")))?;
                if let Some(new) = apply(program, &plan(program)?, &mut edit)? {
                    *program = new;
                }
            }
        }
    }
    Ok(())
}

/// The program after its plan, or `None` if it stays as it is.
fn apply<P: Default + PartialEq>(
    program: &ShaderProgram,
    plan: &P,
    edit: &mut impl FnMut(&[u8], &P) -> Result<Option<Vec<u8>>>,
) -> Result<Option<ShaderProgram>> {
    if *plan == P::default() {
        return Ok(None);
    }
    let (prefix, container) = split(program)?;
    let Some(container) = edit(container, plan)? else {
        return Ok(None);
    };
    let mut edited = program.clone();
    edited.code = [prefix, &container].concat();
    Ok(Some(edited))
}

/// The parameters in a program's constant buffers, with the slots of those.
pub fn parameters(program: &ShaderProgram) -> Result<Vec<(u32, &ShaderParameter)>> {
    let mut found = Vec::new();
    for buffer in &program.buffers {
        if let Some(slot) = buffer_slot(program, &buffer.name)? {
            found.extend(buffer.parameters.iter().map(|parameter| (slot, parameter)));
        }
    }
    Ok(found)
}

pub fn buffer_slot(program: &ShaderProgram, name: &str) -> Result<Option<u32>> {
    let slot = program.bindings.iter().find_map(|binding| {
        let is_buffer = matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_));
        (is_buffer && binding.name == name).then_some(binding.register)
    });
    slot.map(unsigned).transpose()
}

/// The row that a vector is in, and the place of its first number there.
pub fn row_and_lane(parameter: &ShaderParameter) -> Result<(u32, u32)> {
    let what = if parameter.is_matrix != 0 || parameter.array_size > 1 {
        "layout"
    } else if parameter.offset % 4 != 0 {
        "alignment"
    } else {
        let offset = unsigned(parameter.offset)?;
        return Ok((offset / 16, offset % 16 / 4));
    };
    Err(Error::Unsupported(format!(
        "{what} of shader uniform {}",
        parameter.name
    )))
}

/// Where a program has the height of a texel of the screen, given the names of the
/// uniforms with its size.
///
/// Measured in Unity 6000.4.7f1: on Direct3D, BiRP makes it negative for the screen
/// that a `GrabPass` copies, and URP positive for its own copy. On OpenGL it is
/// positive in both.
pub fn texel_heights(program: &ShaderProgram, sizes: &[&str]) -> Result<Vec<ConstantLanes>> {
    let mut found = Vec::new();
    for (slot, parameter) in parameters(program)? {
        if !sizes.contains(&parameter.name.as_str()) || parameter.columns < 2 {
            continue;
        }
        let (row, lane) = row_and_lane(parameter)?;
        // Direct3D never splits a vector between rows.
        let mask = 0b10_u8.checked_shl(lane).filter(|mask| *mask < 0b1_0000);
        let mask = mask.ok_or_else(|| Error::Malformed("shader uniform across rows".into()))?;
        found.push(ConstantLanes { slot, row, mask });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use bundle_fairy_core::Limits;
    use bundle_fairy_shader::urp::negate_constants;
    use bundle_fairy_unity::ConstantBufferInfo;

    use super::*;
    use crate::shader::{
        api::to_d3d11::tests::player::{direct3d_drawing, pixel_code},
        object::D3D11,
    };

    /// The buffer with the uniforms that are in no other.
    fn globals(buffers: &mut [ConstantBufferInfo]) -> &mut ConstantBufferInfo {
        let mut buffers = buffers.iter_mut();
        buffers.find(|buffer| buffer.name == "$Globals").unwrap()
    }

    /// Two variants can use one program and still give what it reads other names.
    #[test]
    fn variants_that_share_a_program_part_if_their_plans_differ() {
        let uniforms = "uniform vec4 _One_TexelSize;\n";
        let mut shader = direct3d_drawing(&[&[2]], uniforms, "_One_TexelSize");
        let mut blob = Blob::read_player(&shader, D3D11, &Limits::default()).unwrap();
        let entries = &mut blob.programs.programs;

        // Adds the second variant.
        let form = shader.field_mut("m_ParsedForm").unwrap();
        let sub_shaders = array_mut(form.field_mut("m_SubShaders").unwrap()).unwrap();
        let passes_ = array_mut(sub_shaders[0].field_mut("m_Passes").unwrap()).unwrap();
        let stage = passes_[0].field_mut("progFragment").unwrap();
        for group in array_mut(stage.field_mut("m_PlayerSubPrograms").unwrap()).unwrap() {
            let records = array_mut(group).unwrap();
            records.extend(records.first().cloned());
        }
        for group in array_mut(stage.field_mut("m_ParameterBlobIndices").unwrap()).unwrap() {
            let indices = array_mut(group).unwrap();
            let Some(index) = indices.first().and_then(Value::as_u64) else {
                continue;
            };
            indices.push(Value::U32(entries.len() as u32));
            let mut entry = entries[index as usize].clone();
            let ShaderEntry::Parameters(parameters) = &mut entry else {
                panic!("the entry has parameters");
            };
            globals(&mut parameters.buffers).parameters[0].name = "_Two_TexelSize".into();
            entries.push(entry);
        }

        let plan = |program: &ShaderProgram| texel_heights(program, &["_One_TexelSize"]);
        let edit = |container: &[u8], lanes: &Vec<_>| negate_constants(container, lanes);
        edit_player(&mut shader, &mut blob, plan, edit).unwrap();
        blob.write(&mut shader).unwrap();
        let [one, two] = &pixel_code(&shader)[..] else {
            panic!("there are two variants");
        };
        assert!(one.contains(".y, -cb0[0]"), "{one}");
        assert!(!two.contains("-cb0"), "{two}");
    }

    #[test]
    fn finds_the_height_wherever_the_size_is() {
        let parameter = |columns, offset| ShaderParameter {
            name: "_GrabTexture_TexelSize".into(),
            component: 0,
            rows: 1,
            columns,
            is_matrix: 0,
            array_size: 0,
            offset,
        };
        for (columns, offset, expected) in [
            (4, 48, Some((3, 0b0010))),
            (2, 24, Some((1, 0b1000))),
            // Only the width.
            (1, 48, None),
        ] {
            let uniforms = "uniform vec4 _GrabTexture_TexelSize;\n";
            let shader = direct3d_drawing(&[&[2]], uniforms, "_GrabTexture_TexelSize");
            let blob = Blob::read_player(&shader, D3D11, &Limits::default()).unwrap();
            let pass = passes(shader.field("m_ParsedForm").unwrap()).unwrap()[0];
            let variant = &stage_variants(pass, "progFragment").unwrap()[0];
            let mut program = blob.resolve(pass, "progFragment", variant).unwrap();
            globals(&mut program.buffers).parameters = vec![parameter(columns, offset)];
            let found = texel_heights(&program, &["_GrabTexture_TexelSize"]).unwrap();
            let found: Vec<_> = found.iter().map(|lanes| (lanes.row, lanes.mask)).collect();
            assert_eq!(found, expected.into_iter().collect::<Vec<_>>());

            globals(&mut program.buffers).parameters[0].array_size = 2;
            let array = texel_heights(&program, &["_GrabTexture_TexelSize"]);
            assert_eq!(array.is_err(), expected.is_some());
        }
    }
}
