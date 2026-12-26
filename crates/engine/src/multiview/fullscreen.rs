//! Conservative evidence for a standalone fullscreen material that has
//! no author-supplied stereo variant. Ordinary surface textures stay 2D.
use super::*;
use crate::bump::local_path;

pub(super) const SOURCE: &str = "_MainTex";

fn unbound(mat: &Value) -> Option<bool> {
    let [(key, slot)] = mat.get("m_SavedProperties")?.get("m_TexEnvs")?.as_map()? else {
        return Some(false);
    };
    let pair = |name: &str, value| {
        ["x", "y"].iter().all(|k| {
            slot.get(name)
                .and_then(|v| v.get(k))
                .and_then(Value::as_f64)
                == Some(value)
        })
    };
    Some(
        key.as_str()? == SOURCE
            && local_path(slot.get("m_Texture")?)? == 0
            && pair("m_Scale", 1.)
            && pair("m_Offset", 0.),
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Replace,
    AlphaOne,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) struct Dependency {
    file: i64,
    path: i64,
}

impl Dependency {
    fn read(value: &Value) -> Option<Self> {
        Some(Self {
            file: value.get("m_FileID")?.as_i64()?,
            path: value.get("m_PathID")?.as_i64()?,
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Export {
    material: i64,
    fallback: Option<Dependency>,
}

// Unity serializes the preload set in either order. Only the two local
// objects may participate, plus at most one external fallback reference.
fn pair(range: &[Value], material: i64) -> Option<(i64, Export)> {
    if material == 0 || !(2..=3).contains(&range.len()) {
        return None;
    }
    let mut shader = None;
    let mut found = false;
    let mut fallback = None;
    for value in range {
        let dep = Dependency::read(value)?;
        match dep.file {
            0 if dep.path == material && !found => found = true,
            0 if dep.path != 0 && dep.path != material && shader.is_none() => {
                shader = Some(dep.path)
            }
            n if n > 0 && dep.path != 0 && fallback.is_none() => fallback = Some(dep),
            _ => return None,
        }
    }
    found.then_some((shader?, Export { material, fallback }))
}

fn exports(bundle: &Value) -> Option<BTreeMap<i64, Vec<Export>>> {
    if !bundle.get("m_Dependencies")?.as_array()?.is_empty()
        || local_path(bundle.get("m_MainAsset")?.get("asset")?)? != 0
    {
        return None;
    }
    let table = bundle.get("m_PreloadTable")?.as_array()?;
    let mut uses = BTreeMap::new();
    for id in table.iter().filter_map(local_path) {
        *uses.entry(id).or_insert(0usize) += 1;
    }
    let mut ranges = Vec::new();
    for (_, v) in bundle.get("m_Container")?.as_map()? {
        let i = usize::try_from(v.get("preloadIndex")?.as_i64()?).ok()?;
        let n = usize::try_from(v.get("preloadSize")?.as_i64()?).ok()?;
        let end = i.checked_add(n)?;
        table.get(i..end)?;
        ranges.push((i, end, local_path(v.get("asset")?)?));
    }
    ranges.sort_unstable();
    let mut result = BTreeMap::new();
    let mut limit = 0;
    let mut ranges = ranges.into_iter().peekable();
    while let Some((i, end, asset)) = ranges.next() {
        // Other exported sub-assets may legitimately share preload ranges.
        // Only reject candidates whose own range is shared.
        let overlaps = i < limit || ranges.peek().is_some_and(|(start, _, _)| *start < end);
        limit = limit.max(end);
        if overlaps {
            continue;
        }
        if let Some((shader, export)) = pair(table.get(i..end)?, asset)
            && uses.get(&asset) == Some(&1)
        {
            result.entry(shader).or_insert_with(Vec::new).push(export);
        }
    }
    // Several standalone materials may use the same shader. Every reference
    // must be accounted for by a disjoint export with the same fallback.
    result.retain(|id, group| {
        uses.get(id) == Some(&group.len())
            && group
                .first()
                .is_some_and(|first| group.iter().all(|e| e.fallback == first.fallback))
    });
    Some(result)
}

pub(super) fn inspect(
    file: &SerializedFile,
    limits: &Limits,
) -> Option<BTreeMap<i64, Option<Dependency>>> {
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
    let mut exposed = None;
    let mut owners = BTreeMap::new();
    for obj in &file.objects {
        match file.object_type(obj).ok()?.class_id {
            114 | 115 => return None,
            142 if exposed.is_none() => {
                exposed = Some(exports(&file.read_object(obj, limits).ok()?)?)
            }
            142 => return None,
            21 => {
                let mat = file.read_object(obj, limits).ok()?;
                if let Some(id) = local_path(mat.get("m_Shader")?).filter(|id| *id != 0) {
                    owners
                        .entry(id)
                        .or_insert_with(BTreeMap::new)
                        .insert(obj.path_id, unbound(&mat) == Some(true));
                }
            }
            _ => {}
        }
    }
    Some(
        exposed?
            .into_iter()
            .filter_map(|(id, group)| {
                let materials = owners.get(&id)?;
                if materials.len() != group.len()
                    || !group
                        .iter()
                        .all(|e| materials.get(&e.material) == Some(&true))
                {
                    return None;
                }
                let export = group.first()?;
                if let Some(dep) = export.fallback {
                    let index = usize::try_from(dep.file).ok()?.checked_sub(1)?;
                    let ext = file.externals.get(index)?;
                    if ext.path != "Resources/unity_builtin_extra"
                        || ext.kind != 0
                        || !ext.asset_path.is_empty()
                    {
                        return None;
                    }
                }
                Some((id, export.fallback))
            })
            .collect(),
    )
}

fn literal(s: &Value, field: &str, expected: f64) -> bool {
    s.get(field).is_some_and(|v| {
        matches!(
            v.get("name").and_then(Value::as_str),
            Some("" | "<noninit>")
        ) && v.get("val").and_then(Value::as_f64) == Some(expected)
    })
}

// A dependency must identify the very same built-in reference in the
// export and in the shader. A shader with other declared dependencies
// or immutable textures cannot establish that it is the sole fallback.
fn fallback(shader: &Value, form: &Value, expected: Dependency) -> Option<()> {
    let [dep] = shader.get("m_Dependencies")?.as_array()? else {
        return None;
    };
    let name = form.get("m_FallbackName")?.as_str()?.trim();
    (Dependency::read(dep)? == expected
        && !name.is_empty()
        && !name.eq_ignore_ascii_case("off")
        && form.get("m_Dependencies")?.as_array()?.is_empty()
        && shader.get("m_NonModifiableTextures")?.as_map()?.is_empty())
    .then_some(())
}

fn state(s: &Value, mode: Mode) -> bool {
    let (z_test, src, dst) = match mode {
        Mode::Replace => (8., 1., 0.),
        Mode::AlphaOne => (4., 5., 10.),
    };
    s.get("lighting").and_then(Value::as_bool) == Some(false)
        && literal(s, "zTest", z_test)
        && literal(s, "zWrite", 0.)
        && literal(s, "culling", 0.)
        && s.get("rtBlend0").is_some_and(|v| {
            [
                ("srcBlend", src),
                ("destBlend", dst),
                ("srcBlendAlpha", src),
                ("destBlendAlpha", dst),
                ("blendOp", 0.),
                ("blendOpAlpha", 0.),
                ("colMask", 15.),
            ]
            .iter()
            .all(|&(field, val)| literal(v, field, val))
        })
        && (mode == Mode::Replace
            || (s.get("rtSeparateBlend").and_then(Value::as_bool) == Some(false)
                && literal(s, "alphaToMask", 0.)
                && literal(s, "offsetFactor", 0.)
                && literal(s, "offsetUnits", 0.)
                && ["stencilOp", "stencilOpFront", "stencilOpBack"]
                    .iter()
                    .all(|key| {
                        s.get(key).is_some_and(|op| {
                            literal(op, "comp", 8.)
                                && ["pass", "fail", "zFail"].iter().all(|k| literal(op, k, 0.))
                        })
                    })))
}

pub(super) fn eligible(shader: &Value, dep: Option<Dependency>) -> Option<Mode> {
    let form = shader.get("m_ParsedForm")?;
    if let Some(dep) = dep {
        fallback(shader, form, dep)?;
    }
    let mut props = form
        .get("m_PropInfo")?
        .get("m_Props")?
        .as_array()?
        .iter()
        .filter(|p| p.get("m_Type").and_then(Value::as_i64) == Some(4));
    let main = props.next()?;
    if props.next().is_some()
        || main.get("m_Name")?.as_str()? != SOURCE
        || main.get("m_DefTexture")?.get("m_TexDim")?.as_i64()? != 2
    {
        return None;
    }
    let all = passes(form).ok()?;
    let [p] = all.as_slice() else { return None };
    if integer(p, "m_Type").ok()? != 0 || integer(p, "m_ProgramMask").ok()? != 6 {
        return None;
    }
    // Preload order and fallback metadata say nothing about blending.
    let pass_state = p.get("m_State")?;
    let mode = [Mode::Replace, Mode::AlphaOne]
        .into_iter()
        .find(|&mode| state(pass_state, mode))?;
    let mut family = None;
    for stage in ["progVertex", "progFragment"] {
        let variants = stage_variants(p, stage).ok()?;
        let keys = variants
            .iter()
            .map(|v| variant_keywords(form, p, v.record))
            .collect::<Result<Vec<_>>>()
            .ok()?;
        let instanced = instance_family(&keys)?;
        let first = variants.first()?;
        if instanced
            && (mode != Mode::Replace
                || variants.get(1)?.group != first.group
                || (stage == "progFragment"
                    && (first.parameter_index.is_none()
                        || first.parameter_index != variants.get(1)?.parameter_index)))
        {
            return None;
        }
        let current = (instanced, first.group);
        if family
            .replace(current)
            .is_some_and(|prior| prior != current)
        {
            return None;
        }
    }
    Some(mode)
}

// GPU instancing is independent of eye layout. Reject any other keywords,
// including authored stereo, and require a matching plain variant.
fn instance_family(keys: &[Vec<String>]) -> Option<bool> {
    match keys {
        [a] if a.is_empty() => Some(false),
        [a, b]
            if (a.is_empty() && b == &["INSTANCING_ON"])
                || (b.is_empty() && a == &["INSTANCING_ON"]) =>
        {
            Some(true)
        }
        _ => None,
    }
}

// A single straight-line return with one write per channel makes the
// source-alpha blend an overwrite. Do not infer constants across branches,
// through temporary values, or from the value of a material parameter.
fn opaque(body: &[ir::Statement]) -> bool {
    use ir::{ExprKind, Place, Statement};
    let [statements @ .., Statement::Return] = body else {
        return false;
    };
    let mut mask = 0u8;
    for stmt in statements {
        match stmt {
            Statement::Assign {
                place: Place::Output(0),
                components,
                value,
            } => {
                if value.ty.scalar != Scalar::Float
                    || components.len() != usize::from(value.ty.width)
                {
                    return false;
                }
                for (i, &c) in components.iter().enumerate() {
                    if c > 3 || mask & (1 << c) != 0 {
                        return false;
                    }
                    mask |= 1 << c;
                    if c == 3
                        && !matches!(&value.kind, ExprKind::Literal(bits) if bits.get(i)==Some(&1f32.to_bits()))
                    {
                        return false;
                    }
                }
            }
            Statement::Assign {
                place: Place::Temp { .. } | Place::Scratch(_) | Place::Indexable { .. },
                ..
            }
            | Statement::Let(..) => {}
            _ => return false,
        }
    }
    mask == 15
}

impl Mode {
    pub(super) fn accepts(self, fragment: &ir::Module) -> bool {
        self == Self::Replace
            || (matches!(fragment.outputs.as_slice(), [out] if out.index == 0 && out.ty.scalar == Scalar::Float && out.ty.width == 4)
                && opaque(&fragment.body))
    }
}

pub(super) fn source(vertex: &ShaderProgram, fragment: &ShaderProgram) -> bool {
    let mut textures = fragment
        .bindings
        .iter()
        .filter(|b| !matches!(b.kind, ShaderBindingKind::ConstantBuffer(_)));
    // The exposed source is the only inferred screen texture. Preserve
    // independent dimensions on a second, non-material 2D sampler.
    let Some(input) = textures.next() else {
        return false;
    };
    vertex.channels.len() == 2
        && channel_map(vertex) == 17
        && vertex
            .bindings
            .iter()
            .all(|b| matches!(b.kind, ShaderBindingKind::ConstantBuffer(_)))
        && input.name == SOURCE
        && matches!(
            input.kind,
            ShaderBindingKind::Texture {
                dimension: TEXTURE_2D,
                multisampled: false,
                ..
            }
        )
        && textures.next().is_none_or(|other| {
            other.name != SOURCE
                && other.register != input.register
                && matches!(
                    other.kind,
                    ShaderBindingKind::Texture {
                        dimension: TEXTURE_2D,
                        multisampled: false,
                        ..
                    }
                )
                && textures.next().is_none()
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ptr(id: i64) -> Value {
        fields(vec![
            ("m_FileID", Value::I32(0)),
            ("m_PathID", Value::I64(id)),
        ])
    }
    fn material(id: i64) -> Value {
        let pair = |n| fields(vec![("x", Value::F32(n)), ("y", Value::F32(n))]);
        let v = fields(vec![
            ("m_Texture", ptr(id)),
            ("m_Scale", pair(1.)),
            ("m_Offset", pair(0.)),
        ]);
        fields(vec![(
            "m_SavedProperties",
            fields(vec![(
                "m_TexEnvs",
                Value::Map(vec![(Value::String(SOURCE.into()), v)]),
            )]),
        )])
    }
    #[test]
    fn requires_one_unbound_export_without_other_consumers() {
        assert_eq!(unbound(&material(0)), Some(true));
        assert_eq!(unbound(&material(7)), Some(false));
        let bundle = |ids: Vec<i64>| {
            fields(vec![
                ("m_MainAsset", fields(vec![("asset", ptr(0))])),
                ("m_Dependencies", Value::Array(vec![])),
                (
                    "m_Container",
                    Value::Map(vec![(
                        Value::String("effect".into()),
                        fields(vec![
                            ("asset", ptr(2)),
                            ("preloadIndex", Value::I32(0)),
                            ("preloadSize", Value::I32(2)),
                        ]),
                    )]),
                ),
                (
                    "m_PreloadTable",
                    Value::Array(ids.into_iter().map(ptr).collect()),
                ),
            ])
        };
        for ids in [vec![1, 2], vec![2, 1]] {
            assert_eq!(
                exports(&bundle(ids)),
                Some(BTreeMap::from([(
                    1,
                    vec![Export {
                        material: 2,
                        fallback: None
                    }]
                )]))
            );
        }
        for ids in [
            vec![1, 2, 1],
            vec![1, 2, 2],
            vec![1, 3],
            vec![2, 2],
            vec![2, 1, 1],
            vec![2, 1, 2],
            vec![0, 2],
        ] {
            assert_eq!(exports(&bundle(ids)), Some(BTreeMap::new()));
        }
    }
    #[test]
    fn accepts_only_plain_and_ordinary_instance_siblings() {
        let plain = Vec::<String>::new();
        let instance = vec!["INSTANCING_ON".to_owned()];
        assert_eq!(
            instance_family(&[plain.clone(), instance.clone()]),
            Some(true)
        );
        assert_eq!(
            instance_family(&[instance.clone(), plain.clone()]),
            Some(true)
        );
        assert_eq!(instance_family(&[instance]), None);
        assert_eq!(instance_family(&[plain.clone(), plain.clone()]), None);
        for other in [INSTANCED, "UNITY_SINGLE_PASS_STEREO", "DIRECTIONAL"] {
            assert_eq!(instance_family(&[plain.clone(), vec![other.into()]]), None);
        }
    }

    #[test]
    fn shared_shader_requires_disjoint_complete_export_ranges() {
        let entry = |mat, i| {
            (
                Value::String(format!("effect{mat}").into()),
                fields(vec![
                    ("asset", ptr(mat)),
                    ("preloadIndex", Value::I32(i)),
                    ("preloadSize", Value::I32(2)),
                ]),
            )
        };
        let bundle = |ids: Vec<i64>, i| {
            fields(vec![
                ("m_MainAsset", fields(vec![("asset", ptr(0))])),
                ("m_Dependencies", Value::Array(vec![])),
                ("m_Container", Value::Map(vec![entry(2, 0), entry(3, i)])),
                (
                    "m_PreloadTable",
                    Value::Array(ids.into_iter().map(ptr).collect()),
                ),
            ])
        };
        assert_eq!(exports(&bundle(vec![2, 1, 1, 3], 2)).unwrap()[&1].len(), 2);
        for ids in [vec![2, 1, 1, 3, 1], vec![2, 1, 1, 3, 2], vec![2, 1, 2, 3]] {
            assert!(exports(&bundle(ids, 2)).unwrap().is_empty());
        }
        assert!(exports(&bundle(vec![2, 1, 3], 1)).unwrap().is_empty());
    }
    #[test]
    fn requires_position_uv_and_one_unambiguous_2d_source() {
        let mut header = [0; 40];
        header[..4].copy_from_slice(&bundle_fairy_unity::PLAYER_BLOB_VERSION.to_le_bytes());
        let mut vs = ShaderProgram::parse(&header).unwrap();
        let mut fs = vs.clone();
        vs.channels = vec![[0, 0], [4, 5]];
        fs.bindings.push(ShaderBinding {
            name: SOURCE.into(),
            register: 0,
            kind: ShaderBindingKind::Texture {
                dimension: 2,
                sampler: 0,
                multisampled: false,
            },
        });
        assert!(source(&vs, &fs));
        vs.channels.push([1, 1]);
        assert!(!source(&vs, &fs));
        vs.channels.pop();
        fs.bindings.extend_from_within(..);
        assert!(!source(&vs, &fs));
        fs.bindings.pop();
        fs.bindings.first_mut().unwrap().name = "_Surface".into();
        assert!(!source(&vs, &fs));
    }
    #[test]
    fn only_one_literal_alpha_and_one_exit() {
        use ir::{Expr, ExprKind, Place, Statement, Type};
        let write = |lanes: &[u8], bits: &[f32]| Statement::Assign {
            place: Place::Output(0),
            components: lanes.to_vec(),
            value: Expr {
                ty: Type {
                    scalar: Scalar::Float,
                    width: lanes.len() as u8,
                },
                kind: ExprKind::Literal(bits.iter().map(|x| x.to_bits()).collect()),
            },
        };
        let rgb = write(&[0, 1, 2], &[0., 0., 0.]);
        let alpha = write(&[3], &[1.]);
        let check = |a: Statement| opaque(&[rgb.clone(), a, Statement::Return]);
        assert!(check(alpha.clone()));
        assert!(!check(write(&[3], &[0.99])));
        assert!(!check(write(&[2], &[1.])));
        assert!(!opaque(&[alpha.clone(), Statement::Return]));
        assert!(!opaque(&[
            rgb.clone(),
            alpha.clone(),
            alpha.clone(),
            Statement::Return
        ]));
        for stmt in [Statement::Discard, Statement::Return, Statement::Loop] {
            assert!(!opaque(&[
                stmt,
                rgb.clone(),
                alpha.clone(),
                Statement::Return
            ]));
        }
        let mut read = alpha.clone();
        if let Statement::Assign { value, .. } = &mut read {
            value.kind = ExprKind::Read(Place::Input(0));
        }
        assert!(!check(read));
    }
    #[test]
    fn builtin_pointer_must_match_the_only_shader_dependency() {
        let external = |path| {
            fields(vec![
                ("m_FileID", Value::I32(2)),
                ("m_PathID", Value::I64(path)),
            ])
        };
        let dep = Dependency { file: 2, path: 4 };
        let pair0 = Export {
            material: 2,
            fallback: Some(dep),
        };
        for ids in [[external(4), ptr(1), ptr(2)], [ptr(2), external(4), ptr(1)]] {
            assert_eq!(pair(&ids, 2), Some((1, pair0)));
        }
        for ids in [
            [ptr(1), ptr(2), ptr(3)],
            [external(4), external(5), ptr(2)],
            [external(0), ptr(2), ptr(1)],
        ] {
            assert!(pair(&ids, 2).is_none());
        }
        let shader = |deps| {
            fields(vec![
                ("m_Dependencies", Value::Array(deps)),
                ("m_NonModifiableTextures", Value::Map(vec![])),
            ])
        };
        let form = |name: &str| {
            fields(vec![
                ("m_FallbackName", Value::String(name.into())),
                ("m_Dependencies", Value::Array(vec![])),
            ])
        };
        let good = shader(vec![external(4)]);
        let named = form("fallback");
        assert_eq!(fallback(&good, &named, dep), Some(()));
        for deps in [
            vec![],
            vec![external(5)],
            vec![external(4), external(4)],
            vec![ptr(4)],
        ] {
            assert!(fallback(&shader(deps), &named, dep).is_none());
        }
        for name in ["", "Off"] {
            assert!(fallback(&good, &form(name), dep).is_none());
        }
    }
}
