//! Edits the parallel player variant and parameter-blob arrays.

use bundle_fairy_unity::{ShaderEntry, ShaderParameters};

use super::*;

const KEYWORD_MASK: &str = "m_SerializedKeywordStateMask";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Target,
    Opposite,
    Mono,
    Empty,
}

pub(super) fn convert_shader(
    shader: &mut Value,
    limits: &Limits,
    to_instanced: bool,
) -> Result<Outcome> {
    let (target, opposite) = if to_instanced {
        (INSTANCED, SINGLE_PASS)
    } else {
        (SINGLE_PASS, INSTANCED)
    };
    let form = shader.field("m_ParsedForm")?;
    let mut grabbed = BTreeSet::from(["_GrabTexture".to_owned()]);
    let mut plan = Vec::new();
    for pass in passes(form)? {
        if integer(pass, "m_Type")? == GRAB_PASS
            && let Some(name) = pass.field("m_TextureName")?.as_str()
            && !name.is_empty()
        {
            grabbed.insert(name.to_owned());
        }
        let mut variants = Vec::new();
        for stage in STAGES {
            for variant in stage_variants(pass, stage)? {
                variants.push(variant_keywords(form, pass, variant.record)?);
            }
        }
        let has_keyword = |keyword: &str| variants.iter().flatten().any(|word| word == keyword);
        plan.push(if variants.is_empty() {
            Source::Empty
        } else if has_keyword(target) {
            Source::Target
        } else if has_keyword(opposite) {
            Source::Opposite
        } else {
            Source::Mono
        });
    }
    let from_mono = plan.contains(&Source::Mono);
    let from_opposite = plan.contains(&Source::Opposite);
    if !from_mono && !from_opposite {
        return Ok(if plan.contains(&Source::Target) {
            if to_instanced {
                Outcome::AlreadyInstanced
            } else {
                Outcome::AlreadySinglePass
            }
        } else {
            Outcome::NothingToDraw
        });
    }

    let mut blob = Blob::read_player(shader, D3D11, limits)?;
    let form = shader.field_mut("m_ParsedForm")?;
    let target_index = register_keyword(form, target)?;
    let word_table = form.field("m_KeywordNames")?.clone();
    let form_for_keywords = Value::Struct(vec![("m_KeywordNames".into(), word_table)]);
    let mut stretches = false;
    let mut sources = plan.into_iter();
    for sub in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub.field_mut("m_Passes")?)? {
            let source = sources
                .next()
                .ok_or_else(|| Error::Malformed("pass count changed".into()))?;
            if !matches!(source, Source::Opposite | Source::Mono) {
                continue;
            }
            let from_mono = source == Source::Mono;
            let mut selected = Vec::new();
            let mut eye_register = 0;
            let has_stage =
                |stage: &str| -> Result<bool> { Ok(!stage_variants(pass, stage)?.is_empty()) };
            let tessellated = has_stage("progDomain")? || has_stage("progHull")?;
            let geometry = has_stage("progGeometry")?;
            for stage in STAGES {
                for variant in stage_variants(pass, stage)? {
                    let words = variant_keywords(&form_for_keywords, pass, variant.record)?;
                    if !(words.iter().any(|word| word == opposite)
                        || from_mono && !words.iter().any(|word| stereo_keyword(word)))
                    {
                        continue;
                    }
                    let mut program = blob.resolve(pass, stage, &variant)?;
                    program.keywords = words;
                    if (from_mono || to_instanced)
                        && let Some(highest) = stereo::highest_varying(split(&program)?.1)?
                    {
                        eye_register = eye_register.max(highest.saturating_add(1));
                    }
                    let index = variant.parameter_index.ok_or_else(|| {
                        Error::Unsupported("player program without parameter metadata".into())
                    })?;
                    selected.push((stage, variant.group, variant.record.clone(), index, program));
                }
            }
            if selected.is_empty() {
                return Err(Error::Unsupported(
                    "no compatible stereo variants for pass".into(),
                ));
            }
            let stages = Interstage {
                eye_register,
                tessellated,
                geometry,
            };
            for (stage, group, mut record, parameter_index, before) in selected {
                let (edited, forward) = if from_mono || to_instanced {
                    let (program, metadata) =
                        convert_program(&before, stages, from_mono, &grabbed)?;
                    (program, Some(metadata))
                } else {
                    (before.clone(), None)
                };
                let edited = if to_instanced {
                    stretches |= forward.is_some_and(|edit| edit.scales_screen);
                    edited
                } else {
                    single_pass::convert_program_to_sp(edited, &grabbed)?.0
                };
                let parameters = blob.programs.parameters(parameter_index)?;
                let mut missing_shared = Vec::new();
                for binding in &before.bindings {
                    let updated = edited
                        .bindings
                        .iter()
                        .find(|item| same_binding_slot(item, binding));
                    if updated != Some(binding)
                        && !parameters.bindings.iter().any(|item| item == binding)
                    {
                        missing_shared.push(binding.clone());
                    }
                }
                if !missing_shared.is_empty() {
                    demote_shared_bindings(pass, stage, &mut blob, &missing_shared)?;
                }
                let parameters = blob.programs.parameters(parameter_index)?;
                let delta = patch_parameters(parameters, &before, &edited)?;
                let original = blob.programs.program(blob_index(&record)?)?;
                let mut program = original.clone();
                program.code = edited.code;
                let code_index = store_entry(&mut blob, ShaderEntry::Program(program))?;
                let parameters_index = store_entry(&mut blob, ShaderEntry::Parameters(delta))?;
                set_integer(record.field_mut("m_BlobIndex")?, i64::from(code_index))?;
                let opposite_index = keyword_index(&form_for_keywords, opposite)?;
                set_stereo_keyword(&mut record, opposite_index, target_index.into())?;
                let program_stage = pass.field_mut(stage)?;
                for (field, value) in [
                    ("m_PlayerSubPrograms", record),
                    ("m_ParameterBlobIndices", Value::U32(parameters_index)),
                ] {
                    let groups = array_mut(program_stage.field_mut(field)?)?;
                    let group = groups
                        .get_mut(group)
                        .ok_or_else(|| Error::Malformed("no shader player group".into()))?;
                    array_mut(group)?.push(value);
                }
            }
            if let Some(mask) = pass.get_mut(KEYWORD_MASK) {
                insert_keyword(array_mut(mask)?, target_index);
            }
        }
    }
    blob.write(shader)?;
    Ok(if to_instanced {
        if from_mono {
            Outcome::FromMono
        } else {
            Outcome::FromSinglePass { stretches }
        }
    } else {
        match (from_mono, from_opposite) {
            (true, true) => Outcome::ToSinglePassFromMixed,
            (true, false) => Outcome::ToSinglePassFromMono,
            _ => Outcome::FromInstanced,
        }
    })
}

fn stereo_keyword(word: &str) -> bool {
    matches!(
        word,
        SINGLE_PASS | INSTANCED | "STEREO_MULTIVIEW_ON" | "STEREO_CUBEMAP_RENDER_ON"
    )
}

fn keyword_index(form: &Value, keyword: &str) -> Result<Option<i32>> {
    form.field("m_KeywordNames")?
        .as_array()
        .ok_or_else(|| Error::Malformed("shader keyword table".into()))?
        .iter()
        .position(|word| word.as_str() == Some(keyword))
        .map(|index| {
            i32::try_from(index).map_err(|_| Error::Unsupported("too many shader keywords".into()))
        })
        .transpose()
}

fn register_keyword(form: &mut Value, keyword: &str) -> Result<u16> {
    let index = |index| {
        u16::try_from(index).map_err(|_| Error::Unsupported("too many shader keywords".into()))
    };
    if let Some(found) = keyword_index(form, keyword)? {
        return index(found as usize);
    }
    let names = array_mut(form.field_mut("m_KeywordNames")?)?;
    let inserted = index(names.len())?;
    names.push(Value::String(keyword.as_bytes().to_vec()));
    match form.field_mut("m_KeywordFlags")? {
        Value::Bytes(flags) if flags.len() == usize::from(inserted) => flags.push(0),
        _ => return Err(Error::Unsupported("shader keyword flags".into())),
    }
    Ok(inserted)
}

fn insert_keyword(mask: &mut Vec<Value>, keyword: u16) {
    let word = Value::U16(keyword);
    if !mask.contains(&word) {
        mask.push(word);
        mask.sort_by_key(Value::as_i64);
    }
}

fn store_entry(blob: &mut PlayerBlob, entry: ShaderEntry) -> Result<u32> {
    let entries = &mut blob.programs.programs;
    let index = u32::try_from(entries.len())
        .map_err(|_| Error::Unsupported("too many shader entries".into()))?;
    entries.push(entry);
    Ok(index)
}

fn same_binding_slot(a: &ShaderBinding, b: &ShaderBinding) -> bool {
    a.name == b.name && std::mem::discriminant(&a.kind) == std::mem::discriminant(&b.kind)
}

/// Moves shared bindings from `m_CommonParameters` into every existing variant's
/// parameter delta for `stage` so a new stereo variant can change them per-variant.
fn demote_shared_bindings(
    pass: &mut Value,
    stage: &str,
    blob: &mut PlayerBlob,
    bindings: &[ShaderBinding],
) -> Result<()> {
    let names = Names::new(pass)?;
    let mut param_indices = BTreeSet::new();
    for variant in stage_variants(pass, stage)? {
        if let Some(index) = variant.parameter_index {
            param_indices.insert(index);
        }
    }
    let common = pass.field_mut(stage)?.field_mut("m_CommonParameters")?;
    for binding in bindings {
        let field = match binding.kind {
            ShaderBindingKind::Texture { .. } => "m_TextureParams",
            ShaderBindingKind::ConstantBuffer(_) => "m_ConstantBufferBindings",
            ShaderBindingKind::Other { .. } => "m_BufferParams",
        };
        let list = array_mut(common.field_mut(field)?)?;
        let mut removed = false;
        list.retain(|raw| {
            let matches = raw
                .get("m_NameIndex")
                .and_then(Value::as_i64)
                .and_then(|idx| i32::try_from(idx).ok())
                .and_then(|idx| names.name(idx).ok())
                == Some(binding.name.as_str())
                && raw.get("m_Index").and_then(Value::as_i64) == Some(i64::from(binding.register));
            if matches && !removed {
                removed = true;
                false
            } else {
                true
            }
        });
        if !removed {
            return Err(Error::Unsupported(format!(
                "stereo changes shared binding {}",
                binding.name
            )));
        }
        for &index in &param_indices {
            if let Some(ShaderEntry::Parameters(params)) = blob.programs.programs.get_mut(index)
                && !params.bindings.iter().any(|item| item == binding)
            {
                params.bindings.push(binding.clone());
            }
        }
    }
    Ok(())
}

/// Keep the stage's common metadata and apply variant-specific changes in its delta.
fn patch_parameters(
    delta: &ShaderParameters,
    before: &ShaderProgram,
    after: &ShaderProgram,
) -> Result<ShaderParameters> {
    let mut delta = delta.clone();
    for binding in &before.bindings {
        let updated = after
            .bindings
            .iter()
            .find(|item| same_binding_slot(item, binding));
        if updated == Some(binding) {
            continue;
        }
        let index = delta
            .bindings
            .iter()
            .position(|item| item == binding)
            .ok_or_else(|| {
                Error::Unsupported(format!("stereo changes shared binding {}", binding.name))
            })?;
        if let Some(updated) = updated {
            let entry = delta
                .bindings
                .get_mut(index)
                .ok_or_else(|| Error::Malformed("missing program binding".into()))?;
            *entry = updated.clone();
        } else {
            delta.bindings.remove(index);
        }
    }
    for binding in &after.bindings {
        if !before
            .bindings
            .iter()
            .any(|item| same_binding_slot(item, binding))
        {
            delta.bindings.push(binding.clone());
        }
    }
    for buffer in &before.buffers {
        let updated = after.buffers.iter().find(|item| item.name == buffer.name);
        if updated == Some(buffer) {
            continue;
        }
        let index = delta
            .buffers
            .iter()
            .position(|item| item.name == buffer.name);
        match (index, updated) {
            (Some(index), None) if delta.buffers.get(index) == Some(buffer) => {
                delta.buffers.remove(index);
            }
            (index, Some(updated))
                if buffer.name == GLOBALS
                    && updated.structs == buffer.structs
                    && updated.parameters.starts_with(&buffer.parameters) =>
            {
                let added = updated
                    .parameters
                    .iter()
                    .skip(buffer.parameters.len())
                    .cloned();
                if let Some(entry) = index.and_then(|index| delta.buffers.get_mut(index)) {
                    entry.size = updated.size;
                    entry.parameters.extend(added);
                } else {
                    delta.buffers.push(ConstantBufferInfo {
                        name: updated.name.clone(),
                        size: updated.size,
                        parameters: added.collect(),
                        structs: Vec::new(),
                    });
                }
            }
            _ => {
                return Err(Error::Unsupported(format!(
                    "stereo changes shared buffer {}",
                    buffer.name
                )));
            }
        }
    }
    for buffer in &after.buffers {
        if !before.buffers.iter().any(|item| item.name == buffer.name) {
            delta.buffers.push(buffer.clone());
        }
    }
    Ok(delta)
}
