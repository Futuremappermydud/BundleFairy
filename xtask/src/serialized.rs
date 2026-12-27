//! Round-trip checks for serialized files.

use std::{
    io::{Cursor, Read},
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result, ensure};
use bundle_fairy::Limits;
use bundle_fairy_unity::{Bundle, SerializedFile, Value, write_value};
use zip::ZipArchive;

/// Set on a bundle entry that is a serialized file.
pub const IS_SERIALIZED: u32 = 4;

/// More than a host should allow by default. One mesh in the corpus takes over a
/// gibibyte once it is read, and should still round-trip.
pub const LIMITS: Limits = Limits {
    max_input_bytes: 256 << 20,
    max_unpacked_bytes: 4 << 30,
};

const GAME_OBJECT: i32 = 1;

/// Transform, MeshRenderer, MeshFilter, CanvasRenderer and RectTransform: the
/// components we add, and what goes with them.
const SINGLE: [i32; 5] = [4, 23, 33, 222, 224];

static FILES: AtomicUsize = AtomicUsize::new(0);
static OBJECTS: AtomicUsize = AtomicUsize::new(0);
static OBJECT_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Checks that every serialized file in an asset, and every object in it,
/// reads and writes back to the same bytes.
pub fn check(asset: &[u8]) -> Result<()> {
    if asset.starts_with(Bundle::MAGIC) {
        return check_bundle(asset);
    }
    let mut archive = ZipArchive::new(Cursor::new(asset))?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let mut bytes = Vec::new();
        entry.read_to_end(&mut bytes)?;
        if bytes.starts_with(Bundle::MAGIC) {
            check_bundle(&bytes).with_context(|| entry.name().to_owned())?;
        }
    }
    Ok(())
}

pub fn print_summary() {
    println!(
        "{} serialized files and {} objects ({} bytes) round-trip exactly",
        FILES.load(Ordering::Relaxed),
        OBJECTS.load(Ordering::Relaxed),
        OBJECT_BYTES.load(Ordering::Relaxed)
    );
}

/// Checks that no GameObject in an asset has two components of a class that
/// Unity allows once. Unity loads such an object and only logs an error, and
/// what uses it may find the wrong component.
pub fn check_components(asset: &[u8]) -> Result<()> {
    for (_, bundle) in crate::rewrite::bundles(asset)? {
        let bundle = Bundle::parse(&bundle, &LIMITS)?;
        let files = bundle.files.iter();
        for entry in files.filter(|entry| entry.flags & IS_SERIALIZED != 0) {
            let file = SerializedFile::parse(bundle.contents(entry), &LIMITS)?;
            for object in &file.objects {
                if file.object_type(object)?.class_id == GAME_OBJECT {
                    check_game_object(&file, &file.read_object(object, &LIMITS)?)?;
                }
            }
        }
    }
    Ok(())
}

fn check_game_object(file: &SerializedFile, game_object: &Value) -> Result<()> {
    let mut seen = Vec::new();
    let components = game_object.field("m_Component")?.as_array();
    for item in components.context("m_Component is no array")? {
        let id = item.field("component")?.field("m_PathID")?.as_i64();
        let Some(object) = id.and_then(|id| file.object(id)) else {
            continue;
        };
        let class = file.object_type(object)?.class_id;
        ensure!(
            !SINGLE.contains(&class) || !seen.contains(&class),
            "GameObject {:?} has two components of class {class}",
            game_object.field("m_Name")?.as_str().unwrap_or_default()
        );
        seen.push(class);
    }
    Ok(())
}

fn check_bundle(input: &[u8]) -> Result<()> {
    let bundle = Bundle::parse(input, &Limits::default())?;
    let mut found = false;
    for entry in &bundle.files {
        let is_resource = entry.path.ends_with(".resS") || entry.path.ends_with(".resource");
        let is_serialized = entry.flags & IS_SERIALIZED != 0;
        ensure!(
            is_serialized != is_resource,
            "{} has flags {:#x}",
            entry.path,
            entry.flags
        );
        if is_serialized {
            check_file(bundle.contents(entry)).with_context(|| entry.path.clone())?;
            found = true;
        }
    }
    ensure!(found, "bundle has no serialized file");
    Ok(())
}

fn check_file(input: &[u8]) -> Result<()> {
    let file = SerializedFile::parse(input, &LIMITS)?;
    ensure!(file.write()? == input, "file changed in a round trip");
    for object in &file.objects {
        let kind = file.object_type(object)?;
        let check = || -> Result<()> {
            let tree = kind.tree.as_ref().context("no type tree")?;
            let mut value = file.read_object(object, &LIMITS)?;
            let written = write_value(tree, &value, file.endian())?;
            ensure!(written == *object.data, "object changed in a round trip");
            // A cross-platform conversion only needs these fields to check
            // resource references. That read must fit the normal host limit
            // even when expanding every vertex of a mesh would exceed it.
            if let Value::Struct(fields) = &mut value {
                let keep = |name: &str| {
                    matches!(
                        name,
                        "m_StreamData" | "m_Resource" | "m_ExternalResources" | "m_TextureFormat"
                    )
                };
                fields.retain(|(name, _)| keep(name));
                let selected = file.read_fields(object, &Limits::default(), keep)?;
                ensure!(value == selected, "selected fields differ from a full read");
            }
            Ok(())
        };
        check().with_context(|| format!("object {} class {}", object.path_id, kind.class_id))?;
        OBJECTS.fetch_add(1, Ordering::Relaxed);
        OBJECT_BYTES.fetch_add(object.data.len(), Ordering::Relaxed);
    }
    FILES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
