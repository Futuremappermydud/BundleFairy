//! Quest can draw incorrect transforms with the translated Unity instance
//! block. Only opt a local material out of automatic batching when the emitted
//! shader supplies the corresponding ordinary draw in every affected pass.
use super::*;

const AUTO: &str = "INSTANCING_ON";
const TRANSFORMS: &str = "UnityInstancing_PerDraw0";

fn matrix(p: &ShaderParameter, name: &str) -> bool {
    p.name == name
        && p.component == 0
        && p.is_matrix == 1
        && p.rows == 4
        && p.columns == 4
        && p.array_size == 0
}

fn conventional(buffer: &ConstantBufferInfo) -> bool {
    let [item] = buffer.structs.as_slice() else {
        return false;
    };
    let [object, world] = item.members.as_slice() else {
        return false;
    };
    buffer.name == TRANSFORMS
        && buffer.parameters.is_empty()
        && item.array_size > 0
        && item.array_size.checked_mul(item.size) == Some(buffer.size)
        && item.name == "unity_Builtins0Array"
        && item.offset == 0
        && item.size == 128
        && object.offset == 0
        && world.offset == 64
        && matrix(object, "unity_ObjectToWorldArray")
        && matrix(world, "unity_WorldToObjectArray")
}

fn per_instance(buffers: &[ConstantBufferInfo], bindings: &[ShaderBinding]) -> bool {
    // Ordinary Unity instancing can also carry light probes or material
    // properties. Do not substitute arbitrary user buffers or procedural draws.
    buffers.iter().any(conventional)
        && bindings
            .iter()
            .any(|b| b.name == TRANSFORMS && matches!(b.kind, ShaderBindingKind::ConstantBuffer(_)))
        && buffers.iter().all(|b| match b.name.as_str() {
            "" | LOOSE | STEREO_GLOBALS => true,
            TRANSFORMS => conventional(b),
            "UnityInstancing_PerDraw2" => {
                matches!(b.structs.as_slice(), [s] if s.name == "unity_Builtins2Array")
            }
            "UnityInstancing_Props" => {
                matches!(b.structs.as_slice(), [s] if s.name == "PropsArray")
            }
            _ => false,
        })
}

fn ordinary(buffers: &[ConstantBufferInfo]) -> bool {
    buffers.iter().all(|b| b.structs.is_empty())
        && buffers.iter().any(|b| {
            b.name == LOOSE
                && b.parameters
                    .iter()
                    .any(|p| matrix(p, "unity_ObjectToWorld"))
        })
}

fn special(name: &str) -> bool {
    matches!(
        name,
        "PROCEDURAL_INSTANCING_ON" | "DOTS_INSTANCING_ON" | "UNITY_PROCEDURAL_INSTANCING_ENABLED"
    )
}

fn check(form: &Value, programs: &ShaderPrograms<ShaderEntry>) -> Result<bool> {
    // A same-named local keyword is not Unity's automatic batching switch.
    if let Some(names) = form.get("m_KeywordNames").and_then(Value::as_array) {
        let flags = form
            .get("m_KeywordFlags")
            .and_then(Value::as_bytes)
            .unwrap_or_default();
        if names
            .iter()
            .enumerate()
            .any(|(i, name)| name.as_str() == Some(AUTO) && flags.get(i) != Some(&0))
        {
            return Ok(false);
        }
    }
    let mut found = false;
    for pass in passes(form)? {
        if integer(pass, "m_ProgramMask")? & !6 != 0 {
            return Ok(false);
        }
        for stage in ["progVertex", "progFragment"] {
            // Fragment entries in legacy GLES blobs are empty companions.
            // Player blobs keep all linked code and metadata on the vertex.
            let vertex = stage == "progVertex";
            let mut provided = BTreeSet::new();
            let mut required = BTreeSet::new();
            for variant in stage_variants(pass, stage)? {
                let record = variant.record;
                let mut global = variant_keywords(form, pass, record)?;
                if global.iter().any(|word| special(word)) {
                    return Ok(false);
                }
                let len = record
                    .field(keyword_field(record))?
                    .as_array()
                    .unwrap_or_default()
                    .len();
                let mut local = global.split_off(len);
                if local.iter().any(|word| word == AUTO) {
                    return Ok(false);
                }
                let instanced = global.iter().any(|word| word == AUTO);
                global.retain(|word| word != AUTO);
                global.sort_unstable();
                local.sort_unstable();
                let key = (
                    variant.group,
                    record.get("m_ShaderHardwareTier").and_then(Value::as_i64),
                    integer(record, "m_GpuProgramType")?,
                    global,
                    local,
                );

                let program = programs.program(blob_index(record)?)?;
                let (buffers, bindings) = if let Some(index) = variant.parameter_index {
                    let params = programs.parameters(index)?;
                    (&params.buffers, &params.bindings)
                } else {
                    (&program.buffers, &program.bindings)
                };
                if bindings
                    .iter()
                    .any(|b| matches!(b.kind, ShaderBindingKind::Other { .. }))
                {
                    return Ok(false);
                }
                if instanced {
                    if vertex {
                        if program.code.is_empty() || !per_instance(buffers, bindings) {
                            return Ok(false);
                        }
                        found = true;
                    }
                    required.insert(key);
                } else if !vertex || (!program.code.is_empty() && ordinary(buffers)) {
                    provided.insert(key);
                }
            }
            if !required.is_subset(&provided) {
                return Ok(false);
            }
        }
    }
    Ok(found)
}

pub(super) fn eligible(form: &Value, programs: &ShaderPrograms<ShaderEntry>) -> bool {
    // Most shaders have no instance data. Avoid decoding their keywords twice.
    programs.programs.iter().any(|entry| {
        let buffers = match entry {
            ShaderEntry::Program(p) => &p.buffers,
            ShaderEntry::Parameters(p) => &p.buffers,
        };
        buffers.iter().any(conventional)
    }) && check(form, programs).unwrap_or(false)
}

pub(crate) fn apply(
    eligible: &BTreeSet<i64>,
    material: &mut Value,
    entries: &mut Vec<ReportEntry>,
) -> bool {
    let Some(path) = material.get("m_Shader").and_then(crate::bump::local_path) else {
        return false;
    };
    if path == 0 || !eligible.contains(&path) {
        return false;
    }
    // Explicitly selected variants may be consumed by an authored draw path.
    let explicit = |word: &str| word == AUTO || special(word);
    if material
        .get("m_ShaderKeywords")
        .and_then(Value::as_str)
        .is_some_and(|words| words.split_ascii_whitespace().any(explicit))
        || ["m_ValidKeywords", "m_InvalidKeywords"]
            .iter()
            .any(|field| {
                material
                    .get(field)
                    .and_then(Value::as_array)
                    .is_some_and(|words| words.iter().filter_map(Value::as_str).any(explicit))
            })
    {
        return false;
    }
    let Some(flag @ Value::Bool(true)) = material.get_mut("m_EnableInstancingVariants") else {
        return false;
    };
    *flag = Value::Bool(false);
    entries.push(ReportEntry {
        kind: "material".into(),
        name: material.get("m_Name").and_then(Value::as_str).unwrap_or_default().into(),
        fidelity: Fidelity::Fallback,
        note: Some("using matching non-instanced variants to preserve object transforms on Quest. Disabling automatic GPU instancing can increase draw calls".into()),
    });
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    fn matrix_field(name: &str, offset: i32) -> ShaderParameter {
        ShaderParameter {
            name: name.into(),
            offset,
            rows: 4,
            columns: 4,
            component: 0,
            is_matrix: 1,
            array_size: 0,
        }
    }

    fn transforms(count: i32) -> ConstantBufferInfo {
        ConstantBufferInfo {
            name: TRANSFORMS.into(),
            size: count.saturating_mul(128),
            parameters: vec![],
            structs: vec![StructParameter {
                name: "unity_Builtins0Array".into(),
                offset: 0,
                array_size: count,
                size: 128,
                members: vec![
                    matrix_field("unity_ObjectToWorldArray", 0),
                    matrix_field("unity_WorldToObjectArray", 64),
                ],
            }],
        }
    }

    #[test]
    fn requires_the_conventional_matrix_array_and_exact_byte_extent() {
        assert!(conventional(&transforms(2)));
        assert!(conventional(&transforms(64)));
        assert!(!conventional(&transforms(0)));
        assert!(!conventional(&transforms(i32::MAX)));
        let mut custom = transforms(2);
        custom
            .structs
            .first_mut()
            .unwrap()
            .members
            .first_mut()
            .unwrap()
            .offset = 16;
        assert!(!conventional(&custom));
    }

    fn linked() -> ShaderPrograms<ShaderEntry> {
        let mut header = [0; 40];
        header[..4].copy_from_slice(&bundle_fairy_unity::PLAYER_BLOB_VERSION.to_le_bytes());
        let mut auto = ShaderProgram::parse(&header).unwrap();
        auto.code = b"void main() {}".to_vec();
        let mut plain = auto.clone();
        auto.buffers.push(transforms(2));
        auto.bindings.push(ShaderBinding {
            name: TRANSFORMS.into(),
            register: 1,
            kind: ShaderBindingKind::ConstantBuffer(0),
        });
        plain.buffers.push(ConstantBufferInfo {
            name: LOOSE.into(),
            size: 64,
            parameters: vec![matrix_field("unity_ObjectToWorld", 0)],
            structs: vec![],
        });
        ShaderPrograms {
            programs: vec![ShaderEntry::Program(auto), ShaderEntry::Program(plain)],
            segmented: true,
        }
    }

    fn record(index: i32, tier: i32, global: &[i32], local: &[i32]) -> Value {
        let list = |ids: &[i32]| Value::Array(ids.iter().copied().map(Value::I32).collect());
        fields(vec![
            ("m_BlobIndex", Value::I32(index)),
            ("m_ShaderHardwareTier", Value::I32(tier)),
            ("m_GpuProgramType", Value::I32(GLES3_PROGRAM)),
            ("m_GlobalKeywordIndices", list(global)),
            (LOCAL_KEYWORDS, list(local)),
        ])
    }

    fn form(vertex: Vec<Value>, fragment: Vec<Value>) -> Value {
        let names = [AUTO, MULTIVIEW, "FOG", "PROCEDURAL_INSTANCING_ON"];
        let map = names
            .iter()
            .enumerate()
            .map(|(i, n)| (Value::String((*n).into()), Value::I32(i as i32)))
            .collect();
        let stage = |records| fields(vec![("m_SubPrograms", Value::Array(records))]);
        let pass = fields(vec![
            ("m_NameIndices", Value::Map(map)),
            ("m_ProgramMask", Value::I32(6)),
            ("progVertex", stage(vertex)),
            ("progFragment", stage(fragment)),
        ]);
        let sub = fields(vec![("m_Passes", Value::Array(vec![pass]))]);
        fields(vec![("m_SubShaders", Value::Array(vec![sub]))])
    }

    #[test]
    fn all_stages_need_an_alternative_in_the_same_tier_and_eye_mode() {
        let programs = linked();
        let auto = record(0, 1, &[0, 1], &[2]);
        let plain = record(1, 1, &[1], &[2]);
        let both = vec![auto.clone(), plain.clone()];
        assert!(eligible(&form(both.clone(), both.clone()), &programs));
        for wrong in [
            record(1, 0, &[1], &[2]),
            record(1, 1, &[], &[2]),
            record(1, 1, &[1, 2], &[]),
        ] {
            assert!(!eligible(
                &form(vec![auto.clone(), wrong], both.clone()),
                &programs
            ));
        }
        assert!(!eligible(&form(both.clone(), vec![auto]), &programs));
        assert!(!eligible(
            &form(both.clone(), vec![record(1, 1, &[3], &[])]),
            &programs
        ));
        assert!(!eligible(
            &form(vec![record(0, 1, &[1], &[0, 2]), plain], both),
            &programs
        ));
    }

    #[test]
    fn only_local_enabled_automatic_materials_change_and_report_once() {
        let paths = BTreeSet::from([7]);
        let mut entries = vec![];
        let material = |file, path, enabled, keywords: &str| {
            fields(vec![
                ("m_Name", Value::String("Surface".into())),
                (
                    "m_Shader",
                    fields(vec![
                        ("m_FileID", Value::I32(file)),
                        ("m_PathID", Value::I64(path)),
                    ]),
                ),
                ("m_EnableInstancingVariants", Value::Bool(enabled)),
                ("m_ShaderKeywords", Value::String(keywords.into())),
            ])
        };
        for original in [
            material(1, 7, true, ""),
            material(0, 8, true, ""),
            material(0, 7, false, ""),
            material(0, 7, true, "DOTS_INSTANCING_ON"),
        ] {
            let mut value = original.clone();
            assert!(!apply(&paths, &mut value, &mut entries));
            assert_eq!(value, original);
        }
        let mut m = material(0, 7, true, "FOG");
        assert!(apply(&paths, &mut m, &mut entries));
        assert_eq!(m, material(0, 7, false, "FOG"));
        assert!(!apply(&paths, &mut m, &mut entries));
        assert_eq!(entries.len(), 1);
        let entry = entries.first().unwrap();
        assert_eq!(entry.fidelity, Fidelity::Fallback);
        assert!(entry.note.as_ref().unwrap().contains("draw calls"));
    }
}
