//! Describes a PC Custom Avatars prefab without changing it.
//!
//! A converted avatar keeps its meshes and materials, but the scripts that say
//! how to drive it exist only in Beat Saber on PC. This reads what they hold,
//! so that a mod can do their work.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Limits, Result};
use bundle_fairy_unity::{Bundle, SerializedFile, Value};
use serde::Serialize;

use crate::convert::IS_SERIALIZED;
use crate::package::thumbnail;
use crate::whacker::{Scene, TextureReference, cover_texture, local, reference};

/// Version of [`AvatarDescription`].
pub const AVATAR_SCHEMA: u32 = 1;

const PREFAB: &str = "assets/_customavatar.prefab";

const GAME_OBJECT: i32 = 1;
const TRANSFORM: i32 = 4;
const MESH_RENDERER: i32 = 23;
const ANIMATOR: i32 = 95;
const BEHAVIOUR: i32 = 114;
const MONO_SCRIPT: i32 = 115;
const SKINNED_MESH_RENDERER: i32 = 137;
const ASSET_BUNDLE: i32 = 142;
const RECT_TRANSFORM: i32 = 224;

/// Guide meshes that Beat Saber on PC never draws are on this layer.
const HIDDEN_LAYER: i64 = 24;

/// Where an object is below the prefab root: the index of each child to take.
/// The root itself is empty. Names do not identify objects, they repeat.
pub type NodePath = Vec<u32>;

/// What [`describe_avatar`] returns.
#[derive(Debug)]
pub struct Avatar {
    pub description: AvatarDescription,
    /// The cover picture, if the avatar has one that can be decoded.
    pub cover_png: Option<Vec<u8>>,
}

/// What a PC avatar's scripts say about it.
#[derive(Debug, Serialize)]
pub struct AvatarDescription {
    pub schema: u32,
    pub name: String,
    pub author: String,
    /// Whether the avatar may be scaled to the player's size.
    pub height_calibration: bool,
    pub tracked: TrackedPoints,
    /// How to move the skeleton. Without it, only the tracked points move.
    pub rig: Option<AvatarRig>,
    /// Objects the player must not see, with everything below them.
    pub first_person_exclude: Vec<NodePath>,
    /// Renderers that are never drawn.
    pub hidden: Vec<NodePath>,
    /// Scripts that are not carried over, and how many of each there are.
    pub dropped: BTreeMap<String, u32>,
}

/// The children of the root that follow the headset, controllers and trackers.
#[derive(Debug, Default, Serialize)]
pub struct TrackedPoints {
    pub head: Option<NodePath>,
    pub left_hand: Option<NodePath>,
    pub right_hand: Option<NodePath>,
    pub body: Option<NodePath>,
    pub pelvis: Option<NodePath>,
    pub left_leg: Option<NodePath>,
    pub right_leg: Option<NodePath>,
}

#[derive(Debug, Serialize)]
pub struct AvatarRig {
    /// The object with the skeleton's Animator.
    pub animator: NodePath,
    /// Bones by FinalIK reference name. Empty if only the Animator knows them.
    pub bones: BTreeMap<String, NodePath>,
    /// IK targets: `head`, `leftHand`, `rightHand` and so on.
    pub targets: BTreeMap<String, NodePath>,
    /// VRIK solver numbers, such as `spine.minHeadHeight` or `plantFeet`.
    pub solver: BTreeMap<String, f32>,
}

/// Describes the avatar in a PC `.avatar` bundle.
pub fn describe_avatar(input: &[u8], limits: &Limits) -> Result<Avatar> {
    let bundle = Bundle::parse(input, limits)?;
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), limits)?;
        let scene = Scene::read_classes(
            &file,
            limits,
            &[
                GAME_OBJECT,
                TRANSFORM,
                ANIMATOR,
                BEHAVIOUR,
                MONO_SCRIPT,
                ASSET_BUNDLE,
                RECT_TRANSFORM,
            ],
        )?;
        let root = match find_prefab(&scene) {
            Ok(root) => root,
            Err(Error::Unsupported(_)) => continue,
            Err(error) => return Err(error),
        };
        let (description, cover) = describe(&scene, root, limits)?;
        // A cover that cannot be decoded is no reason to refuse the avatar.
        let cover_png = match cover {
            Some(cover) => cover_texture(&file, limits, cover)
                .ok()
                .flatten()
                .and_then(|cover| thumbnail(&bundle, &file, cover, limits).ok()),
            None => None,
        };
        return Ok(Avatar {
            description,
            cover_png,
        });
    }
    Err(not_an_avatar())
}

fn not_an_avatar() -> Error {
    Error::Unsupported(format!("not a Custom Avatars bundle: no {PREFAB}"))
}

fn find_prefab(scene: &Scene) -> Result<i64> {
    for node in scene.nodes.values() {
        if node.class != ASSET_BUNDLE {
            continue;
        }
        if let Some(asset) = node
            .value
            .get("m_Container")
            .and_then(|container| container.get(PREFAB))
        {
            let root = local(asset.field("asset")?)?;
            return root
                .filter(|root| scene.classes.get(root) == Some(&GAME_OBJECT))
                .ok_or_else(|| Error::Malformed("the avatar prefab is not a GameObject".into()));
        }
    }
    Err(not_an_avatar())
}

/// The objects of the prefab, and where each one is.
struct Prefab<'a> {
    scene: &'a Scene,
    paths: BTreeMap<i64, NodePath>,
}

/// A script on an object of the prefab.
struct Script<'a> {
    class: &'a str,
    owner: i64,
    value: &'a Value,
}

impl<'a> Prefab<'a> {
    fn read(scene: &'a Scene, root: i64, limits: &Limits) -> Result<Self> {
        let mut paths = BTreeMap::new();
        let mut used = 0_u64;
        let mut pending = vec![(root, NodePath::new())];
        while let Some((object, path)) = pending.pop() {
            let children = scene
                .transforms
                .get(&object)
                .and_then(|transform| scene.nodes.get(transform))
                .and_then(|node| node.value.get("m_Children"))
                .and_then(Value::as_array)
                .unwrap_or_default();
            for (index, child) in children.iter().enumerate() {
                let Some(child) = owner_of(scene, child) else {
                    continue;
                };
                // A deep hierarchy makes long paths, and one list may repeat a
                // child, so each path is counted before it is made.
                used = used.saturating_add((path.len() as u64 + 2).saturating_mul(4));
                limits.check_unpacked(used)?;
                let mut below = path.clone();
                below.push(u32::try_from(index).unwrap_or(u32::MAX));
                pending.push((child, below));
            }
            if paths.insert(object, path).is_some() {
                return Err(Error::Malformed("cycle in the avatar hierarchy".into()));
            }
        }
        Ok(Self { scene, paths })
    }

    /// The GameObject in the prefab that `value` points to, or that has the
    /// component it points to.
    fn object(&self, value: &Value) -> Option<i64> {
        owner_of(self.scene, value).filter(|object| self.paths.contains_key(object))
    }

    fn path(&self, object: i64) -> Option<NodePath> {
        self.paths.get(&object).cloned()
    }

    fn pointed(&self, value: Option<&Value>) -> Option<NodePath> {
        self.path(self.object(value?)?)
    }

    fn components(&self, object: i64) -> impl Iterator<Item = i64> + '_ {
        self.scene
            .nodes
            .get(&object)
            .and_then(|node| node.value.get("m_Component"))
            .and_then(Value::as_array)
            .unwrap_or_default()
            .iter()
            .filter_map(|item| local(item.get("component")?).ok().flatten())
    }

    fn has_class(&self, object: i64, classes: &[i32]) -> bool {
        self.components(object).any(|component| {
            self.scene
                .classes
                .get(&component)
                .is_some_and(|class| classes.contains(class))
        })
    }

    fn is_renderer(&self, object: i64) -> bool {
        self.has_class(object, &[MESH_RENDERER, SKINNED_MESH_RENDERER])
    }

    /// The scripts of the prefab, those nearest the root first.
    fn scripts(&self) -> Vec<Script<'a>> {
        let mut scripts: Vec<_> = self
            .scene
            .nodes
            .values()
            .filter(|node| node.class == BEHAVIOUR)
            .filter_map(|node| {
                let owner = self.object(node.value.get("m_GameObject")?)?;
                let script = local(node.value.get("m_Script")?).ok().flatten()?;
                let class = self.scene.nodes.get(&script)?;
                Some(Script {
                    class: class.value.get("m_ClassName")?.as_str()?,
                    owner,
                    value: &node.value,
                })
            })
            .collect();
        scripts.sort_by_key(|script| {
            let path = self.paths.get(&script.owner);
            (path.map(Vec::len), path)
        });
        scripts
    }

    /// The Animator for a script on `anchor`: on the same object, else below
    /// it, else above. One with an Avatar is preferred.
    fn animator(&self, anchor: i64) -> Option<i64> {
        let start = self.paths.get(&anchor)?;
        let mut found: Vec<(u8, usize, &NodePath, i64, bool)> = self
            .paths
            .iter()
            .filter_map(|(&object, path)| {
                let near = if object == anchor {
                    0
                } else if path.starts_with(start) {
                    1
                } else if start.starts_with(path) {
                    2
                } else {
                    return None;
                };
                let animator = self.components(object).find_map(|component| {
                    let node = self.scene.nodes.get(&component)?;
                    (node.class == ANIMATOR).then_some(&node.value)
                })?;
                let has_avatar = animator
                    .get("m_Avatar")
                    .and_then(|avatar| reference(avatar).ok())
                    .is_some_and(|avatar| avatar.path_id != 0);
                // The nearest ancestor, but the highest descendant.
                let distance = if near == 2 {
                    start.len() - path.len()
                } else {
                    path.len()
                };
                Some((near, distance, path, object, has_avatar))
            })
            .collect();
        found.sort();
        found
            .iter()
            .find(|(.., has_avatar)| *has_avatar)
            .or_else(|| found.first())
            .map(|(.., object, _)| *object)
    }

    fn tracked(&self, root: i64, name: &str) -> Option<NodePath> {
        let mut named: Vec<_> = self
            .paths
            .iter()
            .filter(|(object, path)| {
                path.len() == 1
                    && **object != root
                    && self
                        .scene
                        .nodes
                        .get(object)
                        .and_then(|node| node.value.get("m_Name"))
                        .and_then(Value::as_str)
                        == Some(name)
            })
            .collect();
        named.sort_by_key(|(object, path)| (self.is_renderer(**object), *path));
        named.first().map(|(_, path)| (*path).clone())
    }
}

fn value_of<'a>(script: Option<&Script<'a>>) -> Option<&'a Value> {
    script.map(|script| script.value)
}

/// The GameObject that `value` points to, or that has the component it
/// points to.
fn owner_of(scene: &Scene, value: &Value) -> Option<i64> {
    let id = local(value).ok().flatten()?;
    if scene.classes.get(&id) == Some(&GAME_OBJECT) {
        return Some(id);
    }
    let component = scene.nodes.get(&id)?;
    local(component.value.get("m_GameObject")?).ok().flatten()
}

/// The field of the first script that has a value for it.
fn first<'a>(
    scripts: &[Option<&'a Value>],
    field: impl Fn(&'a Value) -> Option<NodePath>,
) -> Option<NodePath> {
    scripts.iter().flatten().find_map(|script| field(script))
}

fn describe(
    scene: &Scene,
    root: i64,
    limits: &Limits,
) -> Result<(AvatarDescription, Option<TextureReference>)> {
    let prefab = Prefab::read(scene, root, limits)?;
    let scripts = prefab.scripts();
    let script = |class: &str| scripts.iter().find(|script| script.class == class);

    let descriptor = script("AvatarDescriptor")
        .ok_or_else(|| Error::Unsupported("the avatar has no AvatarDescriptor".into()))?
        .value;
    // Old avatars use other field names, newer ones carry both.
    let text = |new: &str, old: &str| {
        [new, old]
            .iter()
            .filter_map(|key| descriptor.get(key)?.as_str())
            .find(|text| !text.is_empty())
            .unwrap_or_default()
            .to_string()
    };
    let cover = ["cover", "CoverImage"]
        .iter()
        .filter_map(|key| reference(descriptor.get(key)?).ok())
        .find(|cover| cover.path_id != 0);
    let height_calibration = ["allowHeightCalibration", "_allowHeightCalibration"]
        .iter()
        .find_map(|key| descriptor.get(key)?.as_bool())
        .unwrap_or(true);

    let tracked = TrackedPoints {
        head: prefab.tracked(root, "Head"),
        left_hand: prefab.tracked(root, "LeftHand"),
        right_hand: prefab.tracked(root, "RightHand"),
        body: prefab.tracked(root, "Body"),
        pelvis: prefab.tracked(root, "Pelvis"),
        left_leg: prefab.tracked(root, "LeftLeg"),
        right_leg: prefab.tracked(root, "RightLeg"),
    };

    let manager = script("VRIKManager");
    let vrik = script("VRIK");
    let advanced = script("IKManagerAdvanced");
    let plain = script("IKManager");
    let rig = manager
        .or(vrik)
        .or(advanced)
        .or(plain)
        .and_then(|anchor| prefab.animator(anchor.owner))
        .and_then(|animator| prefab.path(animator))
        .map(|animator| {
            let (manager, vrik) = (value_of(manager), value_of(vrik));
            let (advanced, plain) = (value_of(advanced), value_of(plain));
            AvatarRig {
                animator,
                bones: bones(&prefab, manager, vrik),
                targets: targets(&prefab, manager, [advanced, plain], vrik, &tracked),
                solver: solver(manager, advanced, vrik),
            }
        });

    let mut exclude = BTreeSet::new();
    let mut dropped = BTreeMap::new();
    for script in &scripts {
        match script.class {
            "AvatarDescriptor" | "VRIK" | "VRIKManager" | "IKManager" | "IKManagerAdvanced" => {}
            "FirstPersonExclusion" => {
                for key in ["exclude", "Exclude"] {
                    let objects = script.value.get(key).and_then(Value::as_array);
                    for object in objects.unwrap_or_default() {
                        if let Some(path) = prefab.pointed(Some(object)) {
                            exclude.insert(path);
                        }
                    }
                }
            }
            class => *dropped.entry(class.to_string()).or_insert(0) += 1,
        }
    }
    if !scene.unreadable_scripts.is_empty() {
        let count = u32::try_from(scene.unreadable_scripts.len()).unwrap_or(u32::MAX);
        dropped.insert("unreadable script".to_string(), count);
    }

    let mut hidden: Vec<NodePath> = prefab
        .paths
        .iter()
        .filter(|(object, _)| {
            let layer = scene
                .nodes
                .get(object)
                .and_then(|node| node.value.get("m_Layer")?.as_i64());
            layer == Some(HIDDEN_LAYER) && prefab.is_renderer(**object)
        })
        .map(|(_, path)| path.clone())
        .collect();
    hidden.sort();

    Ok((
        AvatarDescription {
            schema: AVATAR_SCHEMA,
            name: text("name", "AvatarName"),
            author: text("author", "AuthorName"),
            height_calibration,
            tracked,
            rig,
            first_person_exclude: exclude.into_iter().collect(),
            hidden,
            dropped,
        },
        cover,
    ))
}

const BONES: [&str; 22] = [
    "root",
    "pelvis",
    "spine",
    "chest",
    "neck",
    "head",
    "leftShoulder",
    "leftUpperArm",
    "leftForearm",
    "leftHand",
    "rightShoulder",
    "rightUpperArm",
    "rightForearm",
    "rightHand",
    "leftThigh",
    "leftCalf",
    "leftFoot",
    "leftToes",
    "rightThigh",
    "rightCalf",
    "rightFoot",
    "rightToes",
];

fn bones(
    prefab: &Prefab<'_>,
    manager: Option<&Value>,
    vrik: Option<&Value>,
) -> BTreeMap<String, NodePath> {
    let read = |field: &dyn Fn(&str) -> Option<NodePath>| {
        BONES
            .iter()
            .filter_map(|bone| Some((bone.to_string(), field(bone)?)))
            .collect::<BTreeMap<_, _>>()
    };
    if let Some(manager) = manager {
        let found = read(&|bone| prefab.pointed(manager.get(&format!("references_{bone}"))));
        if !found.is_empty() {
            return found;
        }
    }
    let references = vrik.and_then(|vrik| vrik.get("references"));
    read(&|bone| prefab.pointed(references?.get(bone)))
}

fn targets(
    prefab: &Prefab<'_>,
    manager: Option<&Value>,
    managers: [Option<&Value>; 2],
    vrik: Option<&Value>,
    tracked: &TrackedPoints,
) -> BTreeMap<String, NodePath> {
    // (key, VRIK group, VRIK field, IKManager field)
    const TARGETS: [(&str, &str, &str, &str); 11] = [
        ("head", "spine", "headTarget", "HeadTarget"),
        ("pelvis", "spine", "pelvisTarget", "Spine_pelvisTarget"),
        ("chest", "spine", "chestGoal", "Spine_chestGoal"),
        ("leftHand", "leftArm", "target", "LeftHandTarget"),
        ("leftElbow", "leftArm", "bendGoal", "LeftArm_bendGoal"),
        ("rightHand", "rightArm", "target", "RightHandTarget"),
        ("rightElbow", "rightArm", "bendGoal", "RightArm_bendGoal"),
        ("leftFoot", "leftLeg", "target", "LeftLeg_target"),
        ("leftKnee", "leftLeg", "bendGoal", "LeftLeg_bendGoal"),
        ("rightFoot", "rightLeg", "target", "RightLeg_target"),
        ("rightKnee", "rightLeg", "bendGoal", "RightLeg_bendGoal"),
    ];
    let solver = vrik.and_then(|vrik| vrik.get("solver"));
    TARGETS
        .iter()
        .filter_map(|&(key, group, field, plain)| {
            let found = first(&[manager], |script| {
                prefab.pointed(script.get(&format!("solver_{group}_{field}")))
            })
            .or_else(|| first(&managers, |script| prefab.pointed(script.get(plain))))
            .or_else(|| {
                first(&[solver], |solver| {
                    prefab.pointed(solver.get(group)?.get(field))
                })
            })
            .or_else(|| match key {
                "head" => tracked.head.clone(),
                "leftHand" => tracked.left_hand.clone(),
                "rightHand" => tracked.right_hand.clone(),
                _ => None,
            })?;
            Some((key.to_string(), found))
        })
        .collect()
}

/// The solver fields that are numbers and that FinalIK reads.
const SOLVER: [(&str, &[&str]); 6] = [
    (
        "spine",
        &[
            "positionWeight",
            "rotationWeight",
            "pelvisPositionWeight",
            "pelvisRotationWeight",
            "chestGoalWeight",
            "minHeadHeight",
            "bodyPosStiffness",
            "bodyRotStiffness",
            "neckStiffness",
            "rotateChestByHands",
            "chestClampWeight",
            "headClampWeight",
            "moveBodyBackWhenCrouching",
            "maintainPelvisPosition",
            "maxRootAngle",
        ],
    ),
    ("leftArm", &ARM),
    ("rightArm", &ARM),
    ("leftLeg", &LEG),
    ("rightLeg", &LEG),
    (
        "locomotion",
        &[
            "weight",
            "footDistance",
            "stepThreshold",
            "angleThreshold",
            "comAngleMlp",
            "maxVelocity",
            "velocityFactor",
            "maxLegStretch",
            "rootSpeed",
            "stepSpeed",
        ],
    ),
];

const ARM: [&str; 8] = [
    "positionWeight",
    "rotationWeight",
    "shoulderRotationMode",
    "shoulderRotationWeight",
    "shoulderTwistWeight",
    "bendGoalWeight",
    "swivelOffset",
    "armLengthMlp",
];

const LEG: [&str; 6] = [
    "positionWeight",
    "rotationWeight",
    "bendGoalWeight",
    "swivelOffset",
    "bendToTargetWeight",
    "legLengthMlp",
];

fn number(value: &Value) -> Option<f32> {
    let number = value
        .as_f64()
        .or_else(|| value.as_i64().map(|number| number as f64))
        .or_else(|| value.as_bool().map(|flag| f64::from(u8::from(flag))))? as f32;
    number.is_finite().then_some(number)
}

fn solver(
    manager: Option<&Value>,
    advanced: Option<&Value>,
    vrik: Option<&Value>,
) -> BTreeMap<String, f32> {
    let mut found = BTreeMap::new();
    let mut add = |key: String, value: Option<&Value>| {
        if let Some(number) = value.and_then(number) {
            found.insert(key, number);
        }
    };
    let fields = || {
        SOLVER
            .iter()
            .flat_map(|(group, fields)| fields.iter().map(move |field| (*group, *field)))
    };
    if let Some(manager) = manager {
        add("plantFeet".into(), manager.get("solver_plantFeet"));
        for (group, field) in fields() {
            let value = manager.get(&format!("solver_{group}_{field}"));
            add(format!("{group}.{field}"), value);
        }
        return found;
    }
    // Custom Avatars writes the advanced settings onto the VRIK component.
    if let Some(solver) = vrik.and_then(|vrik| vrik.get("solver")) {
        add("plantFeet".into(), solver.get("plantFeet"));
        for (group, field) in fields() {
            let value = solver.get(group).and_then(|group| group.get(field));
            add(format!("{group}.{field}"), value);
        }
    }
    if let Some(advanced) = advanced {
        for (group, field) in fields() {
            let mut name = group.to_string();
            if let Some(initial) = name.get_mut(..1) {
                initial.make_ascii_uppercase();
            }
            let value = advanced.get(&format!("{name}_{field}"));
            add(format!("{group}.{field}"), value);
        }
        // Older versions keep the head's weights under its own name.
        for field in ["positionWeight", "rotationWeight"] {
            let value = advanced.get(&format!("Head_{field}"));
            add(format!("spine.{field}"), value);
        }
    }
    found
}

#[cfg(test)]
mod tests;
