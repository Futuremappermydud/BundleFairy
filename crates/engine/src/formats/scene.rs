//! The objects of a prefab and how they refer to each other, to read and edit.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Limits, Result};
use bundle_fairy_unity::{SerializedFile, Value};

pub const GAME_OBJECT: i32 = 1;
pub const TRANSFORM: i32 = 4;
pub const BEHAVIOUR: i32 = 114;
pub const MONO_SCRIPT: i32 = 115;
pub const ASSET_BUNDLE: i32 = 142;
pub const RECT_TRANSFORM: i32 = 224;

/// Where a reference leads: a file, with 0 for the same one, and an object in it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Reference {
    pub file_id: i32,
    pub path_id: i64,
}

pub struct Node {
    pub class: i32,
    pub value: Value,
}

pub struct Scene {
    pub nodes: BTreeMap<i64, Node>,
    pub transforms: BTreeMap<i64, i64>,
    /// The class of every object in the file, also of those that are not read.
    pub classes: BTreeMap<i64, i32>,
    pub game_object_types: BTreeMap<i64, usize>,
    pub unreadable_scripts: BTreeSet<i64>,
    pub changed: BTreeSet<i64>,
    pub added: BTreeMap<i64, usize>,
    reserved: BTreeSet<i64>,
    next_id: i64,
}

impl Scene {
    pub fn empty() -> Self {
        Self {
            nodes: BTreeMap::new(),
            transforms: BTreeMap::new(),
            classes: BTreeMap::new(),
            game_object_types: BTreeMap::new(),
            unreadable_scripts: BTreeSet::new(),
            changed: BTreeSet::new(),
            added: BTreeMap::new(),
            reserved: BTreeSet::new(),
            next_id: 1,
        }
    }

    /// Reads the objects of the classes in `wanted`.
    pub fn read(file: &SerializedFile<'_>, limits: &Limits, wanted: &[i32]) -> Result<Self> {
        let mut scene = Self {
            reserved: file.objects.iter().map(|object| object.path_id).collect(),
            ..Self::empty()
        };
        for object in &file.objects {
            let class = file.object_type(object)?.class_id;
            scene.classes.insert(object.path_id, class);
            if !wanted.contains(&class) {
                continue;
            }
            let value = match file.read_object(object, limits) {
                Ok(value) => value,
                Err(Error::Unsupported(_)) if class == BEHAVIOUR => {
                    scene.unreadable_scripts.insert(object.path_id);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if matches!(class, TRANSFORM | RECT_TRANSFORM)
                && let Some(owner) = local(value.field("m_GameObject")?)?
                && scene.transforms.insert(owner, object.path_id).is_some()
            {
                return Err(bad("GameObject has multiple transforms"));
            }
            if class == GAME_OBJECT {
                scene
                    .game_object_types
                    .insert(object.path_id, object.type_index);
            }
            scene.nodes.insert(object.path_id, Node { class, value });
        }
        Ok(scene)
    }

    pub fn node(&self, id: i64) -> Result<&Node> {
        self.nodes
            .get(&id)
            .ok_or_else(|| bad(format!("no scene object {id}")))
    }

    pub fn class(&self, id: i64) -> Result<i32> {
        Ok(self.node(id)?.class)
    }

    pub fn value(&self, id: i64) -> Result<&Value> {
        Ok(&self.node(id)?.value)
    }

    pub fn value_mut(&mut self, id: i64) -> Result<&mut Value> {
        self.changed.insert(id);
        self.nodes
            .get_mut(&id)
            .map(|node| &mut node.value)
            .ok_or_else(|| bad(format!("no scene object {id}")))
    }

    pub fn set(&mut self, id: i64, key: &str, value: Value) -> Result<()> {
        *self.value_mut(id)?.field_mut(key)? = value;
        Ok(())
    }

    pub fn transform(&self, game_object: i64) -> Result<i64> {
        self.transforms
            .get(&game_object)
            .copied()
            .ok_or_else(|| bad("missing transform"))
    }

    pub fn add(&mut self, class: i32, kind: usize, value: Value) -> Result<i64> {
        while !self.reserved.insert(self.next_id) {
            self.next_id = self
                .next_id
                .checked_add(1)
                .ok_or_else(|| bad("object IDs exhausted"))?;
        }
        let id = self.next_id;
        self.nodes.insert(id, Node { class, value });
        self.added.insert(id, kind);
        Ok(id)
    }

    pub fn attach(&mut self, owner: i64, component: i64) -> Result<()> {
        array_mut(self.value_mut(owner)?.field_mut("m_Component")?)?
            .push(fields([("component", ptr(0, component))]));
        Ok(())
    }

    pub fn owner(&self, transform: i64) -> Result<i64> {
        local(self.value(transform)?.field("m_GameObject")?)?
            .ok_or_else(|| bad("Transform has no local GameObject"))
    }

    pub fn game_object(&self, transform: i64) -> Result<&Value> {
        self.value(self.owner(transform)?)
    }

    pub fn is_leaf(&self, transform: i64) -> Result<bool> {
        Ok(array(self.value(transform)?.field("m_Children")?)?.is_empty())
    }

    /// Lists the nodes from child upward, excluding the requested ancestor.
    pub fn path_to(&self, mut child: i64, ancestor: i64) -> Result<Option<Vec<i64>>> {
        let mut path = Vec::new();
        let mut seen = BTreeSet::new();
        while child != ancestor {
            if !seen.insert(child) {
                return Err(bad("cycle in Transform parents"));
            }
            if !matches!(self.class(child)?, TRANSFORM | RECT_TRANSFORM) {
                return Err(bad("hierarchy reference is not a Transform"));
            }
            path.push(child);
            let Some(parent) = local(self.value(child)?.field("m_Father")?)? else {
                return Ok(None);
            };
            child = parent;
        }
        Ok(Some(path))
    }

    pub fn write(
        self,
        file: &mut SerializedFile<'_>,
        limits: &Limits,
        removed: &BTreeSet<i64>,
    ) -> Result<()> {
        file.objects
            .retain(|object| !removed.contains(&object.path_id));
        let mut total = object_bytes(file)?;
        for (id, node) in self.nodes {
            if removed.contains(&id) {
                continue;
            }
            let previous_size = file.object(id).map_or(0, |object| object.data.len() as u64);
            if let Some(&kind) = self.added.get(&id) {
                if file.object(id).is_some() {
                    file.replace_typed_value(id, kind, &node.value)?;
                } else {
                    file.add_value(id, kind, &node.value)?;
                }
            } else if self.changed.contains(&id) {
                file.replace_object(id, &node.value)?;
            } else {
                continue;
            }
            total = total
                .checked_sub(previous_size)
                .ok_or_else(|| bad("object sizes underflow"))?
                .checked_add(
                    file.object(id)
                        .ok_or_else(|| bad("missing edited object"))?
                        .data
                        .len() as u64,
                )
                .ok_or_else(|| bad("object sizes overflow"))?;
            limits.check_unpacked(total)?;
        }
        Ok(())
    }
}

pub fn object_bytes(file: &SerializedFile<'_>) -> Result<u64> {
    file.objects.iter().try_fold(0u64, |size, object| {
        size.checked_add(object.data.len() as u64)
            .ok_or_else(|| bad("object sizes overflow"))
    })
}

pub fn reference(value: &Value) -> Result<Reference> {
    Ok(Reference {
        file_id: i32::try_from(integer(value, "m_FileID")?)
            .map_err(|_| bad("file ID out of range"))?,
        path_id: integer(value, "m_PathID")?,
    })
}

pub fn local(value: &Value) -> Result<Option<i64>> {
    let ptr = reference(value)?;
    Ok((ptr.file_id == 0 && ptr.path_id != 0).then_some(ptr.path_id))
}

pub fn integer(value: &Value, key: &str) -> Result<i64> {
    value
        .field(key)?
        .as_i64()
        .ok_or_else(|| bad(format!("{key} is not an integer")))
}

pub fn name<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .field(key)?
        .as_str()
        .ok_or_else(|| bad(format!("{key} is not UTF-8 text")))
}

pub fn array(value: &Value) -> Result<&[Value]> {
    value.as_array().ok_or_else(|| bad("expected an array"))
}

pub fn fields<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Struct(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

pub fn ptr(file_id: i32, path_id: i64) -> Value {
    fields([
        ("m_FileID", Value::I32(file_id)),
        ("m_PathID", Value::I64(path_id)),
    ])
}

pub fn string(s: &str) -> Value {
    Value::String(s.as_bytes().to_vec())
}

pub fn array_mut(value: &mut Value) -> Result<&mut Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(bad("expected an array")),
    }
}

pub fn bad(message: impl Into<String>) -> Error {
    Error::Malformed(message.into())
}
