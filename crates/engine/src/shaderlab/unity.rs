use super::Listing;
use crate::{
    Error, Limits, Result,
    shader::api::to_gles3::{GLES3, PROJECTION_PARAMETERS, PROJECTIONS, stage_input},
    shader::object::{
        Blob, D3D11, D3D11_PROGRAMS, GLES3_PROGRAMS, PlayerBlob, StageVariant, blob_index, integer,
        stage_variants, visit_keywords,
    },
};
use bundle_fairy_shader::{glsl, hlsl, ir};
use bundle_fairy_unity::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Unity<'a> {
    blob: PlayerBlob,
    pc: bool,
    limits: &'a Limits,
}

impl<'a> Unity<'a> {
    pub(super) fn new(shader: &Value, limits: &'a Limits) -> Result<Self> {
        let pc = super::array(shader.field("platforms")?)?
            .iter()
            .any(|v| v.as_u64() == Some(D3D11));
        let api = if pc { D3D11 } else { u64::from(GLES3) };
        Ok(Self {
            blob: Blob::read_among(shader, api, limits)?,
            pc,
            limits,
        })
    }

    pub(super) fn pass(&self, out: &mut Listing, form: &Value, pass: &Value) -> Result<()> {
        for stage in ["progHull", "progDomain", "progGeometry"] {
            if !stage_variants(pass, stage)?.is_empty() {
                return Err(Error::Unsupported(format!("Unity export needs {stage}")));
            }
        }
        let mut choices = BTreeMap::new();
        let mut budget = self.limits.max_unpacked_bytes;
        let mut keywords = |record: &Value| -> Result<Vec<String>> {
            let mut words = Vec::new();
            visit_keywords(form, pass, record, |word| {
                budget = budget
                    .checked_sub(word.len() as u64 + 24)
                    .ok_or_else(|| Error::LimitExceeded("Unity variant keywords".into()))?;
                words.push(word.to_owned());
                Ok(())
            })?;
            words.sort();
            Ok(words)
        };
        let kinds = if self.pc {
            D3D11_PROGRAMS
        } else {
            GLES3_PROGRAMS
        };
        for variant in stage_variants(pass, "progVertex")? {
            let kind = integer(variant.record, "m_GpuProgramType")?;
            if !kinds.contains(&kind) {
                continue;
            }
            let words = keywords(variant.record)?;
            choices.entry(words).or_insert(variant);
        }
        let fragments = stage_variants(pass, "progFragment")?;
        let mut pairs = Vec::new();
        if self.pc {
            // A keyword may affect the fragment alone. In that case Unity
            // stores just one vertex variant for several fragment variants.
            let vertex_words: BTreeSet<_> = choices.keys().flatten().collect();
            for frag in &fragments {
                if !D3D11_PROGRAMS.contains(&integer(frag.record, "m_GpuProgramType")?) {
                    continue;
                }
                let words = keywords(frag.record)?;
                let vertex = choices.get(&words).or_else(|| {
                    let projected: Vec<_> = words
                        .iter()
                        .filter(|w| vertex_words.contains(w))
                        .cloned()
                        .collect();
                    choices.get(&projected)
                });
                if let Some(vertex) = vertex {
                    pairs.push((words, vertex, Some(frag)));
                }
            }
        } else {
            pairs.extend(choices.iter().map(|(words, v)| (words.clone(), v, None)));
        }
        pairs.sort_by_key(|(words, _, _)| words.len());
        let Some(((words, vertex, fragment), others)) = pairs.split_first() else {
            return Err(Error::Unsupported(
                "no compatible vertex and fragment programs".into(),
            ));
        };
        write!(out, "            // Selected keywords {{")?;
        for word in words {
            write!(out, " {word:?}")?;
        }
        writeln!(out, " }}")?;
        writeln!(
            out,
            "            HLSLPROGRAM\n#pragma target 4.5\n#pragma vertex bf_vert\n#pragma fragment bf_frag"
        )?;

        // Keep the selected lighting and stereo setup. Restore local material
        // switches only for combinations that actually occur in this pass.
        let mut switches = BTreeSet::new();
        let mut variants = BTreeMap::new();
        for (other, v, f) in others {
            if !words.iter().all(|word| other.binary_search(word).is_ok()) {
                continue;
            }
            let extra: Vec<_> = other
                .iter()
                .filter(|w| words.binary_search(w).is_err())
                .collect();
            if extra.is_empty()
                || !extra.iter().all(|w| {
                    w.starts_with('_')
                        && w.len() <= 128
                        && w.bytes().all(|b| b == b'_' || b.is_ascii_alphanumeric())
                })
            {
                continue;
            }
            switches.extend(extra.iter().copied());
            variants.entry(extra).or_insert((*v, *f));
        }
        // Avoid a combinatorial Unity build when a shader has many features.
        if switches.len() > 4 {
            writeln!(
                out,
                "// {} local switches omitted (preview limit 4)",
                switches.len()
            )?;
            variants.clear();
        }
        let mut conditional = false;
        for (enabled, (v, f)) in variants {
            let start = out.text.len();
            if !conditional {
                for word in &switches {
                    writeln!(out, "#pragma shader_feature_local _ {word}")?;
                }
            }
            write!(out, "#{} ", if conditional { "elif" } else { "if" })?;
            for (i, word) in switches.iter().enumerate() {
                if i != 0 {
                    write!(out, " && ")?;
                }
                if !enabled.contains(word) {
                    write!(out, "!")?;
                }
                write!(out, "defined({word})")?;
            }
            writeln!(out)?;
            match self.program(out, pass, v, f) {
                Ok(()) => conditional = true,
                Err(Error::Unsupported(reason)) => {
                    out.text.truncate(start);
                    writeln!(out, "// Omitted variant {enabled:?}: {:?}", reason)?;
                }
                Err(e) => return Err(e),
            }
        }
        if conditional {
            writeln!(out, "#else")?;
        }
        self.program(out, pass, vertex, *fragment)?;
        if conditional {
            writeln!(out, "#endif")?;
        }
        writeln!(out, "            ENDHLSL\n        }}")
    }

    fn program(
        &self,
        out: &mut Listing,
        pass: &Value,
        vertex: &StageVariant,
        fragment: Option<&StageVariant>,
    ) -> Result<()> {
        let (vs, ps) = if let Some(fragment) = fragment {
            let lower = |stage, variant: &StageVariant| {
                let program = self.blob.resolve(pass, stage, variant)?;
                ir::lower_for_hlsl(&stage_input(&program)?)
            };
            (
                lower("progVertex", vertex)?,
                lower("progFragment", fragment)?,
            )
        } else {
            let code = &self.blob.programs.program(blob_index(vertex.record)?)?.code;
            let source =
                std::str::from_utf8(code).map_err(|_| Error::Malformed("GLES source".into()))?;
            // HLSLcc includes the loose-uniform form alongside URP's
            // constant blocks. The preview declares its own uniforms.
            let source = source.trim_end_matches('\0');
            let loose;
            let source = if source.contains("uniform UnityPerDraw {") {
                loose = source.replace(
                    "#define HLSLCC_ENABLE_UNIFORM_BUFFERS 1",
                    "#define HLSLCC_ENABLE_UNIFORM_BUFFERS 0",
                );
                &loose
            } else {
                source
            };
            let mut pair = glsl::parse::parse(source, self.limits)?;
            for module in [&mut pair.vertex, &mut pair.fragment] {
                ir::opengl_clip_space(module, &PROJECTIONS, PROJECTION_PARAMETERS);
            }
            (pair.vertex, pair.fragment)
        };
        let source = hlsl::write(&vs, &ps, out.limit.saturating_sub(out.text.len() as u64))?;
        write!(out, "{source}")
    }
}
