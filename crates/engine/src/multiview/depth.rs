//! Identify depth-only render targets from local Unity material bindings.

use super::{BTreeMap, BTreeSet, Limits, SerializedFile, Value};
use crate::bump::local_path;

const MATERIAL: i32 = 21;
const RENDER_TEXTURE: i32 = 84;

fn depth_only(target: &Value) -> bool {
    target.get("m_ColorFormat").and_then(Value::as_i64) == Some(0)
        && target
            .get("m_DepthStencilFormat")
            .and_then(Value::as_i64)
            .is_some_and(|format| format > 0)
}

fn bindings(material: &Value, targets: &BTreeSet<i64>) -> Option<BTreeSet<String>> {
    let mut seen = BTreeSet::new();
    let mut depth = BTreeSet::new();
    for (key, slot) in material
        .get("m_SavedProperties")?
        .get("m_TexEnvs")?
        .as_map()?
    {
        let name = key.as_str()?;
        if name.is_empty() || !seen.insert(name) {
            return None;
        }
        if local_path(slot.get("m_Texture")?).is_some_and(|id| targets.contains(&id)) {
            depth.insert(name.to_owned());
        }
    }
    Some(depth)
}

/// A program is shared by every material using its shader. A missing, external
/// or color binding on any one of them rules that slot out for the program.
pub(super) fn inspect(file: &SerializedFile, limits: &Limits) -> BTreeMap<i64, BTreeSet<String>> {
    let mut targets = BTreeSet::new();
    let mut materials = Vec::new();
    for obj in &file.objects {
        let Ok(ty) = file.object_type(obj) else {
            return BTreeMap::new();
        };
        match ty.class_id {
            RENDER_TEXTURE if obj.path_id != 0 => {
                if let Ok(value) = file.read_object(obj, limits)
                    && depth_only(&value)
                {
                    targets.insert(obj.path_id);
                }
            }
            MATERIAL => materials.push(obj),
            _ => {}
        }
    }
    let mut shared: BTreeMap<i64, BTreeSet<String>> = BTreeMap::new();
    if targets.is_empty() {
        return shared;
    }
    for obj in materials {
        let Ok(value) = file.read_object(obj, limits) else {
            return BTreeMap::new();
        };
        let Some(pointer) = value.get("m_Shader") else {
            return BTreeMap::new();
        };
        if let Some(id) = local_path(pointer).filter(|id| *id != 0) {
            let slots = bindings(&value, &targets).unwrap_or_default();
            shared
                .entry(id)
                .and_modify(|prev| prev.retain(|name| slots.contains(name)))
                .or_insert(slots);
        }
    }
    shared.retain(|_, slots| !slots.is_empty());
    shared
}

#[cfg(test)]
mod tests {
    use super::super::fields;
    use super::*;

    #[test]
    fn rejects_color_targets_even_with_depth() {
        let target = |color, depth| {
            fields(vec![
                ("m_ColorFormat", Value::U32(color)),
                ("m_DepthStencilFormat", Value::U32(depth)),
            ])
        };
        assert!(depth_only(&target(0, 90)));
        assert!(!depth_only(&target(12, 90)));
        assert!(!depth_only(&target(0, 0)));
        assert!(!depth_only(&fields(vec![("m_ColorFormat", Value::I32(0))])));
    }

    #[test]
    fn requires_a_unique_property_and_a_local_depth_target() {
        let slot = |file, path| {
            (
                Value::String(b"surface".to_vec()),
                fields(vec![(
                    "m_Texture",
                    fields(vec![
                        ("m_FileID", Value::I32(file)),
                        ("m_PathID", Value::I64(path)),
                    ]),
                )]),
            )
        };
        let slots = |entries| {
            bindings(
                &fields(vec![(
                    "m_SavedProperties",
                    fields(vec![("m_TexEnvs", Value::Map(entries))]),
                )]),
                &BTreeSet::from([42]),
            )
        };
        assert_eq!(
            slots(vec![slot(0, 42)]),
            Some(BTreeSet::from(["surface".into()]))
        );
        assert_eq!(slots(vec![slot(0, 42), slot(0, 21)]), None);
        for other in [slot(0, 0), slot(0, 21), slot(1, 42)] {
            assert_eq!(slots(vec![other]), Some(BTreeSet::new()));
        }
    }
}
