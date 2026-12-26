//! If every material using a shader is private and a texture property always
//! resolves to the same engine default, the shader can sample that default
//! through a single unit. Fail closed for dynamic, exported or ambiguous inputs.

use super::*;
use crate::bump::local_path;
use ir::{ExprKind, Module, SampleMode};

pub(super) const SHARED: &str =
    "fragment sampler budget exceeded; shared identical white defaults on private prefab materials";
pub(super) const EXCESS: &str =
    "fragment sampler budget exceeded; no proven default sharing can fit 16 units";
pub(super) const MAX: usize = 16;
const GAME_OBJECT: i32 = 1;
const TRANSFORM: i64 = 4;
const MATERIAL: i32 = 21;
const ANIMATION_CLIP: i32 = 74;
const ASSET_BUNDLE: i32 = 142;
const MONO_BEHAVIOUR: i32 = 114;
const MONO_SCRIPT: i32 = 115;

fn empty(value: &Value) -> bool {
    value.as_array().is_some_and(<[_]>::is_empty)
}

fn static_textures(clip: &Value) -> Option<()> {
    let bindings = clip.get("m_ClipBindingConstant")?;
    if !empty(clip.get("m_PPtrCurves")?) || !empty(bindings.get("pptrCurveMapping")?) {
        return None;
    }
    for item in bindings.get("genericBindings")?.as_array()? {
        let pointer = item.get("isPPtrCurve")?;
        if item.get("typeID")?.as_i64()? != TRANSFORM
            || (pointer.as_bool() != Some(false) && pointer.as_i64() != Some(0))
        {
            return None;
        }
    }
    Some(())
}

fn private_assets(bundle: &Value, roots: &BTreeSet<i64>) -> Option<()> {
    if !empty(bundle.get("m_Dependencies")?)
        || local_path(bundle.get("m_MainAsset")?.get("asset")?)? != 0
    {
        return None;
    }
    let exposed = bundle.get("m_Container")?.as_map()?;
    if exposed.is_empty() {
        return None;
    }
    for (_, entry) in exposed {
        if !roots.contains(&local_path(entry.get("asset")?)?) {
            return None;
        }
    }
    Some(())
}

fn null_slots(material: &Value) -> Option<BTreeSet<String>> {
    let mut seen = BTreeSet::new();
    let mut slots = BTreeSet::new();
    for (property, value) in material
        .get("m_SavedProperties")?
        .get("m_TexEnvs")?
        .as_map()?
    {
        let name = property.as_str()?;
        if !seen.insert(name) {
            return None;
        }
        if local_path(value.get("m_Texture")?) == Some(0) {
            slots.insert(name.to_owned());
        }
    }
    Some(slots)
}

/// One serialized file. Unknown asset exposure precludes all substitutions.
/// There is deliberately no chart input or per-game naming in this check.
pub(super) fn inspect(
    file: &SerializedFile,
    limits: &Limits,
) -> Option<BTreeMap<i64, BTreeSet<String>>> {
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
    let mut roots = BTreeSet::new();
    let mut archive = None;
    let mut shared: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    for obj in &file.objects {
        match file.object_type(obj).ok()?.class_id {
            MONO_BEHAVIOUR | MONO_SCRIPT => return None,
            GAME_OBJECT => {
                roots.insert(obj.path_id);
            }
            ASSET_BUNDLE => {
                if archive.is_some() {
                    return None;
                }
                archive = Some(file.read_object(obj, limits).ok()?);
            }
            ANIMATION_CLIP => static_textures(&file.read_object(obj, limits).ok()?)?,
            MATERIAL => {
                let material = file.read_object(obj, limits).ok()?;
                let Some(id) = local_path(material.get("m_Shader")?).filter(|id| *id != 0) else {
                    continue;
                };
                let slots = null_slots(&material)?;
                shared
                    .entry(id)
                    .and_modify(|prev| prev.retain(|n| slots.contains(n)))
                    .or_insert(slots);
            }
            _ => {}
        }
    }
    private_assets(archive.as_ref()?, &roots)?;
    Some(shared)
}

/// Only ordinary 2D white defaults. An explicitly assigned texture, even a
/// white-looking one, can be animated or carry different sampler state.
pub(super) fn eligible(form: &Value, unset: Option<&BTreeSet<String>>) -> Option<BTreeSet<String>> {
    let unset = unset?;
    let mut seen = BTreeSet::new();
    let mut white = BTreeSet::new();
    for prop in form.get("m_PropInfo")?.get("m_Props")?.as_array()? {
        let name = prop.get("m_Name")?.as_str()?;
        if !seen.insert(name) {
            return None;
        }
        if !unset.contains(name)
            || name.is_empty()
            || name == "_MainTex"
            || prop.get("m_Type")?.as_i64()? != 4
        {
            continue;
        }
        let texture = prop.get("m_DefTexture")?;
        // Only NoScaleOffset is allowed. In particular exclude per-renderer,
        // normal, main and non-modifiable texture properties.
        if prop.get("m_Flags")?.as_u64()? & !4 == 0
            && empty(prop.get("m_Attributes")?)
            && texture.get("m_TexDim")?.as_i64()? == 2
            && texture.get("m_DefaultName")?.as_str()? == "white"
        {
            white.insert(name.to_owned());
        }
    }
    Some(white)
}

pub(super) fn lower(
    vertex: &Module,
    fragment: &mut Module,
    white: &BTreeSet<String>,
    notes: &mut BTreeSet<&'static str>,
) {
    if fragment.textures.len() <= MAX {
        return;
    }
    let mut excluded = BTreeSet::new();
    for stmt in &mut fragment.body {
        stmt.walk_mut(&mut |expr| match &expr.kind {
            ExprKind::TextureSize { texture, .. } => {
                excluded.insert(*texture);
            }
            ExprKind::Sample(s)
                if matches!(
                    s.mode,
                    SampleMode::Fetch(_) | SampleMode::Compare(_) | SampleMode::CompareLevelZero(_)
                ) =>
            {
                excluded.insert(s.texture);
            }
            _ => {}
        });
    }
    let mut candidates = fragment
        .textures
        .iter()
        .enumerate()
        .filter(|(i, tex)| {
            !excluded.contains(i)
                && tex.shape == TextureShape::D2
                && !tex.shadow
                && white.contains(&tex.name)
                && !vertex.textures.iter().any(|v| v.name == tex.name)
        })
        .map(|(i, _)| i);
    let Some(keep) = candidates.next() else {
        notes.insert(EXCESS);
        return;
    };
    let need = fragment.textures.len() - MAX;
    let fold: BTreeSet<_> = candidates.rev().take(need).collect();
    if fold.len() != need {
        notes.insert(EXCESS);
        return;
    }
    // Reindex all references after removing redundant bindings. Preserve sample
    // mode, bias, coordinates, UV transforms and property uniforms verbatim.
    let mut index = 0;
    let names: Vec<_> = (0..fragment.textures.len())
        .map(|old| {
            if fold.contains(&old) {
                keep
            } else {
                index += 1;
                index - 1
            }
        })
        .collect();
    let update = |slot: &mut usize| {
        if let Some(found) = names.get(*slot) {
            *slot = *found;
        }
    };
    for stmt in &mut fragment.body {
        stmt.walk_mut(&mut |expr| match &mut expr.kind {
            ExprKind::Sample(s) => update(&mut s.texture),
            ExprKind::TextureSize { texture, .. } => update(texture),
            _ => {}
        });
    }
    for old in fold.into_iter().rev() {
        fragment.textures.remove(old);
    }
    notes.insert(SHARED);
}

#[cfg(test)]
mod tests {
    use super::*;
    use bundle_fairy_shader::sm5::Stage;
    use ir::{Expr, Sample, Statement, Texture, Type};

    fn literal(bits: u32) -> Expr {
        Expr {
            ty: Type {
                scalar: Scalar::Float,
                width: 1,
            },
            kind: ExprKind::Literal(vec![bits]),
        }
    }
    fn stage(count: usize) -> Module {
        let textures = (0..count)
            .map(|i| Texture {
                name: format!("tex{i}"),
                shape: TextureShape::D2,
                shadow: false,
            })
            .collect();
        let body = (0..count)
            .map(|texture| {
                Statement::Let(
                    0,
                    Expr {
                        ty: Type {
                            scalar: Scalar::Float,
                            width: 4,
                        },
                        kind: ExprKind::Sample(Box::new(Sample {
                            texture,
                            coordinates: literal(texture as u32),
                            mode: SampleMode::Bias(literal(2)),
                            offset: Some([1, 0, 0]),
                        })),
                    },
                )
            })
            .collect();
        Module {
            stage: Stage::Pixel,
            inputs: vec![],
            outputs: vec![],
            uniforms: vec![],
            blocks: vec![],
            textures,
            buffers: vec![],
            immediates: vec![],
            indexable: vec![],
            body,
            uses_clip_space: false,
            is_direct3d_position: false,
        }
    }
    fn names() -> BTreeSet<String> {
        [0, 2, 5, 17, 18]
            .into_iter()
            .map(|i| format!("tex{i}"))
            .collect()
    }
    #[test]
    fn budget_remaps_indices_but_preserves_coordinates_bias_and_offsets() {
        let mut f = stage(19);
        let mut expected = f.clone();
        let mut notes = BTreeSet::new();
        lower(&stage(0), &mut f, &names(), &mut notes);
        assert_eq!(notes, BTreeSet::from([SHARED]));
        assert_eq!(f.textures.len(), 16);
        for (i, (original, changed)) in expected.body.iter_mut().zip(&f.body).enumerate() {
            let new_index = match i {
                5 | 17 | 18 => 0,
                6..=16 => i - 1,
                _ => i,
            };
            original.walk_mut(&mut |e| {
                if let ExprKind::Sample(s) = &mut e.kind {
                    s.texture = new_index
                }
            });
            assert_eq!(original, changed);
        }
    }
    #[test]
    fn in_budget_shaders_and_insufficient_evidence_stay_intact() {
        for count in [16, 19] {
            let mut f = stage(count);
            let original = f.clone();
            let mut notes = BTreeSet::new();
            lower(&stage(0), &mut f, &BTreeSet::new(), &mut notes);
            assert_eq!(f, original);
            assert_eq!(notes.contains(EXCESS), count > 16);
        }
    }
    #[test]
    fn excludes_cube_shadow_vertex_and_size_queries() {
        let mut f = stage(19);
        if let Some(tex) = f.textures.get_mut(2) {
            tex.shape = TextureShape::Cube
        }
        if let Some(tex) = f.textures.get_mut(5) {
            tex.shadow = true
        }
        f.body.push(Statement::Let(
            0,
            Expr {
                ty: literal(0).ty,
                kind: ExprKind::TextureSize {
                    texture: 17,
                    level: Box::new(literal(0)),
                },
            },
        ));
        let original = f.clone();
        let mut notes = BTreeSet::new();
        lower(&stage(1), &mut f, &names(), &mut notes);
        assert_eq!(notes, BTreeSet::from([EXCESS]));
        assert_eq!(f, original);
    }
    fn pointer(file: i32, id: i64) -> Value {
        fields(vec![
            ("m_FileID", Value::I32(file)),
            ("m_PathID", Value::I64(id)),
        ])
    }
    #[test]
    fn rejects_exported_assets_and_dynamic_texture_bindings() {
        let exposed = |id| {
            fields(vec![
                ("m_MainAsset", fields(vec![("asset", pointer(0, 0))])),
                (
                    "m_Container",
                    Value::Map(vec![(
                        Value::String(b"exposed".to_vec()),
                        fields(vec![("asset", pointer(0, id))]),
                    )]),
                ),
                ("m_Dependencies", Value::Array(vec![])),
            ])
        };
        let roots = BTreeSet::from([33]);
        assert!(private_assets(&exposed(33), &roots).is_some());
        assert!(private_assets(&exposed(34), &roots).is_none());
        let binding = |file, id| {
            (
                Value::String(b"tex".to_vec()),
                fields(vec![("m_Texture", pointer(file, id))]),
            )
        };
        let material = |textures| {
            fields(vec![(
                "m_SavedProperties",
                fields(vec![("m_TexEnvs", Value::Map(textures))]),
            )])
        };
        assert_eq!(
            null_slots(&material(vec![binding(0, 0)])),
            Some(BTreeSet::from(["tex".to_string()]))
        );
        for slot in [binding(1, 0), binding(1, 5), binding(0, 8)] {
            assert_eq!(null_slots(&material(vec![slot])), Some(BTreeSet::new()));
        }
        assert_eq!(
            null_slots(&material(vec![binding(0, 0), binding(0, 0)])),
            None
        );
        let clip = |animated| {
            fields(vec![
                ("m_PPtrCurves", Value::Array(vec![])),
                (
                    "m_ClipBindingConstant",
                    fields(vec![
                        ("pptrCurveMapping", Value::Array(vec![])),
                        (
                            "genericBindings",
                            Value::Array(vec![fields(vec![
                                ("typeID", Value::I32(4)),
                                ("isPPtrCurve", Value::Bool(animated)),
                            ])]),
                        ),
                    ]),
                ),
            ])
        };
        assert!(static_textures(&clip(false)).is_some());
        assert!(static_textures(&clip(true)).is_none());
    }
    #[test]
    fn only_matching_white_defaults_on_plain_properties() {
        let prop = |name: &str, default: &str, flags: u32| {
            fields(vec![
                ("m_Name", Value::String(name.into())),
                ("m_Type", Value::I32(4)),
                ("m_Flags", Value::U32(flags)),
                ("m_Attributes", Value::Array(vec![])),
                (
                    "m_DefTexture",
                    fields(vec![
                        ("m_TexDim", Value::I32(2)),
                        ("m_DefaultName", Value::String(default.into())),
                    ]),
                ),
            ])
        };
        let props = vec![
            prop("tex0", "white", 0),
            prop("tex2", "black", 0),
            prop("tex5", "bump", 0),
            prop("tex17", "white", 2),
            prop("tex18", "white", 4),
        ];
        let form = fields(vec![(
            "m_PropInfo",
            fields(vec![("m_Props", Value::Array(props))]),
        )]);
        assert_eq!(
            eligible(&form, Some(&names())),
            Some(BTreeSet::from(["tex0".to_owned(), "tex18".to_owned()]))
        );
    }
}
