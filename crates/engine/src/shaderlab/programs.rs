use super::Listing;
use crate::{
    Error, Limits, Result,
    shader::api::to_gles3::{GLES3, stage_input},
    shader::object::{
        Blob, D3D11, D3D11_PROGRAMS, GLES3_PROGRAMS, PlayerBlob, StageVariant, blob_index, integer,
        split,
    },
};
use bundle_fairy_shader::{dxbc, glsl, ir, sm5::Program};
use bundle_fairy_unity::Value;
use std::collections::{BTreeMap, BTreeSet};

pub(super) struct Programs<'a> {
    shader: &'a Value,
    limits: &'a Limits,
    blobs: BTreeMap<u64, Result<PlayerBlob>>,
    shown: BTreeSet<(u64, usize)>,
    // Player bindings can depend on the pass, stage and parameter entry.
    player: BTreeSet<(&'static str, usize, usize)>,
}

impl<'a> Programs<'a> {
    pub(super) fn new(shader: &'a Value, limits: &'a Limits) -> Self {
        Self {
            shader,
            limits,
            blobs: BTreeMap::new(),
            shown: BTreeSet::new(),
            player: BTreeSet::new(),
        }
    }

    pub(super) fn begin_pass(&mut self) {
        self.player.clear();
    }

    pub(super) fn show(
        &mut self,
        out: &mut Listing,
        pass: &Value,
        stage: &'static str,
        variant: &StageVariant,
    ) -> Result<()> {
        let kind = integer(variant.record, "m_GpuProgramType")?;
        let index = blob_index(variant.record)?;
        let api = if D3D11_PROGRAMS.contains(&kind) {
            D3D11
        } else if GLES3_PROGRAMS.contains(&kind) {
            u64::from(GLES3)
        } else {
            return writeln!(out, "            // No decoder for GPU type {kind}");
        };
        let first = if api == D3D11
            && let Some(parameters) = variant.parameter_index
        {
            self.player.insert((stage, index, parameters))
        } else {
            self.shown.insert((api, index))
        };
        if !first {
            return Ok(());
        }
        let blob = self
            .blobs
            .entry(api)
            .or_insert_with(|| Blob::read_among(self.shader, api, self.limits));
        let blob = match blob {
            Ok(blob) => blob,
            Err(Error::LimitExceeded(reason)) => return Err(Error::LimitExceeded(reason.clone())),
            Err(e) => return writeln!(out, "            // Program table unavailable: {e}"),
        };
        match recover(out, blob, pass, stage, variant, index, api) {
            Err(e @ (Error::Malformed(_) | Error::Unsupported(_))) => {
                writeln!(out, "            // Program unavailable: {e}")
            }
            result => result,
        }
    }
}

fn recover(
    out: &mut Listing,
    blob: &PlayerBlob,
    pass: &Value,
    stage: &str,
    variant: &StageVariant,
    index: usize,
    api: u64,
) -> Result<()> {
    let raw = blob.programs.program(index)?;
    if raw.code.is_empty() {
        return writeln!(out, "            // Empty program entry");
    }
    if api != D3D11 {
        let source = std::str::from_utf8(&raw.code)
            .map_err(|_| Error::Malformed("non-UTF8 GLES program".into()))?;
        return out.source(
            "Stored GLSL ES (combined stages)",
            source.trim_end_matches('\0'),
        );
    }
    let remaining = out.limit.saturating_sub(out.text.len() as u64);
    let reconstructed = blob
        .resolve(pass, stage, variant)
        .and_then(|program| ir::lower(&stage_input(&program)?))
        .and_then(|module| glsl::debug_stage(&module, remaining));
    match reconstructed {
        Ok(source) => return out.source("Reconstructed GLSL ES from DXBC (unlinked)", &source),
        Err(e @ Error::LimitExceeded(_)) => return Err(e),
        Err(e) => writeln!(out, "            // GLSL reconstruction unavailable: {e}")?,
    }
    let (_, container) = split(raw)?;
    let chunk = dxbc::chunks(container)?
        .into_iter()
        .find(|c| matches!(&c.tag, b"SHDR" | b"SHEX"))
        .ok_or_else(|| Error::Malformed("missing DXBC instruction chunk".into()))?;
    let program = Program::decode(chunk.data)?;
    let mut assembly = Listing {
        text: String::new(),
        limit: remaining,
    };
    write!(assembly, "{program}")?;
    out.source("DXBC disassembly", &assembly.text)
}

impl Listing {
    fn source(&mut self, label: &str, source: &str) -> Result<()> {
        writeln!(self, "            // {label}")?;
        for line in source.lines() {
            writeln!(self, "            // | {line}")?;
        }
        Ok(())
    }
}
