//! A readable view of m_ParsedForm. Program recovery is opt-in.
mod programs;
mod unity;

use crate::{
    Error, Limits, Result,
    convert::IS_SERIALIZED,
    inspect::{inspect_archive, open_archive},
    shader::object::{
        GRAB_PASS, SHADER_CLASS, STAGES, blob_index, integer, stage_variants, visit_keywords,
    },
};
use bundle_fairy_unity::{Bundle, SerializedFile, Value};
use programs::Programs;
use std::fmt;

enum Mode {
    Listing,
    Programs,
    Unity(usize),
}

enum Bodies<'a> {
    None,
    Debug(Programs<'a>),
    Unity(unity::Unity<'a>),
}

/// List all serialized shaders in bundle and object order, including both
/// halves of an archive. This is diagnostic text, not recompilable source.
pub fn export_shaderlab(input: &[u8], limits: &Limits) -> Result<String> {
    export(input, limits, Mode::Listing)
}

/// Include stored GLES source and best-effort D3D11 stage reconstructions.
pub fn export_shaderlab_with_programs(input: &[u8], limits: &Limits) -> Result<String> {
    export(input, limits, Mode::Programs)
}

/// Export a single shader in listing order with HLSL and material variants.
pub fn export_unity_shader(input: &[u8], index: usize, limits: &Limits) -> Result<String> {
    export(input, limits, Mode::Unity(index))
}

fn export(input: &[u8], limits: &Limits, mut mode: Mode) -> Result<String> {
    let mut out = Listing {
        text: String::new(),
        limit: limits.max_unpacked_bytes,
    };
    if input.starts_with(Bundle::MAGIC) {
        out.bundle(&Bundle::parse(input, limits)?, None, limits, &mut mode)?;
    } else {
        inspect_archive(
            &mut open_archive(input, limits)?,
            limits,
            |_, _, info, bundle| {
                out.bundle(&bundle, info.path.as_deref(), limits, &mut mode)?;
                Ok(bundle)
            },
        )?;
    }
    if out.text.is_empty() && matches!(mode, Mode::Unity(_)) {
        return Err(Error::Unsupported("shader index out of range".into()));
    }
    if out.text.is_empty() {
        return Err(Error::Unsupported("asset contains no shaders".into()));
    }
    Ok(out.text)
}

struct Listing {
    text: String,
    limit: u64,
}

impl fmt::Write for Listing {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if self.text.len().saturating_add(s.len()) as u64 > self.limit {
            return Err(fmt::Error);
        }
        self.text.push_str(s);
        Ok(())
    }
}

fn string(v: &Value) -> Result<&str> {
    v.as_str()
        .ok_or_else(|| Error::Malformed("expected shader string".into()))
}

fn array(v: &Value) -> Result<&[Value]> {
    v.as_array()
        .ok_or_else(|| Error::Malformed("expected shader array".into()))
}

/// Whether a render state has this value, and no property sets it.
pub(crate) fn constant(operand: &Value, expected: f32) -> bool {
    matches!(
        operand.get("name").and_then(Value::as_str),
        Some("" | "<noninit>")
    ) && matches!(operand.get("val"),Some(Value::F32(n)) if *n==expected)
}

fn number(v: &Value, field: &str) -> Result<f32> {
    match v.field(field)? {
        Value::F32(n) => Ok(*n),
        _ => Err(Error::Malformed(format!("expected shader float {field}"))),
    }
}

impl Listing {
    fn write_fmt(&mut self, args: fmt::Arguments<'_>) -> Result<()> {
        fmt::write(self, args).map_err(|_| Error::LimitExceeded("ShaderLab listing size".into()))
    }

    fn bundle(
        &mut self,
        bundle: &Bundle,
        path: Option<&str>,
        limits: &Limits,
        mode: &mut Mode,
    ) -> Result<()> {
        for entry in &bundle.files {
            if entry.flags & IS_SERIALIZED == 0 {
                continue;
            }
            let file = SerializedFile::parse(bundle.contents(entry), limits)?;
            for obj in &file.objects {
                if file.object_type(obj)?.class_id != SHADER_CLASS {
                    continue;
                }
                if let Mode::Unity(remaining) = mode {
                    if !self.text.is_empty() {
                        return Ok(());
                    }
                    if *remaining != 0 {
                        *remaining -= 1;
                        continue;
                    }
                }
                let shader = file.read_fields(obj, limits, |key| {
                    key == "m_ParsedForm"
                        || !matches!(mode, Mode::Listing)
                            && matches!(
                                key,
                                "platforms"
                                    | "compressedBlob"
                                    | "offsets"
                                    | "compressedLengths"
                                    | "decompressedLengths"
                            )
                })?;
                let mut recovery = match mode {
                    Mode::Unity(_) => Bodies::Unity(unity::Unity::new(&shader, limits)?),
                    Mode::Programs => Bodies::Debug(Programs::new(&shader, limits)),
                    Mode::Listing => Bodies::None,
                };
                if let Some(path) = path {
                    writeln!(self, "// Archive member {path:?}")?;
                }
                writeln!(self, "// {:?}, path ID {}", entry.path, obj.path_id)?;
                self.shader(shader.field("m_ParsedForm")?, &mut recovery)?;
            }
        }
        Ok(())
    }

    fn shader(&mut self, form: &Value, recovery: &mut Bodies) -> Result<()> {
        let unity = matches!(recovery, Bodies::Unity(_));
        let name = string(form.field("m_Name")?)?;
        if unity {
            writeln!(
                self,
                "// Recovered preview. Selected variants and partial render state."
            )?;
            writeln!(self, "Shader {:?} {{", format!("BundleFairy/{name}"))?;
        } else {
            writeln!(
                self,
                "// ShaderLab debug listing only. Incomplete render state. Not recompilable."
            )?;
            writeln!(self, "Shader {name:?} {{")?;
        }
        if let Some(info) = form.get("m_PropInfo") {
            writeln!(self, "    Properties {{")?;
            for p in array(info.field("m_Props")?)? {
                self.property(p)?;
            }
            writeln!(self, "    }}")?;
        }
        for sub in array(form.field("m_SubShaders")?)? {
            writeln!(self, "    SubShader {{")?;
            self.tags(sub, "        ")?;
            for pass in array(sub.field("m_Passes")?)? {
                self.pass(form, pass, recovery)?;
            }
            writeln!(self, "    }}")?;
        }
        if unity {
            return writeln!(self, "    Fallback Off\n}}");
        }
        for (key, label) in [
            ("m_FallbackName", "Fallback"),
            ("m_CustomEditorName", "CustomEditor"),
        ] {
            if let Some(name) = form
                .get(key)
                .map(string)
                .transpose()?
                .filter(|s| !s.is_empty())
            {
                writeln!(self, "    {label} {name:?}")?;
            }
        }
        writeln!(self, "}}\n")
    }

    fn property(&mut self, p: &Value) -> Result<()> {
        write!(self, "        ")?;
        let flags = integer(p, "m_Flags")?;
        let attributes = array(p.field("m_Attributes")?)?;
        for (bit, attribute) in [
            (1, "HideInInspector"),
            (2, "PerRendererData"),
            (4, "NoScaleOffset"),
            (8, "Normal"),
            (16, "HDR"),
            (32, "Gamma"),
            (64, "NonModifiableTextureData"),
            (128, "MainTexture"),
            (256, "MainColor"),
        ] {
            if flags & bit != 0
                && !attributes.iter().any(|a| {
                    a.as_str()
                        .is_some_and(|s| s.eq_ignore_ascii_case(attribute))
                })
            {
                write!(self, "[{attribute}] ")?;
            }
        }
        for attribute in attributes {
            write!(self, "[{}] ", string(attribute)?.escape_debug())?;
        }
        let name = string(p.field("m_Name")?)?.escape_debug();
        let desc = string(p.field("m_Description")?)?;
        write!(self, "{name} ({desc:?}, ")?;
        let x = number(p, "m_DefValue[0]")?;
        match integer(p, "m_Type")? {
            ty @ (0 | 1) => {
                let kind = if ty == 0 { "Color" } else { "Vector" };
                write!(
                    self,
                    "{kind}) = ({x}, {}, {}, {})",
                    number(p, "m_DefValue[1]")?,
                    number(p, "m_DefValue[2]")?,
                    number(p, "m_DefValue[3]")?
                )?;
            }
            2 => write!(self, "Float) = {x}")?,
            3 => write!(
                self,
                "Range({}, {})) = {x}",
                number(p, "m_DefValue[1]")?,
                number(p, "m_DefValue[2]")?
            )?,
            4 => {
                let tex = p.field("m_DefTexture")?;
                let dim = integer(tex, "m_TexDim")?;
                let kind = match dim {
                    1 => "Any",
                    2 => "2D",
                    3 => "3D",
                    4 => "Cube",
                    5 => "2DArray",
                    6 => "CubeArray",
                    _ => {
                        return Err(Error::Unsupported(format!(
                            "shader texture dimension {dim}"
                        )));
                    }
                };
                write!(
                    self,
                    "{kind}) = {:?} {{}}",
                    string(tex.field("m_DefaultName")?)?
                )?;
            }
            5 => write!(self, "Integer) = {x}")?,
            ty => return Err(Error::Unsupported(format!("shader property type {ty}"))),
        }
        if flags != 0 {
            write!(self, " // flags {flags:#x}")?;
        }
        writeln!(self)
    }

    fn tags(&mut self, v: &Value, indent: &str) -> Result<()> {
        if let Some(map) = v.get("m_Tags") {
            let tags = map
                .field("tags")?
                .as_map()
                .ok_or_else(|| Error::Malformed("shader tags".into()))?;
            if !tags.is_empty() {
                write!(self, "{indent}Tags {{")?;
                for (k, v) in tags {
                    write!(self, " {:?}={:?}", string(k)?, string(v)?)?;
                }
                writeln!(self, " }}")?;
            }
        }
        if let Some(lod) = v.get("m_LOD").and_then(Value::as_i64).filter(|n| *n != 0) {
            writeln!(self, "{indent}LOD {lod}")?;
        }
        Ok(())
    }

    fn pass(&mut self, form: &Value, pass: &Value, recovery: &mut Bodies) -> Result<()> {
        match integer(pass, "m_Type")? {
            1 => {
                return writeln!(
                    self,
                    "        UsePass {:?}",
                    string(pass.field("m_UseName")?)?
                );
            }
            GRAB_PASS => {
                let tex = string(pass.field("m_TextureName")?)?;
                return if tex.is_empty() {
                    writeln!(self, "        GrabPass {{}}")
                } else {
                    writeln!(self, "        GrabPass {{ {tex:?} }}")
                };
            }
            0 => (),
            ty => return Err(Error::Unsupported(format!("shader pass type {ty}"))),
        }
        writeln!(self, "        Pass {{")?;
        let state = pass.field("m_State")?;
        for v in [state, pass] {
            if let Some(name) = v
                .get("m_Name")
                .map(string)
                .transpose()?
                .filter(|s| !s.is_empty())
            {
                writeln!(self, "            Name {name:?}")?;
                break;
            }
        }
        self.tags(pass, "            ")?;
        self.tags(state, "            ")?;
        self.state(state)?;
        if let Bodies::Unity(compiler) = recovery {
            return compiler.pass(self, form, pass);
        }
        if let Bodies::Debug(programs) = recovery {
            programs.begin_pass();
        }
        for stage in STAGES.into_iter().chain(["progRayTracing"]) {
            for variant in stage_variants(pass, stage)? {
                let record = variant.record;
                write!(
                    self,
                    "            // {stage} blob {} gpu type {}",
                    blob_index(record)?,
                    integer(record, "m_GpuProgramType")?
                )?;
                if let Some(index) = variant.parameter_index {
                    write!(self, " group {} parameters {index}", variant.group)?;
                }
                write!(self, " keywords {{")?;
                visit_keywords(form, pass, record, |word| write!(self, " {word:?}"))?;
                writeln!(self, " }}")?;
                if matches!(stage, "progVertex" | "progFragment")
                    && let Bodies::Debug(programs) = recovery
                {
                    programs.show(self, pass, stage, &variant)?;
                }
            }
        }
        writeln!(self, "        }}")
    }

    fn state(&mut self, state: &Value) -> Result<()> {
        const SWITCH: &[&str] = &["Off", "On"];
        const TEST: &[&str] = &[
            "Off", "Never", "Less", "Equal", "LEqual", "Greater", "NotEqual", "GEqual", "Always",
        ];
        const BLEND: &[&str] = &[
            "Zero",
            "One",
            "DstColor",
            "SrcColor",
            "OneMinusDstColor",
            "SrcAlpha",
            "OneMinusSrcColor",
            "DstAlpha",
            "OneMinusDstAlpha",
            "SrcAlphaSaturate",
            "OneMinusSrcAlpha",
        ];
        for (field, label, values) in [
            ("culling", "Cull", &["Off", "Front", "Back"][..]),
            ("zTest", "ZTest", TEST),
            ("zWrite", "ZWrite", SWITCH),
            ("zClip", "ZClip", SWITCH),
            ("alphaToMask", "AlphaToMask", SWITCH),
        ] {
            if let Some(value) = state.get(field) {
                write!(self, "            {label} ")?;
                self.operand(value, values)?;
                writeln!(self)?;
            }
        }
        if let (Some(factor), Some(units)) = (state.get("offsetFactor"), state.get("offsetUnits"))
            && !(constant(factor, 0.) && constant(units, 0.))
        {
            write!(self, "            Offset ")?;
            self.operand(factor, &[])?;
            write!(self, ", ")?;
            self.operand(units, &[])?;
            writeln!(self)?;
        }
        self.stencil(state, TEST)?;
        const OPS: &[&str] = &["Add", "Sub", "RevSub", "Min", "Max"];
        const MASKS: &[&str] = &[
            "0", "A", "B", "BA", "G", "GA", "GB", "GBA", "R", "RA", "RB", "RBA", "RG", "RGA",
            "RGB", "RGBA",
        ];
        let separate = state.get("rtSeparateBlend").and_then(Value::as_bool) == Some(true);
        for i in 0..if separate { 8 } else { 1 } {
            let Some(rt) = state.get(&format!("rtBlend{i}")) else {
                continue;
            };
            write!(self, "            Blend ")?;
            if separate {
                write!(self, "{i} ")?;
            }
            self.operand(rt.field("srcBlend")?, BLEND)?;
            write!(self, " ")?;
            self.operand(rt.field("destBlend")?, BLEND)?;
            write!(self, ", ")?;
            self.operand(rt.field("srcBlendAlpha")?, BLEND)?;
            write!(self, " ")?;
            self.operand(rt.field("destBlendAlpha")?, BLEND)?;
            writeln!(self)?;
            write!(self, "            BlendOp ")?;
            if separate {
                write!(self, "{i} ")?;
            }
            self.operand(rt.field("blendOp")?, OPS)?;
            write!(self, ", ")?;
            self.operand(rt.field("blendOpAlpha")?, OPS)?;
            writeln!(self)?;
            write!(self, "            ColorMask ")?;
            self.operand(rt.field("colMask")?, MASKS)?;
            if separate {
                write!(self, " {i}")?;
            }
            writeln!(self)?;
        }
        Ok(())
    }

    fn stencil(&mut self, state: &Value, tests: &[&str]) -> Result<()> {
        const OPS: &[&str] = &[
            "Keep", "Zero", "Replace", "IncrSat", "DecrSat", "Invert", "IncrWrap", "DecrWrap",
        ];
        let mut started = false;
        let mut directive =
            |label: &str, suffix: &str, value: &Value, values: &[&str]| -> Result<()> {
                if !started {
                    writeln!(self, "            Stencil {{")?;
                    started = true;
                }
                write!(self, "                {label}{suffix} ")?;
                self.operand(value, values)?;
                writeln!(self)
            };
        for (key, label, default) in [
            ("stencilRef", "Ref", 0.),
            ("stencilReadMask", "ReadMask", 255.),
            ("stencilWriteMask", "WriteMask", 255.),
        ] {
            if let Some(value) = state.get(key)
                && !constant(value, default)
            {
                directive(label, "", value, &[])?;
            }
        }
        for (key, suffix) in [
            ("stencilOp", ""),
            ("stencilOpFront", "Front"),
            ("stencilOpBack", "Back"),
        ] {
            let Some(op) = state.get(key) else { continue };
            for (field, label, default, values) in [
                ("comp", "Comp", 8., tests),
                ("pass", "Pass", 0., OPS),
                ("fail", "Fail", 0., OPS),
                ("zFail", "ZFail", 0., OPS),
            ] {
                let value = op.field(field)?;
                if !constant(value, default) {
                    directive(label, suffix, value, values)?;
                }
            }
        }
        if started {
            writeln!(self, "            }}")?;
        }
        Ok(())
    }

    fn operand(&mut self, value: &Value, names: &[&str]) -> Result<()> {
        let name = string(value.field("name")?)?;
        if !name.is_empty() && name != "<noninit>" {
            return write!(self, "[{}]", name.escape_debug());
        }
        let n = number(value, "val")?;
        if let Some(label) = names.get(n as usize).filter(|_| n >= 0. && n.fract() == 0.) {
            write!(self, "{label}")
        } else {
            write!(self, "{n}")
        }
    }
}

#[cfg(test)]
pub(crate) fn unity_pass(shader: &Value) -> Result<String> {
    let limits = Limits::default();
    let mut out = Listing {
        text: String::new(),
        limit: 65536,
    };
    let form = shader.field("m_ParsedForm")?;
    let pass = crate::shader::object::passes(form)?[0];
    out.pass(
        form,
        pass,
        &mut Bodies::Unity(unity::Unity::new(shader, &limits)?),
    )?;
    Ok(out.text)
}

#[cfg(test)]
pub(crate) fn debug_pass(shader: &Value) -> String {
    let limits = Limits::default();
    let mut out = Listing {
        text: String::new(),
        limit: 65536,
    };
    let form = shader.field("m_ParsedForm").unwrap();
    let pass = crate::shader::object::passes(form).unwrap()[0];
    out.pass(
        form,
        pass,
        &mut Bodies::Debug(Programs::new(shader, &limits)),
    )
    .unwrap();
    out.text
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields(values: Vec<(&str, Value)>) -> Value {
        Value::Struct(values.into_iter().map(|(k, v)| (k.into(), v)).collect())
    }

    fn text(s: &str) -> Value {
        Value::String(s.into())
    }

    #[test]
    fn unity_pass_lowers_gles_and_ignores_other_apis() {
        use crate::shader::api::to_d3d11::tests::player::{UNITYS, shader};
        let input = shader(UNITYS, &[&[]]);
        let pass = unity_pass(&input).unwrap();
        assert!(pass.contains("HLSLPROGRAM"));
        assert!(pass.contains("SV_Position"));
        assert!(pass.contains("bf_target0 = _Color;"));
        assert_eq!(pass.matches("void bf_frag(").count(), 1);
    }

    #[test]
    fn shows_combined_gles_source_once_across_tiers() {
        use crate::shader::api::to_d3d11::tests::player::{UNITYS, shader};
        let input = shader(UNITYS, &[&[]]);
        let listing = debug_pass(&input);
        assert_eq!(listing.matches("#ifdef VERTEX").count(), 1);
        assert_eq!(listing.matches("#ifdef FRAGMENT").count(), 1);
        assert!(listing.contains("SV_Target0 = _Color;"));
        assert!(listing.contains("No decoder for GPU type"));
    }

    #[test]
    fn stencil_and_offset_preserve_property_references() {
        let mut out = Listing {
            text: String::new(),
            limit: 1024,
        };
        let arg = |name, n| fields(vec![("name", text(name)), ("val", Value::F32(n))]);
        let val = |n| arg("<noninit>", n);
        let state = fields(vec![
            ("offsetFactor", val(-1.)),
            ("offsetUnits", arg("_Units", 0.)),
            ("stencilRef", arg("_Ref", 0.)),
            ("stencilReadMask", val(255.)),
            (
                "stencilOpBack",
                fields(vec![
                    ("pass", val(2.)),
                    ("comp", val(3.)),
                    ("fail", val(0.)),
                    ("zFail", val(0.)),
                ]),
            ),
        ]);
        out.state(&state).unwrap();
        assert_eq!(
            out.text.trim(),
            "Offset -1, [_Units]
            Stencil {
                Ref [_Ref]
                CompBack Equal
                PassBack Replace
            }"
        );
    }

    #[test]
    fn texture_without_a_specific_dimension() {
        let mut out = Listing {
            text: String::new(),
            limit: 256,
        };
        let texture = fields(vec![
            ("m_DefaultName", text("black")),
            ("m_TexDim", Value::I32(1)),
        ]);
        out.property(&fields(vec![
            ("m_Name", text("_MainTex")),
            ("m_Description", text("Texture")),
            ("m_Attributes", Value::Array(vec![])),
            ("m_Type", Value::I32(4)),
            ("m_Flags", Value::U32(0)),
            ("m_DefValue[0]", Value::F32(0.)),
            ("m_DefTexture", texture),
        ]))
        .unwrap();
        assert_eq!(out.text.trim(), r#"_MainTex ("Texture", Any) = "black" {}"#);
    }

    #[test]
    fn property_and_pass_preserve_references_and_escape_strings() {
        let mut out = Listing {
            text: String::new(),
            limit: 1024,
        };
        out.property(&fields(vec![
            ("m_Name", text("_Depth")),
            ("m_Description", text("Write \"Depth\"\n")),
            ("m_Attributes", Value::Array(vec![text("Toggle")])),
            ("m_Type", Value::I32(2)),
            ("m_Flags", Value::U32(0)),
            ("m_DefValue[0]", Value::F32(1.)),
        ]))
        .unwrap();
        let form = fields(vec![("m_KeywordNames", Value::Array(vec![text("FOG")]))]);
        let record = fields(vec![
            ("m_BlobIndex", Value::U32(12)),
            ("m_GpuProgramType", Value::I8(15)),
            ("m_KeywordIndices", Value::Array(vec![Value::U16(0)])),
        ]);
        let pass = fields(vec![
            ("m_Type", Value::I32(0)),
            (
                "m_State",
                fields(vec![("zWrite", fields(vec![("name", text("_Depth"))]))]),
            ),
            (
                "progVertex",
                fields(vec![("m_SubPrograms", Value::Array(vec![record]))]),
            ),
        ]);
        out.pass(&form, &pass, &mut Bodies::None).unwrap();
        assert_eq!(
            out.text,
            r#"        [Toggle] _Depth ("Write \"Depth\"\n", Float) = 1
        Pass {
            ZWrite [_Depth]
            // progVertex blob 12 gpu type 15 keywords { "FOG" }
        }
"#
        );
        out.limit = out.text.len() as u64;
        assert!(matches!(
            out.pass(&form, &pass, &mut Bodies::None),
            Err(Error::LimitExceeded(_))
        ));
    }
}
