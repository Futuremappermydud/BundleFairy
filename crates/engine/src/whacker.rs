//! Maps the saber prefab and its trail data to the Qosmetics layout.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Fidelity, Limits, ReportEntry, Result};
use bundle_fairy_unity::{External, ScriptType, SerializedFile, SerializedType, Value};

pub const SABER: &str = "assets/_customsaber.prefab";
const WHACKER: &str = "assets/qosmetics/_whacker.prefab";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextureReference {
    pub file_id: i32,
    pub path_id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WhackerDescriptor {
    pub name: String,
    pub author: String,
    pub description: String,
    pub cover_image: Option<TextureReference>,
    pub has_trail: bool,
}

/// Changes the serialized file only after all edits can be encoded.
pub fn map_saber(
    file: &mut SerializedFile<'_>,
    limits: &Limits,
    report: &mut Vec<ReportEntry>,
) -> Result<WhackerDescriptor> {
    limits.check_unpacked(object_bytes(file)?)?;
    // Stage metadata and small object edits. Parsed large payloads are borrowed.
    let mut output = file.clone();
    let mut notes = Vec::new();
    let descriptor = map(&mut output, limits, &mut notes)?;
    *file = output;
    report.extend(notes);
    Ok(descriptor)
}

fn map(
    file: &mut SerializedFile<'_>,
    limits: &Limits,
    report: &mut Vec<ReportEntry>,
) -> Result<WhackerDescriptor> {
    let mut scene = Scene::read(file, limits)?;
    let mut containers = scene.nodes.iter().filter(|(_, node)| node.class == 142);
    let (&bundle, _) = containers
        .next()
        .ok_or_else(|| bad("missing AssetBundle"))?;
    if containers.next().is_some() {
        return Err(bad("multiple AssetBundle objects"));
    }
    let root = local(
        scene
            .value(bundle)?
            .field("m_Container")?
            .field(SABER)?
            .field("asset")?,
    )?
    .ok_or_else(|| bad("missing local saber prefab"))?;
    if scene.class(root)? != 1 || name(scene.value(root)?, "m_Name")? != "_CustomSaber" {
        return Err(bad("unexpected saber prefab root"));
    }
    scene.set(root, "m_Name", string("_Whacker"))?;

    let mut descriptor = None;
    let mut removed = scene.unreadable_scripts.clone();
    for id in &removed {
        note(
            report,
            "script",
            &id.to_string(),
            Fidelity::Dropped,
            "removed MonoBehaviour with an unsupported serialized layout",
        );
    }
    let mut trail_candidates = Vec::new();
    for (&id, node) in &scene.nodes {
        if node.class != 114 {
            continue;
        }
        removed.insert(id);
        let owner = local(node.value.field("m_GameObject")?)?;
        let script = local(node.value.field("m_Script")?)?
            .and_then(|script| scene.nodes.get(&script))
            .filter(|node| node.class == 115)
            .and_then(|node| node.value.get("m_ClassName"))
            .and_then(Value::as_str)
            .unwrap_or("unknown MonoBehaviour");
        match script {
            "SaberDescriptor" if owner == Some(root) => {
                if descriptor.is_some() {
                    return Err(bad("multiple saber descriptors"));
                }
                let (mut metadata, cover) = read_descriptor(&node.value)?;
                if let Some(cover) = cover {
                    metadata.cover_image = cover_texture(file, limits, cover)?;
                    if cover.path_id != 0 && metadata.cover_image.is_none() {
                        note(
                            report,
                            "descriptor",
                            script,
                            Fidelity::Dropped,
                            "cover image has no local Texture2D",
                        );
                    }
                }
                descriptor = Some(metadata);
                note(
                    report,
                    "descriptor",
                    script,
                    Fidelity::Translated,
                    "mapped to package metadata",
                );
            }
            "CustomTrail" => trail_candidates.push((id, owner)),
            _ => note(
                report,
                "script",
                script,
                Fidelity::Dropped,
                "removed unsupported script component",
            ),
        }
    }
    let mut descriptor =
        descriptor.ok_or_else(|| Error::Unsupported("missing SaberDescriptor".into()))?;
    let root_transform = scene.transform(root)?;
    let mut next_trail = [0usize, 1];
    let mut used = BTreeSet::new();
    let mut trails = Vec::new();
    for (source, owner) in trail_candidates {
        match Trail::read(
            &scene,
            file,
            limits,
            source,
            owner,
            root_transform,
            &mut used,
        ) {
            Ok(trail) => trails.push((source, trail)),
            Err(error @ Error::LimitExceeded(_)) => return Err(error),
            Err(error) => note(
                report,
                "trail",
                &source.to_string(),
                Fidelity::Dropped,
                &error.to_string(),
            ),
        }
    }
    let mut types = None;
    for (source, trail) in trails {
        let slot = next_trail
            .get_mut(trail.hand)
            .ok_or_else(|| bad("invalid hand"))?;
        let id = *slot;
        *slot = slot
            .checked_add(2)
            .ok_or_else(|| bad("trail ID overflows"))?;
        if types.is_none() {
            types = Some(TrailTypes::add(file, &mut scene)?);
        }
        trail.write(
            &mut scene,
            types.as_ref().ok_or_else(|| bad("missing trail types"))?,
            id,
        )?;
        descriptor.has_trail = true;
        note(
            report,
            "trail",
            &source.to_string(),
            Fidelity::Translated,
            match trail.layout {
                TrailLayout::Existing(_) => {
                    "mapped existing guide to disabled UI Text and a trail material renderer"
                }
                TrailLayout::New { .. } => {
                    "created a trail guide from static hand-relative point positions"
                }
            },
        );
    }

    for (&id, node) in &mut scene.nodes {
        if node.class == 1 {
            let components = array_mut(node.value.field_mut("m_Component")?)?;
            let before = components.len();
            components.retain(|entry| {
                !entry
                    .get("component")
                    .and_then(|p| local(p).ok().flatten())
                    .is_some_and(|path| removed.contains(&path))
            });
            if before != components.len() {
                scene.changed.insert(id);
            }
        }
    }
    let added: Vec<_> = scene
        .added
        .keys()
        .copied()
        .filter(|&id| file.object(id).is_none())
        .collect();
    let asset = scene.value_mut(bundle)?;
    rewrite_preload(asset, &removed, &added)?;
    scene.write(file, limits, &removed)?;
    note(
        report,
        "prefab",
        "_Whacker",
        Fidelity::Translated,
        "renamed the prefab root and container path",
    );
    Ok(descriptor)
}

fn read_descriptor(value: &Value) -> Result<(WhackerDescriptor, Option<TextureReference>)> {
    // The oldest descriptors contain only the name and author.
    let description = if value.get("Description").is_some() {
        name(value, "Description")?
    } else {
        ""
    };
    let cover = value.get("CoverImage").map(reference).transpose()?;
    Ok((
        WhackerDescriptor {
            name: name(value, "SaberName")?.into(),
            author: name(value, "AuthorName")?.into(),
            description: description.into(),
            cover_image: None,
            has_trail: false,
        },
        cover,
    ))
}

pub(crate) fn cover_texture(
    file: &SerializedFile<'_>,
    limits: &Limits,
    mut cover: TextureReference,
) -> Result<Option<TextureReference>> {
    if cover.path_id == 0 || cover.file_id != 0 {
        return Ok(None);
    }
    if let Some(object) = file.object(cover.path_id)
        && file.object_type(object)?.class_id == 213
    {
        let sprite = file.read_object(object, limits)?;
        let render = sprite.field("m_RD")?;
        cover = reference(render.field("texture")?)?;
        // A sprite needs its atlas to resolve this field when it is packed.
        if cover.path_id == 0 || cover.file_id != 0 {
            return Ok(None);
        }
    }
    Ok(file
        .object(cover.path_id)
        .filter(|object| {
            file.object_type(object)
                .is_ok_and(|kind| kind.class_id == 28)
        })
        .map(|_| cover))
}

pub(crate) struct Node {
    pub(crate) class: i32,
    pub(crate) value: Value,
}

pub(crate) struct Scene {
    pub(crate) nodes: BTreeMap<i64, Node>,
    pub(crate) transforms: BTreeMap<i64, i64>,
    /// The class of every object in the file, also of those that are not read.
    pub(crate) classes: BTreeMap<i64, i32>,
    game_object_types: BTreeMap<i64, usize>,
    pub(crate) unreadable_scripts: BTreeSet<i64>,
    changed: BTreeSet<i64>,
    added: BTreeMap<i64, usize>,
    reserved: BTreeSet<i64>,
    next_id: i64,
}

impl Scene {
    fn read(file: &SerializedFile<'_>, limits: &Limits) -> Result<Self> {
        Self::read_classes(file, limits, &[1, 4, 114, 115, 142, 224])
    }

    /// Reads the objects of the classes in `wanted`.
    pub(crate) fn read_classes(
        file: &SerializedFile<'_>,
        limits: &Limits,
        wanted: &[i32],
    ) -> Result<Self> {
        let mut scene = Self {
            nodes: BTreeMap::new(),
            transforms: BTreeMap::new(),
            classes: BTreeMap::new(),
            game_object_types: BTreeMap::new(),
            unreadable_scripts: BTreeSet::new(),
            changed: BTreeSet::new(),
            added: BTreeMap::new(),
            reserved: file.objects.iter().map(|object| object.path_id).collect(),
            next_id: 1,
        };
        for object in &file.objects {
            let class = file.object_type(object)?.class_id;
            scene.classes.insert(object.path_id, class);
            if !wanted.contains(&class) {
                continue;
            }
            let value = match file.read_object(object, limits) {
                Ok(value) => value,
                Err(Error::Unsupported(_)) if class == 114 => {
                    scene.unreadable_scripts.insert(object.path_id);
                    continue;
                }
                Err(error) => return Err(error),
            };
            if matches!(class, 4 | 224)
                && let Some(owner) = local(value.field("m_GameObject")?)?
                && scene.transforms.insert(owner, object.path_id).is_some()
            {
                return Err(bad("GameObject has multiple transforms"));
            }
            if class == 1 {
                scene
                    .game_object_types
                    .insert(object.path_id, object.type_index);
            }
            scene.nodes.insert(object.path_id, Node { class, value });
        }
        Ok(scene)
    }

    #[cfg(test)]
    pub(crate) fn empty() -> Self {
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

    fn node(&self, id: i64) -> Result<&Node> {
        self.nodes
            .get(&id)
            .ok_or_else(|| bad(format!("no scene object {id}")))
    }

    fn class(&self, id: i64) -> Result<i32> {
        Ok(self.node(id)?.class)
    }

    fn value(&self, id: i64) -> Result<&Value> {
        Ok(&self.node(id)?.value)
    }

    fn value_mut(&mut self, id: i64) -> Result<&mut Value> {
        self.changed.insert(id);
        self.nodes
            .get_mut(&id)
            .map(|node| &mut node.value)
            .ok_or_else(|| bad(format!("no scene object {id}")))
    }

    fn set(&mut self, id: i64, key: &str, value: Value) -> Result<()> {
        *self.value_mut(id)?.field_mut(key)? = value;
        Ok(())
    }

    fn transform(&self, game_object: i64) -> Result<i64> {
        self.transforms
            .get(&game_object)
            .copied()
            .ok_or_else(|| bad("missing transform"))
    }

    fn add(&mut self, class: i32, kind: usize, value: Value) -> Result<i64> {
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

    fn attach(&mut self, owner: i64, component: i64) -> Result<()> {
        array_mut(self.value_mut(owner)?.field_mut("m_Component")?)?
            .push(fields([("component", ptr(0, component))]));
        Ok(())
    }

    fn owner(&self, transform: i64) -> Result<i64> {
        local(self.value(transform)?.field("m_GameObject")?)?
            .ok_or_else(|| bad("Transform has no local GameObject"))
    }

    fn game_object(&self, transform: i64) -> Result<&Value> {
        self.value(self.owner(transform)?)
    }

    fn is_leaf(&self, transform: i64) -> Result<bool> {
        Ok(array(self.value(transform)?.field("m_Children")?)?.is_empty())
    }

    /// Whether nothing is on a GameObject but its transform and scripts, which
    /// are removed.
    fn is_marker(&self, game_object: i64) -> Result<bool> {
        for item in array(self.value(game_object)?.field("m_Component")?)? {
            let component = local(item.field("component")?)?;
            if !component.is_some_and(|id| {
                self.nodes.contains_key(&id) || self.unreadable_scripts.contains(&id)
            }) {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Lists the nodes from child upward, excluding the requested ancestor.
    fn path_to(&self, mut child: i64, ancestor: i64) -> Result<Option<Vec<i64>>> {
        let mut path = Vec::new();
        let mut seen = BTreeSet::new();
        while child != ancestor {
            if !seen.insert(child) {
                return Err(bad("cycle in Transform parents"));
            }
            if !matches!(self.class(child)?, 4 | 224) {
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

    fn relative_position(&self, path: &[i64]) -> Result<[f32; 3]> {
        let mut position = [0.0; 3];
        for &node in path {
            position = transform_position(self.value(node)?, position)?;
        }
        let position = position.map(|component| component as f32);
        if position.into_iter().all(f32::is_finite) {
            Ok(position)
        } else {
            Err(bad("trail point position is out of float range"))
        }
    }

    fn add_marker(
        &mut self,
        template: &Value,
        game_object_type: usize,
        rect_type: usize,
        parent: i64,
        label: &str,
        position: [f32; 3],
    ) -> Result<(i64, i64)> {
        let mut object = template.clone();
        *object.field_mut("m_Name")? = string(label);
        *object.field_mut("m_Component")? = Value::Array(Vec::new());
        if let Some(Value::U16(tag)) = object.get_mut("m_Tag") {
            *tag = 0;
        }
        let owner = self.add(1, game_object_type, object)?;
        let base = fields([
            ("m_GameObject", ptr(0, owner)),
            (
                "m_LocalRotation",
                fields([
                    ("x", Value::F32(0.0)),
                    ("y", Value::F32(0.0)),
                    ("z", Value::F32(0.0)),
                    ("w", Value::F32(1.0)),
                ]),
            ),
            ("m_LocalPosition", vector3(position)),
            ("m_LocalScale", vector3([1.0; 3])),
            ("m_Children", Value::Array(Vec::new())),
            ("m_Father", ptr(0, parent)),
        ]);
        let transform = self.add(224, rect_type, rect_transform(&base)?)?;
        self.transforms.insert(owner, transform);
        self.attach(owner, transform)?;
        array_mut(self.value_mut(parent)?.field_mut("m_Children")?)?.push(ptr(0, transform));
        Ok((owner, transform))
    }

    fn write(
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

fn object_bytes(file: &SerializedFile<'_>) -> Result<u64> {
    file.objects.iter().try_fold(0u64, |size, object| {
        size.checked_add(object.data.len() as u64)
            .ok_or_else(|| bad("object sizes overflow"))
    })
}

struct Trail {
    hand: usize,
    layout: TrailLayout,
    material: Value,
    color_type: i64,
    color: String,
    multiplier: String,
    length: i64,
}

enum TrailLayout {
    Existing([i64; 3]),
    New {
        hand: i64,
        bottom: [f32; 3],
        top: [f32; 3],
    },
}

impl Trail {
    fn read(
        scene: &Scene,
        file: &SerializedFile<'_>,
        limits: &Limits,
        source: i64,
        owner: Option<i64>,
        root: i64,
        used: &mut BTreeSet<i64>,
    ) -> Result<Self> {
        let owner = owner.ok_or_else(|| unsupported("trail has no local owner"))?;
        let owner_transform = scene.transform(owner)?;
        let parents = scene
            .path_to(owner_transform, root)?
            .ok_or_else(|| unsupported("CustomTrail is under neither saber hand"))?;
        let &hand_transform = parents
            .last()
            .ok_or_else(|| unsupported("CustomTrail is under neither saber hand"))?;
        let hand = match name(scene.game_object(hand_transform)?, "m_Name")? {
            "LeftSaber" => 0,
            "RightSaber" => 1,
            _ => return Err(unsupported("CustomTrail is under neither saber hand")),
        };
        let source = scene.value(source)?;
        if source.field("m_Enabled")?.as_i64() != Some(1) {
            return Err(unsupported("CustomTrail is disabled"));
        }
        let start = local(source.field("PointStart")?)?
            .ok_or_else(|| unsupported("missing local PointStart"))?;
        let end = local(source.field("PointEnd")?)?
            .ok_or_else(|| unsupported("missing local PointEnd"))?;
        if start == end {
            return Err(unsupported("trail points refer to the same transform"));
        }
        let bottom_path = scene
            .path_to(start, hand_transform)?
            .ok_or_else(|| unsupported("PointStart is outside its saber hand"))?;
        let top_path = scene
            .path_to(end, hand_transform)?
            .ok_or_else(|| unsupported("PointEnd is outside its saber hand"))?;
        let material = source.field("TrailMaterial")?;
        let material_id =
            local(material)?.ok_or_else(|| unsupported("missing local trail material"))?;
        if !file.object(material_id).is_some_and(|object| {
            file.object_type(object)
                .is_ok_and(|kind| kind.class_id == 21)
        }) {
            return Err(bad("trail material does not reference a Material"));
        }

        let color_type = integer(source, "colorType")?;
        let color = color_json(source.field("TrailColor")?)?;
        let multiplier = color_json(source.field("MultiplierColor")?)?;
        let length = integer(source, "Length")?;
        let existing = match (bottom_path.as_slice(), top_path.as_slice()) {
            ([bottom, guide], [top, other])
                if guide == other && scene.is_leaf(*bottom)? && scene.is_leaf(*top)? =>
            {
                let objects = [
                    scene.owner(*guide)?,
                    scene.owner(*bottom)?,
                    scene.owner(*top)?,
                ];
                let mut is_free = true;
                for object in objects {
                    is_free &= !used.contains(&object) && scene.is_marker(object)?;
                }
                is_free.then_some(objects)
            }
            _ => None,
        };
        let layout = if let Some(objects) = existing {
            used.extend(objects);
            TrailLayout::Existing(objects)
        } else {
            let hand_path = scene
                .path_to(hand_transform, root)?
                .ok_or_else(|| bad("saber hand has no prefab root"))?;
            for path in [&bottom_path, &top_path] {
                check_animation(scene, file, limits, path, &hand_path, root)?;
            }
            TrailLayout::New {
                hand: hand_transform,
                bottom: scene.relative_position(&bottom_path)?,
                top: scene.relative_position(&top_path)?,
            }
        };

        Ok(Self {
            hand,
            layout,
            material: material.clone(),
            color_type,
            color,
            multiplier,
            length,
        })
    }

    fn write(&self, scene: &mut Scene, types: &TrailTypes, id: usize) -> Result<()> {
        let json = format!(
            "{{\r\n  \"trailId\": {id},\r\n  \"colorType\": {},\r\n  \"trailColor\": {},\r\n  \"multiplierColor\": {},\r\n  \"length\": {},\r\n  \"whiteStep\": 0.0\r\n}}",
            self.color_type, self.color, self.multiplier, self.length
        );
        let [guide, bottom, top] = match self.layout {
            TrailLayout::Existing(objects) => {
                for (owner, label) in
                    objects
                        .into_iter()
                        .zip(["Trail", "Trail Bottom", "Trail Top"])
                {
                    scene.set(owner, "m_Name", string(label))?;
                    let id = scene.transform(owner)?;
                    let value = rect_transform(scene.value(id)?)?;
                    // Transform and RectTransform share the PPtr representation.
                    scene.nodes.insert(id, Node { class: 224, value });
                    scene.added.insert(id, types.rect);
                }
                objects
            }
            TrailLayout::New { hand, bottom, top } => {
                let template = scene.game_object(hand)?.clone();
                let kind = *scene
                    .game_object_types
                    .get(&scene.owner(hand)?)
                    .ok_or_else(|| bad("could not find saber hand GameObject type"))?;
                let (guide, guide_transform) =
                    scene.add_marker(&template, kind, types.rect, hand, "Trail", [0.0; 3])?;
                let (bottom, _) = scene.add_marker(
                    &template,
                    kind,
                    types.rect,
                    guide_transform,
                    "Trail Bottom",
                    bottom,
                )?;
                let (top, _) = scene.add_marker(
                    &template,
                    kind,
                    types.rect,
                    guide_transform,
                    "Trail Top",
                    top,
                )?;
                [guide, bottom, top]
            }
        };
        for (owner, json) in [
            (guide, json),
            (bottom, point_json(id, false)),
            (top, point_json(id, true)),
        ] {
            let canvas = scene.add(
                222,
                types.canvas,
                fields([
                    ("m_GameObject", ptr(0, owner)),
                    ("m_CullTransparentMesh", Value::Bool(false)),
                ]),
            )?;
            scene.attach(owner, canvas)?;
            let text = scene.add(114, types.text, text_component(owner, types, &json))?;
            scene.attach(owner, text)?;
        }
        let renderer = scene.add(
            23,
            types.mesh_renderer,
            mesh_renderer(guide, self.material.clone()),
        )?;
        scene.attach(guide, renderer)?;
        Ok(())
    }
}

fn vector3([x, y, z]: [f32; 3]) -> Value {
    fields([
        ("x", Value::F32(x)),
        ("y", Value::F32(y)),
        ("z", Value::F32(z)),
    ])
}

fn channel(value: &Value, key: &str) -> Result<f64> {
    value
        .field(key)?
        .as_f64()
        .filter(|n| n.is_finite())
        .ok_or_else(|| bad(format!("invalid Transform channel {key}")))
}

fn transform_position(transform: &Value, [px, py, pz]: [f64; 3]) -> Result<[f64; 3]> {
    let scale = transform.field("m_LocalScale")?;
    let [px, py, pz] = [
        px * channel(scale, "x")?,
        py * channel(scale, "y")?,
        pz * channel(scale, "z")?,
    ];
    let rotation = transform.field("m_LocalRotation")?;
    let (x, y, z, w) = (
        channel(rotation, "x")?,
        channel(rotation, "y")?,
        channel(rotation, "z")?,
        channel(rotation, "w")?,
    );
    // q * p * conjugate(q) / |q|² keeps rounded serialized unit quaternions
    // from introducing a second scale.
    let norm = x * x + y * y + z * z + w * w;
    if norm == 0.0 {
        return Err(bad("zero Transform quaternion"));
    }
    let (tx, ty, tz) = (
        2.0 * (y * pz - z * py),
        2.0 * (z * px - x * pz),
        2.0 * (x * py - y * px),
    );
    let position = transform.field("m_LocalPosition")?;
    Ok([
        channel(position, "x")? + px + (w * tx + y * tz - z * ty) / norm,
        channel(position, "y")? + py + (w * ty + z * tx - x * tz) / norm,
        channel(position, "z")? + pz + (w * tz + x * ty - y * tx) / norm,
    ])
}

/// Static markers follow the hand. Only animation of a transform below that
/// hand can change the position relative to the generated guide.
fn check_animation(
    scene: &Scene,
    file: &SerializedFile<'_>,
    limits: &Limits,
    path: &[i64],
    hand_path: &[i64],
    root: i64,
) -> Result<()> {
    if path.is_empty() {
        return Ok(());
    }
    let chain: Vec<_> = path
        .iter()
        .chain(hand_path)
        .copied()
        .chain([root])
        .collect();
    for (depth, transform) in chain.iter().copied().enumerate() {
        let game_object = scene.game_object(transform)?;
        let mut relevant = None;
        for item in array(game_object.field("m_Component")?)? {
            let Some(id) = local(item.field("component")?)? else {
                continue;
            };
            let Some(object) = file.object(id) else {
                continue;
            };
            let class = file.object_type(object)?.class_id;
            if !matches!(class, 95 | 111) {
                continue;
            }
            let component = file.read_object(object, limits)?;
            let clips = animation_clips(file, limits, class, &component)?;
            if clips.is_empty() {
                continue;
            }
            let paths = match &relevant {
                Some(paths) => paths,
                None => relevant.insert(binding_paths(scene, &chain, depth, path.len(), limits)?),
            };
            for id in clips {
                let clip = file
                    .object(id)
                    .ok_or_else(|| bad("missing AnimationClip"))?;
                if file.object_type(clip)?.class_id != 74 {
                    return Err(bad("animation reference is not an AnimationClip"));
                }
                let curves = file.read_object(clip, limits)?;
                if moves_point(&curves, paths)? {
                    return Err(unsupported(format!(
                        "trail point or its parent is animated by clip {id}"
                    )));
                }
            }
        }
    }
    Ok(())
}

fn animation_clips(
    file: &SerializedFile<'_>,
    limits: &Limits,
    class: i32,
    component: &Value,
) -> Result<BTreeSet<i64>> {
    let mut clips = BTreeSet::new();
    let mut include = |value: &Value| -> Result<()> {
        let reference = reference(value)?;
        if reference.path_id != 0 {
            if reference.file_id != 0 {
                return Err(unsupported(
                    "cannot check trail point animation from an external clip",
                ));
            }
            clips.insert(reference.path_id);
        }
        Ok(())
    };
    if class == 111 {
        include(component.field("m_Animation")?)?;
        for value in array(component.field("m_Animations")?)? {
            include(value)?;
        }
    } else {
        let controller = reference(component.field("m_Controller")?)?;
        if controller.path_id == 0 {
            return Ok(clips);
        }
        if controller.file_id != 0 {
            return Err(unsupported(
                "cannot check trail point animation from an external controller",
            ));
        }
        let object = file
            .object(controller.path_id)
            .ok_or_else(|| bad("missing AnimatorController"))?;
        if file.object_type(object)?.class_id != 91 {
            return Err(unsupported(
                "cannot check trail point animation from this controller type",
            ));
        }
        let controller = file.read_object(object, limits)?;
        for value in array(controller.field("m_AnimationClips")?)? {
            include(value)?;
        }
    }
    Ok(clips)
}

fn binding_paths(
    scene: &Scene,
    chain: &[i64],
    depth: usize,
    target_count: usize,
    limits: &Limits,
) -> Result<Vec<String>> {
    let mut paths = Vec::new();
    let mut path = String::new();
    let mut total = 0u64;
    for (index, &id) in chain.iter().enumerate().take(depth.saturating_add(1)).rev() {
        if index != depth {
            let segment = name(scene.game_object(id)?, "m_Name")?;
            let separator = index + 1 != depth;
            limits.check_unpacked(
                (path.len() as u64)
                    .saturating_add(segment.len() as u64)
                    .saturating_add(u64::from(separator)),
            )?;
            if separator {
                path.push('/');
            }
            path.push_str(segment);
        }
        if index < target_count {
            total = total
                .checked_add(path.len() as u64)
                .ok_or_else(|| Error::LimitExceeded("trail animation binding paths".into()))?;
            limits.check_unpacked(total)?;
            paths.push(path.clone());
        }
    }
    Ok(paths)
}

fn moves_point(clip: &Value, paths: &[String]) -> Result<bool> {
    for key in [
        "m_PositionCurves",
        "m_RotationCurves",
        "m_CompressedRotationCurves",
        "m_EulerCurves",
        "m_ScaleCurves",
        "m_FloatCurves",
    ] {
        let Some(curves) = clip.get(key) else {
            continue;
        };
        for curve in array(curves)? {
            if key == "m_FloatCurves" && !matches!(integer(curve, "classID")?, 4 | 224) {
                continue;
            }
            let path = name(curve, "path")?;
            if paths.iter().any(|target| target == path) {
                return Ok(true);
            }
        }
    }
    if let Some(bindings) = clip
        .get("m_ClipBindingConstant")
        .and_then(|value| value.get("genericBindings"))
    {
        let hashes: BTreeSet<_> = paths
            .iter()
            .map(|path| i64::from(binding_hash(path)))
            .collect();
        for binding in array(bindings)? {
            if matches!(integer(binding, "typeID")?, 4 | 224)
                && hashes.contains(&integer(binding, "path")?)
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

// Unity stores generic animation paths as CRC-32 values.
fn binding_hash(path: &str) -> u32 {
    let mut crc = !0u32;
    for byte in path.bytes() {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            let mask = 0u32.wrapping_sub(crc & 1);
            crc = (crc >> 1) ^ (0xedb8_8320 & mask);
        }
    }
    !crc
}

fn unsupported(message: impl Into<String>) -> Error {
    Error::Unsupported(message.into())
}

fn array(value: &Value) -> Result<&[Value]> {
    value.as_array().ok_or_else(|| bad("expected an array"))
}

fn point_json(id: usize, is_top: bool) -> String {
    format!("{{\r\n  \"isTop\": {is_top},\r\n  \"trailId\": {id}\r\n}}")
}

fn color_json(color: &Value) -> Result<String> {
    let [r, g, b, a] = ["r", "g", "b", "a"].map(|key| -> Result<String> {
        let Value::F32(value) = color.field(key)? else {
            return Err(bad("trail color channel is not a float"));
        };
        if !value.is_finite() {
            return Err(bad("nonfinite trail color"));
        }
        Ok(format!("{value:?}"))
    });
    let (r, g, b, a) = (r?, g?, b?, a?);
    Ok(format!(
        "{{\r\n    \"r\": {r},\r\n    \"g\": {g},\r\n    \"b\": {b},\r\n    \"a\": {a}\r\n  }}"
    ))
}

fn bad(message: impl Into<String>) -> Error {
    Error::Malformed(message.into())
}

pub(crate) fn reference(value: &Value) -> Result<TextureReference> {
    Ok(TextureReference {
        file_id: i32::try_from(integer(value, "m_FileID")?)
            .map_err(|_| bad("file ID out of range"))?,
        path_id: integer(value, "m_PathID")?,
    })
}

pub(crate) fn local(value: &Value) -> Result<Option<i64>> {
    let ptr = reference(value)?;
    Ok((ptr.file_id == 0 && ptr.path_id != 0).then_some(ptr.path_id))
}

fn integer(value: &Value, key: &str) -> Result<i64> {
    value
        .field(key)?
        .as_i64()
        .ok_or_else(|| bad(format!("{key} is not an integer")))
}

fn name<'a>(value: &'a Value, key: &str) -> Result<&'a str> {
    value
        .field(key)?
        .as_str()
        .ok_or_else(|| bad(format!("{key} is not UTF-8 text")))
}

fn note(report: &mut Vec<ReportEntry>, kind: &str, name: &str, fidelity: Fidelity, message: &str) {
    report.push(ReportEntry {
        kind: kind.into(),
        name: name.into(),
        fidelity,
        note: Some(message.into()),
    });
}

pub(crate) fn fields<const N: usize>(fields: [(&str, Value); N]) -> Value {
    Value::Struct(
        fields
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    )
}

pub(crate) fn ptr(file_id: i32, path_id: i64) -> Value {
    fields([
        ("m_FileID", Value::I32(file_id)),
        ("m_PathID", Value::I64(path_id)),
    ])
}

pub(crate) fn string(s: &str) -> Value {
    Value::String(s.as_bytes().to_vec())
}

fn array_mut(value: &mut Value) -> Result<&mut Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(bad("expected an array")),
    }
}
/// Produces deterministic package metadata with JSON string escaping.
/// When a cover texture exists, the archive writer must supply thumbnail.png.
/// Clear the cover reference if the archive writer cannot produce that file,
/// and report the lost cover in the conversion report.
pub fn package_json(
    descriptor: &WhackerDescriptor,
    pc_file_name: &str,
    android_file_name: &str,
) -> Result<String> {
    let cover = descriptor
        .cover_image
        .as_ref()
        .map_or("null".to_owned(), |_| "\"thumbnail.png\"".to_owned());
    Ok(format!(
        "{{\n  \"androidFileName\": {},\n  \"pcFileName\": {},\n  \"descriptor\": {{\n    \"objectName\": {},\n    \"author\": {},\n    \"description\": {},\n    \"coverImage\": {}\n  }},\n  \"config\": {{\n    \"hasTrail\": {}\n  }}\n}}",
        quote(android_file_name),
        quote(pc_file_name),
        quote(&descriptor.name),
        quote(&descriptor.author),
        quote(&descriptor.description),
        cover,
        descriptor.has_trail
    ))
}

fn quote(value: &str) -> String {
    let mut out = String::from("\"");
    for character in value.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c <= '\u{1f}' => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn rewrite_preload(asset: &mut Value, removed: &BTreeSet<i64>, added: &[i64]) -> Result<()> {
    let table = array_mut(asset.field_mut("m_PreloadTable")?)?;
    let mut offsets = Vec::with_capacity(table.len().saturating_add(1));
    let mut filtered = Vec::with_capacity(table.len());
    offsets.push(0);
    for entry in std::mem::take(table) {
        if !local(&entry)?.is_some_and(|id| removed.contains(&id)) {
            filtered.push(entry);
        }
        offsets.push(filtered.len());
    }
    let mut ranges = Vec::new();
    let Value::Map(container) = asset.field_mut("m_Container")? else {
        return Err(bad("AssetBundle container is not a map"));
    };
    for (key, entry) in container {
        let target = key.as_str() == Some(SABER);
        if target {
            *key = string(WHACKER);
        }
        let (start, end) = filtered_range(entry, &offsets)?;
        ranges.push((entry, start, end, target));
    }
    let position = ranges
        .iter()
        .find_map(|(_, _, end, target)| target.then_some(*end))
        .ok_or_else(|| bad("missing saber preload range"))?;
    for (entry, mut start, mut end, target) in ranges {
        if target {
            end = end
                .checked_add(added.len())
                .ok_or_else(|| bad("preload size overflows"))?;
        } else if start >= position {
            start = start
                .checked_add(added.len())
                .ok_or_else(|| bad("preload index overflows"))?;
            end = end
                .checked_add(added.len())
                .ok_or_else(|| bad("preload size overflows"))?;
        } else if end > position {
            return Err(Error::Unsupported(
                "overlapping saber preload ranges".into(),
            ));
        }
        set_range(entry, start, end)?;
    }
    // Unity normally leaves m_MainAsset empty. A nonempty range is another
    // consumer of the old table, so adjust it if it does not span insertion.
    if let Some(main) = asset.get_mut("m_MainAsset") {
        let (mut start, mut end) = filtered_range(main, &offsets)?;
        if start >= position && start != end {
            start = start
                .checked_add(added.len())
                .ok_or_else(|| bad("preload index overflows"))?;
            end = end
                .checked_add(added.len())
                .ok_or_else(|| bad("preload size overflows"))?;
        } else if end > position || (start != end && end == position) {
            end = end
                .checked_add(added.len())
                .ok_or_else(|| bad("preload size overflows"))?;
        }
        set_range(main, start, end)?;
    }
    filtered.splice(position..position, added.iter().map(|&id| ptr(0, id)));
    *asset.field_mut("m_PreloadTable")? = Value::Array(filtered);
    Ok(())
}

fn filtered_range(entry: &Value, offsets: &[usize]) -> Result<(usize, usize)> {
    let start = usize::try_from(integer(entry, "preloadIndex")?)
        .map_err(|_| bad("negative preload index"))?;
    let size = usize::try_from(integer(entry, "preloadSize")?)
        .map_err(|_| bad("negative preload size"))?;
    let end = start
        .checked_add(size)
        .ok_or_else(|| bad("preload range overflows"))?;
    let start = *offsets
        .get(start)
        .ok_or_else(|| bad("preload index out of bounds"))?;
    let end = *offsets
        .get(end)
        .ok_or_else(|| bad("preload end out of bounds"))?;
    Ok((start, end))
}

fn set_range(entry: &mut Value, start: usize, end: usize) -> Result<()> {
    *entry.field_mut("preloadIndex")? =
        Value::I32(i32::try_from(start).map_err(|_| bad("preload index out of range"))?);
    *entry.field_mut("preloadSize")? =
        Value::I32(i32::try_from(end - start).map_err(|_| bad("preload size out of range"))?);
    Ok(())
}

struct TrailTypes {
    text: usize,
    script: i64,
    font_file: i32,
    mesh_renderer: usize,
    canvas: usize,
    rect: usize,
}

type Field = (u8, &'static str, &'static str, i32, u32, u8, u16);

impl TrailTypes {
    fn add(file: &mut SerializedFile<'_>, scene: &mut Scene) -> Result<Self> {
        let script_type = add_type(file, 115, HASH_115, TREE_115, None, -1)?;
        let properties = Value::Struct(
            HASH_114
                .into_iter()
                .enumerate()
                .map(|(i, byte)| (format!("bytes[{i}]").into(), Value::U8(byte)))
                .collect(),
        );
        let script = scene.add(
            115,
            script_type,
            fields([
                ("m_Name", string("Text")),
                ("m_ExecutionOrder", Value::I32(0)),
                ("m_PropertiesHash", properties),
                ("m_ClassName", string("Text")),
                ("m_Namespace", string("UnityEngine.UI")),
                ("m_AssemblyName", string("UnityEngine.UI.dll")),
            ]),
        )?;
        let script_index =
            i16::try_from(file.script_types.len()).map_err(|_| bad("too many script types"))?;
        file.script_types.push(ScriptType {
            file_index: 0,
            path_id: script,
        });
        let font_external = External {
            asset_path: String::new(),
            guid: [0, 0, 0, 0, 0, 0, 0, 0, 14, 0, 0, 0, 0, 0, 0, 0],
            kind: 0,
            path: "Library/unity default resources".into(),
        };
        let font_index = match file
            .externals
            .iter()
            .position(|existing| *existing == font_external)
        {
            Some(index) => index,
            None => {
                let index = file.externals.len();
                file.externals.push(font_external);
                index
            }
        };
        let font_file = i32::try_from(font_index)
            .ok()
            .and_then(|index| index.checked_add(1))
            .ok_or_else(|| bad("too many external files"))?;
        Ok(Self {
            text: add_type(file, 114, HASH_114, TREE_114, TEXT_SCRIPT_ID, script_index)?,
            script,
            font_file,
            mesh_renderer: add_type(file, 23, HASH_23, TREE_23, None, -1)?,
            canvas: add_type(file, 222, HASH_222, TREE_222, None, -1)?,
            rect: add_type(file, 224, HASH_224, TREE_224, None, -1)?,
        })
    }
}

fn add_type(
    file: &mut SerializedFile<'_>,
    class_id: i32,
    type_hash: [u8; 16],
    rows: &[Field],
    script_id: Option<[u8; 16]>,
    script_type_index: i16,
) -> Result<usize> {
    if script_id.is_none()
        && let Some(index) = file.types.iter().position(|kind| {
            kind.class_id == class_id && kind.type_hash == type_hash && kind.tree.is_some()
        })
    {
        return Ok(index);
    }
    file.add_type(SerializedType {
        class_id,
        type_hash,
        script_id,
        script_type_index,
        is_stripped: false,
        tree: Some(SerializedFile::build_type_tree(rows)?),
        dependencies: Vec::new(),
        ref_name: None,
    })
}

fn vector2(x: f32, y: f32) -> Value {
    fields([("x", Value::F32(x)), ("y", Value::F32(y))])
}

fn rect_transform(transform: &Value) -> Result<Value> {
    Ok(fields([
        ("m_GameObject", transform.field("m_GameObject")?.clone()),
        (
            "m_LocalRotation",
            transform.field("m_LocalRotation")?.clone(),
        ),
        (
            "m_LocalPosition",
            transform.field("m_LocalPosition")?.clone(),
        ),
        ("m_LocalScale", transform.field("m_LocalScale")?.clone()),
        ("m_Children", transform.field("m_Children")?.clone()),
        ("m_Father", transform.field("m_Father")?.clone()),
        ("m_AnchorMin", vector2(0.5, 0.5)),
        ("m_AnchorMax", vector2(0.5, 0.5)),
        ("m_AnchoredPosition", vector2(0.0, 0.0)),
        ("m_SizeDelta", vector2(100.0, 100.0)),
        ("m_Pivot", vector2(0.5, 0.5)),
    ]))
}

fn text_component(owner: i64, types: &TrailTypes, json: &str) -> Value {
    fields([
        ("m_GameObject", ptr(0, owner)),
        ("m_Enabled", Value::U8(0)),
        ("m_Script", ptr(0, types.script)),
        ("m_Name", string("")),
        ("m_Material", ptr(0, 0)),
        (
            "m_Color",
            fields(["r", "g", "b", "a"].map(|key| (key, Value::F32(1.0)))),
        ),
        ("m_RaycastTarget", Value::U8(1)),
        ("m_Maskable", Value::U8(1)),
        (
            "m_OnCullStateChanged",
            fields([(
                "m_PersistentCalls",
                fields([("m_Calls", Value::Array(Vec::new()))]),
            )]),
        ),
        (
            "m_FontData",
            fields([
                ("m_Font", ptr(types.font_file, 10102)),
                ("m_FontSize", Value::I32(0)),
                ("m_FontStyle", Value::I32(0)),
                ("m_BestFit", Value::U8(0)),
                ("m_MinSize", Value::I32(0)),
                ("m_MaxSize", Value::I32(40)),
                ("m_Alignment", Value::I32(0)),
                ("m_AlignByGeometry", Value::U8(0)),
                ("m_RichText", Value::U8(1)),
                ("m_HorizontalOverflow", Value::I32(0)),
                ("m_VerticalOverflow", Value::I32(0)),
                ("m_LineSpacing", Value::F32(1.0)),
            ]),
        ),
        ("m_Text", string(json)),
    ])
}

fn mesh_renderer(owner: i64, material: Value) -> Value {
    let tiling = fields([
        ("x", Value::F32(1.0)),
        ("y", Value::F32(1.0)),
        ("z", Value::F32(0.0)),
        ("w", Value::F32(0.0)),
    ]);
    fields([
        ("m_GameObject", ptr(0, owner)),
        ("m_Enabled", Value::Bool(true)),
        ("m_CastShadows", Value::U8(1)),
        ("m_ReceiveShadows", Value::U8(1)),
        ("m_DynamicOccludee", Value::U8(1)),
        ("m_MotionVectors", Value::U8(1)),
        ("m_LightProbeUsage", Value::U8(1)),
        ("m_ReflectionProbeUsage", Value::U8(1)),
        ("m_RayTracingMode", Value::U8(2)),
        ("m_RenderingLayerMask", Value::U32(1)),
        ("m_RendererPriority", Value::I32(0)),
        ("m_LightmapIndex", Value::U16(u16::MAX)),
        ("m_LightmapIndexDynamic", Value::U16(u16::MAX)),
        ("m_LightmapTilingOffset", tiling.clone()),
        ("m_LightmapTilingOffsetDynamic", tiling),
        ("m_Materials", Value::Array(vec![material])),
        (
            "m_StaticBatchInfo",
            fields([
                ("firstSubMesh", Value::U16(0)),
                ("subMeshCount", Value::U16(0)),
            ]),
        ),
        ("m_StaticBatchRoot", ptr(0, 0)),
        ("m_ProbeAnchor", ptr(0, 0)),
        ("m_LightProbeVolumeOverride", ptr(0, 0)),
        ("m_SortingLayerID", Value::I32(0)),
        ("m_SortingLayer", Value::I16(0)),
        ("m_SortingOrder", Value::I16(0)),
        ("m_AdditionalVertexStreams", ptr(0, 0)),
    ])
}

// Release-player schemas measured in the paired Unity 2019.3 whacker bundles.
// These rows are field definitions. The component payloads are constructed above.
const HASH_114: [u8; 16] = [
    174, 182, 47, 114, 156, 82, 200, 20, 222, 200, 108, 71, 220, 172, 20, 113,
];
const TEXT_SCRIPT_ID: Option<[u8; 16]> = Some([
    175, 209, 60, 26, 84, 203, 224, 71, 105, 103, 53, 111, 187, 104, 172, 57,
]);
const TREE_114: &[Field] = &[
    (0, "MonoBehaviour", "Base", -1, 32768, 0, 1),
    (1, "PPtr<GameObject>", "m_GameObject", 12, 65, 0, 1),
    (2, "int", "m_FileID", 4, 65, 0, 1),
    (2, "SInt64", "m_PathID", 8, 65, 0, 1),
    (1, "UInt8", "m_Enabled", 1, 16641, 0, 1),
    (1, "PPtr<MonoScript>", "m_Script", 12, 0, 0, 1),
    (2, "int", "m_FileID", 4, 8388609, 0, 1),
    (2, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (1, "string", "m_Name", -1, 557057, 0, 1),
    (2, "Array", "Array", -1, 540673, 1, 1),
    (3, "int", "size", 4, 524289, 0, 1),
    (3, "char", "data", 1, 524289, 0, 1),
    (1, "PPtr<$Material>", "m_Material", 12, 0, 0, 1),
    (2, "int", "m_FileID", 4, 8388609, 0, 1),
    (2, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (1, "ColorRGBA", "m_Color", 16, 2097152, 0, 1),
    (2, "float", "r", 4, 2097153, 0, 1),
    (2, "float", "g", 4, 2097153, 0, 1),
    (2, "float", "b", 4, 2097153, 0, 1),
    (2, "float", "a", 4, 2097153, 0, 1),
    (1, "UInt8", "m_RaycastTarget", 1, 16640, 0, 1),
    (1, "UInt8", "m_Maskable", 1, 16640, 0, 1),
    (
        1,
        "CullStateChangedEvent",
        "m_OnCullStateChanged",
        -1,
        32768,
        0,
        1,
    ),
    (
        2,
        "PersistentCallGroup",
        "m_PersistentCalls",
        -1,
        32768,
        0,
        1,
    ),
    (3, "PersistentCall", "m_Calls", -1, 32768, 0, 1),
    (4, "Array", "Array", -1, 32768, 1, 1),
    (5, "int", "size", 4, 0, 0, 1),
    (5, "PersistentCall", "data", -1, 32768, 0, 1),
    (6, "PPtr<$Object>", "m_Target", 12, 0, 0, 1),
    (7, "int", "m_FileID", 4, 8388609, 0, 1),
    (7, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (6, "string", "m_MethodName", -1, 32768, 0, 1),
    (7, "Array", "Array", -1, 16385, 1, 1),
    (8, "int", "size", 4, 1, 0, 1),
    (8, "char", "data", 1, 1, 0, 1),
    (6, "int", "m_Mode", 4, 0, 0, 1),
    (6, "ArgumentCache", "m_Arguments", -1, 32768, 0, 1),
    (7, "PPtr<$Object>", "m_ObjectArgument", 12, 0, 0, 1),
    (8, "int", "m_FileID", 4, 8388609, 0, 1),
    (8, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (
        7,
        "string",
        "m_ObjectArgumentAssemblyTypeName",
        -1,
        32768,
        0,
        1,
    ),
    (8, "Array", "Array", -1, 16385, 1, 1),
    (9, "int", "size", 4, 1, 0, 1),
    (9, "char", "data", 1, 1, 0, 1),
    (7, "int", "m_IntArgument", 4, 0, 0, 1),
    (7, "float", "m_FloatArgument", 4, 0, 0, 1),
    (7, "string", "m_StringArgument", -1, 32768, 0, 1),
    (8, "Array", "Array", -1, 16385, 1, 1),
    (9, "int", "size", 4, 1, 0, 1),
    (9, "char", "data", 1, 1, 0, 1),
    (7, "UInt8", "m_BoolArgument", 1, 16640, 0, 1),
    (6, "int", "m_CallState", 4, 0, 0, 1),
    (1, "FontData", "m_FontData", 47, 32768, 0, 1),
    (2, "PPtr<$Font>", "m_Font", 12, 0, 0, 1),
    (3, "int", "m_FileID", 4, 8388609, 0, 1),
    (3, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (2, "int", "m_FontSize", 4, 0, 0, 1),
    (2, "int", "m_FontStyle", 4, 0, 0, 1),
    (2, "UInt8", "m_BestFit", 1, 16640, 0, 1),
    (2, "int", "m_MinSize", 4, 0, 0, 1),
    (2, "int", "m_MaxSize", 4, 0, 0, 1),
    (2, "int", "m_Alignment", 4, 0, 0, 1),
    (2, "UInt8", "m_AlignByGeometry", 1, 16640, 0, 1),
    (2, "UInt8", "m_RichText", 1, 16640, 0, 1),
    (2, "int", "m_HorizontalOverflow", 4, 0, 0, 1),
    (2, "int", "m_VerticalOverflow", 4, 0, 0, 1),
    (2, "float", "m_LineSpacing", 4, 0, 0, 1),
    (1, "string", "m_Text", -1, 32768, 0, 1),
    (2, "Array", "Array", -1, 16385, 1, 1),
    (3, "int", "size", 4, 1, 0, 1),
    (3, "char", "data", 1, 1, 0, 1),
];
const HASH_115: [u8; 16] = [
    244, 110, 142, 48, 236, 194, 147, 73, 63, 24, 171, 39, 19, 66, 16, 238,
];
const TREE_115: &[Field] = &[
    (0, "MonoScript", "Base", -1, 32768, 0, 5),
    (1, "string", "m_Name", -1, 557057, 0, 1),
    (2, "Array", "Array", -1, 540673, 1, 1),
    (3, "int", "size", 4, 524289, 0, 1),
    (3, "char", "data", 1, 524289, 0, 1),
    (1, "int", "m_ExecutionOrder", 4, 16, 0, 1),
    (1, "Hash128", "m_PropertiesHash", 16, 16, 0, 1),
    (2, "UInt8", "bytes[0]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[1]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[2]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[3]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[4]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[5]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[6]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[7]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[8]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[9]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[10]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[11]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[12]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[13]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[14]", 1, 16, 0, 1),
    (2, "UInt8", "bytes[15]", 1, 16, 0, 1),
    (1, "string", "m_ClassName", -1, 32784, 0, 1),
    (2, "Array", "Array", -1, 16401, 1, 1),
    (3, "int", "size", 4, 17, 0, 1),
    (3, "char", "data", 1, 17, 0, 1),
    (1, "string", "m_Namespace", -1, 32784, 0, 1),
    (2, "Array", "Array", -1, 16401, 1, 1),
    (3, "int", "size", 4, 17, 0, 1),
    (3, "char", "data", 1, 17, 0, 1),
    (1, "string", "m_AssemblyName", -1, 32784, 0, 1),
    (2, "Array", "Array", -1, 16401, 1, 1),
    (3, "int", "size", 4, 17, 0, 1),
    (3, "char", "data", 1, 17, 0, 1),
];
const HASH_23: [u8; 16] = [
    109, 167, 11, 27, 110, 78, 253, 84, 26, 218, 130, 176, 156, 59, 92, 139,
];
const TREE_23: &[Field] = &[
    (0, "MeshRenderer", "Base", -1, 32768, 0, 1),
    (1, "PPtr<GameObject>", "m_GameObject", 12, 65, 0, 1),
    (2, "int", "m_FileID", 4, 65, 0, 1),
    (2, "SInt64", "m_PathID", 8, 65, 0, 1),
    (1, "bool", "m_Enabled", 1, 1, 0, 1),
    (1, "UInt8", "m_CastShadows", 1, 0, 0, 1),
    (1, "UInt8", "m_ReceiveShadows", 1, 256, 0, 1),
    (1, "UInt8", "m_DynamicOccludee", 1, 256, 0, 1),
    (1, "UInt8", "m_MotionVectors", 1, 0, 0, 1),
    (1, "UInt8", "m_LightProbeUsage", 1, 0, 0, 1),
    (1, "UInt8", "m_ReflectionProbeUsage", 1, 0, 0, 1),
    (1, "UInt8", "m_RayTracingMode", 1, 16384, 0, 1),
    (1, "unsigned int", "m_RenderingLayerMask", 4, 0, 0, 1),
    (1, "int", "m_RendererPriority", 4, 0, 0, 1),
    (1, "UInt16", "m_LightmapIndex", 2, 8388609, 0, 1),
    (1, "UInt16", "m_LightmapIndexDynamic", 2, 8388609, 0, 1),
    (1, "Vector4f", "m_LightmapTilingOffset", 16, 10485761, 0, 1),
    (2, "float", "x", 4, 10485761, 0, 1),
    (2, "float", "y", 4, 10485761, 0, 1),
    (2, "float", "z", 4, 10485761, 0, 1),
    (2, "float", "w", 4, 10485761, 0, 1),
    (
        1,
        "Vector4f",
        "m_LightmapTilingOffsetDynamic",
        16,
        10485761,
        0,
        1,
    ),
    (2, "float", "x", 4, 10485761, 0, 1),
    (2, "float", "y", 4, 10485761, 0, 1),
    (2, "float", "z", 4, 10485761, 0, 1),
    (2, "float", "w", 4, 10485761, 0, 1),
    (1, "vector", "m_Materials", -1, 32768, 0, 1),
    (2, "Array", "Array", -1, 16384, 1, 1),
    (3, "int", "size", 4, 0, 0, 1),
    (3, "PPtr<Material>", "data", 12, 0, 0, 1),
    (4, "int", "m_FileID", 4, 8388609, 0, 1),
    (4, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (1, "StaticBatchInfo", "m_StaticBatchInfo", 4, 1, 0, 1),
    (2, "UInt16", "firstSubMesh", 2, 1, 0, 1),
    (2, "UInt16", "subMeshCount", 2, 1, 0, 1),
    (1, "PPtr<Transform>", "m_StaticBatchRoot", 12, 1, 0, 1),
    (2, "int", "m_FileID", 4, 8388609, 0, 1),
    (2, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (1, "PPtr<Transform>", "m_ProbeAnchor", 12, 0, 0, 1),
    (2, "int", "m_FileID", 4, 8388609, 0, 1),
    (2, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (
        1,
        "PPtr<GameObject>",
        "m_LightProbeVolumeOverride",
        12,
        16384,
        0,
        1,
    ),
    (2, "int", "m_FileID", 4, 8388609, 0, 1),
    (2, "SInt64", "m_PathID", 8, 8388609, 0, 1),
    (1, "int", "m_SortingLayerID", 4, 8388609, 0, 1),
    (1, "SInt16", "m_SortingLayer", 2, 1, 0, 1),
    (1, "SInt16", "m_SortingOrder", 2, 16385, 0, 1),
    (1, "PPtr<Mesh>", "m_AdditionalVertexStreams", 12, 1, 0, 1),
    (2, "int", "m_FileID", 4, 8388609, 0, 1),
    (2, "SInt64", "m_PathID", 8, 8388609, 0, 1),
];
const HASH_222: [u8; 16] = [
    87, 80, 229, 144, 78, 32, 225, 233, 183, 104, 66, 77, 135, 4, 161, 13,
];
const TREE_222: &[Field] = &[
    (0, "CanvasRenderer", "Base", 13, 0, 0, 1),
    (1, "PPtr<GameObject>", "m_GameObject", 12, 65, 0, 1),
    (2, "int", "m_FileID", 4, 65, 0, 1),
    (2, "SInt64", "m_PathID", 8, 65, 0, 1),
    (1, "bool", "m_CullTransparentMesh", 1, 8388608, 0, 1),
];
const HASH_224: [u8; 16] = [
    126, 5, 7, 129, 208, 140, 169, 209, 11, 199, 75, 235, 126, 145, 195, 181,
];
const TREE_224: &[Field] = &[
    (0, "RectTransform", "Base", -1, 32768, 0, 1),
    (1, "PPtr<GameObject>", "m_GameObject", 12, 65, 0, 1),
    (2, "int", "m_FileID", 4, 65, 0, 1),
    (2, "SInt64", "m_PathID", 8, 65, 0, 1),
    (1, "Quaternionf", "m_LocalRotation", 16, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (2, "float", "z", 4, 2097152, 0, 1),
    (2, "float", "w", 4, 2097152, 0, 1),
    (1, "Vector3f", "m_LocalPosition", 12, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (2, "float", "z", 4, 2097152, 0, 1),
    (1, "Vector3f", "m_LocalScale", 12, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (2, "float", "z", 4, 2097152, 0, 1),
    (1, "vector", "m_Children", -1, 32833, 0, 1),
    (2, "Array", "Array", -1, 16449, 1, 1),
    (3, "int", "size", 4, 65, 0, 1),
    (3, "PPtr<Transform>", "data", 12, 65, 0, 1),
    (4, "int", "m_FileID", 4, 65, 0, 1),
    (4, "SInt64", "m_PathID", 8, 65, 0, 1),
    (1, "PPtr<Transform>", "m_Father", 12, 1, 0, 1),
    (2, "int", "m_FileID", 4, 1, 0, 1),
    (2, "SInt64", "m_PathID", 8, 1, 0, 1),
    (1, "Vector2f", "m_AnchorMin", 8, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (1, "Vector2f", "m_AnchorMax", 8, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (1, "Vector2f", "m_AnchoredPosition", 8, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (1, "Vector2f", "m_SizeDelta", 8, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
    (1, "Vector2f", "m_Pivot", 8, 2097152, 0, 1),
    (2, "float", "x", 4, 2097152, 0, 1),
    (2, "float", "y", 4, 2097152, 0, 1),
];

#[cfg(test)]
mod tests {
    use super::*;

    fn test_transform(
        parent: i64,
        position: [f32; 3],
        scale: [f32; 3],
        [x, y, z, w]: [f32; 4],
    ) -> Node {
        Node {
            class: 4,
            value: fields([
                ("m_Father", ptr(0, parent)),
                ("m_LocalPosition", vector3(position)),
                ("m_LocalScale", vector3(scale)),
                (
                    "m_LocalRotation",
                    fields([
                        ("x", Value::F32(x)),
                        ("y", Value::F32(y)),
                        ("z", Value::F32(z)),
                        ("w", Value::F32(w)),
                    ]),
                ),
            ]),
        }
    }

    #[test]
    fn legacy_descriptor_defaults_only_optional_metadata() {
        let legacy = fields([
            ("SaberName", string("Old saber")),
            ("AuthorName", string("Maker")),
        ]);
        let (descriptor, cover) = read_descriptor(&legacy).unwrap();
        assert_eq!(descriptor.name, "Old saber");
        assert_eq!(descriptor.author, "Maker");
        assert!(descriptor.description.is_empty());
        assert_eq!(cover, None);
        assert!(read_descriptor(&fields([("SaberName", string("Old saber"))])).is_err());
        let wrong_cover = fields([
            ("SaberName", string("Old saber")),
            ("AuthorName", string("Maker")),
            ("CoverImage", string("not a reference")),
        ]);
        assert!(read_descriptor(&wrong_cover).is_err());
    }

    #[test]
    fn nested_point_is_composed_in_hand_space() {
        let identity = [0.0, 0.0, 0.0, 1.0];
        // The hand position is deliberately nonzero. Parent scales (1,2,3)
        // to (2,6,12), rotates about Z by 90 degrees, then adds (10,20,30).
        let scene = fixture_scene(BTreeMap::from([
            (1, test_transform(0, [100.0; 3], [2.0; 3], identity)),
            (
                2,
                test_transform(1, [10.0, 20.0, 30.0], [2.0, 3.0, 4.0], [0.0, 0.0, 0.5, 0.5]),
            ),
            (3, test_transform(2, [1.0, 2.0, 3.0], [9.0; 3], identity)),
        ]));
        let path = scene.path_to(3, 1).unwrap().unwrap();
        assert_eq!(path, [3, 2]);
        assert_eq!(scene.relative_position(&path).unwrap(), [4.0, 22.0, 42.0]);
    }

    #[test]
    fn point_in_the_other_hand_is_outside() {
        let identity = [0.0, 0.0, 0.0, 1.0];
        let scene = fixture_scene(BTreeMap::from([
            (1, test_transform(0, [0.0; 3], [1.0; 3], identity)),
            (2, test_transform(1, [0.0; 3], [1.0; 3], identity)),
            (3, test_transform(1, [0.0; 3], [1.0; 3], identity)),
            (4, test_transform(3, [0.0; 3], [1.0; 3], identity)),
        ]));
        assert_eq!(scene.path_to(4, 2).unwrap(), None);
        assert_eq!(scene.path_to(4, 3).unwrap(), Some(vec![4]));
    }

    #[test]
    fn animation_matching_uses_transform_bindings_on_the_point_path() {
        let binding = |type_id| {
            fields([
                ("path", Value::U32(binding_hash("Guide/Point"))),
                ("typeID", Value::I32(type_id)),
            ])
        };
        let clip = |type_id| {
            fields([(
                "m_ClipBindingConstant",
                fields([("genericBindings", Value::Array(vec![binding(type_id)]))]),
            )])
        };
        assert!(moves_point(&clip(4), &["Guide/Point".into()]).unwrap());
        assert!(!moves_point(&clip(23), &["Guide/Point".into()]).unwrap());
        assert!(!moves_point(&clip(4), &["Another/Point".into()]).unwrap());
    }

    fn fixture_scene(nodes: BTreeMap<i64, Node>) -> Scene {
        Scene {
            nodes,
            transforms: BTreeMap::new(),
            classes: BTreeMap::new(),
            game_object_types: BTreeMap::new(),
            unreadable_scripts: BTreeSet::new(),
            changed: BTreeSet::new(),
            added: BTreeMap::new(),
            reserved: BTreeSet::new(),
            next_id: 10,
        }
    }

    #[test]
    fn a_marker_has_only_a_transform_and_scripts() {
        let object = |components: [i64; 3]| {
            let entry = |id| fields([("component", ptr(0, id))]);
            let components = components.map(entry).to_vec();
            Node {
                class: 1,
                value: fields([("m_Component", Value::Array(components))]),
            }
        };
        let transform = test_transform(0, [0.0; 3], [1.0; 3], [0.0, 0.0, 0.0, 1.0]);
        let script = Node {
            class: 114,
            value: fields([]),
        };
        let mut scene = fixture_scene(BTreeMap::from([
            (1, object([3, 4, 5])),
            (2, object([3, 4, 6])),
            (3, transform),
            (4, script),
        ]));
        scene.unreadable_scripts.insert(5);
        assert!(scene.is_marker(1).unwrap());
        assert!(!scene.is_marker(2).unwrap(), "6 could be a MeshRenderer");
    }

    #[test]
    fn package_json_escapes_and_uses_whacker_field_names() {
        let descriptor = WhackerDescriptor {
            name: "a\"b".into(),
            author: "c\\d".into(),
            description: "line\nnext".into(),
            cover_image: None,
            has_trail: true,
        };
        let json = package_json(&descriptor, "pc\"name", "android").unwrap();
        assert!(json.contains("\"androidFileName\": \"android\""));
        assert!(json.contains("\"pcFileName\": \"pc\\\"name\""));
        assert!(json.contains("\"objectName\": \"a\\\"b\""));
        assert!(json.contains("\"hasTrail\": true"));
    }

    #[test]
    fn preload_keeps_other_ranges_and_removes_inactive_scripts() {
        let entry = |start, size, id| {
            fields([
                ("preloadIndex", Value::I32(start)),
                ("preloadSize", Value::I32(size)),
                ("asset", ptr(0, id)),
            ])
        };
        let mut bundle = fields([
            (
                "m_PreloadTable",
                Value::Array(vec![ptr(0, 8), ptr(0, 9), ptr(0, 10)]),
            ),
            (
                "m_Container",
                Value::Map(vec![
                    (string(SABER), entry(0, 2, 8)),
                    (string("other"), entry(2, 1, 10)),
                ]),
            ),
            ("m_MainAsset", entry(0, 0, 0)),
        ]);
        rewrite_preload(&mut bundle, &BTreeSet::from([9]), &[11, 12]).unwrap();
        let table = bundle.field("m_PreloadTable").unwrap().as_array().unwrap();
        assert_eq!(table, [ptr(0, 8), ptr(0, 11), ptr(0, 12), ptr(0, 10)]);
        let container = bundle.field("m_Container").unwrap();
        assert_eq!(container.field(WHACKER).unwrap(), &entry(0, 3, 8));
        assert_eq!(container.field("other").unwrap(), &entry(3, 1, 10));
        assert!(filtered_range(&entry(4, 2, 8), &[0, 1]).is_err());
        assert!(filtered_range(&entry(-1, 0, 8), &[0]).is_err());
    }

    #[test]
    fn trail_json_preserves_float_shape_and_rejects_bad_channels() {
        let color = |r| {
            fields([
                ("r", Value::F32(r)),
                ("g", Value::F32(1.0)),
                ("b", Value::F32(0.25)),
                ("a", Value::F32(1.0)),
            ])
        };
        assert_eq!(
            color_json(&color(0.0)).unwrap(),
            "{\r\n    \"r\": 0.0,\r\n    \"g\": 1.0,\r\n    \"b\": 0.25,\r\n    \"a\": 1.0\r\n  }"
        );
        assert!(color_json(&color(f32::INFINITY)).is_err());
        assert!(color_json(&Value::I32(0)).is_err());
        assert_eq!(
            point_json(1, true),
            "{\r\n  \"isTop\": true,\r\n  \"trailId\": 1\r\n}"
        );
    }
}
