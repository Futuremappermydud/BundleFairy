//! Converts the PC half of each `.whacker` for Quest and compares the result
//! with the Quest half that Unity made from the same project.

// A failed index here is a bug in a test tool, not a way to crash a host.
#![allow(clippy::indexing_slicing)]

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::{Cursor, Read},
    path::PathBuf,
    sync::Mutex,
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Limits, Platform, TargetProfile, convert, inspect};
use bundle_fairy_unity::{Bundle, SerializedFile, Value};
use zip::{ZipArchive, ZipWriter};

const SHADER: i32 = 48;
pub const TEXTURES: [i32; 2] = [28, 89];
const ASSET_BUNDLE: i32 = 142;
const TARGET: &str = "quest-birp-multiview";

/// Counts by what they count, and notes about single assets.
static SUMMARY: Mutex<(BTreeMap<String, usize>, BTreeSet<String>)> =
    Mutex::new((BTreeMap::new(), BTreeSet::new()));

pub fn count(what: impl Into<String>) {
    if let Ok(mut summary) = SUMMARY.lock() {
        *summary.0.entry(what.into()).or_default() += 1;
    }
}

pub fn note(what: String) {
    if let Ok(mut summary) = SUMMARY.lock() {
        summary.1.insert(what);
    }
}

pub fn dir() -> PathBuf {
    crate::root().join("target/quest")
}

pub fn prepare() -> Result<()> {
    let dir = dir();
    if dir.exists() {
        fs::remove_dir_all(&dir)?;
    }
    fs::create_dir_all(dir)?;
    Ok(())
}

pub fn print_summary() {
    if let Ok(summary) = SUMMARY.lock() {
        for (what, count) in &summary.0 {
            println!("{count:6} {what}");
        }
        for note in &summary.1 {
            println!("  {note}");
        }
    }
}

/// Converts an asset without its Quest half, and compares the two halves where
/// there is one. Refusing to convert is not a failure here, but is counted.
pub fn check(id: u32, asset: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let target = TargetProfile::by_id(TARGET)?;
    let pc = half(asset, Platform::Windows)?.context("no PC bundle")?;
    let quest = half(asset, Platform::Android)?;
    let mut input = asset.to_vec();
    if quest.is_some() {
        ensure!(
            convert(asset, target, &limits)?.bytes == asset,
            "an asset for Quest changed"
        );
        input = without(asset, Platform::Android)?;
    }
    let output = match convert(&input, target, &limits) {
        Ok(output) => output,
        Err(error) => {
            note(format!("{id} refused: {error}"));
            count("assets refused");
            return Ok(());
        }
    };
    ensure!(
        convert(&input, target, &limits)?.bytes == output.bytes,
        "output is not deterministic"
    );
    ensure!(
        convert(&output.bytes, target, &limits)?.bytes == output.bytes,
        "output is not stable"
    );
    count("assets converted");
    for entry in &output.report.entries {
        if entry.kind != "texture" && entry.kind != "shader" {
            let what = entry.note.as_deref().unwrap_or_default();
            count(format!(
                "report: {} {:?}: {what}",
                entry.kind, entry.fidelity
            ));
        }
    }
    check_archive(&input, &output.bytes)?;
    fs::write(dir().join(format!("{id}.whacker")), &output.bytes)?;
    let ours = half(&output.bytes, Platform::Android)?.context("no Quest bundle")?;
    fs::write(dir().join(format!("{id}-pc.bundle")), &pc)?;
    fs::write(dir().join(format!("{id}-ours.bundle")), &ours)?;
    if let Some(quest) = quest {
        fs::write(dir().join(format!("{id}-unity.bundle")), &quest)?;
        compare(id, &pc, &ours, &quest)?;
        count("assets compared with Unity's Quest half");
    }
    Ok(())
}

/// The bundle for one platform in an asset.
pub(crate) fn half(asset: &[u8], platform: Platform) -> Result<Option<Vec<u8>>> {
    let found = inspect(asset, &Limits::default())?.bundles;
    let mut pairs = found.iter().zip(crate::rewrite::bundles(asset)?);
    let half = pairs.find(|(info, _)| info.platform == Some(platform));
    Ok(half.map(|(_, (_, bytes))| bytes))
}

pub fn without(asset: &[u8], platform: Platform) -> Result<Vec<u8>> {
    let found = inspect(asset, &Limits::default())?.bundles;
    let mut archive = ZipArchive::new(Cursor::new(asset))?;
    let mut output = ZipWriter::new(Cursor::new(Vec::new()));
    for index in 0..archive.len() {
        let entry = archive.by_index_raw(index)?;
        let mut bundles = found.iter();
        let is_half = bundles.any(|info| {
            info.platform == Some(platform) && info.path.as_deref() == Some(entry.name())
        });
        if !is_half {
            output.raw_copy_file(entry)?;
        }
    }
    Ok(output.finish()?.into_inner())
}

/// A host finds everything through `package.json`.
pub fn check_archive(input: &[u8], output: &[u8]) -> Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(output))?;
    let manifest: serde_json::Value = serde_json::from_reader(archive.by_name("package.json")?)?;
    let info = inspect(output, &Limits::default())?;
    for (field, platform) in [
        ("pcFileName", Platform::Windows),
        ("androidFileName", Platform::Android),
    ] {
        let name = manifest[field].as_str().context(field)?;
        let mut bundles = info.bundles.iter();
        let found = bundles
            .any(|item| item.platform == Some(platform) && item.path.as_deref() == Some(name));
        ensure!(found, "{field} names no bundle for its platform");
    }
    let descriptor = &manifest["descriptor"];
    for field in ["objectName", "author", "description"] {
        ensure!(descriptor[field].is_string(), "{field} is not text");
    }
    match descriptor["coverImage"].as_str() {
        // Some published archives name an image they do not have.
        Some(name)
            if archive.index_for_name(name).is_none()
                && ZipArchive::new(Cursor::new(input)).is_ok() =>
        {
            count("archives that never had the cover image they name");
        }
        Some(name) => {
            let mut bytes = Vec::new();
            archive.by_name(name)?.read_to_end(&mut bytes)?;
            ensure!(!bytes.is_empty(), "cover image is empty");
            count("archives with a cover image");
        }
        None => count("archives without a cover image"),
    }
    ensure!(manifest["config"]["hasTrail"].is_boolean(), "hasTrail");
    Ok(())
}

fn compare(id: u32, pc: &[u8], ours: &[u8], unity: &[u8]) -> Result<()> {
    let limits = Limits::default();
    let bundles = [pc, ours, unity].map(|bytes| Bundle::parse(bytes, &limits));
    let [pc, ours, unity] = bundles;
    let bundles = [pc?, ours?, unity?];
    let mut files = Vec::new();
    for bundle in &bundles {
        let entry = bundle.files.iter().find(|entry| entry.flags & 4 != 0);
        let entry = entry.context("no serialized file")?;
        files.push(SerializedFile::parse(bundle.contents(entry), &limits)?);
    }
    let [_, ours, unity] = files.as_slice() else {
        bail!("expected three files");
    };
    ensure!(ours.raw_target == unity.raw_target, "target differs");
    ensure!(ours.types == unity.types, "types differ");
    let ids = |file: &SerializedFile| -> Vec<_> {
        let objects = file.objects.iter();
        objects
            .map(|item| (item.path_id, item.type_index))
            .collect()
    };
    ensure!(ids(ours) == ids(unity), "objects differ");
    for object in &ours.objects {
        let class = ours.object_type(object)?.class_id;
        let mut values = Vec::new();
        for file in &files {
            let object = file.object(object.path_id).context("missing object")?;
            values.push(file.read_object(object, &limits)?);
        }
        let name = text(values[0].get("m_Name"));
        if TEXTURES.contains(&class) {
            texture(id, &name, &bundles, &values).with_context(|| format!("texture {name}"))?;
            for value in &mut values {
                for field in ["m_TextureFormat", "m_CompleteImageSize", "image data"] {
                    *value.field_mut(field)? = Value::Bool(false);
                }
            }
        }
        if class == SHADER {
            shader(id, &values[1], &values[2])?;
            continue;
        }
        for value in &mut values {
            if let Some(stream) = value.get_mut("m_StreamData") {
                *stream = Value::Bool(false);
            }
            if class == ASSET_BUNDLE {
                for field in ["m_Name", "m_AssetBundleName"] {
                    *value.field_mut(field)? = Value::Bool(false);
                }
            }
        }
        ensure!(
            values[1] == values[2],
            "object {} of class {class} differs",
            object.path_id
        );
        count("other objects equal to Unity's");
    }
    Ok(())
}

pub fn text(value: Option<&Value>) -> String {
    value.and_then(Value::as_str).unwrap_or_default().to_owned()
}

pub fn number(value: &Value, field: &str) -> Result<i64> {
    value.field(field)?.as_i64().context("not a number")
}

// Textures

pub fn pixels(bundle: &Bundle, value: &Value) -> Result<Vec<u32>> {
    let stream = value.field("m_StreamData")?;
    let size = number(stream, "size")? as usize;
    let data = if size == 0 {
        value.field("image data")?.as_bytes().context("no data")?
    } else {
        let path = text(stream.get("path"));
        let mut files = bundle.files.iter();
        let file = files.find(|file| path.ends_with(&file.path) && file.flags & 4 == 0);
        let start = number(stream, "offset")? as usize;
        let file = bundle.contents(file.context("no resource file")?);
        file.get(start..start + size).context("out of bounds")?
    };
    // Only the first level of the first image.
    let (width, height) = (number(value, "m_Width")?, number(value, "m_Height")?);
    let (width, height) = (width as usize, height as usize);
    let mut out = vec![0; width * height];
    let decoded = match number(value, "m_TextureFormat")? {
        3 => {
            for (out, pixel) in out.iter_mut().zip(data.chunks_exact(3)) {
                *out = u32::from_le_bytes([pixel[2], pixel[1], pixel[0], 255]);
            }
            Ok(())
        }
        4 => {
            for (out, pixel) in out.iter_mut().zip(data.chunks_exact(4)) {
                *out = u32::from_le_bytes([pixel[2], pixel[1], pixel[0], pixel[3]]);
            }
            Ok(())
        }
        10 => texture2ddecoder::decode_bc1a(data, width, height, &mut out),
        12 => texture2ddecoder::decode_bc3(data, width, height, &mut out),
        25 => texture2ddecoder::decode_bc7(data, width, height, &mut out),
        34 => texture2ddecoder::decode_etc1(data, width, height, &mut out),
        45 => texture2ddecoder::decode_etc2_rgb(data, width, height, &mut out),
        47 => texture2ddecoder::decode_etc2_rgba8(data, width, height, &mut out),
        other => bail!("texture format {other}"),
    };
    decoded.map_err(anyhow::Error::msg)?;
    Ok(out)
}

/// Peak signal-to-noise ratio over all four channels, in decibels.
pub fn psnr(a: &[u32], b: &[u32]) -> f64 {
    let mut sum = 0u64;
    for (a, b) in a.iter().zip(b) {
        for (a, b) in a.to_le_bytes().into_iter().zip(b.to_le_bytes()) {
            sum += u64::from(a.abs_diff(b)).pow(2);
        }
    }
    let mean = sum as f64 / (a.len() * 4) as f64;
    (10.0 * (255.0 * 255.0 / mean).log10()).min(99.0)
}

fn texture(id: u32, name: &str, bundles: &[Bundle; 3], values: &[Value]) -> Result<()> {
    let mut decoded = Vec::new();
    for (bundle, value) in bundles.iter().zip(values) {
        decoded.push(pixels(bundle, value)?);
    }
    let ours = psnr(&decoded[0], &decoded[1]);
    let unity = psnr(&decoded[0], &decoded[2]);
    count(match ours - unity {
        gain if gain >= 0.0 => "textures at least as close to the PC one as Unity's",
        gain if gain >= -1.0 => "textures up to 1 dB further from the PC one than Unity's",
        _ => "textures over 1 dB further from the PC one than Unity's",
    });
    if ours - unity < -1.0 || ours < 30.0 {
        note(format!(
            "{id} texture {name}: {ours:.1} dB, Unity {unity:.1} dB"
        ));
    }
    Ok(())
}

// Shaders

/// What a variant binds, with names in place of indices.
#[derive(Debug, Default, PartialEq, Eq)]
struct Bindings {
    kind: i64,
    requirements: i64,
    source_map: i64,
    textures: BTreeSet<String>,
    uniforms: BTreeSet<String>,
    blocks: BTreeSet<String>,
}

/// Bindings by sub-shader, pass, stage, tier and keywords.
type Variants = BTreeMap<(usize, usize, &'static str, i64, Vec<String>), Bindings>;

fn variants(form: &Value) -> Result<Variants> {
    let mut found = Variants::new();
    let list = |value: &Value, field: &str| -> Result<Vec<Value>> {
        Ok(value.field(field)?.as_array().unwrap_or_default().to_vec())
    };
    for (sub_index, sub_shader) in list(form, "m_SubShaders")?.iter().enumerate() {
        for (pass_index, pass) in list(sub_shader, "m_Passes")?.iter().enumerate() {
            let table = pass.field("m_NameIndices")?.as_map().unwrap_or_default();
            let names: BTreeMap<i64, String> = table
                .iter()
                .filter_map(|(name, index)| Some((index.as_i64()?, text(Some(name)))))
                .collect();
            let named = |value: &Value| -> Result<String> {
                let index = number(value, "m_NameIndex")?;
                names.get(&index).cloned().context("unknown name")
            };
            for stage in ["progVertex", "progFragment"] {
                for program in list(pass.field(stage)?, "m_SubPrograms")? {
                    let mut keywords = Vec::new();
                    for field in ["m_GlobalKeywordIndices", "m_LocalKeywordIndices"] {
                        for index in list(&program, field)? {
                            let index = index.as_i64().context("not a number")?;
                            keywords.push(names.get(&index).cloned().context("unknown name")?);
                        }
                    }
                    keywords.sort();
                    let mut item = Bindings {
                        kind: number(&program, "m_GpuProgramType")?,
                        requirements: number(&program, "m_ShaderRequirements")?,
                        source_map: number(program.field("m_Channels")?, "m_SourceMap")?,
                        ..Bindings::default()
                    };
                    for texture in list(&program, "m_TextureParams")? {
                        let dimension = number(&texture, "m_Dim")?;
                        let name = named(&texture)?;
                        item.textures.insert(format!("{name}:{dimension}"));
                    }
                    for buffer in list(&program, "m_ConstantBuffers")? {
                        let name = named(&buffer)?;
                        if name != "$Globals" {
                            item.blocks
                                .insert(format!("{name}:{}", number(&buffer, "m_Size")?));
                            continue;
                        }
                        for (field, shape) in [
                            ("m_VectorParams", "m_Dim"),
                            ("m_MatrixParams", "m_RowCount"),
                        ] {
                            for uniform in list(&buffer, field)? {
                                item.uniforms.insert(format!(
                                    "{}:{field}:{}:{}",
                                    named(&uniform)?,
                                    number(&uniform, shape)?,
                                    number(&uniform, "m_ArraySize")?
                                ));
                            }
                        }
                    }
                    let tier = number(&program, "m_ShaderHardwareTier")?;
                    let key = (sub_index, pass_index, stage, tier, keywords);
                    ensure!(found.insert(key, item).is_none(), "variant appears twice");
                }
            }
        }
    }
    Ok(found)
}

fn shader(id: u32, ours: &Value, unity: &Value) -> Result<()> {
    let form = ours.field("m_ParsedForm")?;
    let name = text(form.get("m_Name"));
    ensure!(
        ours.field("platforms")? == unity.field("platforms")?,
        "graphics APIs differ"
    );
    let a = variants(form)?;
    let b = variants(unity.field("m_ParsedForm")?)?;
    for (key, unity) in &b {
        let Some(ours) = a.get(key) else {
            count("shader variants we lack");
            note(format!("{id} {name}: lacks {key:?}"));
            continue;
        };
        count("shader variants in both");
        for (what, equal) in [
            ("program types", ours.kind == unity.kind),
            ("requirements", ours.requirements == unity.requirements),
            ("vertex data", ours.source_map == unity.source_map),
        ] {
            if !equal {
                count(format!("shader variants with other {what}"));
                note(format!(
                    "{id} {name} {}: {what} {} {} {}, Unity {} {} {}",
                    key.2,
                    ours.kind,
                    ours.requirements,
                    ours.source_map,
                    unity.kind,
                    unity.requirements,
                    unity.source_map
                ));
            }
        }
        for (what, ours, unity) in [
            ("texture", &ours.textures, &unity.textures),
            ("uniform", &ours.uniforms, &unity.uniforms),
            ("block", &ours.blocks, &unity.blocks),
        ] {
            for (who, a, b) in [("only ours", ours, unity), ("only Unity's", unity, ours)] {
                for item in a.difference(b) {
                    count(format!("{what}s bound by {who}"));
                    let kind = if key.4.iter().any(|word| word == "STEREO_MULTIVIEW_ON") {
                        "multiview"
                    } else {
                        "one eye"
                    };
                    note(format!("{what} {item}: {who}, {kind}, {name}"));
                }
            }
        }
    }
    for key in a.keys().filter(|key| !b.contains_key(key)) {
        count("shader variants Unity lacks");
        note(format!("{id} {name}: only ours {key:?}"));
    }
    // Everything else, such as render state, must be the same.
    let rest = |shader: &Value| -> Result<Value> {
        let mut form = shader.field("m_ParsedForm")?.clone();
        for sub_shader in array(form.field_mut("m_SubShaders")?)? {
            for pass in array(sub_shader.field_mut("m_Passes")?)? {
                for field in ["m_NameIndices", "progVertex", "progFragment"] {
                    *pass.field_mut(field)? = Value::Bool(false);
                }
            }
        }
        Ok(form)
    };
    if rest(ours)? == rest(unity)? {
        count("shaders with equal state");
    } else {
        count("shaders with other state");
        note(format!("{id} {name}: state differs"));
    }
    Ok(())
}

fn array(value: &mut Value) -> Result<&mut Vec<Value>> {
    match value {
        Value::Array(items) => Ok(items),
        _ => bail!("not an array"),
    }
}
