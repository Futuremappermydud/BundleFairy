//! If every material using a shader is private and a texture property always
//! resolves to the same engine default, the shader can sample that default
//! through a single unit. Fail closed for dynamic, exported or ambiguous inputs.

use super::*;
use crate::bump::local_path;
use ir::{ExprKind, Module, SampleMode};

pub(super) const SHARED: &str = "fragment sampler budget exceeded; shared identical texture defaults on private prefab materials";
pub(super) const EXCESS: &str =
    "fragment sampler budget exceeded; no proven default sharing can fit 16 units";
pub(super) const MAX: usize = 16;
const GAME_OBJECT: i32 = 1;
const TRANSFORM: i64 = 4;
const MATERIAL: i32 = 21;
const MESH: i32 = 43;

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum DefaultTexture {
    White,
    Black,
    Gray,
    Bump,
}

pub(super) type Defaults = BTreeMap<String, (DefaultTexture, u64)>;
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
pub(super) fn inspect(file: &SerializedFile, limits: &Limits) -> Option<BTreeMap<i64, Defaults>> {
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
    let mut owners = BTreeMap::new();
    let mut ids = BTreeMap::new();
    let mut aliases = BTreeMap::<i64, BTreeSet<String>>::new();
    let mut dependencies = BTreeSet::new();
    let mut fallback = BTreeSet::new();
    let mut properties = BTreeMap::new();
    let mut shared: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    for obj in &file.objects {
        match file.object_type(obj).ok()?.class_id {
            MONO_BEHAVIOUR | MONO_SCRIPT => return None,
            SHADER_CLASS => {
                let shader = file.read_object(obj, limits).ok()?;
                let form = shader.get("m_ParsedForm")?;
                let name = form.get("m_Name")?.as_str()?;
                if name.is_empty()
                    || ids.insert(name.to_owned(), obj.path_id).is_some()
                    || !empty(form.get("m_Dependencies")?)
                {
                    return None;
                }
                fallback.insert(form.get("m_FallbackName")?.as_str()?.to_owned());
                for reference in shader.get("m_Dependencies")?.as_array()? {
                    if let Some(target) = local_path(reference) {
                        dependencies.insert((obj.path_id, target));
                    }
                }
                for pass in passes(form).ok()? {
                    let path = pass.get("m_UseName")?.as_str()?;
                    if !path.is_empty() {
                        let (provider, _) = path.rsplit_once('/')?;
                        aliases
                            .entry(obj.path_id)
                            .or_default()
                            .insert(provider.into());
                    }
                }
                properties.insert(obj.path_id, eligible(form)?);
            }
            GAME_OBJECT | MESH => {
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
                roots.insert(obj.path_id);
                owners.insert(obj.path_id, id);
                let slots = null_slots(&material)?;
                shared
                    .entry(id)
                    .and_modify(|prev| prev.retain(|n| slots.contains(n)))
                    .or_insert(slots);
            }
            _ => {}
        }
    }
    let archive = archive.as_ref()?;
    private_assets(archive, &roots)?;
    // Exporting a material invalidates every slot of its shader. An unrelated
    // exported mesh or material cannot override a private shader's textures.
    for (_, entry) in archive.get("m_Container")?.as_map()? {
        let id = local_path(entry.get("asset")?)?;
        if let Some(owner) = owners.get(&id) {
            shared.get_mut(owner)?.clear();
        }
    }
    let mut safe = BTreeMap::new();
    for (id, slots) in shared {
        let mut defaults = properties.get(&id)?.clone();
        defaults.retain(|key, _| slots.contains(key));
        safe.insert(id, defaults);
    }
    // Only resolve direct UsePass edges. Unresolved, nested or fallback
    // consumers must never allow a new substitution on the provider.
    let mut blocked: BTreeSet<_> = fallback
        .iter()
        .filter_map(|name| ids.get(name).copied())
        .collect();
    let providers: BTreeSet<_> = aliases
        .values()
        .flatten()
        .filter_map(|name| ids.get(name).copied())
        .collect();
    for (owner, names) in aliases {
        for name in names {
            let provider = *ids.get(&name)?;
            if providers.contains(&owner)
                || blocked.contains(&owner)
                || !dependencies.contains(&(owner, provider))
            {
                blocked.insert(provider);
                continue;
            }
            let mut common = safe.get(&owner).cloned().unwrap_or_default();
            intersect(&mut common, properties.get(&provider)?);
            safe.entry(provider)
                .and_modify(|prior| intersect(prior, &common))
                .or_insert(common);
        }
    }
    safe.retain(|id, _| !blocked.contains(id));
    Some(safe)
}

fn intersect(slots: &mut Defaults, other: &Defaults) {
    slots.retain(|name, kind| other.get(name) == Some(kind));
}

fn eligible(form: &Value) -> Option<Defaults> {
    let mut seen = BTreeMap::new();
    let mut defaults = Defaults::new();
    for prop in form.get("m_PropInfo")?.get("m_Props")?.as_array()? {
        let name = prop.get("m_Name")?.as_str()?;
        let texture = prop.get("m_Type")?.as_i64()? == 4;
        if let Some(previous) = seen.insert(name, texture)
            && (previous || texture)
        {
            return None;
        }
        if !texture || name.is_empty() || name == "_MainTex" {
            continue;
        }
        let texture = prop.get("m_DefTexture")?;
        let flags = prop.get("m_Flags")?.as_u64()?;
        if !empty(prop.get("m_Attributes")?) || texture.get("m_TexDim")?.as_i64()? != 2 {
            continue;
        }
        // Keep NoScaleOffset groups separate. Normals require both the Normal flag
        // and a bump default. Never substitute a normal for a color sampler.
        let kind = match (texture.get("m_DefaultName")?.as_str()?, flags & !4) {
            ("white", 0) => DefaultTexture::White,
            ("black", 0) => DefaultTexture::Black,
            ("gray", 0) => DefaultTexture::Gray,
            ("bump", 8) => DefaultTexture::Bump,
            _ => continue,
        };
        defaults.insert(name.to_owned(), (kind, flags));
    }
    Some(defaults)
}

pub(super) fn lower(
    vertex: &Module,
    fragment: &mut Module,
    defaults: &Defaults,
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
    let mut first = BTreeMap::new();
    let mut fold = BTreeMap::new();
    for (index, tex) in fragment.textures.iter().enumerate() {
        if excluded.contains(&index)
            || tex.shape != TextureShape::D2
            || tex.shadow
            || vertex.textures.iter().any(|v| v.name == tex.name)
        {
            continue;
        }
        if let Some(kind) = defaults.get(&tex.name) {
            let keep = *first.entry(kind).or_insert(index);
            if keep != index {
                fold.insert(index, keep);
            }
        }
    }
    let need = fragment.textures.len() - MAX;
    if fold.len() < need {
        notes.insert(EXCESS);
        return;
    }
    while fold.len() > need {
        fold.pop_first();
    }
    // Keep the first binding of each class, accounting for earlier removals.
    let mut names = Vec::new();
    let mut next = 0;
    for old in 0..fragment.textures.len() {
        if let Some(&keep) = fold.get(&old) {
            let Some(&slot) = names.get(keep) else { return };
            names.push(slot);
        } else {
            names.push(next);
            next += 1;
        }
    }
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
    for old in fold.into_keys().rev() {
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
            layout: Default::default(),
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
            preserve_sine_hashes: false,
        }
    }
    fn names() -> Defaults {
        [0, 2, 5, 17, 18]
            .into_iter()
            .map(|i| (format!("tex{i}"), (DefaultTexture::White, 0)))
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
    fn independent_classes_use_compacted_indices_and_require_common_defaults() {
        let mut slots = Defaults::from([
            ("tex0".into(), (DefaultTexture::White, 0)),
            ("tex1".into(), (DefaultTexture::White, 0)),
            ("tex2".into(), (DefaultTexture::Bump, 8)),
            ("tex3".into(), (DefaultTexture::Bump, 8)),
        ]);
        let mut shader = stage(18);
        let mut notes = BTreeSet::new();
        lower(&stage(0), &mut shader, &slots, &mut notes);
        assert_eq!(shader.textures.len(), 16);
        assert_eq!(shader.textures[1].name, "tex2");
        let mut indices = Vec::new();
        for stmt in &mut shader.body {
            stmt.walk_mut(&mut |expr| {
                if let ExprKind::Sample(s) = &expr.kind {
                    indices.push(s.texture);
                }
            });
        }
        assert_eq!(&indices[..5], &[0, 0, 1, 1, 2]);
        let mut other = slots.clone();
        other.remove("tex0");
        other.insert("tex1".into(), (DefaultTexture::Black, 0));
        other.insert("tex2".into(), (DefaultTexture::Bump, 12));
        intersect(&mut slots, &other);
        assert_eq!(slots.len(), 1);
        assert!(slots.contains_key("tex3"));
        let mut blocked = stage(18);
        lower(&stage(0), &mut blocked, &slots, &mut notes);
        assert_eq!(blocked, stage(18));
    }

    #[test]
    fn in_budget_shaders_and_insufficient_evidence_stay_intact() {
        for count in [16, 19] {
            let mut f = stage(count);
            let original = f.clone();
            let mut notes = BTreeSet::new();
            lower(&stage(0), &mut f, &Defaults::new(), &mut notes);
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
    fn group_only_matching_defaults_on_plain_properties() {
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
            eligible(&form),
            Some(Defaults::from([
                ("tex0".into(), (DefaultTexture::White, 0)),
                ("tex2".into(), (DefaultTexture::Black, 0)),
                ("tex18".into(), (DefaultTexture::White, 4))
            ]))
        );
    }
}
