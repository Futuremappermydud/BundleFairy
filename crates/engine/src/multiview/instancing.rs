//! Quest can draw incorrect transforms with the translated Unity instance
//! block. Only opt a local material out of automatic batching when the emitted
//! shader supplies the corresponding ordinary draw in every affected pass.
use super::*;

const AUTO: &str = "INSTANCING_ON";
const PROCEDURAL: &str = "PROCEDURAL_INSTANCING_ON";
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

// Unity's named instancing macro emits UnityInstancing_<name> with
// <name>Array as its only member. The ordinary variant must expose the
// same properties as loose uniforms. Never infer a binding from a prefix.
fn named_fields<'a>(
    buffer: &'a ConstantBufferInfo,
    bindings: &[ShaderBinding],
    extent: i32,
) -> Option<&'a [ShaderParameter]> {
    let name = buffer.name.strip_prefix("UnityInstancing_")?;
    let [item] = buffer.structs.as_slice() else {
        return None;
    };
    if name.is_empty()
        || name.starts_with("PerDraw")
        || item.name.strip_suffix("Array") != Some(name)
        || !buffer.parameters.is_empty()
        || item.offset != 0
        || item.array_size != extent
        || item.size <= 0
        || item.size % 16 != 0
        || item.size.checked_mul(extent)? != buffer.size
        || item.members.is_empty()
        || !bindings.iter().any(|b| {
            b.name == buffer.name && matches!(b.kind, ShaderBindingKind::ConstantBuffer(_))
        })
    {
        return None;
    }
    let mut names = BTreeSet::new();
    let mut end = 0;
    for p in &item.members {
        if p.name.is_empty()
            || !names.insert(&p.name)
            || p.offset < end
            || p.offset % 4 != 0
            || p.component != 0
            || p.rows != 1
            || !(1..=4).contains(&p.columns)
            || p.is_matrix != 0
            || p.array_size != 0
        {
            return None;
        }
        end = p.offset.checked_add(4 * p.columns)?;
    }
    (end <= item.size).then_some(&item.members)
}

fn per_instance<'a>(
    buffers: &'a [ConstantBufferInfo],
    bindings: &[ShaderBinding],
) -> Option<&'a [ShaderParameter]> {
    let transforms = buffers.iter().find(|b| conventional(b))?;
    let extent = transforms.structs.first()?.array_size;
    if !bindings
        .iter()
        .any(|b| b.name == TRANSFORMS && matches!(b.kind, ShaderBindingKind::ConstantBuffer(_)))
    {
        return None;
    }
    let mut required = None;
    for b in buffers {
        match b.name.as_str() {
            "" | LOOSE | STEREO_GLOBALS => {}
            TRANSFORMS if conventional(b) => {}
            "UnityInstancing_PerDraw2" if matches!(b.structs.as_slice(), [s] if s.name == "unity_Builtins2Array") =>
                {}
            "UnityInstancing_Props" if matches!(b.structs.as_slice(), [s] if s.name == "PropsArray") =>
                {}
            TRANSFORMS | "UnityInstancing_PerDraw2" | "UnityInstancing_Props" => return None,
            _ if required.is_none() => required = Some(named_fields(b, bindings, extent)?),
            _ => return None,
        }
    }
    Some(required.unwrap_or_default())
}

fn loose_field(buffers: &[ConstantBufferInfo], field: &ShaderParameter) -> bool {
    let mut found = false;
    for p in buffers
        .iter()
        .filter(|b| b.name == LOOSE)
        .flat_map(|b| &b.parameters)
        .filter(|p| p.name == field.name)
    {
        if p.component != field.component
            || p.rows != field.rows
            || p.columns != field.columns
            || p.is_matrix != field.is_matrix
            || p.array_size != field.array_size
        {
            return false;
        }
        found = true;
    }
    found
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
        PROCEDURAL | "DOTS_INSTANCING_ON" | "UNITY_PROCEDURAL_INSTANCING_ENABLED"
    )
}

/// For one pass, stage, tier and keyword combination. A procedural sibling
/// can require GLES 3.1 for storage buffers while both mesh draws use 3.0.
#[derive(Default)]
struct Coverage<'a> {
    automatic: BTreeMap<i64, Vec<&'a ShaderParameter>>,
    ordinary: BTreeMap<i64, Vec<&'a [ConstantBufferInfo]>>,
    empty_auto: BTreeMap<i64, &'a [u8]>,
    empty_plain: BTreeMap<i64, &'a [u8]>,
    procedural: bool,
}

impl Coverage<'_> {
    fn complete(&self) -> bool {
        (!self.procedural || !self.automatic.is_empty())
            && self.empty_auto.iter().all(|(kind, code)| {
                !self.procedural
                    && !self.automatic.contains_key(kind)
                    && !self.ordinary.contains_key(kind)
                    && self.empty_plain.get(kind) == Some(code)
            })
            && self.automatic.iter().all(|(kind, required)| {
                self.ordinary.get(kind).is_some_and(|variants| {
                    variants
                        .iter()
                        .all(|buffers| required.iter().all(|p| loose_field(buffers, p)))
                })
            })
    }
}

// Some permutations compile to the same constant draw with and without
// batching. The blob reader may retain an empty anonymous parameter block.
fn unbound(
    program: &ShaderProgram,
    buffers: &[ConstantBufferInfo],
    bindings: &[ShaderBinding],
) -> bool {
    program.source_map == 0
        && program.channels.is_empty()
        && bindings.is_empty()
        && buffers.iter().all(|b| {
            b.name.is_empty() && b.size == 0 && b.parameters.is_empty() && b.structs.is_empty()
        })
        && std::str::from_utf8(&program.code).is_ok_and(|s| {
            !s.is_empty() && !s.contains("gl_InstanceID") && !s.contains("gl_BaseInstance")
        })
}

fn packed_geometry(code: &[u8], vertex: bool, tessellated: bool) -> bool {
    if !vertex {
        return code.is_empty();
    }
    std::str::from_utf8(code).is_ok_and(|source| {
        source.contains("#ifdef VERTEX")
            && source.contains("#ifdef GEOMETRY")
            && source.contains("#ifdef FRAGMENT")
            && source.contains("#ifdef HULL") == tessellated
            && source.contains("#ifdef DOMAIN") == tessellated
    })
}

fn check(form: &Value, programs: &ShaderPrograms<ShaderEntry>) -> Result<bool> {
    // A same-named local keyword is not Unity's automatic batching switch.
    if let Some(names) = form.get("m_KeywordNames").and_then(Value::as_array) {
        let flags = form
            .get("m_KeywordFlags")
            .and_then(Value::as_bytes)
            .unwrap_or_default();
        if names.iter().enumerate().any(|(i, name)| {
            matches!(name.as_str(), Some(AUTO | PROCEDURAL)) && flags.get(i) != Some(&0)
        }) {
            return Ok(false);
        }
    }
    let mut found = false;
    for pass in passes(form)? {
        let mask = integer(pass, "m_ProgramMask")?;
        let geometry = matches!(mask, 0x0e | 0x3e);
        if !geometry && mask & !6 != 0 {
            return Ok(false);
        }
        for stage in STAGES {
            // Legacy GLES blobs retain empty companions for the other stages.
            // Player blobs keep only the vertex entry with all linked code.
            let vertex = stage == "progVertex";
            let mut coverage = BTreeMap::<_, Coverage>::new();
            let variants = stage_variants(pass, stage)?;
            if geometry && vertex && variants.is_empty() {
                return Ok(false);
            }
            for variant in variants {
                let record = variant.record;
                let mut global = variant_keywords(form, pass, record)?;
                let len = record
                    .field(keyword_field(record))?
                    .as_array()
                    .unwrap_or_default()
                    .len();
                let mut local = global.split_off(len);
                if local.iter().any(|word| word == AUTO || special(word))
                    || global
                        .iter()
                        .any(|word| special(word) && word != PROCEDURAL)
                {
                    return Ok(false);
                }
                let instanced = global.iter().any(|word| word == AUTO);
                let procedural = global.iter().any(|word| word == PROCEDURAL);
                if instanced && procedural {
                    return Ok(false);
                }
                global.retain(|word| word != AUTO && word != PROCEDURAL);
                global.sort_unstable();
                local.sort_unstable();
                let key = (
                    variant.group,
                    record.get("m_ShaderHardwareTier").and_then(Value::as_i64),
                    global,
                    local,
                );
                let draws = coverage.entry(key).or_default();
                let kind = integer(record, "m_GpuProgramType")?;
                let program = programs.program(blob_index(record)?)?;
                if geometry && !packed_geometry(&program.code, vertex, mask & PATCH_PROGRAMS != 0) {
                    return Ok(false);
                }
                // A procedural draw has its own resources. Never use it as
                // the replacement for automatic batching or vice versa.
                if procedural {
                    draws.procedural = true;
                    continue;
                }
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
                if vertex && !geometry && unbound(program, buffers, bindings) {
                    // Match only within this pass, keyword set, tier and kind.
                    // A resource-free pair never counts as transform coverage.
                    let pairs = if instanced {
                        &mut draws.empty_auto
                    } else {
                        &mut draws.empty_plain
                    };
                    if pairs.insert(kind, &program.code).is_some() {
                        return Ok(false);
                    }
                } else if instanced {
                    let required = draws.automatic.entry(kind).or_default();
                    if vertex {
                        let Some(fields) = per_instance(buffers, bindings) else {
                            return Ok(false);
                        };
                        if program.code.is_empty() {
                            return Ok(false);
                        }
                        required.extend(fields);
                        found = true;
                    }
                } else if !vertex || (!program.code.is_empty() && ordinary(buffers)) {
                    draws.ordinary.entry(kind).or_default().push(buffers);
                }
            }
            if !coverage.values().all(Coverage::complete) {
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

    fn named() -> ShaderPrograms<ShaderEntry> {
        let mut linked = linked();
        let [ShaderEntry::Program(auto), ShaderEntry::Program(plain)] =
            linked.programs.as_mut_slice()
        else {
            unreachable!()
        };
        let vector = ShaderParameter {
            name: "_Tint".into(),
            component: 0,
            rows: 1,
            columns: 4,
            is_matrix: 0,
            array_size: 0,
            offset: 0,
        };
        let scalar = ShaderParameter {
            name: "_Amount".into(),
            columns: 1,
            offset: 16,
            ..vector.clone()
        };
        let name = "UnityInstancing_Paint";
        auto.bindings.push(ShaderBinding {
            name: name.into(),
            register: 2,
            kind: ShaderBindingKind::ConstantBuffer(0),
        });
        auto.buffers.push(ConstantBufferInfo {
            name: name.into(),
            size: 64,
            parameters: vec![],
            structs: vec![StructParameter {
                name: "PaintArray".into(),
                offset: 0,
                array_size: 2,
                size: 32,
                members: vec![vector.clone(), scalar.clone()],
            }],
        });
        let loose = plain.buffers.last_mut().unwrap();
        loose.parameters.push(ShaderParameter {
            offset: 64,
            ..vector
        });
        loose.parameters.push(ShaderParameter {
            offset: 80,
            ..scalar
        });
        loose.size = 96;
        linked
    }

    #[test]
    fn named_instance_fields_require_equivalent_loose_uniforms_on_each_draw() {
        let shader = form(
            vec![record(0, 1, &[0], &[]), record(1, 1, &[], &[])],
            vec![],
        );
        assert!(eligible(&shader, &named()));
        for fault in 0..11 {
            let mut programs = named();
            let [ShaderEntry::Program(auto), ShaderEntry::Program(plain)] =
                programs.programs.as_mut_slice()
            else {
                unreachable!()
            };
            let block = auto.buffers.last_mut().unwrap();
            let item = block.structs.first_mut().unwrap();
            let last = item.members.last_mut().unwrap();
            let loose = plain
                .buffers
                .last_mut()
                .unwrap()
                .parameters
                .last_mut()
                .unwrap();
            match fault {
                0 => block.name = "UserBuffer".into(),
                1 => item.name = "OtherArray".into(),
                2 => item.array_size = 1,
                3 => block.size = 60,
                4 => last.offset = 32,
                5 => last.array_size = 1,
                6 => {
                    auto.bindings.pop();
                }
                7 => loose.name = "_Different".into(),
                8 => loose.component = 1,
                9 => loose.columns = 2,
                _ => loose.array_size = 1,
            }
            assert!(!eligible(&shader, &programs), "fault {fault}");
        }
    }

    #[test]
    fn constant_variants_require_an_identical_sibling_and_a_real_draw() {
        let mut programs = linked();
        let mut empty = programs.program(1).unwrap().clone();
        empty.buffers.clear();
        empty.code = b"void main(){ gl_Position = vec4(0.0); }".to_vec();
        programs.programs.push(ShaderEntry::Program(empty.clone()));
        programs.programs.push(ShaderEntry::Program(empty));
        let auto = record(2, 1, &[0, 2], &[]);
        let plain = record(3, 1, &[2], &[]);
        let shader = |other| {
            form(
                vec![
                    record(0, 1, &[0], &[]),
                    record(1, 1, &[], &[]),
                    auto.clone(),
                    other,
                ],
                vec![],
            )
        };
        assert!(eligible(&shader(plain.clone()), &programs));
        assert!(!eligible(
            &form(vec![auto.clone(), plain.clone()], vec![]),
            &programs
        ));
        assert!(!eligible(&shader(record(3, 2, &[2], &[])), &programs));
        assert!(!eligible(&shader(record(3, 1, &[1], &[])), &programs));
        assert!(!eligible(&shader(record(1, 1, &[2], &[])), &programs));
        for fault in 0..4 {
            let mut bad = programs.clone();
            for entry in bad.programs.iter_mut().skip(2) {
                let ShaderEntry::Program(p) = entry else {
                    unreachable!()
                };
                match fault {
                    0 => {
                        p.code.push(b' ');
                        break;
                    }
                    1 => p.source_map = 1,
                    2 => p.code = b"void main(){ int i = gl_InstanceID; }".to_vec(),
                    _ => p.buffers.push(transforms(2)),
                }
            }
            assert!(!eligible(&shader(plain.clone()), &bad), "fault {fault}");
        }
    }

    #[test]
    fn named_fields_must_match_in_both_eye_modes() {
        let mut programs = named();
        programs.programs.push(linked().programs.pop().unwrap());
        let shader = |idx| {
            form(
                vec![
                    record(0, 1, &[0], &[]),
                    record(1, 1, &[], &[]),
                    record(0, 1, &[0, 1], &[]),
                    record(idx, 1, &[1], &[]),
                ],
                vec![],
            )
        };
        assert!(eligible(&shader(1), &programs));
        assert!(!eligible(&shader(2), &programs));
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
        staged_form(6, vertex, fragment, vec![])
    }

    fn staged_form(
        mask: i32,
        vertex: Vec<Value>,
        fragment: Vec<Value>,
        geometry: Vec<Value>,
    ) -> Value {
        let names = [AUTO, MULTIVIEW, "FOG", PROCEDURAL, "DOTS_INSTANCING_ON"];
        let map = names
            .iter()
            .enumerate()
            .map(|(i, n)| (Value::String((*n).into()), Value::I32(i as i32)))
            .collect();
        let stage = |records| fields(vec![("m_SubPrograms", Value::Array(records))]);
        let pass = fields(vec![
            ("m_NameIndices", Value::Map(map)),
            ("m_ProgramMask", Value::I32(mask)),
            ("progVertex", stage(vertex)),
            ("progFragment", stage(fragment)),
            ("progGeometry", stage(geometry)),
        ]);
        let sub = fields(vec![("m_Passes", Value::Array(vec![pass]))]);
        fields(vec![("m_SubShaders", Value::Array(vec![sub]))])
    }

    #[test]
    fn geometry_and_tessellation_require_packed_stages_and_matching_companions() {
        let vertex = vec![record(0, 1, &[0], &[]), record(1, 1, &[], &[])];
        let companion = vec![record(2, 1, &[0], &[]), record(2, 1, &[], &[])];
        for mask in [0x0e, 0x3e] {
            let mut programs = linked();
            for entry in &mut programs.programs {
                if let ShaderEntry::Program(p) = entry {
                    p.code = b"#ifdef VERTEX\n#ifdef GEOMETRY\n#ifdef FRAGMENT\n".to_vec();
                    if mask == 0x3e {
                        p.code.extend_from_slice(b"#ifdef HULL\n#ifdef DOMAIN\n");
                    }
                }
            }
            let stub = programs.program(0).unwrap().with_code(2, vec![]);
            programs.programs.push(ShaderEntry::Program(stub));
            let shader =
                |mask, geometry| staged_form(mask, vertex.clone(), companion.clone(), geometry);
            assert!(eligible(&shader(mask, companion.clone()), &programs));
            assert!(!eligible(
                &shader(mask ^ 0x30, companion.clone()),
                &programs
            ));
            assert!(!eligible(
                &shader(mask, vec![record(2, 1, &[0], &[])]),
                &programs
            ));
            assert!(!eligible(&shader(mask, vertex.clone()), &programs));
        }
    }

    #[test]
    fn procedural_siblings_are_never_mesh_draw_replacements() {
        let mut programs = linked();
        let mut particle = programs.program(1).unwrap().clone();
        particle.bindings.push(ShaderBinding {
            name: "Particles".into(),
            register: 0,
            kind: ShaderBindingKind::Other { kind: 2, value: 0 },
        });
        programs.programs.push(ShaderEntry::Program(particle));
        let auto = record(0, 1, &[0], &[]);
        let plain = record(1, 1, &[], &[]);
        let mut proc = record(2, 1, &[3], &[]);
        *proc.field_mut("m_GpuProgramType").unwrap() = Value::I32(GLES31_PROGRAM);
        let shader = |records| form(records, vec![]);
        assert!(eligible(
            &shader(vec![auto.clone(), plain.clone(), proc.clone()]),
            &programs
        ));
        assert!(!eligible(
            &shader(vec![auto.clone(), proc.clone()]),
            &programs
        ));
        assert!(!eligible(&shader(vec![plain.clone(), proc]), &programs));
        for invalid in [
            record(2, 1, &[0, 3], &[]),
            record(2, 1, &[3, 2], &[]),
            record(2, 1, &[4], &[]),
            record(2, 1, &[], &[3]),
            record(2, 1, &[], &[]),
        ] {
            assert!(!eligible(
                &shader(vec![auto.clone(), plain.clone(), invalid]),
                &programs
            ));
        }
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
            material(0, 7, true, "FOG PROCEDURAL_INSTANCING_ON"),
            material(0, 7, true, "INSTANCING_ON"),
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
