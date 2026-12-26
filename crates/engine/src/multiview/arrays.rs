//! Retry only unresolved fragment budgets. All users of a shader must
//! agree on the source textures. Keep the original properties and UV
//! uniforms for variants that already fit, and bind an additional array
//! on every owning material. A failed retry discards the entire edit.
use super::*;
use crate::{array_asset, bump::local_path, data};
use bundle_fairy_unity::Bundle;

const MAX_LAYERS: usize = 256; // GLES 3.0 minimum
type Groups = BTreeMap<String, Vec<String>>;

#[derive(Default)]
pub(super) struct Need {
    pub save: usize,
    common: BTreeSet<String>,
}

impl Need {
    pub fn record(&mut self, fragment: &ir::Module) {
        let mut names: BTreeSet<_> = fragment
            .textures
            .iter()
            .filter(|t| t.shape == TextureShape::D2 && !t.shadow)
            .map(|t| t.name.clone())
            .collect();
        if self.save != 0 {
            names.retain(|name| self.common.contains(name));
        }
        self.common = names;
        self.save = self
            .save
            .max(fragment.textures.len().saturating_sub(samplers::MAX));
    }
}

fn static_animation(clip: &Value) -> Option<()> {
    // Numeric curves (including animated material floats) can't rebind
    // objects. Any object-reference animation disqualifies the whole file.
    let fields = clip.get("m_ClipBindingConstant")?;
    if !clip.get("m_PPtrCurves")?.as_array()?.is_empty()
        || !fields.get("pptrCurveMapping")?.as_array()?.is_empty()
    {
        return None;
    }
    for binding in fields.get("genericBindings")?.as_array()? {
        let flag = binding.get("isPPtrCurve")?;
        if flag.as_bool() != Some(false) && flag.as_i64() != Some(0) {
            return None;
        }
    }
    Some(())
}

struct Owners {
    archive: i64,
    bundle: Value,
    materials: BTreeMap<i64, Value>,
}

fn owners(file: &SerializedFile, shader: i64, limits: &Limits) -> Option<Owners> {
    if !file.script_types.is_empty()
        || file.externals.iter().any(|e| {
            !matches!(
                e.path.as_str(),
                "Library/unity default resources" | "Resources/unity_builtin_extra"
            )
        })
    {
        return None;
    }
    let mut materials = BTreeMap::new();
    let mut archive = None;
    for object in &file.objects {
        let read = || file.read_object(object, limits).ok();
        match file.object_type(object).ok()?.class_id {
            114 | 115 => return None, // script or behaviour
            74 => static_animation(&read()?)?,
            142 if archive.is_none() => archive = Some((object.path_id, read()?)),
            142 => return None,
            21 => {
                let material = read()?;
                if local_path(material.get("m_Shader")?) == Some(shader) {
                    materials.insert(object.path_id, material);
                }
            }
            _ => {}
        }
    }
    let (archive, bundle) = archive?;
    let table: BTreeSet<_> = bundle
        .get("m_PreloadTable")?
        .as_array()?
        .iter()
        .filter_map(local_path)
        .collect();
    if materials.is_empty()
        || !materials.keys().all(|id| table.contains(id))
        || !bundle.get("m_Dependencies")?.as_array()?.is_empty()
        || local_path(bundle.get("m_MainAsset")?.get("asset")?)? != 0
    {
        return None;
    }
    for (_, entry) in bundle.get("m_Container")?.as_map()? {
        let id = local_path(entry.get("asset")?)?;
        if id == shader || materials.contains_key(&id) {
            return None;
        }
    }
    Some(Owners {
        archive,
        bundle,
        materials,
    })
}

fn slots(material: &Value) -> Option<BTreeMap<String, i64>> {
    let mut slots = BTreeMap::new();
    for (key, entry) in material
        .get("m_SavedProperties")?
        .get("m_TexEnvs")?
        .as_map()?
    {
        let name = key.as_str()?;
        let id = local_path(entry.get("m_Texture")?).unwrap_or(0);
        if slots.insert(name.to_owned(), id).is_some() {
            return None;
        }
    }
    Some(slots)
}

fn eligible(prop: &Value) -> Option<&str> {
    let name = prop.get("m_Name")?.as_str()?;
    (name != "_MainTex"
        && !name.is_empty()
        && prop.get("m_Type")?.as_i64()? == 4
        && prop.get("m_Flags")?.as_u64()? & !5 == 0
        && prop.get("m_DefTexture")?.get("m_TexDim")?.as_i64()? == 2
        && prop.get("m_Attributes")?.as_array()?.is_empty())
    .then_some(name)
}

fn matches(a: &Value, b: &Value) -> bool {
    [
        "m_Width",
        "m_Height",
        "m_MipCount",
        "m_ColorSpace",
        "m_TextureSettings",
    ]
    .iter()
    .all(|field| a.get(field).is_some_and(|v| Some(v) == b.get(field)))
}

fn plan(
    file: &SerializedFile,
    props: &[Value],
    textures: &BTreeMap<String, i64>,
    need: &Need,
    limits: &Limits,
) -> Option<Groups> {
    let mut candidates: Vec<(Value, Vec<String>)> = Vec::new();
    let mut seen = BTreeSet::new();
    for prop in props {
        if !seen.insert(prop.get("m_Name")?.as_str()?) {
            return None;
        }
        let Some(name) = eligible(prop).filter(|n| need.common.contains(*n)) else {
            continue;
        };
        let Some(&id) = textures.get(name).filter(|id| **id != 0) else {
            continue;
        };
        let obj = file.object(id)?;
        if file.object_type(obj).ok()?.class_id != 28 {
            continue;
        }
        let tex = file.read_object(obj, limits).ok()?;
        if !matches!(
            tex.get("m_TextureFormat")?.as_i64()?,
            3 | 4 | 10 | 12 | 25 | 28 | 29
        ) || tex
            .get("m_StreamingMipmaps")
            .is_some_and(|v| v.as_bool() == Some(true) || v.as_i64() == Some(1))
        {
            continue;
        }
        if let Some((_, names)) = candidates
            .iter_mut()
            .find(|(template, _)| matches(template, &tex))
        {
            names.push(name.to_owned());
        } else {
            candidates.push((tex, vec![name.to_owned()]));
        }
    }
    // Pack just enough common layers to fit the worst variant.
    candidates.sort_by_key(|(_, names)| std::cmp::Reverse(names.len()));
    let mut groups = Groups::new();
    let mut left = need.save;
    for (_, mut names) in candidates {
        if left == 0 {
            break;
        }
        names.truncate(MAX_LAYERS.min(left + 1));
        if names.len() < 2 {
            continue;
        }
        let name = format!("_BundleFairyLayers{}", groups.len());
        if seen.contains(name.as_str()) || textures.contains_key(&name) {
            return None;
        }
        left -= names.len() - 1;
        groups.insert(name, names);
    }
    (left == 0 && !groups.is_empty()).then_some(groups)
}

fn bind(material: &mut Value, name: &str, source: &str, id: i64) -> Option<()> {
    let Value::Map(slots) = material
        .get_mut("m_SavedProperties")?
        .get_mut("m_TexEnvs")?
    else {
        return None;
    };
    let mut slot = slots
        .iter()
        .find(|(k, _)| k.as_str() == Some(source))?
        .1
        .clone();
    set_integer(slot.get_mut("m_Texture")?.get_mut("m_PathID")?, id).ok()?;
    slots.push((Value::String(name.into()), slot));
    Some(())
}

fn property(props: &mut Vec<Value>, name: &str, source: &str) -> Option<()> {
    let mut prop = props.iter().find(|p| eligible(p) == Some(source))?.clone();
    *prop.get_mut("m_Name")? = Value::String(name.into());
    *prop.get_mut("m_Description")? = Value::String(name.into());
    set_integer(prop.get_mut("m_Flags")?, 5).ok()?; // hidden, no scale/offset
    let tex = prop.get_mut("m_DefTexture")?;
    set_integer(tex.get_mut("m_TexDim")?, 5).ok()?;
    *tex.get_mut("m_DefaultName")? = Value::String(Vec::new());
    props.push(prop);
    Some(())
}

pub(super) fn pack<'a>(
    bundle: &Bundle,
    file: &SerializedFile<'a>,
    shader_id: i64,
    need: &Need,
    limits: &Limits,
) -> Option<(SerializedFile<'a>, Groups, Value)> {
    let mut owners = owners(file, shader_id, limits)?;
    let mut all = owners.materials.values();
    let mut textures = slots(all.next()?)?;
    for material in all {
        let other = slots(material)?;
        textures.retain(|name, id| other.get(name) == Some(id));
    }
    let mut shader = file.read_object(file.object(shader_id)?, limits).ok()?;
    let Value::Array(props) = shader
        .get_mut("m_ParsedForm")?
        .get_mut("m_PropInfo")?
        .get_mut("m_Props")?
    else {
        return None;
    };
    let groups = plan(file, props, &textures, need, limits)?;
    let mut output = file.clone();
    let mut id = file.objects.iter().map(|o| o.path_id).max()?.max(0);
    let mut allocated = 0_u64;
    for (name, names) in &groups {
        id = id.checked_add(1)?;
        let mut template = None;
        let mut rgba = Vec::new();
        for layer in names {
            let texture = file
                .read_object(file.object(*textures.get(layer)?)?, limits)
                .ok()?;
            let bytes = data::layers::decode(bundle, &texture, limits)?;
            if template.is_none() {
                let total = bytes.len().checked_mul(names.len())?;
                allocated = allocated.checked_add(total as u64)?;
                limits.check_unpacked(allocated).ok()?;
                rgba.try_reserve_exact(total).ok()?;
                template = Some(texture);
            }
            rgba.extend_from_slice(&bytes);
        }
        array_asset::create(
            &mut output,
            id,
            name,
            template.as_ref()?,
            u32::try_from(names.len()).ok()?,
            rgba,
        )
        .ok()?;
        property(props, name, names.first()?)?;
        let mut targets = BTreeMap::new();
        for (&material_id, material) in &mut owners.materials {
            if slots(material)?.contains_key(name) {
                return None;
            }
            bind(material, name, names.first()?, id)?;
            targets.insert(material_id, id);
        }
        point_mesh::add_preloads(&mut owners.bundle, &targets).ok()?;
    }
    for (id, material) in owners.materials {
        output.replace_object(id, &material).ok()?;
    }
    output.replace_object(owners.archive, &owners.bundle).ok()?;
    Some((output, groups, shader))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_static_bindings_survive_animation_checks() {
        let clip = |pointer| {
            fields(vec![
                ("m_PPtrCurves", Value::Array(vec![])),
                (
                    "m_ClipBindingConstant",
                    fields(vec![
                        ("pptrCurveMapping", Value::Array(vec![])),
                        (
                            "genericBindings",
                            Value::Array(vec![fields(vec![
                                ("typeID", Value::I32(23)),
                                ("isPPtrCurve", pointer),
                            ])]),
                        ),
                    ]),
                ),
            ])
        };
        assert!(static_animation(&clip(Value::U8(0))).is_some());
        assert!(static_animation(&clip(Value::Bool(true))).is_none());
        let mut mapped = clip(Value::Bool(false));
        *mapped
            .get_mut("m_ClipBindingConstant")
            .unwrap()
            .get_mut("pptrCurveMapping")
            .unwrap() = Value::Array(vec![Value::I32(12)]);
        assert!(static_animation(&mapped).is_none());
    }

    #[test]
    fn compatibility_includes_color_space_mips_and_sampler_state() {
        let template = fields(vec![
            ("m_Width", Value::I32(8)),
            ("m_Height", Value::I32(8)),
            ("m_MipCount", Value::I32(4)),
            ("m_ColorSpace", Value::I32(1)),
            (
                "m_TextureSettings",
                fields(vec![("m_FilterMode", Value::I32(1))]),
            ),
        ]);
        assert!(matches(&template, &template));
        for field in ["m_Width", "m_Height", "m_MipCount", "m_ColorSpace"] {
            let mut other = template.clone();
            *other.get_mut(field).unwrap() = Value::I32(0);
            assert!(!matches(&template, &other));
        }
        let mut other = template.clone();
        *other
            .get_mut("m_TextureSettings")
            .unwrap()
            .get_mut("m_FilterMode")
            .unwrap() = Value::I32(0);
        assert!(!matches(&template, &other));
    }

    #[test]
    fn added_binding_preserves_original_uv_and_source_pointer() {
        let ptr = fields(vec![
            ("m_FileID", Value::I32(0)),
            ("m_PathID", Value::I64(5)),
        ]);
        let slot = fields(vec![("m_Texture", ptr), ("m_Scale", Value::F32(2.0))]);
        let env = Value::Map(vec![(Value::String("_Texture".into()), slot.clone())]);
        let mut mat = fields(vec![(
            "m_SavedProperties",
            fields(vec![("m_TexEnvs", env)]),
        )]);
        bind(&mut mat, "_Layers", "_Texture", 80).unwrap();
        assert_eq!(
            slots(&mat).unwrap(),
            BTreeMap::from([("_Texture".into(), 5), ("_Layers".into(), 80)])
        );
        let env = mat
            .get("m_SavedProperties")
            .unwrap()
            .get("m_TexEnvs")
            .unwrap();
        assert_eq!(env.get("_Texture"), Some(&slot));
        assert_eq!(
            env.get("_Layers").unwrap().get("m_Scale"),
            slot.get("m_Scale")
        );
    }

    #[test]
    fn shader_keeps_existing_slots_and_rejects_dynamic_properties() {
        let prop = fields(vec![
            ("m_Name", Value::String("_Texture".into())),
            ("m_Description", Value::String("Original".into())),
            ("m_Flags", Value::I32(0)),
            ("m_Type", Value::I32(4)),
            ("m_Attributes", Value::Array(vec![])),
            (
                "m_DefTexture",
                fields(vec![
                    ("m_TexDim", Value::I32(2)),
                    ("m_DefaultName", Value::String("white".into())),
                ]),
            ),
        ]);
        let mut props = vec![prop.clone()];
        property(&mut props, "_Layers", "_Texture").unwrap();
        assert_eq!(props[0], prop);
        assert_eq!(
            props[1].get("m_DefTexture").unwrap().get("m_TexDim"),
            Some(&Value::I32(5))
        );
        assert_eq!(eligible(&props[1]), None);
        for flag in [2, 64, 128] {
            *props[0].get_mut("m_Flags").unwrap() = Value::I32(flag);
            assert_eq!(eligible(&props[0]), None);
        }
    }
}
