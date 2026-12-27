use std::collections::BTreeMap;

use bundle_fairy_core::{Error, Limits};
use bundle_fairy_unity::Value;

use super::*;
use crate::whacker::{Node, Scene, fields, ptr, string};

const GAME_OBJECT: i32 = 1;
const TRANSFORM: i32 = 4;
const SKINNED: i32 = 137;
const ANIMATOR: i32 = 95;
const BEHAVIOUR: i32 = 114;
const SCRIPT: i32 = 115;
const AVATAR_ASSET: i32 = 90;

struct Prefab {
    scene: Scene,
    next: i64,
    root: i64,
}

impl Prefab {
    fn new() -> Self {
        let mut prefab = Self {
            scene: Scene::empty(),
            next: 1,
            root: 0,
        };
        prefab.root = prefab.object(None, "_CustomAvatar", 0);
        prefab
    }

    fn id(&mut self, class: i32) -> i64 {
        let id = self.next;
        self.next += 1;
        self.scene.classes.insert(id, class);
        id
    }

    fn node(&mut self, id: i64, class: i32, value: Value) {
        self.scene.nodes.insert(id, Node { class, value });
    }

    fn object(&mut self, parent: Option<i64>, name: &str, layer: i64) -> i64 {
        let object = self.id(GAME_OBJECT);
        let transform = self.id(TRANSFORM);
        let father = parent.map_or(0, |parent| self.scene.transforms[&parent]);
        self.node(
            object,
            GAME_OBJECT,
            fields([
                ("m_Name", string(name)),
                ("m_Layer", Value::U32(layer as u32)),
                (
                    "m_Component",
                    Value::Array(vec![fields([("component", ptr(0, transform))])]),
                ),
            ]),
        );
        self.node(
            transform,
            TRANSFORM,
            fields([
                ("m_GameObject", ptr(0, object)),
                ("m_Father", ptr(0, father)),
                ("m_Children", Value::Array(Vec::new())),
            ]),
        );
        self.scene.transforms.insert(object, transform);
        if father != 0 {
            let node = self.scene.nodes.get_mut(&father).unwrap();
            let Some(Value::Array(children)) = node.value.get_mut("m_Children") else {
                panic!("transform without children");
            };
            children.push(ptr(0, transform));
        }
        object
    }

    fn child(&mut self, name: &str) -> i64 {
        self.object(Some(self.root), name, 0)
    }

    fn attach(&mut self, object: i64, component: i64) {
        let node = self.scene.nodes.get_mut(&object).unwrap();
        let Some(Value::Array(components)) = node.value.get_mut("m_Component") else {
            panic!("object without components");
        };
        components.push(fields([("component", ptr(0, component))]));
    }

    /// A renderer is not read, only its class is known.
    fn renderer(&mut self, object: i64) {
        let id = self.id(SKINNED);
        self.attach(object, id);
    }

    fn animator(&mut self, object: i64, has_avatar: bool) {
        let avatar = if has_avatar { self.id(AVATAR_ASSET) } else { 0 };
        let id = self.id(ANIMATOR);
        self.node(
            id,
            ANIMATOR,
            fields([
                ("m_GameObject", ptr(0, object)),
                ("m_Avatar", ptr(0, avatar)),
            ]),
        );
        self.attach(object, id);
    }

    fn script<const N: usize>(&mut self, object: i64, class: &str, data: [(&str, Value); N]) {
        let script = self.id(SCRIPT);
        self.node(script, SCRIPT, fields([("m_ClassName", string(class))]));
        let id = self.id(BEHAVIOUR);
        let mut values = vec![
            ("m_GameObject".into(), ptr(0, object)),
            ("m_Script".into(), ptr(0, script)),
        ];
        values.extend(data.map(|(key, value)| (key.into(), value)));
        self.node(id, BEHAVIOUR, Value::Struct(values));
        self.attach(object, id);
    }

    fn descriptor(&mut self) {
        self.script(
            self.root,
            "AvatarDescriptor",
            [("name", string("A")), ("author", string("B"))],
        );
    }

    fn at(&self, object: i64) -> Value {
        ptr(0, self.scene.transforms[&object])
    }

    fn describe(&self) -> AvatarDescription {
        describe(&self.scene, self.root, &Limits::default())
            .unwrap()
            .0
    }
}

/// Head, LeftHand and RightHand under the root, each with a target below it.
fn tracked(prefab: &mut Prefab) -> [(i64, i64); 3] {
    ["Head", "LeftHand", "RightHand"].map(|name| {
        let point = prefab.child(name);
        let target = prefab.object(Some(point), "Target", 0);
        (point, target)
    })
}

#[test]
fn reads_both_descriptor_layouts() {
    let mut old = Prefab::new();
    old.script(
        old.root,
        "AvatarDescriptor",
        [
            ("name", string("")),
            ("author", string("")),
            ("AvatarName", string("Old")),
            ("AuthorName", string("Maker")),
            ("_allowHeightCalibration", Value::U8(0)),
        ],
    );
    let old = old.describe();
    assert_eq!((old.name.as_str(), old.author.as_str()), ("Old", "Maker"));
    assert!(!old.height_calibration);
    assert_eq!(old.schema, 1);

    let mut new = Prefab::new();
    new.script(
        new.root,
        "AvatarDescriptor",
        [
            ("name", string("New")),
            ("author", string("N")),
            ("AvatarName", string("stale")),
            ("allowHeightCalibration", Value::U8(1)),
        ],
    );
    let new = new.describe();
    assert_eq!((new.name.as_str(), new.author.as_str()), ("New", "N"));
    assert!(new.height_calibration);

    let mut bare = Prefab::new();
    bare.descriptor();
    assert!(bare.describe().height_calibration);
}

#[test]
fn floating_avatar_has_no_rig() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let head = prefab.child("Head");
    let mesh = prefab.object(Some(head), "Mesh", 0);
    prefab.renderer(mesh);
    prefab.child("LeftHand");
    prefab.child("RightHand");
    let found = prefab.describe();
    assert!(found.rig.is_none());
    assert_eq!(found.tracked.head, Some(vec![0]));
    assert_eq!(found.tracked.left_hand, Some(vec![1]));
    assert_eq!(found.tracked.right_hand, Some(vec![2]));
    assert_eq!(found.tracked.body, None);
}

#[test]
fn ik_manager_targets_beat_the_vrik_solver() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let [(_, head), (_, left), (_, right)] = tracked(&mut prefab);
    let model = prefab.child("Model");
    let hips = prefab.object(Some(model), "Hips", 0);
    let chest_bone = prefab.object(Some(hips), "Head", 0);
    prefab.animator(model, true);
    let other = prefab.child("Other");
    let references = fields([
        ("root", prefab.at(model)),
        ("pelvis", prefab.at(hips)),
        ("head", prefab.at(chest_bone)),
        ("leftToes", ptr(0, 0)),
    ]);
    let solver = fields([
        ("spine", fields([("headTarget", ptr(0, 0))])),
        ("leftArm", fields([("target", prefab.at(other))])),
        ("rightArm", fields([("target", prefab.at(other))])),
    ]);
    prefab.script(
        model,
        "VRIK",
        [("references", references), ("solver", solver)],
    );
    let targets = [
        ("HeadTarget", prefab.at(head)),
        ("LeftHandTarget", prefab.at(left)),
        ("RightHandTarget", prefab.at(right)),
    ];
    prefab.script(prefab.root, "IKManager", targets);

    let rig = prefab.describe().rig.unwrap();
    assert_eq!(rig.animator, vec![3]);
    assert_eq!(rig.targets.get("head"), Some(&vec![0, 0]));
    assert_eq!(rig.targets.get("leftHand"), Some(&vec![1, 0]));
    assert_eq!(rig.targets.get("rightHand"), Some(&vec![2, 0]));
    assert_eq!(rig.targets.get("pelvis"), None);
    assert_eq!(rig.bones.get("root"), Some(&vec![3]));
    assert_eq!(rig.bones.get("pelvis"), Some(&vec![3, 0]));
    assert_eq!(rig.bones.get("head"), Some(&vec![3, 0, 0]));
    assert_eq!(rig.bones.get("leftToes"), None);
}

#[test]
fn missing_targets_fall_back_to_tracked_points() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    tracked(&mut prefab);
    let model = prefab.child("Model");
    let hips = prefab.object(Some(model), "Hips", 0);
    prefab.animator(model, true);
    let pelvis = prefab.at(hips);
    prefab.script(
        model,
        "VRIKManager",
        [
            ("references_pelvis", pelvis),
            ("solver_spine_headTarget", ptr(0, 0)),
            ("solver_leftArm_target", ptr(0, 0)),
            ("solver_rightArm_target", ptr(0, 0)),
        ],
    );
    let rig = prefab.describe().rig.unwrap();
    assert_eq!(rig.targets.get("head"), Some(&vec![0]));
    assert_eq!(rig.targets.get("leftHand"), Some(&vec![1]));
    assert_eq!(rig.targets.get("rightHand"), Some(&vec![2]));
    assert_eq!(rig.bones.get("pelvis"), Some(&vec![3, 0]));
}

#[test]
fn ik_manager_alone_leaves_bones_to_the_animator() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let events = prefab.child("Events");
    prefab.animator(events, false);
    let model = prefab.child("Model");
    prefab.animator(model, true);
    prefab.script(prefab.root, "IKManager", [("HeadTarget", ptr(0, 0))]);
    let rig = prefab.describe().rig.unwrap();
    assert!(rig.bones.is_empty());
    assert_eq!(rig.animator, vec![1]);
}

#[test]
fn an_ik_script_without_an_animator_is_not_a_rig() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    prefab.script(prefab.root, "IKManager", [("HeadTarget", ptr(0, 0))]);
    assert!(prefab.describe().rig.is_none());
}

#[test]
fn solver_numbers_are_keyed_alike_from_all_layouts() {
    let expected = BTreeMap::from([
        ("locomotion.footDistance".to_string(), 0.25_f32),
        ("leftArm.swivelOffset".to_string(), 5.0),
        ("leftArm.shoulderRotationMode".to_string(), 1.0),
        ("plantFeet".to_string(), 1.0),
        ("spine.minHeadHeight".to_string(), 0.75),
        ("spine.positionWeight".to_string(), 0.5),
    ]);
    let build = |add: &dyn Fn(&mut Prefab, i64)| {
        let mut prefab = Prefab::new();
        prefab.descriptor();
        let model = prefab.child("Model");
        prefab.animator(model, true);
        add(&mut prefab, model);
        prefab.describe().rig.unwrap().solver
    };
    let manager = build(&|prefab, model| {
        prefab.script(
            model,
            "VRIKManager",
            [
                ("solver_plantFeet", Value::U8(1)),
                ("solver_spine_minHeadHeight", Value::F32(0.75)),
                ("solver_spine_positionWeight", Value::F32(0.5)),
                ("solver_leftArm_swivelOffset", Value::F32(5.0)),
                ("solver_leftArm_shoulderRotationMode", Value::I32(1)),
                ("solver_locomotion_footDistance", Value::F32(0.25)),
                ("solver_locomotion_weight", Value::F32(f32::NAN)),
                ("solver_spine_unknown", Value::F32(3.0)),
            ],
        );
    });
    assert_eq!(manager, expected);
    let advanced = build(&|prefab, model| {
        prefab.script(
            model,
            "IKManagerAdvanced",
            [
                ("Spine_minHeadHeight", Value::F32(0.75)),
                ("Head_positionWeight", Value::F32(0.5)),
                ("LeftArm_swivelOffset", Value::F32(5.0)),
                ("LeftArm_shoulderRotationMode", Value::I32(1)),
                ("Locomotion_footDistance", Value::F32(0.25)),
            ],
        );
    });
    let mut without_plant_feet = expected.clone();
    without_plant_feet.remove("plantFeet");
    assert_eq!(advanced, without_plant_feet);
    let component = build(&|prefab, model| {
        let solver = fields([
            ("plantFeet", Value::U8(1)),
            (
                "spine",
                fields([
                    ("minHeadHeight", Value::F32(0.75)),
                    ("positionWeight", Value::F32(0.5)),
                ]),
            ),
            (
                "leftArm",
                fields([
                    ("swivelOffset", Value::F32(5.0)),
                    ("shoulderRotationMode", Value::I32(1)),
                ]),
            ),
            ("locomotion", fields([("footDistance", Value::F32(0.25))])),
        ]);
        prefab.script(model, "VRIK", [("solver", solver)]);
    });
    assert_eq!(component, expected);
}

#[test]
fn ik_manager_advanced_numbers_override_the_vrik_solver() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let model = prefab.child("Model");
    prefab.animator(model, true);
    let spine = fields([
        ("minHeadHeight", Value::F32(0.5)),
        ("headClampWeight", Value::F32(0.25)),
    ]);
    prefab.script(model, "VRIK", [("solver", fields([("spine", spine)]))]);
    prefab.script(
        model,
        "IKManagerAdvanced",
        [
            ("Spine_minHeadHeight", Value::F32(0.75)),
            ("Spine_positionWeight", Value::F32(0.5)),
        ],
    );
    assert_eq!(
        prefab.describe().rig.unwrap().solver,
        BTreeMap::from([
            ("spine.headClampWeight".to_string(), 0.25_f32),
            ("spine.minHeadHeight".to_string(), 0.75),
            ("spine.positionWeight".to_string(), 0.5),
        ])
    );
}

#[test]
fn tracked_body_skips_a_mesh_of_the_same_name() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let mesh = prefab.child("Body");
    prefab.renderer(mesh);
    prefab.child("Body");
    assert_eq!(prefab.describe().tracked.body, Some(vec![1]));
}

#[test]
fn exclusions_hidden_layer_and_dropped_scripts() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let shown = prefab.child("Hair");
    prefab.renderer(shown);
    let guide = prefab.object(Some(prefab.root), "Guide", 24);
    prefab.renderer(guide);
    prefab.object(Some(prefab.root), "Empty", 24);
    let newer = Value::Array(vec![ptr(0, shown)]);
    let older = Value::Array(vec![ptr(0, guide)]);
    prefab.script(
        prefab.root,
        "FirstPersonExclusion",
        [("exclude", newer), ("Exclude", older)],
    );
    prefab.script(shown, "DynamicBone", []);
    prefab.script(shown, "DynamicBone", []);
    prefab.script(prefab.root, "EventManager", []);
    let found = prefab.describe();
    assert_eq!(found.first_person_exclude, vec![vec![0], vec![1]]);
    assert_eq!(found.hidden, vec![vec![1]]);
    assert_eq!(
        found.dropped,
        BTreeMap::from([
            ("DynamicBone".to_string(), 2),
            ("EventManager".to_string(), 1)
        ])
    );
}

#[test]
fn references_outside_the_prefab_are_left_out() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let model = prefab.child("Model");
    prefab.animator(model, true);
    let outside = prefab.object(None, "Elsewhere", 0);
    let references = fields([
        ("pelvis", prefab.at(outside)),
        ("neck", ptr(0, 9999)),
        ("head", ptr(1, prefab.scene.transforms[&model])),
        ("spine", string("not a reference")),
    ]);
    prefab.script(model, "VRIK", [("references", references)]);
    assert!(prefab.describe().rig.unwrap().bones.is_empty());
}

#[test]
fn missing_descriptor_is_unsupported() {
    let prefab = Prefab::new();
    let result = describe(&prefab.scene, prefab.root, &Limits::default());
    assert!(matches!(result, Err(Error::Unsupported(_))));
}

#[test]
fn a_bundle_without_the_avatar_prefab_is_unsupported() {
    let mut prefab = Prefab::new();
    let bundle = prefab.id(142);
    let container = Value::Map(vec![(
        string("assets/_customsaber.prefab"),
        fields([("asset", ptr(0, prefab.root))]),
    )]);
    prefab.node(bundle, 142, fields([("m_Container", container)]));
    assert!(matches!(
        find_prefab(&prefab.scene),
        Err(Error::Unsupported(_))
    ));
}

#[test]
fn a_very_deep_hierarchy_hits_the_limit() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let mut parent = prefab.root;
    for _ in 0..200 {
        parent = prefab.object(Some(parent), "Deeper", 0);
    }
    let limits = Limits {
        max_unpacked_bytes: 4096,
        ..Limits::default()
    };
    let result = describe(&prefab.scene, prefab.root, &limits);
    assert!(matches!(result, Err(Error::LimitExceeded(_))));
}

#[test]
fn garbage_and_truncated_input_are_errors() {
    let limits = Limits::default();
    assert!(describe_avatar(b"", &limits).is_err());
    assert!(describe_avatar(b"not a bundle at all", &limits).is_err());
    assert!(describe_avatar(b"PK\x03\x04zip", &limits).is_err());
    assert!(describe_avatar(b"UnityFS\0\0\0\0\x07", &limits).is_err());
}

#[test]
fn a_repeated_child_cannot_outgrow_the_memory_limit() {
    let mut prefab = Prefab::new();
    prefab.descriptor();
    let child = prefab.child("Head");
    let repeated = prefab.at(child);
    let root = prefab.scene.transforms[&prefab.root];
    let node = prefab.scene.nodes.get_mut(&root).unwrap();
    let Some(Value::Array(children)) = node.value.get_mut("m_Children") else {
        panic!("transform without children");
    };
    children.extend(std::iter::repeat_n(repeated, 10_000));

    // Every entry gets a path before any is visited, so the limit must apply
    // while they are made, not when the repeat is noticed.
    let limits = Limits {
        max_unpacked_bytes: 1_000,
        ..Limits::default()
    };
    let Err(error) = describe(&prefab.scene, prefab.root, &limits) else {
        panic!("described a hierarchy that repeats a child");
    };
    assert!(matches!(error, Error::LimitExceeded(_)), "{error}");
}
