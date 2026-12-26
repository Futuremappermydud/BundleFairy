//! Linked GLES 3.1 AEP programs with a real geometry stage.
use super::*;

const GLES31_AEP: i32 = 2;
const GEOMETRY_REQUIREMENT: i64 = 0x1000;
const GS_MASK: i64 = 0x08;

/// Unity can compile fewer GS/PS variants than vertex variants. Only ignore a
/// keyword if it never controls a variant of that stage in this player group.
pub(super) fn pair(vertices: &[Variant], candidates: &[Variant]) -> Result<Vec<usize>> {
    let mut vocabulary = BTreeMap::<usize, BTreeSet<&str>>::new();
    let mut by_key = BTreeMap::new();
    for (index, stage) in candidates.iter().enumerate() {
        vocabulary
            .entry(stage.group)
            .or_default()
            .extend(stage.keywords.iter().map(String::as_str));
        if by_key
            .insert((stage.group, stage.keywords.as_slice()), index)
            .is_some()
        {
            return Err(Error::Unsupported("ambiguous geometry pass variant".into()));
        }
    }
    let mut used = BTreeSet::new();
    let mut result = Vec::with_capacity(vertices.len());
    for vertex in vertices {
        let known = vocabulary
            .get(&vertex.group)
            .ok_or_else(|| Error::Unsupported("missing geometry pass group".into()))?;
        let projected: Vec<_> = vertex
            .keywords
            .iter()
            .filter(|k| known.contains(k.as_str()))
            .cloned()
            .collect();
        let index = by_key
            .get(&(vertex.group, projected.as_slice()))
            .copied()
            .ok_or_else(|| {
                Error::Unsupported(format!(
                    "missing geometry pass variant [{}]",
                    projected.join(" ")
                ))
            })?;
        used.insert(index);
        result.push(index);
    }
    if used.len() != candidates.len() {
        return Err(Error::Unsupported("unpaired geometry pass variants".into()));
    }
    Ok(result)
}

fn requirements(variant: &Variant) -> i64 {
    variant
        .parsed
        .get("m_ShaderRequirements")
        .and_then(Value::as_i64)
        .unwrap_or(0)
}

fn require_geometry(variant: &mut Variant, required: i64) -> Result<()> {
    if let Some(field) = variant.parsed.get_mut("m_ShaderRequirements") {
        set_integer(field, required | GEOMETRY_REQUIREMENT)?;
    }
    Ok(())
}

impl Output<'_> {
    pub(super) fn geometry_pass(
        &mut self,
        pass: &mut Value,
        player: Option<&(Value, u16)>,
    ) -> Result<()> {
        if integer(pass, "m_ProgramMask")? & GS_MASK == 0 {
            return Err(Error::Malformed(
                "geometry pass missing program mask bit".into(),
            ));
        }
        let empty = Value::Array(Vec::new());
        let form = player.map_or(&empty, |(form, _)| form);
        let keyword = player.map(|(_, index)| *index);
        let old_names = names_by_index(pass)?;
        let mut names = Names::empty();
        let mut vertices = self.variants(form, pass, "progVertex", false)?;
        let mut geometries = self.variants(form, pass, "progGeometry", false)?;
        let mut fragments = self.variants(form, pass, "progFragment", false)?;
        for (stages, kinds) in [
            (&vertices, 15..=16),
            (&geometries, 19..=20),
            (&fragments, 17..=18),
        ] {
            if stages.is_empty() || stages.iter().any(|v| !kinds.contains(&v.program.kind)) {
                return Err(Error::Unsupported(
                    "geometry pass missing a D3D11 single-eye stage".into(),
                ));
            }
        }
        let g = pair(&vertices, &geometries)?;
        let f = pair(&vertices, &fragments)?;
        let mut screen_hints = [
            StereoTextures::default(),
            StereoTextures::default(),
            StereoTextures::default(),
        ];
        for (stage, hints) in ["progVertex", "progGeometry", "progFragment"]
            .into_iter()
            .zip(&mut screen_hints)
        {
            for other in self.variants(form, pass, stage, true)? {
                hints.record(other.group, other.keywords, &other.program.bindings);
            }
        }
        let mut records = Records::default();
        for ((vertex, gi), fi) in vertices.iter_mut().zip(g).zip(f) {
            let geom = geometries
                .get(gi)
                .ok_or_else(|| Error::Malformed("geometry variant index".into()))?;
            let fragment = fragments
                .get(fi)
                .ok_or_else(|| Error::Malformed("fragment variant index".into()))?;
            let required = requirements(vertex) | requirements(geom) | requirements(fragment);
            require_geometry(vertex, required)?;
            let stages = [&*vertex, geom, fragment];
            let screens = screen_hints
                .iter()
                .zip(stages)
                .flat_map(|(h, v)| h.screens(v.group, &v.keywords, &v.program.bindings))
                .collect::<BTreeSet<_>>();
            if !screens.is_empty() {
                self.notes
                    .insert("screen texture dimensions inferred from matching stereo variants");
            }
            let sources = stages.map(|v| &v.program);
            let [vs, gs, ps] = sources;
            let (v, g, f) = (stage_input(vs)?, stage_input(gs)?, stage_input(ps)?);
            ir::check_geometry_link(&v, &g, &f)?;
            let mut vertex_module = ir::lower(&v)?;
            let mut geometry_module = ir::lower_geometry(&g)?;
            let mut fragment_module = ir::lower(&f)?;
            // VS output is still in Direct3D space when read by GS. Only the
            // final position handed to the rasterizer gets the GLES transform.
            vertex_module.uses_clip_space = true;
            geometry_module.module.uses_clip_space = true;
            for stage in [
                &mut vertex_module,
                &mut geometry_module.module,
                &mut fragment_module,
            ] {
                ir::direct3d_clip_space(stage, &PROJECTIONS, PROJECTION_PARAMETERS);
            }
            vertex_module.is_direct3d_position = false;
            geometry_module.module.is_direct3d_position = true;
            for multiview in [false, true] {
                if multiview {
                    for stage in [
                        &mut vertex_module,
                        &mut geometry_module.module,
                        &mut fragment_module,
                    ] {
                        ir::multiview(stage, &CAMERA, |name| {
                            is_screen_texture(name, self.grabbed, false) || screens.contains(name)
                        })?;
                    }
                }
                let linked = glsl::write_geometry(
                    &vertex_module,
                    &geometry_module,
                    &fragment_module,
                    Options {
                        es31: true,
                        multiview,
                    },
                )?;
                let mut output = vs.with_code(GLES31_AEP, linked.source.clone().into_bytes());
                output.source_map = channel_map(vs);
                describe(&mut output, &linked, &sources)?;
                set_multiview(&mut output, multiview);
                self.push_variant(
                    &mut records,
                    vertex,
                    output,
                    &mut names,
                    &old_names,
                    keyword,
                )?;
            }
        }
        if player.is_some() {
            // Player blobs split parameters from code. Direct3D's default
            // group is not one of the three Android hardware tiers.
            let mut tiers = Vec::new();
            let mut seen = BTreeMap::new();
            for (_, record, index, params) in records.player {
                let key = keywords(&record)?.collect::<Vec<_>>();
                if let Some(previous) = seen.insert(key, (index, params)) {
                    if previous != (index, params) {
                        return Err(Error::Unsupported(
                            "conflicting geometry program tiers".into(),
                        ));
                    }
                    continue;
                }
                for tier in 0..TIERS {
                    let mut copy = record.clone();
                    if let Some(field) = copy.get_mut("m_ShaderHardwareTier") {
                        set_integer(field, tier)?;
                    }
                    tiers.push((tier as usize, copy, index, params));
                }
            }
            records.player = tiers;
        }
        records.write(pass.field_mut("progVertex")?, false)?;
        for (key, variants) in [
            ("progGeometry", &mut geometries),
            ("progFragment", &mut fragments),
        ] {
            let stage = pass.field_mut(key)?;
            if player.is_some() {
                Records::write_player(Vec::new(), stage, false)?;
                continue;
            }
            let mut empty = Records::default();
            for variant in variants {
                let required = requirements(variant);
                require_geometry(variant, required)?;
                for multiview in [false, true] {
                    let mut stub = variant.program.with_code(GLES31_AEP, Vec::new());
                    set_multiview(&mut stub, multiview);
                    self.push_variant(&mut empty, variant, stub, &mut names, &old_names, None)?;
                }
            }
            empty.write(stage, false)?;
        }
        self.notes
            .insert("linked vertex, geometry and fragment programs for GLES 3.1 AEP");
        names.write(pass)
    }
}
