use super::*;

const EYE_NAME: &str = "unity_StereoEyeIndex";
const SCALE_NAME: &str = "unity_StereoScaleOffset";

pub(super) fn convert_shader(shader: &mut Value, limits: &Limits) -> Result<Outcome> {
    let form = shader.field("m_ParsedForm")?;
    if form.get("m_KeywordNames").is_some() {
        return Err(Error::Unsupported(
            "single-pass variants in Unity 2021 or later".into(),
        ));
    }
    let mut grabbed = BTreeSet::from(["_GrabTexture".to_owned()]);
    let mut needs_work = false;
    let mut drawable = false;
    for pass in passes(form)? {
        if integer(pass, "m_Type")? == GRAB_PASS
            && let Some(name) = pass.field("m_TextureName")?.as_str()
            && !name.is_empty()
        {
            grabbed.insert(name.to_owned());
        }
        if !subprograms(pass)?.is_empty() {
            drawable = true;
            needs_work |= !pass_has_keyword(pass, SINGLE_PASS)?;
        }
    }
    if !needs_work {
        return Ok(if drawable {
            Outcome::AlreadySinglePass
        } else {
            Outcome::NothingToDraw
        });
    }

    let mut blob = Blob::read(shader, D3D11, limits)?;
    let source = blob.programs.programs.clone();
    let mut used_mono = false;
    let mut used_instanced = false;
    let form = shader.field_mut("m_ParsedForm")?;
    for sub in array_mut(form.field_mut("m_SubShaders")?)? {
        for pass in array_mut(sub.field_mut("m_Passes")?)? {
            if subprograms(pass)?.is_empty() || pass_has_keyword(pass, SINGLE_PASS)? {
                continue;
            }
            let from_mono = !pass_has_keyword(pass, INSTANCED)?;
            used_mono |= from_mono;
            used_instanced |= !from_mono;
            convert_pass(pass, &source, &mut blob, &grabbed, from_mono)?;
        }
    }
    blob.write(shader)?;
    Ok(match (used_mono, used_instanced) {
        (true, true) => Outcome::ToSinglePassFromMixed,
        (true, false) => Outcome::ToSinglePassFromMono,
        _ => Outcome::FromInstanced,
    })
}

fn convert_pass(
    pass: &mut Value,
    source: &[ShaderProgram],
    blob: &mut Blob,
    grabbed: &BTreeSet<String>,
    from_mono: bool,
) -> Result<()> {
    let instanced = name_index(pass, INSTANCED)?;
    let mut eye_register = 0;
    if from_mono {
        for record in subprograms(pass)? {
            let (_, container) = split(program_at(source, blob_index(record)?)?)?;
            if let Some(highest) = stereo::highest_varying(container)? {
                eye_register = eye_register.max(highest.saturating_add(1));
            }
        }
    }
    let has_stage = |stage: &str| -> Result<bool> { Ok(!stage_programs(pass, stage)?.is_empty()) };
    let stages = Interstage {
        eye_register,
        tessellated: has_stage("progDomain")? || has_stage("progHull")?,
        geometry: has_stage("progGeometry")?,
    };
    let mut names = Names::new(pass)?;
    let keyword = names.index(SINGLE_PASS)?;
    let mut done = HashMap::new();
    for stage in STAGES {
        let Some(stage) = pass.get_mut(stage) else {
            continue;
        };
        let programs = array_mut(stage.field_mut("m_SubPrograms")?)?;
        let mut added = Vec::new();
        for parsed in programs.iter() {
            if !from_mono && !keywords(parsed)?.any(|key| Some(key) == instanced) {
                continue;
            }
            let old = blob_index(parsed)?;
            let (new, forward, reverse) = match done.entry(old) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    let program = program_at(source, old)?;
                    let (program, forward) = if from_mono {
                        let (program, metadata) = convert_program(program, stages, true, grabbed)?;
                        (program, Some(metadata))
                    } else {
                        (program.clone(), None)
                    };
                    let (program, reverse) = convert_program_to_sp(program, grabbed)?;
                    let new = blob.store(program, None)?;
                    entry.insert((new, forward, reverse))
                }
            };
            let mut copy = parsed.clone();
            set_integer(copy.field_mut("m_BlobIndex")?, *new as i64)?;
            set_stereo_keyword(&mut copy, instanced, keyword)?;
            if let Some(edit) = forward {
                edit.apply(&mut copy, &mut names)?;
            }
            reverse.apply(&mut copy, &mut names)?;
            added.push(copy);
        }
        programs.append(&mut added);
    }
    names.write(pass)
}

#[derive(Default)]
pub(super) struct ReverseEdit {
    pub(super) arrays: Vec<i32>,
    pub(super) buffers: Vec<(i32, ConstantBufferInfo)>,
    /// Existing stereo globals may have been too short to hold the scale.
    pub(super) extended_globals: bool,
    version: i32,
}

pub(super) fn convert_program_to_sp(
    mut program: ShaderProgram,
    grabbed: &BTreeSet<String>,
) -> Result<(ShaderProgram, ReverseEdit)> {
    let globals = program
        .bindings
        .iter()
        .find(|binding| {
            binding.name == GLOBALS && matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_))
        })
        .map(|binding| unsigned(binding.register))
        .transpose()?;
    let shadow = program.has_keyword("SHADOWS_SCREEN");
    let mut edit = ReverseEdit {
        version: program.version,
        ..Default::default()
    };
    for binding in &mut program.bindings {
        if let ShaderBindingKind::Texture {
            dimension,
            multisampled,
            ..
        } = &mut binding.kind
            && *dimension == TEXTURE_2D_ARRAY
            && is_screen_texture(&binding.name, grabbed, shadow)
        {
            if *multisampled {
                return Err(Error::Unsupported(
                    "multisampled stereo screen texture".into(),
                ));
            }
            *dimension = TEXTURE_2D;
            edit.arrays.push(binding.register);
        }
    }
    let (prefix, container) = split(&program)?;
    let output = stereo::single_pass(
        container,
        &stereo::SinglePassInput {
            globals,
            screen_textures: edit
                .arrays
                .iter()
                .map(|slot| unsigned(*slot))
                .collect::<Result<_>>()?,
        },
    )?;
    let mut code = prefix.to_vec();
    let count = code
        .get_mut(2)
        .ok_or_else(|| Error::Malformed("short shader prefix".into()))?;
    *count = count
        .checked_add(
            u8::from(output.added_eye.is_some()) + u8::from(output.added_globals.is_some()),
        )
        .ok_or_else(|| Error::Malformed("constant buffer count".into()))?;
    code.extend(output.container);
    program.code = code;

    for (slot, buffer) in [
        (
            output.added_eye,
            ConstantBufferInfo {
                name: EYE_BUFFER.into(),
                size: 16,
                parameters: vec![eye_parameter()],
                structs: Vec::new(),
            },
        ),
        (
            output.added_globals,
            ConstantBufferInfo {
                name: GLOBALS.into(),
                size: (stereo::GLOBALS_ROWS * 16) as i32,
                parameters: vec![scale_parameter()],
                structs: Vec::new(),
            },
        ),
    ] {
        if let Some(slot) = slot {
            let slot = signed(slot)?;
            if program.bindings.iter().any(|binding| {
                matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_))
                    && (binding.register == slot || binding.name == buffer.name)
            }) {
                return Err(Error::Unsupported(
                    "conflicting stereo buffer binding".into(),
                ));
            }
            program.bindings.push(ShaderBinding {
                name: buffer.name.clone(),
                register: slot,
                kind: ShaderBindingKind::ConstantBuffer(0),
            });
            program.buffers.push(buffer.clone());
            edit.buffers.push((slot, buffer));
        }
    }
    if !edit.arrays.is_empty() && globals.is_some() {
        let globals = program
            .buffers
            .iter_mut()
            .find(|buffer| buffer.name == GLOBALS)
            .ok_or_else(|| Error::Malformed("missing stereo globals layout".into()))?;
        globals.size = globals.size.max((stereo::GLOBALS_ROWS * 16) as i32);
        if !globals
            .parameters
            .iter()
            .any(|parameter| parameter.name == SCALE_NAME)
        {
            globals.parameters.push(scale_parameter());
            edit.extended_globals = true;
        }
    }
    program.keywords.retain(|keyword| keyword != INSTANCED);
    program.keywords.push(SINGLE_PASS.into());
    program.keywords.sort_unstable();
    Ok((program, edit))
}

fn eye_parameter() -> ShaderParameter {
    ShaderParameter {
        name: EYE_NAME.into(),
        component: 1,
        rows: 1,
        columns: 1,
        is_matrix: 0,
        array_size: 0,
        offset: 0,
    }
}

pub(super) fn scale_parameter() -> ShaderParameter {
    ShaderParameter {
        name: SCALE_NAME.into(),
        component: 0,
        rows: 1,
        columns: 4,
        is_matrix: 0,
        array_size: 2,
        offset: 66 * 16,
    }
}

fn fields(items: Vec<(&str, Value)>) -> Value {
    Value::Struct(
        items
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    )
}

fn vector(parameter: &ShaderParameter, names: &mut Names) -> Result<Value> {
    Ok(fields(vec![
        ("m_NameIndex", Value::I32(names.index(&parameter.name)?)),
        ("m_Index", Value::I32(parameter.offset)),
        ("m_ArraySize", Value::I32(parameter.array_size)),
        ("m_Type", Value::I8(parameter.component as i8)),
        ("m_Dim", Value::I8(parameter.columns as i8)),
    ]))
}

impl ReverseEdit {
    fn apply(&self, parsed: &mut Value, names: &mut Names) -> Result<()> {
        for texture in array_mut(parsed.field_mut("m_TextureParams")?)? {
            let register = integer(texture, "m_Index")?;
            if self.arrays.iter().any(|slot| i64::from(*slot) == register) {
                set_integer(texture.field_mut("m_Dim")?, TEXTURE_2D.into())?;
            }
        }
        let buffers = array_mut(parsed.field_mut("m_ConstantBuffers")?)?;
        if self.extended_globals {
            let globals = names.index(GLOBALS)?;
            let buffer = buffers
                .iter_mut()
                .find(|buffer| integer(buffer, "m_NameIndex").ok() == Some(globals.into()))
                .ok_or_else(|| Error::Malformed("missing parsed stereo globals layout".into()))?;
            set_integer(
                buffer.field_mut("m_Size")?,
                i64::from(stereo::GLOBALS_ROWS * 16),
            )?;
            array_mut(buffer.field_mut("m_VectorParams")?)?
                .push(vector(&scale_parameter(), names)?);
        }
        for (_, buffer) in &self.buffers {
            let name = names.index(&buffer.name)?;
            let vectors = buffer
                .parameters
                .iter()
                .map(|param| vector(param, names))
                .collect::<Result<Vec<_>>>()?;
            let entry = if let Some(mut entry) = buffers.first().cloned() {
                set_integer(entry.field_mut("m_NameIndex")?, name.into())?;
                *entry.field_mut("m_MatrixParams")? = Value::Array(Vec::new());
                *entry.field_mut("m_VectorParams")? = Value::Array(vectors);
                if let Some(structs) = entry.get_mut("m_StructParams") {
                    *structs = Value::Array(Vec::new());
                }
                set_integer(entry.field_mut("m_Size")?, buffer.size.into())?;
                entry
            } else {
                let mut layout = vec![
                    ("m_NameIndex", Value::I32(name)),
                    ("m_MatrixParams", Value::Array(Vec::new())),
                    ("m_VectorParams", Value::Array(vectors)),
                ];
                if self.version >= 201_802_150 {
                    layout.push(("m_StructParams", Value::Array(Vec::new())));
                }
                layout.push(("m_Size", Value::I32(buffer.size)));
                fields(layout)
            };
            buffers.push(entry);
        }
        let bindings = array_mut(parsed.field_mut("m_ConstantBufferBindings")?)?;
        for (slot, buffer) in &self.buffers {
            let name = names.index(&buffer.name)?;
            let entry = if let Some(mut entry) = bindings.first().cloned() {
                set_integer(entry.field_mut("m_NameIndex")?, name.into())?;
                set_integer(entry.field_mut("m_Index")?, (*slot).into())?;
                entry
            } else {
                fields(vec![
                    ("m_NameIndex", Value::I32(name)),
                    ("m_Index", Value::I32(*slot)),
                ])
            };
            bindings.push(entry);
        }
        Ok(())
    }
}
