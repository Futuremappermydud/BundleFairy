//! A translated D3D11 normal decoder needs the Windows default when the
//! material explicitly leaves a bump texture unset. A failed reference can
//! also look null at runtime, so preserve the distinction in bundle metadata.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_unity::{SerializedFile, Value};

const MATERIAL: i32 = 21;
const TEXTURE: i64 = 4;
const TEX_2D: i64 = 2;
const PER_RENDERER: u64 = 0x02;
const NON_MODIFIABLE: u64 = 0x40;
// Serialized material tag. Changing the spelling breaks existing bundles.
const MARKER: &str = "VivifyPcBumpDefault";

#[derive(Default)]
pub(crate) struct BumpDefaults(BTreeMap<i64, BTreeSet<String>>);

fn clear_tags(tags: &mut Vec<(Value, Value)>) -> bool {
    let before = tags.len();
    tags.retain(|(name, _)| {
        !name
            .as_str()
            .and_then(|s| s.strip_prefix(MARKER))
            .is_some_and(|rest| rest.starts_with(':'))
    });
    tags.len() != before
}

fn candidate(prop: &Value) -> Option<&str> {
    let name = prop.get("m_Name")?.as_str()?;
    let texture = prop.get("m_DefTexture")?;
    (!name.is_empty()
        && prop.get("m_Type")?.as_i64()? == TEXTURE
        && prop.get("m_Flags")?.as_u64()? & (PER_RENDERER | NON_MODIFIABLE) == 0
        && texture.get("m_TexDim")?.as_i64()? == TEX_2D
        && texture.get("m_DefaultName")?.as_str()? == "bump")
        .then_some(name)
}

fn local_path(ptr: &Value) -> Option<i64> {
    if ptr.get("m_FileID")?.as_i64()? != 0 {
        return None;
    }
    ptr.get("m_PathID")?.as_i64()
}

impl BumpDefaults {
    pub(crate) fn record_shader(&mut self, path: i64, form: &mut Value) {
        // Material.GetTag can inherit subshader tags. Never accept either
        // half of the marker pair from the input bundle.
        if let Some(Value::Array(subs)) = form.get_mut("m_SubShaders") {
            for sub in subs {
                if let Some(Value::Map(tags)) =
                    sub.get_mut("m_Tags").and_then(|v| v.get_mut("tags"))
                {
                    clear_tags(tags);
                }
            }
        }
        let Some(Value::Array(props)) = form
            .get_mut("m_PropInfo")
            .and_then(|v| v.get_mut("m_Props"))
        else {
            return;
        };
        let mut seen = BTreeSet::new();
        let mut duplicates = BTreeSet::new();
        for name in props.iter().filter_map(|p| p.get("m_Name")?.as_str()) {
            if !seen.insert(name) {
                duplicates.insert(name.to_owned());
            }
        }
        for prop in props {
            let name = candidate(prop)
                .filter(|name| !duplicates.contains(*name))
                .map(str::to_owned);
            if let Some(Value::Array(attrs)) = prop.get_mut("m_Attributes") {
                attrs.retain(|a| a.as_str() != Some(MARKER));
                if let Some(name) = name {
                    attrs.push(Value::String(MARKER.into()));
                    self.0.entry(path).or_default().insert(name);
                }
            }
        }
    }

    fn unbound<'a>(&'a self, material: &Value) -> Vec<&'a str> {
        let Some(props) = material
            .get("m_Shader")
            .and_then(local_path)
            .filter(|id| *id != 0)
            .and_then(|id| self.0.get(&id))
        else {
            return Vec::new();
        };
        let Some(textures) = material
            .get("m_SavedProperties")
            .and_then(|p| p.get("m_TexEnvs"))
            .and_then(Value::as_map)
        else {
            return Vec::new();
        };
        let mut bindings = BTreeMap::new();
        for (key, entry) in textures {
            if let Some(name) = key.as_str().and_then(|s| props.get(s)) {
                let null = entry.get("m_Texture").and_then(local_path) == Some(0);
                // Even two identical null slots are ambiguous.
                bindings
                    .entry(name.as_str())
                    .and_modify(|v| *v = false)
                    .or_insert(null);
            }
        }
        bindings
            .into_iter()
            .filter_map(|(name, ok)| ok.then_some(name))
            .collect()
    }

    fn mark<'a>(&'a self, material: &mut Value) -> Option<Vec<&'a str>> {
        let slots = self.unbound(material);
        let Value::Map(tags) = material.get_mut("stringTagMap")? else {
            return None;
        };
        let cleared = clear_tags(tags);
        for name in &slots {
            tags.push((
                Value::String(format!("{MARKER}:{name}").into_bytes()),
                Value::String("1".into()),
            ));
        }
        (cleared || !slots.is_empty()).then_some(slots)
    }

    pub(crate) fn mark_materials(
        &self,
        file: &mut SerializedFile,
        limits: &Limits,
        entries: &mut Vec<ReportEntry>,
    ) -> Result<()> {
        for object in file.objects.clone() {
            if file.object_type(&object)?.class_id != MATERIAL {
                continue;
            }
            let mut material = file.read_object(&object, limits)?;
            if let Some(slots) = self.mark(&mut material) {
                file.replace_object(object.path_id, &material)?;
                if !slots.is_empty() {
                    entries.push(ReportEntry {
                        kind: "material".into(),
                        name: material
                            .get("m_Name")
                            .and_then(Value::as_str)
                            .unwrap_or_default()
                            .into(),
                        fidelity: Fidelity::Translated,
                        note: Some(format!(
                            "unbound Windows bump defaults for the loader: {}",
                            slots.join(", ")
                        )),
                    });
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(items: Vec<(&str, Value)>) -> Value {
        Value::Struct(items.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    fn text(s: &str) -> Value {
        Value::String(s.into())
    }

    fn ptr(file: i32, path: i64) -> Value {
        fields(vec![
            ("m_FileID", Value::I32(file)),
            ("m_PathID", Value::I64(path)),
        ])
    }

    fn tags() -> Value {
        Value::Map(vec![
            (text("RenderType"), text("Opaque")),
            (text("VivifyPcBumpDefault:_B"), text("1")),
        ])
    }

    fn prop() -> Value {
        fields(vec![
            ("m_Name", text("_B")),
            ("m_Type", Value::I32(4)),
            ("m_Flags", Value::I32(4)),
            (
                "m_Attributes",
                Value::Array(vec![text("Normal"), text(MARKER)]),
            ),
            (
                "m_DefTexture",
                fields(vec![
                    ("m_TexDim", Value::I32(2)),
                    ("m_DefaultName", text("bump")),
                ]),
            ),
        ])
    }

    fn form(props: Vec<Value>) -> Value {
        fields(vec![
            ("m_PropInfo", fields(vec![("m_Props", Value::Array(props))])),
            (
                "m_SubShaders",
                Value::Array(vec![fields(vec![(
                    "m_Tags",
                    fields(vec![("tags", tags())]),
                )])]),
            ),
        ])
    }

    fn material(shader: Value, slots: Vec<Value>) -> Value {
        let bindings = slots
            .into_iter()
            .map(|p| (text("_B"), fields(vec![("m_Texture", p)])))
            .collect();
        fields(vec![
            ("m_Shader", shader),
            ("stringTagMap", tags()),
            (
                "m_SavedProperties",
                fields(vec![("m_TexEnvs", Value::Map(bindings))]),
            ),
        ])
    }

    #[test]
    fn certifies_only_an_explicit_local_null_and_preserves_other_data() {
        let mut defaults = BumpDefaults::default();
        let mut shader = form(vec![prop()]);
        defaults.record_shader(-7, &mut shader);
        let inherited = &shader.get("m_SubShaders").unwrap().as_array().unwrap()[0];
        assert_eq!(
            inherited.get("m_Tags").unwrap().get("tags").unwrap(),
            &Value::Map(vec![(text("RenderType"), text("Opaque"))])
        );
        let mut mat = material(ptr(0, -7), vec![ptr(0, 0)]);
        let original = mat.clone();
        assert_eq!(defaults.mark(&mut mat).unwrap(), ["_B"]);
        assert_eq!(mat, original);
        *mat.field_mut("stringTagMap").unwrap() = Value::Map(vec![]);
        assert_eq!(defaults.mark(&mut mat).unwrap(), ["_B"]);
        assert_eq!(
            mat.get("stringTagMap")
                .unwrap()
                .get("VivifyPcBumpDefault:_B"),
            Some(&text("1"))
        );
    }

    #[test]
    fn never_overrides_an_explicit_or_ambiguous_reference() {
        let mut defaults = BumpDefaults::default();
        defaults.record_shader(7, &mut form(vec![prop()]));
        for mut mat in [
            material(ptr(0, 7), vec![]),
            material(ptr(0, 7), vec![ptr(0, 0), ptr(0, 0)]),
            material(ptr(0, 7), vec![ptr(0, 9)]),
            material(ptr(0, 7), vec![ptr(1, 0)]),
            material(ptr(0, 7), vec![ptr(1, 9)]),
            material(ptr(2, 7), vec![ptr(0, 0)]),
            material(ptr(0, 99), vec![ptr(0, 0)]),
        ] {
            let saved = mat.get("m_SavedProperties").unwrap().clone();
            assert!(defaults.mark(&mut mat).unwrap().is_empty());
            assert_eq!(mat.get("m_SavedProperties"), Some(&saved));
            assert_eq!(
                mat.get("stringTagMap").unwrap(),
                &Value::Map(vec![(text("RenderType"), text("Opaque"))])
            );
        }
    }

    #[test]
    fn clears_reserved_attributes_on_ineligible_or_duplicate_properties() {
        let mut cases = vec![vec![prop(), prop()]];
        for (key, value) in [("m_Flags", 2), ("m_Flags", 64), ("m_Type", 1)] {
            let mut p = prop();
            *p.field_mut(key).unwrap() = Value::I32(value);
            cases.push(vec![p]);
        }
        for (key, value) in [
            ("m_TexDim", Value::I32(4)),
            ("m_DefaultName", text("white")),
        ] {
            let mut p = prop();
            *p.field_mut("m_DefTexture").unwrap().field_mut(key).unwrap() = value;
            cases.push(vec![p]);
        }
        for props in cases {
            let mut shader = form(props);
            let mut defaults = BumpDefaults::default();
            defaults.record_shader(7, &mut shader);
            assert!(defaults.0.is_empty());
            for p in shader
                .field("m_PropInfo")
                .unwrap()
                .field("m_Props")
                .unwrap()
                .as_array()
                .unwrap()
            {
                assert_eq!(
                    p.get("m_Attributes"),
                    Some(&Value::Array(vec![text("Normal")]))
                );
            }
        }
    }
}
