//! Gives what a shader refers to the names of another render pipeline.
//!
//! Two old names can share a new one. Both then refer to the same value.

use std::collections::{BTreeMap, BTreeSet};

use bundle_fairy_core::{Error, Result};
use bundle_fairy_unity::{
    ConstantBufferInfo, ShaderBinding, ShaderBindingKind, ShaderEntry, ShaderParameter,
    ShaderProgram, Value,
};

use crate::shader::object::{GLES3, STAGES, array_mut, set_integer};

/// What HLSLcc puts before the name of a texture that it compares depths with.
const HLSLCC_ZCMP: &str = "hlslcc_zcmp";

/// New names by old one, and which names a shader turned out to have.
pub struct Renames {
    table: BTreeMap<String, String>,
    seen: BTreeSet<String>,
}

impl Renames {
    pub fn new(table: BTreeMap<String, String>) -> Self {
        Self {
            table,
            seen: BTreeSet::new(),
        }
    }

    /// Whether the shader had any of these old names.
    pub fn saw(&self, names: &[&str]) -> bool {
        names.iter().any(|name| self.seen.contains(*name))
    }

    /// Whether any name but these was replaced.
    pub fn replaced_besides(&self, names: &[&str]) -> bool {
        let mut replaced = self.table.keys().filter(|old| self.seen.contains(*old));
        replaced.any(|old| !names.contains(&old.as_str()))
    }

    fn look_up(&mut self, name: &str) -> Option<&String> {
        if !self.seen.contains(name) {
            self.seen.insert(name.to_owned());
        }
        self.table.get(name)
    }

    fn rename(&mut self, name: &mut String) {
        if let Some(new) = self.look_up(name) {
            name.clone_from(new);
        }
    }

    /// Renames what is in a pass's `m_NameIndices`.
    pub fn pass(&mut self, pass: &mut Value) -> Result<()> {
        let Some(names) = pass.get("m_NameIndices") else {
            return Ok(());
        };
        let existing: Vec<(String, i32)> = names
            .as_map()
            .unwrap_or_default()
            .iter()
            .map(|(k, v)| Some((k.as_str()?.to_owned(), i32::try_from(v.as_i64()?).ok()?)))
            .collect::<Option<_>>()
            .ok_or_else(|| Error::Malformed("shader name table".into()))?;

        let mut map: BTreeMap<String, i32> = existing.iter().cloned().collect();
        let mut merged = BTreeMap::new();
        let mut changed = false;
        for (old, index) in existing {
            let Some(new) = self.look_up(&old) else {
                continue;
            };
            map.remove(&old);
            if let Some(&known) = map.get(new) {
                merged.insert(index, known);
            } else {
                map.insert(new.clone(), index);
            }
            changed = true;
        }
        if !changed {
            return Ok(());
        }
        *pass.field_mut("m_NameIndices")? = Value::Map(
            map.into_iter()
                .map(|(name, index)| (Value::String(name.into_bytes()), Value::I32(index)))
                .collect(),
        );
        if merged.is_empty() {
            return Ok(());
        }
        for stage in STAGES.into_iter().chain(["progRayTracing"]) {
            let Some(stage) = pass.get_mut(stage) else {
                continue;
            };
            if let Some(common) = stage.get_mut("m_CommonParameters") {
                replace_indices(common, &merged)?;
            }
            if let Some(records) = stage.get_mut("m_SubPrograms") {
                for record in array_mut(records)? {
                    replace_indices(record, &merged)?;
                }
            }
        }
        Ok(())
    }

    /// Renames what an entry of the table of programs for `api` refers to.
    pub fn entry(&mut self, entry: &mut ShaderEntry, api: u64) -> Result<()> {
        match entry {
            ShaderEntry::Program(program) => self.program(program, api),
            ShaderEntry::Parameters(parameters) => {
                self.buffers(&mut parameters.buffers);
                self.bindings(&mut parameters.bindings, api);
                Ok(())
            }
        }
    }

    pub fn program(&mut self, program: &mut ShaderProgram, api: u64) -> Result<()> {
        self.buffers(&mut program.buffers);
        self.bindings(&mut program.bindings, api);
        // Bytecode has registers in place of names.
        if api == GLES3
            && let Ok(source) = std::str::from_utf8(&program.code)
        {
            let renamed = rename_identifiers(source, &self.table);
            if renamed != source {
                program.code = merge_uniforms(source, &renamed)?.into_bytes();
            }
        }
        Ok(())
    }

    fn buffers(&mut self, buffers: &mut [ConstantBufferInfo]) {
        for buffer in buffers {
            self.rename(&mut buffer.name);
            self.parameters(&mut buffer.parameters);
            for item in &mut buffer.structs {
                self.parameters(&mut item.members);
            }
        }
    }

    fn parameters(&mut self, parameters: &mut [ShaderParameter]) {
        for parameter in parameters {
            self.rename(&mut parameter.name);
        }
    }

    fn bindings(&mut self, bindings: &mut Vec<ShaderBinding>, api: u64) {
        for binding in bindings.iter_mut() {
            self.rename(&mut binding.name);
        }
        if api != GLES3 {
            return;
        }
        // Bytecode reads every register that it did, but `merge_uniforms`
        // leaves GLSL one location for each name.
        let mut first: BTreeMap<String, _> = BTreeMap::new();
        for binding in bindings.iter().filter(|binding| is_texture(binding)) {
            let register = first.entry(binding.name.clone());
            let register = register.or_insert(binding.register);
            *register = binding.register.min(*register);
        }
        bindings.retain(|binding| {
            !is_texture(binding) || first.get(&binding.name) == Some(&binding.register)
        });
    }
}

fn is_texture(binding: &ShaderBinding) -> bool {
    matches!(binding.kind, ShaderBindingKind::Texture { .. })
}

/// Makes everything in `value` that refers to a merged name by its old number
/// use the number that is left.
fn replace_indices(value: &mut Value, merged: &BTreeMap<i32, i32>) -> Result<()> {
    match value {
        Value::Struct(fields) => {
            for (name, field) in fields {
                let index = field.as_i64().and_then(|index| i32::try_from(index).ok());
                if name.as_ref() == "m_NameIndex"
                    && let Some(new) = index.and_then(|index| merged.get(&index))
                {
                    set_integer(field, i64::from(*new))?;
                } else {
                    replace_indices(field, merged)?;
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                replace_indices(item, merged)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// Replaces complete GLSL identifiers in `table` (and `hlslcc_zcmp<old>`),
/// skipping line/block comments and preserving all other source bytes.
fn rename_identifiers(source: &str, table: &BTreeMap<String, String>) -> String {
    let bytes = source.as_bytes();
    let mut out = String::with_capacity(source.len());
    let mut i = 0;
    while i < bytes.len() {
        let Some(&b) = bytes.get(i) else {
            break;
        };
        // Skip line comments.
        if b == b'/' && bytes.get(i + 1) == Some(&b'/') {
            let start = i;
            i += 2;
            while let Some(&c) = bytes.get(i) {
                i += 1;
                if c == b'\n' {
                    break;
                }
            }
            if let Some(slice) = source.get(start..i) {
                out.push_str(slice);
            }
            continue;
        }
        // Skip block comments.
        if b == b'/' && bytes.get(i + 1) == Some(&b'*') {
            let start = i;
            i += 2;
            while i < bytes.len() {
                if bytes.get(i) == Some(&b'*') && bytes.get(i + 1) == Some(&b'/') {
                    i += 2;
                    break;
                }
                i += 1;
            }
            if let Some(slice) = source.get(start..i) {
                out.push_str(slice);
            }
            continue;
        }
        // Identifier token.
        if is_ident_start(b) {
            let start = i;
            i += 1;
            while bytes.get(i).copied().is_some_and(is_ident_continue) {
                i += 1;
            }
            if let Some(ident) = source.get(start..i) {
                if let Some(new) = table.get(ident) {
                    out.push_str(new);
                } else if let Some(rest) = ident.strip_prefix(HLSLCC_ZCMP)
                    && let Some(new) = table.get(rest)
                {
                    out.push_str(HLSLCC_ZCMP);
                    out.push_str(new);
                } else {
                    out.push_str(ident);
                }
            }
            continue;
        }
        // Copy UTF-8 char.
        if let Some(ch) = source.get(i..).and_then(|s| s.chars().next()) {
            out.push(ch);
            i += ch.len_utf8();
        } else {
            i += 1;
        }
    }
    out
}

/// A line of GLSL that declares one uniform, as HLSLcc and we write them.
struct Uniform<'a> {
    name: &'a str,
    /// The type without its precision.
    kind: &'a str,
    size: &'a str,
    location: Option<u32>,
    /// Whether it has a place in a block, which cannot be taken out.
    is_member: bool,
}

impl<'a> Uniform<'a> {
    fn read(line: &'a str) -> Option<Self> {
        let mut line = line.trim().strip_suffix(';')?;
        let mut location = None;
        if line.starts_with("layout") || line.starts_with("UNITY_LOCATION") {
            let (layout, rest) = line.split_once(')')?;
            let number = layout.rsplit(['(', '=']).next()?;
            location = number.trim().parse().ok();
            line = rest;
        }
        let mut words = line.split_whitespace();
        let is_member = match words.next()? {
            "uniform" => false,
            "UNITY_UNIFORM" => true,
            _ => return None,
        };
        let mut words = words.filter(|word| !["lowp", "mediump", "highp"].contains(word));
        let (kind, name) = (words.next()?, words.next()?);
        let (name, size) = name.split_at(name.find('[').unwrap_or(name.len()));
        Some(Self {
            name,
            kind,
            size,
            location,
            is_member,
        })
    }

    /// Whether `other` can be declared in place of this one.
    fn can_be(&self, other: &Self) -> bool {
        !self.is_member && (self.kind, self.size) == (other.kind, other.size)
    }
}

struct Declaration<'a> {
    /// Which branch of every open `#if` it is in. Each stage has one, and does
    /// not see what another declares.
    branches: Vec<usize>,
    old: &'a str,
    new: Uniform<'a>,
    number: usize,
    line: &'a str,
}

/// The uniforms of a program by new name. `source` is the text with the old
/// names, and `renamed` the same with the new ones.
fn declarations<'a>(source: &'a str, renamed: &'a str) -> BTreeMap<&'a str, Vec<Declaration<'a>>> {
    let mut found: BTreeMap<_, Vec<_>> = BTreeMap::new();
    let mut branches = Vec::new();
    let lines = source.lines().zip(renamed.split_inclusive('\n'));
    for (number, (before, line)) in lines.enumerate() {
        if let Some(directive) = line.trim_start().strip_prefix('#') {
            let directive = directive.trim_start();
            if directive.starts_with("el") || directive.starts_with("endif") {
                branches.pop();
            }
            if directive.starts_with("el") || directive.starts_with("if") {
                branches.push(number);
            }
        } else if let (Some(old), Some(new)) = (Uniform::read(before), Uniform::read(line)) {
            found.entry(new.name).or_default().push(Declaration {
                branches: branches.clone(),
                old: old.name,
                new,
                number,
                line,
            });
        }
    }
    found
}

/// Declares uniforms alike that have come to share a name, and only once where
/// one sees the other. GLSL refuses a name that is declared twice, and does not
/// link stages that give it another precision or location.
fn merge_uniforms(source: &str, renamed: &str) -> Result<String> {
    // What to write in place of each line.
    let mut lines: BTreeMap<usize, &str> = BTreeMap::new();
    for (name, all) in declarations(source, renamed) {
        // Bindings are merged into the first location too.
        let first = all
            .iter()
            .min_by_key(|item| item.new.location.unwrap_or(u32::MAX));
        let Some(first) = first else { continue };
        let Some(other) = all.iter().find(|item| item.old != first.old) else {
            continue;
        };
        if all.iter().any(|item| !item.new.can_be(&first.new)) {
            return Err(Error::Unsupported(format!(
                "{} and {} both become {name}, but are not declared alike",
                first.old, other.old
            )));
        }
        for (place, item) in all.iter().enumerate() {
            let mut earlier = all.iter().take(place);
            let is_known = earlier.any(|known| item.branches.starts_with(&known.branches));
            lines.insert(item.number, if is_known { "" } else { first.line });
        }
    }
    let merged = renamed.split_inclusive('\n').enumerate();
    Ok(merged
        .map(|(number, line)| lines.get(&number).copied().unwrap_or(line))
        .collect())
}

fn is_ident_start(b: u8) -> bool {
    b.is_ascii_alphabetic() || b == b'_'
}

fn is_ident_continue(b: u8) -> bool {
    b.is_ascii_alphanumeric() || b == b'_'
}

#[cfg(test)]
mod tests {
    use super::*;

    fn renames(pairs: &[(&str, &str)]) -> Renames {
        let pairs = pairs.iter();
        Renames::new(
            pairs
                .map(|(old, new)| ((*old).into(), (*new).into()))
                .collect(),
        )
    }

    fn glsl(source: &str) -> Result<String> {
        let table = renames(&[("a", "z"), ("b", "z")]).table;
        merge_uniforms(source, &rename_identifiers(source, &table))
    }

    #[test]
    fn declares_a_shared_name_once_in_each_stage() {
        let stage = |name: &str, uniforms: &str| {
            format!("#ifdef {name}\n{uniforms}void main() {{ x = a + b; }}\n#endif\n")
        };
        let both = "uniform \tvec4 a;\nuniform highp vec4 b;\nuniform vec4 c;\n";
        let one = "uniform vec4 b;\n";
        let source = [stage("VERTEX", both), stage("FRAGMENT", one)].concat();
        let expected = [
            stage("VERTEX", "uniform \tvec4 z;\nuniform vec4 c;\n"),
            stage("FRAGMENT", "uniform \tvec4 z;\n"),
        ];
        let expected = expected.concat().replace("a + b", "z + z");
        assert_eq!(glsl(&source).unwrap(), expected);
    }

    #[test]
    fn declares_a_shared_texture_once() {
        let source = "UNITY_LOCATION(0) uniform mediump sampler2D a;\n\
             layout(location = 1) uniform highp sampler2D b;\n";
        let expected = "UNITY_LOCATION(0) uniform mediump sampler2D z;\n";
        assert_eq!(glsl(source).unwrap(), expected);
    }

    #[test]
    fn stages_agree_on_a_shared_texture() {
        let source = "#ifdef VERTEX\n\
             UNITY_LOCATION(3) uniform mediump sampler2D b;\n\
             #endif\n#ifdef FRAGMENT\n\
             UNITY_LOCATION(1) uniform highp sampler2D a;\n\
             UNITY_LOCATION(3) uniform mediump sampler2D b;\n#endif\n";
        let line = "UNITY_LOCATION(1) uniform highp sampler2D z;\n";
        let expected = format!("#ifdef VERTEX\n{line}#endif\n#ifdef FRAGMENT\n{line}#endif\n");
        assert_eq!(glsl(source).unwrap(), expected);

        let texture = |name: &str, register| ShaderBinding {
            name: name.into(),
            register,
            kind: ShaderBindingKind::Texture {
                dimension: 2,
                sampler: register,
                multisampled: false,
            },
        };
        let bindings = || vec![texture("b", 3), texture("c", 2), texture("a", 1)];
        let mut names = renames(&[("a", "z"), ("b", "z")]);
        let mut opengl = bindings();
        names.bindings(&mut opengl, GLES3);
        assert_eq!(opengl, [texture("c", 2), texture("z", 1)]);
        let mut direct3d = bindings();
        names.bindings(&mut direct3d, 4);
        assert_eq!(
            direct3d,
            [texture("z", 3), texture("c", 2), texture("z", 1)]
        );
    }

    #[test]
    fn keeps_the_same_uniform_in_branches_that_exclude_each_other() {
        for source in [
            "#if X\nuniform vec4 a;\n#else\nuniform vec4 b;\n#endif\n",
            "#if X\nuniform vec4 a;\n#elif Y\nuniform vec4 a;\n#endif\n",
        ] {
            let result = glsl(source).unwrap();
            assert_eq!(result.matches("uniform vec4 z;").count(), 2, "{result}");
        }
        let nested = "uniform vec4 a;\n#if X\nuniform vec4 b;\n#endif\n";
        assert_eq!(glsl(nested).unwrap(), "uniform vec4 z;\n#if X\n#endif\n");
    }

    #[test]
    fn refuses_to_merge_uniforms_that_differ() {
        for second in [
            "uniform sampler2DArray b;",
            "uniform sampler2D b[2];",
            "\tUNITY_UNIFORM sampler2D b;",
        ] {
            let result = glsl(&format!("uniform sampler2D a;\n{second}\n"));
            assert!(
                matches!(&result, Err(Error::Unsupported(why)) if why.contains("a and b")),
                "{second}: {result:?}"
            );
        }
    }

    #[test]
    fn rewrites_glsl_identifiers_without_touching_comments_or_substrings() {
        let table =
            crate::shader::pipeline::to_urp::build_renames(&BTreeSet::from(["_SceneColor".into()]));
        let src = "// _WorldSpaceLightPos0 in comment\nuniform vec4 _WorldSpaceLightPos0;\nuniform vec4 _WorldSpaceLightPos0Extra;\nuniform sampler2DArray _SceneColor;\nuniform sampler2DShadow hlslcc_zcmp_SceneColor;\n/* _LightColor0 */ col = _LightColor0.rgb;\n";
        let out = rename_identifiers(src, &table);
        assert!(out.contains("// _WorldSpaceLightPos0 in comment"));
        assert!(out.contains("uniform vec4 _MainLightPosition;"));
        assert!(out.contains("uniform vec4 _WorldSpaceLightPos0Extra;"));
        assert!(out.contains("uniform sampler2DArray _CameraOpaqueTexture;"));
        assert!(out.contains("uniform sampler2DShadow hlslcc_zcmp_CameraOpaqueTexture;"));
        assert!(out.contains("/* _LightColor0 */ col = _MainLightColor.rgb;"));
    }

    #[test]
    fn refuses_names_that_it_cannot_read() {
        let names = vec![(Value::String(b"a".to_vec()), Value::I64(i64::MAX))];
        let mut pass = Value::Struct(vec![("m_NameIndices".into(), Value::Map(names))]);
        let result = renames(&[("a", "z")]).pass(&mut pass);
        assert!(matches!(result, Err(Error::Malformed(_))), "{result:?}");
    }

    #[test]
    fn knows_which_names_a_shader_had() {
        let mut renames = renames(&[("a", "z"), ("b", "z")]);
        assert!(!renames.replaced_besides(&[]));
        for name in ["a", "other"] {
            renames.rename(&mut name.to_owned());
        }
        assert!(renames.saw(&["b", "other"]) && !renames.saw(&["b", "z"]));
        assert!(renames.replaced_besides(&["b"]) && !renames.replaced_besides(&["a"]));
    }
}
