//! Round-trip checks for serialized files.

use std::{
    io::{Cursor, Read},
    sync::atomic::{AtomicUsize, Ordering},
};

use anyhow::{Context, Result, ensure};
use bundle_fairy::Limits;
use bundle_fairy_unity::{Bundle, SerializedFile, write_value};
use zip::ZipArchive;

/// Set on a bundle entry that is a serialized file.
pub const IS_SERIALIZED: u32 = 4;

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
    let limits = Limits::default();
    let file = SerializedFile::parse(input, &limits)?;
    ensure!(file.write()? == input, "file changed in a round trip");
    for object in &file.objects {
        let kind = file.object_type(object)?;
        let check = || -> Result<()> {
            let tree = kind.tree.as_ref().context("no type tree")?;
            let value = file.read_object(object, &limits)?;
            let written = write_value(tree, &value, file.endian())?;
            ensure!(written == *object.data, "object changed in a round trip");
            Ok(())
        };
        check().with_context(|| format!("object {} class {}", object.path_id, kind.class_id))?;
        OBJECTS.fetch_add(1, Ordering::Relaxed);
        OBJECT_BYTES.fetch_add(object.data.len(), Ordering::Relaxed);
    }
    FILES.fetch_add(1, Ordering::Relaxed);
    Ok(())
}
