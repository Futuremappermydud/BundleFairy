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

// Each candidate must be a direct material export whose complete dependency
// list consists of its own shader and itself. Sharing either invalidates it.
fn exports(bundle: &Value) -> Option<BTreeMap<i64, i64>> {
    if !bundle.get("m_Dependencies")?.as_array()?.is_empty()
        || local_path(bundle.get("m_MainAsset")?.get("asset")?)? != 0
    {
        return None;
    }
    let table = bundle.get("m_PreloadTable")?.as_array()?;
    let mut used = BTreeSet::new();
    let mut shared = BTreeSet::new();
    for id in table.iter().filter_map(local_path) {
        if !used.insert(id) {
            shared.insert(id);
        }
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
        if let [first, last] = table.get(i..end)?
            && let Some(shader) = local_path(first)
            && local_path(last) == Some(asset)
            && !shared.contains(&asset)
            && !shared.contains(&shader)
        {
            result.insert(shader, asset);
        }
    }
    Some(result)
}

pub(super) fn inspect(file: &SerializedFile, limits: &Limits) -> Option<BTreeSet<i64>> {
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
                        .and_modify(|v| *v = None)
                        .or_insert_with(|| (unbound(&mat) == Some(true)).then_some(obj.path_id));
                }
            }
            _ => {}
        }
    }
    Some(
        exposed?
            .into_iter()
            .filter_map(|(id, mat)| (owners.get(&id) == Some(&Some(mat))).then_some(id))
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

fn overwrite(s: &Value) -> bool {
    s.get("lighting").and_then(Value::as_bool) == Some(false)
        && literal(s, "zTest", 8.)
        && literal(s, "zWrite", 0.)
        && literal(s, "culling", 0.)
        && s.get("rtBlend0").is_some_and(|v| {
            [
                ("srcBlend", 1.),
                ("destBlend", 0.),
                ("srcBlendAlpha", 1.),
                ("destBlendAlpha", 0.),
                ("blendOp", 0.),
                ("blendOpAlpha", 0.),
                ("colMask", 15.),
            ]
            .iter()
            .all(|&(field, val)| literal(v, field, val))
        })
}

pub(super) fn eligible(form: &Value) -> Option<()> {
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
    if integer(p, "m_Type").ok()? != 0
        || integer(p, "m_ProgramMask").ok()? != 6
        || !overwrite(p.get("m_State")?)
    {
        return None;
    }
    for stage in ["progVertex", "progFragment"] {
        let variants = stage_variants(p, stage).ok()?;
        let [entry] = variants.as_slice() else {
            return None;
        };
        if !variant_keywords(form, p, entry.record).ok()?.is_empty() {
            return None;
        }
    }
    Some(())
}

pub(super) fn source(vertex: &ShaderProgram, fragment: &ShaderProgram) -> bool {
    let mut textures = fragment
        .bindings
        .iter()
        .filter(|b| !matches!(b.kind, ShaderBindingKind::ConstantBuffer(_)));
    vertex.channels.len()==2 && channel_map(vertex)==17 // position and UV0
       && vertex.bindings.iter().all(|b|matches!(b.kind,ShaderBindingKind::ConstantBuffer(_)))
       && textures.next().is_some_and(|t|t.name==SOURCE&&matches!(t.kind,ShaderBindingKind::Texture{dimension:TEXTURE_2D,multisampled:false,..}))
       && textures.next().is_none()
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
        assert_eq!(exports(&bundle(vec![1, 2])), Some(BTreeMap::from([(1, 2)])));
        for ids in [vec![1, 2, 1], vec![1, 2, 2], vec![1, 3]] {
            assert_eq!(exports(&bundle(ids)), Some(BTreeMap::new()));
        }
    }
    #[test]
    fn requires_position_uv_and_exactly_one_ordinary_2d_source() {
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
}
