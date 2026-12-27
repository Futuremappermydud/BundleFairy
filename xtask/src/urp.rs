//! Inspects and tests URP demo bundles and BiRP -> URP shader conversions.

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Conversion, Limits, ReportEntry, TargetProfile};
use bundle_fairy_shader::{dxbc, sm5};
use bundle_fairy_unity::{
    BuildTarget, Bundle, SerializedFile, ShaderBindingKind, ShaderEntry, ShaderPrograms, Value,
};
use std::io::{Cursor, Read};
use zip::ZipArchive;

use crate::corpus::Asset;

/// Targets, the folder in `target/urp` for each, and the built-in targets to
/// test converting back to.
const TARGETS: [(&str, &str, &[&str]); 2] = [
    ("pc-urp-spi", "pc", &["pc-birp-sp", "pc-birp-spi"]),
    ("quest-urp-multiview", "quest", &["quest-birp-multiview"]),
];
const SHADER_CLASS: i32 = 48;
const IS_SERIALIZED: u32 = 4;

fn dir() -> PathBuf {
    crate::root().join("target/urp")
}

/// Empties the folders that [`check`] fills.
pub fn prepare() -> Result<()> {
    for (_, folder, _) in TARGETS {
        let dir = dir().join(folder);
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
    }
    Ok(())
}

/// Converts an asset for both URP targets and saves the results.
pub fn check(asset: &Asset, bytes: &[u8]) -> Result<()> {
    let mut problems = Vec::new();
    for (target, folder, built_ins) in TARGETS {
        match asset.convert(bytes, TargetProfile::by_id(target)?) {
            Ok(Some(output)) => {
                fs::write(dir().join(folder).join(asset.id.to_string()), &output.bytes)?;
                for &built_in in built_ins {
                    if built_in == "pc-birp-sp" && !asset.has_pc_bundle() {
                        continue;
                    }
                    if let Err(error) = check_way_back(&output, TargetProfile::by_id(built_in)?) {
                        problems.push(format!("{error:#}"));
                    }
                }
            }
            Ok(None) => {}
            Err(error) => problems.push(format!("{error:#}")),
        }
    }
    ensure!(problems.is_empty(), "{}", problems.join("; "));
    Ok(())
}

/// Converts URP output back to the built-in pipeline and checks idempotence.
fn check_way_back(output: &Conversion, target: &TargetProfile) -> Result<()> {
    let is_urp = |entry: &ReportEntry| {
        let note = entry.note.as_deref();
        note.is_some_and(|note| note.starts_with("converted to URP"))
    };
    if !output.report.entries.iter().any(is_urp) {
        return Ok(());
    }
    let back = bundle_fairy::convert(&output.bytes, target, &Limits::default())
        .with_context(|| format!("URP to {}", target.id))?;
    let converted_back = |entry: &ReportEntry| {
        entry
            .note
            .as_deref()
            .is_some_and(|note| note.starts_with("converted from URP to built-in pipeline"))
    };
    if !back.report.entries.iter().any(converted_back) {
        bail!("URP to {} did not report URP->BiRP conversion", target.id);
    }
    crate::serialized::check_components(&back.bytes)
        .with_context(|| format!("URP to {} components", target.id))?;
    let again = bundle_fairy::convert(&back.bytes, target, &Limits::default())
        .with_context(|| format!("URP to {} idempotence", target.id))?;
    if again.bytes != back.bytes {
        bail!("URP to {} was not idempotent", target.id);
    }
    Ok(())
}

pub fn survey_corpus() -> Result<()> {
    let limits = Limits::default();
    let mut shaders = 0usize;
    let mut lightmodes: BTreeMap<String, usize> = BTreeMap::new();
    let mut pass_types: BTreeMap<i64, usize> = BTreeMap::new();
    let mut forward_pass_counts: BTreeMap<usize, usize> = BTreeMap::new();
    let mut grab_names: BTreeMap<String, usize> = BTreeMap::new();
    let mut cbuf_names: BTreeMap<String, usize> = BTreeMap::new();
    let mut birp_uniforms: BTreeMap<String, usize> = BTreeMap::new();
    let mut render_pipelines: BTreeMap<String, usize> = BTreeMap::new();

    let watch_uniforms: BTreeSet<&str> = [
        "_WorldSpaceLightPos0",
        "_LightColor0",
        "_MainLightPosition",
        "_MainLightColor",
        "_GrabTexture",
        "_CameraOpaqueTexture",
        "_CameraDepthTexture",
        "_ShadowMapTexture",
        "unity_SHAr",
        "unity_SHAg",
        "unity_SHAb",
        "unity_SHBr",
        "unity_SHBg",
        "unity_SHBb",
        "unity_SHC",
        "unity_SpecCube0",
        "unity_SpecCube1",
        "unity_4LightPosX0",
        "unity_LightColor",
        "unity_FogColor",
        "unity_FogParams",
        "_LightMatrix0",
        "unity_WorldToLight",
        "unity_WorldToShadow",
    ]
    .into_iter()
    .collect();

    let mut entries: Vec<_> = fs::read_dir("corpus/files")?
        .filter_map(|e| e.ok())
        .map(|e| e.path())
        .collect();
    entries.sort();

    for path in entries {
        let bytes = fs::read(&path)?;
        let bundles = extract_windows_bundles(&bytes, &limits)?;
        for bundle_bytes in bundles {
            let bundle = Bundle::parse(&bundle_bytes, &limits)?;
            for entry in &bundle.files {
                if entry.flags & IS_SERIALIZED == 0 {
                    continue;
                }
                let file = SerializedFile::parse(bundle.contents(entry), &limits)?;
                if file.target() != BuildTarget::Windows {
                    continue;
                }
                for object in &file.objects {
                    if file.types.get(object.type_index).map(|t| t.class_id) != Some(SHADER_CLASS) {
                        continue;
                    }
                    let shader = file.read_object(object, &limits)?;
                    shaders += 1;
                    let form = shader.field("m_ParsedForm")?;
                    for sub in array(form.field("m_SubShaders")?) {
                        for (k, v) in read_map(
                            sub.field("m_Tags")?
                                .get("tags")
                                .unwrap_or(sub.field("m_Tags")?),
                        ) {
                            if k.as_str() == Some("RenderPipeline") {
                                *render_pipelines
                                    .entry(v.as_str().unwrap_or("").to_owned())
                                    .or_default() += 1;
                            }
                        }
                        let mut fwd_count = 0usize;
                        for pass in array(sub.field("m_Passes")?) {
                            let ptype = pass.field("m_Type")?.as_i64().unwrap_or(-1);
                            *pass_types.entry(ptype).or_default() += 1;
                            if ptype == 2 {
                                let gname = pass
                                    .get("m_TextureName")
                                    .and_then(|v| v.as_str())
                                    .unwrap_or("")
                                    .to_owned();
                                *grab_names.entry(gname).or_default() += 1;
                            }
                            let state = pass.field("m_State")?;
                            let tags = state.field("m_Tags")?;
                            let mut lm = "(none)".to_owned();
                            for (k, v) in read_map(tags.get("tags").unwrap_or(tags)) {
                                if k.as_str().map(|s| s.eq_ignore_ascii_case("LIGHTMODE"))
                                    == Some(true)
                                {
                                    lm = v.as_str().unwrap_or("").to_owned();
                                }
                            }
                            if ptype == 0 {
                                *lightmodes.entry(lm.clone()).or_default() += 1;
                                if lm == "(none)"
                                    || lm.eq_ignore_ascii_case("FORWARDBASE")
                                    || lm.eq_ignore_ascii_case("ALWAYS")
                                {
                                    fwd_count += 1;
                                }
                            }
                            if let Some(names) = pass.get("m_NameIndices") {
                                for (k, _) in read_map(names) {
                                    if let Some(s) = k.as_str() {
                                        if watch_uniforms.contains(s) {
                                            *birp_uniforms.entry(s.to_owned()).or_default() += 1;
                                        }
                                        if s.starts_with("Unity") || s == "$Globals" {
                                            *cbuf_names.entry(s.to_owned()).or_default() += 1;
                                        }
                                    }
                                }
                            }
                        }
                        *forward_pass_counts.entry(fwd_count).or_default() += 1;
                    }
                }
            }
        }
    }

    println!("Surveyed {shaders} Windows shaders across corpus:");
    println!("  SubShader RenderPipeline tags: {render_pipelines:?}");
    println!("  Pass types (0=Normal, 1=Use, 2=Grab): {pass_types:?}");
    println!("  GrabPass texture names: {grab_names:?}");
    println!("  Normal pass LIGHTMODE tags: {lightmodes:?}");
    println!("  Forward passes per SubShader: {forward_pass_counts:?}");
    println!("  CBuffer-like names in m_NameIndices: {cbuf_names:?}");
    println!("  Watched BiRP/URP uniforms in m_NameIndices: {birp_uniforms:?}");
    Ok(())
}

fn extract_windows_bundles(bytes: &[u8], limits: &Limits) -> Result<Vec<Vec<u8>>> {
    if bytes.starts_with(b"UnityFS") {
        return Ok(vec![bytes.to_vec()]);
    }
    if bytes.starts_with(b"PK\x03\x04") {
        let mut archive = ZipArchive::new(Cursor::new(bytes))?;
        let mut out = Vec::new();
        for i in 0..archive.len() {
            let mut entry = archive.by_index(i)?;
            let mut buf = Vec::new();
            entry.read_to_end(&mut buf)?;
            if buf.starts_with(b"UnityFS")
                && let Ok(b) = Bundle::parse(&buf, limits)
            {
                let is_win = b.files.iter().any(|f| {
                    f.flags & IS_SERIALIZED != 0
                        && SerializedFile::parse(b.contents(f), limits)
                            .map(|sf| sf.target() == BuildTarget::Windows)
                            .unwrap_or(false)
                });
                if is_win {
                    out.push(buf);
                }
            }
        }
        return Ok(out);
    }
    Ok(Vec::new())
}

pub fn inspect_demo() -> Result<()> {
    let dir = Path::new("target/urp-demo");
    for name in [
        "birp-pc.bundle",
        "urp-pc.bundle",
        "birp-quest.bundle",
        "urp-quest.bundle",
    ] {
        let path = dir.join(name);
        println!("================================================================");
        println!("BUNDLE: {}", path.display());
        println!("================================================================");
        inspect_bundle(&path)?;
    }
    Ok(())
}

pub fn inspect_bundle(path: &Path) -> Result<()> {
    let limits = Limits::default();
    let bytes = fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let bundle = Bundle::parse(&bytes, &limits)?;
    for entry in &bundle.files {
        if entry.flags & IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), &limits)?;
        println!(
            "SerializedFile: {} (version={}, target={:?}, format={})",
            entry.path,
            file.unity_version,
            file.target(),
            file.format()
        );
        for object in &file.objects {
            if file.types.get(object.type_index).map(|t| t.class_id) != Some(SHADER_CLASS) {
                continue;
            }
            let value = file.read_object(object, &limits)?;
            inspect_shader(&value, &limits)?;
        }
    }
    Ok(())
}

fn inspect_shader(shader: &Value, limits: &Limits) -> Result<()> {
    let form = shader.field("m_ParsedForm")?;
    let name = form.field("m_Name")?.as_str().unwrap_or("?");
    let platforms: Vec<i64> = array(shader.field("platforms")?)
        .iter()
        .filter_map(|v| v.as_i64())
        .collect();
    println!("\n--- Shader: {name} (platforms={platforms:?}) ---");

    if let Some(kws) = form.get("m_KeywordNames") {
        let names: Vec<&str> = array(kws).iter().filter_map(|v| v.as_str()).collect();
        let flags: Vec<i64> = form
            .get("m_KeywordFlags")
            .map(|f| array(f).iter().filter_map(|v| v.as_i64()).collect())
            .unwrap_or_default();
        println!("  m_KeywordNames: {names:?} (flags={flags:?})");
    }

    let mut param_indices = BTreeSet::new();
    for (si, sub) in array(form.field("m_SubShaders")?).iter().enumerate() {
        let tags = format_tags(sub.field("m_Tags")?);
        let lod = sub.field("m_LOD")?.as_i64().unwrap_or(0);
        println!("  SubShader[{si}] LOD={lod} tags={tags}");
        for (pi, pass) in array(sub.field("m_Passes")?).iter().enumerate() {
            let ptype = pass.field("m_Type")?.as_i64().unwrap_or(-1);
            let state = pass.field("m_State")?;
            let pname = state.field("m_Name")?.as_str().unwrap_or("");
            let ptags = format_tags(state.field("m_Tags")?);
            let grab = pass
                .get("m_TextureName")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            println!("    Pass[{pi}] type={ptype} name={pname:?} grab={grab:?} tags={ptags}");

            let mut idx_to_name = std::collections::BTreeMap::new();
            if let Some(names) = pass.get("m_NameIndices") {
                for (k, v) in read_map(names) {
                    if let (Some(k), Some(v)) = (k.as_str(), v.as_i64()) {
                        idx_to_name.insert(v, k.to_owned());
                    }
                }
            }

            for stage in ["progVertex", "progFragment"] {
                let prog = pass.field(stage)?;
                let mut count = 0usize;
                if let Some(player) = prog.get("m_PlayerSubPrograms") {
                    for tier in array(player) {
                        for _subprog in array(tier) {
                            count += 1;
                        }
                    }
                }
                if let Some(pidx) = prog.get("m_ParameterBlobIndices") {
                    for tier in array(pidx) {
                        for idx in array(tier) {
                            if let Some(v) = idx.as_i64()
                                && v >= 0
                            {
                                param_indices.insert(v as usize);
                            }
                        }
                    }
                }
                println!("      {stage}: player_variants={count}");
                if let Some(common) = prog.get("m_CommonParameters") {
                    print_common(common, &idx_to_name);
                }
            }
        }
    }

    // Decompress and parse the first platform's blob
    let blob = shader.field("compressedBlob")?.as_bytes().unwrap_or(&[]);
    let offsets = first_nested_ints(shader.field("offsets")?);
    let comp = first_nested_ints(shader.field("compressedLengths")?);
    let decomp = first_nested_ints(shader.field("decompressedLengths")?);
    if !offsets.is_empty() {
        let mut unpacked = Vec::new();
        for ((&off, &clen), &dlen) in offsets.iter().zip(&comp).zip(&decomp) {
            let start = off as usize;
            let end = start.saturating_add(clen as usize);
            let slice = blob.get(start..end).context("blob slice out of bounds")?;
            let part = lz4_flex::block::decompress(slice, dlen as usize)?;
            unpacked.extend_from_slice(&part);
        }
        let segmented = true;
        let parsed =
            ShaderPrograms::parse_with_parameters(&unpacked, segmented, &param_indices, limits)?;
        println!(
            "  Blob entries: {} (param_indices={:?})",
            parsed.programs.len(),
            param_indices
        );
        for (ei, entry) in parsed.programs.iter().enumerate() {
            match entry {
                ShaderEntry::Program(p) => {
                    println!(
                        "    Entry[{ei}] PROGRAM v={} kind={} code={}B bufs={} binds={}",
                        p.version,
                        p.kind,
                        p.code.len(),
                        p.buffers.len(),
                        p.bindings.len()
                    );
                    print_buffers_and_bindings(&p.buffers, &p.bindings);
                    if platforms.first() == Some(&4)
                        && let Some(dxbc_bytes) = p.code.get(38..)
                        && ei < 2
                    {
                        if let Ok(chunks) = dxbc::chunks(dxbc_bytes) {
                            for chunk in chunks {
                                if (&chunk.tag == b"SHDR" || &chunk.tag == b"SHEX")
                                    && let Ok(prog) = sm5::Program::decode(chunk.data)
                                {
                                    let text = prog.to_string();
                                    let preview: String = text
                                        .lines()
                                        .take(25)
                                        .collect::<Vec<_>>()
                                        .join("\n        ");
                                    println!(
                                        "      DXBC({}):\n        {preview}",
                                        prog.stage as u8
                                    );
                                }
                            }
                        }
                    } else if platforms.first() == Some(&9) && !p.code.is_empty() && ei < 2 {
                        let text = String::from_utf8_lossy(&p.code);
                        let preview: String =
                            text.lines().take(35).collect::<Vec<_>>().join("\n        ");
                        println!("      GLES:\n        {preview}");
                    }
                }
                ShaderEntry::Parameters(params) => {
                    println!(
                        "    Entry[{ei}] PARAMS bufs={} binds={}",
                        params.buffers.len(),
                        params.bindings.len()
                    );
                    print_buffers_and_bindings(&params.buffers, &params.bindings);
                }
            }
        }
    }

    Ok(())
}

fn print_buffers_and_bindings(
    buffers: &[bundle_fairy_unity::ConstantBufferInfo],
    bindings: &[bundle_fairy_unity::ShaderBinding],
) {
    for b in buffers {
        let params: Vec<String> = b
            .parameters
            .iter()
            .map(|p| {
                format!(
                    "{}@{}({}x{},m={},a={})",
                    p.name, p.offset, p.rows, p.columns, p.is_matrix, p.array_size
                )
            })
            .collect();
        println!(
            "      cbuf {:?} size={}: [{}]",
            b.name,
            b.size,
            params.join(", ")
        );
    }
    for bind in bindings {
        let kind = match bind.kind {
            ShaderBindingKind::Texture {
                dimension,
                sampler,
                multisampled,
            } => {
                format!("tex(dim={dimension},samp={sampler},ms={multisampled})")
            }
            ShaderBindingKind::ConstantBuffer(v) => format!("cbuf({v})"),
            ShaderBindingKind::Other { kind, value } => format!("other({kind},{value})"),
        };
        println!("      bind {:?} reg={} {kind}", bind.name, bind.register);
    }
}

fn print_common(common: &Value, names: &std::collections::BTreeMap<i64, String>) {
    let resolve = |idx: i64| {
        names
            .get(&idx)
            .cloned()
            .unwrap_or_else(|| format!("#{idx}"))
    };
    if let Some(cbufs) = common.get("m_ConstantBuffers") {
        for cb in array(cbufs) {
            let name = cb
                .get("m_NameIndex")
                .and_then(|v| v.as_i64())
                .map(resolve)
                .unwrap_or_default();
            let size = cb.get("m_Size").and_then(|v| v.as_i64()).unwrap_or(0);
            let mut params = Vec::new();
            for list in ["m_MatrixParams", "m_VectorParams"] {
                if let Some(items) = cb.get(list) {
                    for p in array(items) {
                        let pname = p
                            .get("m_NameIndex")
                            .and_then(|v| v.as_i64())
                            .map(resolve)
                            .unwrap_or_default();
                        let off = p.get("m_Index").and_then(|v| v.as_i64()).unwrap_or(0);
                        params.push(format!("{pname}@{off}"));
                    }
                }
            }
            println!(
                "        common cbuf {name:?} size={size}: [{}]",
                params.join(", ")
            );
        }
    }
    if let Some(cbinds) = common.get("m_ConstantBufferBindings") {
        for b in array(cbinds) {
            let name = b
                .get("m_NameIndex")
                .and_then(|v| v.as_i64())
                .map(resolve)
                .unwrap_or_default();
            let idx = b.get("m_Index").and_then(|v| v.as_i64()).unwrap_or(0);
            println!("        common bind cbuf {name:?} -> cb{idx}");
        }
    }
    if let Some(texs) = common.get("m_TextureParams") {
        for t in array(texs) {
            let name = t
                .get("m_NameIndex")
                .and_then(|v| v.as_i64())
                .map(resolve)
                .unwrap_or_default();
            let idx = t.get("m_Index").and_then(|v| v.as_i64()).unwrap_or(0);
            let dim = t.get("m_Dim").and_then(|v| v.as_i64()).unwrap_or(0);
            println!("        common tex {name:?} -> t{idx} (dim={dim})");
        }
    }
}

fn format_tags(tags: &Value) -> String {
    let mut pairs = Vec::new();
    let target = tags.get("tags").unwrap_or(tags);
    for (k, v) in read_map(target) {
        if let (Some(k), Some(v)) = (k.as_str(), v.as_str()) {
            pairs.push(format!("{k}={v}"));
        }
    }
    format!("[{}]", pairs.join(", "))
}

fn read_map(v: &Value) -> &[(Value, Value)] {
    match v {
        Value::Map(entries) => entries,
        Value::Struct(fields) => {
            for (_, inner) in fields {
                if let Value::Map(entries) = inner {
                    return entries;
                }
            }
            &[]
        }
        _ => &[],
    }
}

fn first_nested_ints(v: &Value) -> Vec<i64> {
    let outer = array(v);
    let Some(first) = outer.first() else {
        return Vec::new();
    };
    array(first).iter().filter_map(|x| x.as_i64()).collect()
}

fn array(v: &Value) -> &[Value] {
    match v {
        Value::Array(items) => items,
        Value::Struct(fields) => fields
            .iter()
            .find(|(k, _)| k.as_ref() == "Array")
            .and_then(|(_, inner)| match inner {
                Value::Array(items) => Some(items.as_slice()),
                _ => None,
            })
            .unwrap_or(&[]),
        _ => &[],
    }
}
