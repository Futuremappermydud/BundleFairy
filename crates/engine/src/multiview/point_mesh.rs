//! GLES requires the draw primitive to match the first geometry stage.
//! A triangle mesh can also be rendered by other materials, so give the
//! affected static MeshFilters a private point-list copy of its index stream.
use super::*;
use crate::bump::local_path;
use bundle_fairy_shader::sm5::InputPrimitive;

const GAME_OBJECT: i32 = 1;
const MATERIAL: i32 = 21;
const MESH_RENDERER: i32 = 23;
const MESH_FILTER: i32 = 33;
const MESH: i32 = 43;
const ASSET_BUNDLE: i32 = 142;

pub(super) fn direct_input(mask: i64, tessellated: bool, primitive: InputPrimitive) -> bool {
    // With a hull and domain stage the tessellator supplies the points.
    const VERTEX_FRAGMENT_GEOMETRY: i64 = 0x0e;
    mask == VERTEX_FRAGMENT_GEOMETRY && !tessellated && primitive == InputPrimitive::Point
}

fn material(renderer: &Value) -> Option<i64> {
    // A static batch can remap submeshes independently of this MeshFilter.
    let batch = renderer.get("m_StaticBatchInfo")?;
    if batch.get("subMeshCount")?.as_i64()? != 0
        || local_path(renderer.get("m_StaticBatchRoot")?)? != 0
    {
        return None;
    }
    let [only] = renderer.get("m_Materials")?.as_array()? else {
        return None;
    };
    local_path(only)
}

fn points(mesh: &mut Value) -> Result<bool> {
    const TRIANGLES: i64 = 0;
    const POINTS: i64 = 5;
    let Some(Value::Array(parts)) = mesh.get_mut("m_SubMeshes") else {
        return Ok(false);
    };
    let [part] = parts.as_mut_slice() else {
        return Ok(false);
    };
    if part.get("topology").and_then(Value::as_i64) != Some(TRIANGLES)
        || !part
            .get("indexCount")
            .and_then(Value::as_u64)
            .is_some_and(|n| n > 0 && n % 3 == 0)
    {
        return Ok(false);
    }
    set_integer(part.field_mut("topology")?, POINTS)?;
    Ok(true)
}

/// Preserve every original dependency, including the triangle mesh. Insert
/// the clone beside the filter in each owning range. Ranges can overlap.
fn add_preloads(bundle: &mut Value, targets: &BTreeMap<i64, i64>) -> Result<()> {
    let table = array_mut(bundle.field_mut("m_PreloadTable")?)?;
    let mut offsets = vec![0];
    for item in std::mem::take(table) {
        if let Some(id) = local_path(&item).and_then(|filter| targets.get(&filter)) {
            let mut dependency = item.clone();
            set_integer(dependency.field_mut("m_PathID")?, *id)?;
            table.push(dependency);
        }
        table.push(item);
        offsets.push(table.len());
    }

    let update = |entry: &mut Value| -> Result<()> {
        let bad = || Error::Malformed("invalid mesh preload range".into());
        let size = usize::try_from(integer(entry, "preloadSize")?).map_err(|_| bad())?;
        if size == 0 {
            return Ok(());
        }
        let start = usize::try_from(integer(entry, "preloadIndex")?).map_err(|_| bad())?;
        let end = start.checked_add(size).ok_or_else(bad)?;
        let from = *offsets.get(start).ok_or_else(bad)?;
        let to = *offsets.get(end).ok_or_else(bad)?;
        set_integer(entry.field_mut("preloadIndex")?, from as i64)?;
        set_integer(entry.field_mut("preloadSize")?, (to - from) as i64)
    };
    let Value::Map(entries) = bundle.field_mut("m_Container")? else {
        return Err(Error::Malformed("invalid AssetBundle container".into()));
    };
    for (_, entry) in entries {
        update(entry)?;
    }
    update(bundle.field_mut("m_MainAsset")?)
}

pub(crate) fn apply(
    file: &mut SerializedFile,
    shaders: &BTreeSet<i64>,
    limits: &Limits,
    entries: &mut Vec<ReportEntry>,
) -> Result<()> {
    let mut classes = BTreeMap::new();
    let mut materials = BTreeSet::new();
    let mut bundles = Vec::new();
    for obj in &file.objects {
        let class = file.object_type(obj)?.class_id;
        classes.insert(obj.path_id, class);
        if class == ASSET_BUNDLE {
            bundles.push(obj.path_id);
        } else if class == MATERIAL {
            let mat = file.read_object(obj, limits)?;
            if mat
                .get("m_Shader")
                .and_then(local_path)
                .is_some_and(|s| shaders.contains(&s))
            {
                materials.insert(obj.path_id);
            }
        }
    }
    let [bundle_id] = bundles.as_slice() else {
        return Ok(());
    };
    let read = |id| {
        let obj = file
            .object(id)
            .ok_or_else(|| Error::Malformed("missing local object".into()))?;
        file.read_object(obj, limits)
    };
    let mut bundle = read(*bundle_id)?;
    let preloaded: BTreeSet<_> = bundle
        .field("m_PreloadTable")?
        .as_array()
        .unwrap_or_default()
        .iter()
        .filter_map(local_path)
        .collect();
    let mut by_mesh = BTreeMap::<i64, Vec<(i64, Value)>>::new();
    for (&renderer_id, _) in classes.iter().filter(|(_, class)| **class == MESH_RENDERER) {
        let renderer = read(renderer_id)?;
        if !material(&renderer).is_some_and(|id| materials.contains(&id)) {
            continue;
        }
        let Some(owner) = renderer
            .get("m_GameObject")
            .and_then(local_path)
            .filter(|id| classes.get(id) == Some(&GAME_OBJECT))
        else {
            continue;
        };
        let game_object = read(owner)?;
        let Some(filter_id) = single_filter(&game_object, renderer_id, &classes) else {
            continue;
        };
        if !preloaded.contains(&filter_id) {
            continue;
        }
        let filter = read(filter_id)?;
        if filter.get("m_GameObject").and_then(local_path) != Some(owner) {
            continue;
        }
        if let Some(mesh) = filter
            .get("m_Mesh")
            .and_then(local_path)
            .filter(|id| classes.get(id) == Some(&MESH))
        {
            by_mesh.entry(mesh).or_default().push((filter_id, filter));
        }
    }

    let mut targets = BTreeMap::new();
    let mut next_id = 0_i64;
    for (id, filters) in by_mesh {
        let object = file
            .object(id)
            .ok_or_else(|| Error::Malformed("missing mesh".into()))?;
        let mut mesh = file.read_object(object, limits)?;
        if !points(&mut mesh)? {
            continue;
        }
        loop {
            next_id = next_id
                .checked_add(1)
                .ok_or_else(|| Error::LimitExceeded("mesh path IDs".into()))?;
            if !classes.contains_key(&next_id) {
                break;
            }
        }
        file.add_value(next_id, object.type_index, &mesh)?;
        for (filter_id, mut filter) in filters {
            let ptr = filter.field_mut("m_Mesh")?;
            set_integer(ptr.field_mut("m_PathID")?, next_id)?;
            file.replace_object(filter_id, &filter)?;
            targets.insert(filter_id, next_id);
        }
        entries.push(ReportEntry {
            kind: "mesh".into(),
            name: mesh.field("m_Name")?.as_str().unwrap_or_default().to_owned(),
            fidelity: Fidelity::Fallback,
            note: Some("using the triangle index stream as points for a point-input geometry shader. Shared triangle draws retain the original mesh".into()),
        });
    }
    if !targets.is_empty() {
        add_preloads(&mut bundle, &targets)?;
        file.replace_object(*bundle_id, &bundle)?;
    }
    Ok(())
}

/// A renderer and a filter must agree on their local GameObject.
fn single_filter(owner: &Value, renderer: i64, classes: &BTreeMap<i64, i32>) -> Option<i64> {
    let mut found_renderer = false;
    let mut filter = None;
    for component in owner.get("m_Component")?.as_array()? {
        let id = local_path(component.get("component")?)?;
        match *classes.get(&id)? {
            MESH_RENDERER if id == renderer && !found_renderer => found_renderer = true,
            MESH_FILTER if filter.is_none() => filter = Some(id),
            MESH_RENDERER | MESH_FILTER => return None,
            _ => {}
        }
    }
    filter.filter(|_| found_renderer)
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

    #[test]
    fn only_direct_point_stages_need_mesh_changes() {
        assert!(direct_input(14, false, InputPrimitive::Point));
        assert!(!direct_input(14, false, InputPrimitive::Triangle));
        assert!(!direct_input(62, true, InputPrimitive::Point));
        assert!(!direct_input(14, true, InputPrimitive::Point));
        assert!(!direct_input(6, false, InputPrimitive::Point));
    }

    #[test]
    fn require_one_local_material_outside_static_batches() {
        let renderer = |count, materials| {
            fields(vec![
                (
                    "m_StaticBatchInfo",
                    fields(vec![("subMeshCount", Value::U16(count))]),
                ),
                ("m_StaticBatchRoot", ptr(0)),
                ("m_Materials", Value::Array(materials)),
            ])
        };
        assert_eq!(material(&renderer(0, vec![ptr(7)])), Some(7));
        assert_eq!(material(&renderer(0, vec![ptr(7), ptr(8)])), None);
        assert_eq!(material(&renderer(1, vec![ptr(7)])), None);
        let external = fields(vec![
            ("m_FileID", Value::I32(2)),
            ("m_PathID", Value::I64(7)),
        ]);
        assert_eq!(material(&renderer(0, vec![external])), None);
    }

    #[test]
    fn owner_must_have_one_unambiguous_pair() {
        let types = BTreeMap::from([
            (1, MESH_FILTER),
            (2, MESH_RENDERER),
            (3, MESH_RENDERER),
            (4, MESH_FILTER),
        ]);
        let filter = |ids: &[i64]| {
            let components = ids
                .iter()
                .map(|id| fields(vec![("component", ptr(*id))]))
                .collect();
            single_filter(
                &fields(vec![("m_Component", Value::Array(components))]),
                2,
                &types,
            )
        };
        assert_eq!(filter(&[1, 2]), Some(1));
        assert_eq!(filter(&[1, 2, 3]), None);
        assert_eq!(filter(&[1, 2, 4]), None);
        assert_eq!(filter(&[1, 3]), None);
        assert_eq!(filter(&[1, 2, 5]), None);
    }

    #[test]
    fn retain_index_stream_and_skip_points_lines_and_multiple_submeshes() -> Result<()> {
        let mesh = |parts: &[u32], n| {
            let submeshes = parts
                .iter()
                .map(|t| {
                    fields(vec![
                        ("topology", Value::U32(*t)),
                        ("indexCount", Value::U32(n)),
                    ])
                })
                .collect();
            fields(vec![
                ("m_SubMeshes", Value::Array(submeshes)),
                ("m_IndexBuffer", Value::Bytes(vec![1, 3, 2])),
            ])
        };
        let mut copy = mesh(&[0], 3);
        assert!(points(&mut copy)?);
        assert_eq!(copy, mesh(&[5], 3));
        for mut skip in [
            mesh(&[5], 3),
            mesh(&[3], 6),
            mesh(&[0, 0], 3),
            mesh(&[0], 0),
            mesh(&[0], 4),
        ] {
            let before = skip.clone();
            assert!(!points(&mut skip)?);
            assert_eq!(skip, before);
        }
        Ok(())
    }

    #[test]
    fn shared_mesh_stays_in_owning_and_independent_preload_ranges() -> Result<()> {
        let range = |i, len| {
            fields(vec![
                ("preloadIndex", Value::I32(i)),
                ("preloadSize", Value::I32(len)),
            ])
        };
        let container = |a, b, c| Value::Map(vec![(ptr(1), a), (ptr(2), b), (ptr(3), c)]);
        let table = |ids: &[i64]| Value::Array(ids.iter().copied().map(ptr).collect());
        let mut bundle = fields(vec![
            ("m_PreloadTable", table(&[8, 10, 8, 11, 12])),
            (
                "m_Container",
                container(range(0, 2), range(2, 2), range(4, 1)),
            ),
            ("m_MainAsset", range(0, 5)),
        ]);
        add_preloads(&mut bundle, &BTreeMap::from([(11, 9)]))?;
        assert_eq!(
            bundle.field("m_PreloadTable")?,
            &table(&[8, 10, 8, 9, 11, 12])
        );
        assert_eq!(
            bundle.field("m_Container")?,
            &container(range(0, 2), range(2, 3), range(5, 1))
        );
        assert_eq!(bundle.field("m_MainAsset")?, &range(0, 6));
        Ok(())
    }
}
