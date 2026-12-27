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
        tessellated: bool,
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
        let by_fragment = !tessellated && fragment_keys(&vertices, &fragments)?;
        let keys = if by_fragment { &fragments } else { &vertices };
        let g = pair(keys, &geometries)?;
        let f = pair(keys, &fragments)?;
        let mut hulls = self.variants(form, pass, "progHull", false)?;
        let stereo_hulls = self.variants(form, pass, "progHull", true)?;
        let mut domains = self.variants(form, pass, "progDomain", false)?;
        let patches = if tessellated {
            if integer(pass, "m_ProgramMask")? & PATCH_PROGRAMS != PATCH_PROGRAMS
                || hulls.iter().any(|v| v.program.kind != 21)
                || domains.iter().any(|v| v.program.kind != 22)
            {
                return Err(Error::Unsupported(
                    "incomplete D3D11 tessellation stages".into(),
                ));
            }
            let h = pair(&vertices, &hulls)?;
            let d = pair(&vertices, &domains)?;
            self.notes
                .insert("preserved hull and domain stages before geometry");
            h.into_iter().zip(d).map(Some).collect()
        } else {
            vec![None; keys.len()]
        };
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
        for (index, ((gi, fi), patch)) in g.into_iter().zip(f).zip(patches).enumerate() {
            let geom = geometries
                .get(gi)
                .ok_or_else(|| Error::Malformed("geometry variant index".into()))?;
            let fragment = fragments
                .get(fi)
                .ok_or_else(|| Error::Malformed("fragment variant index".into()))?;
            let mut specialized;
            let vertex = if by_fragment && let [generic] = vertices.as_slice() {
                self.notes
                    .insert("linked a shared vertex program for each fragment keyword set");
                specialized = keyed_vertex(generic, fragment)?;
                &mut specialized
            } else {
                vertices
                    .get_mut(index)
                    .ok_or_else(|| Error::Malformed("vertex variant index".into()))?
            };
            let mut required = requirements(vertex) | requirements(geom) | requirements(fragment);
            let pair = if let Some((hi, di)) = patch {
                let h = hulls
                    .get(hi)
                    .ok_or_else(|| Error::Malformed("hull variant index".into()))?;
                let d = domains
                    .get(di)
                    .ok_or_else(|| Error::Malformed("domain variant index".into()))?;
                required |= requirements(h) | requirements(d) | PATCH_REQUIREMENTS;
                let mut matching = stereo_hulls
                    .iter()
                    .filter(|other| other.group == h.group && other.keywords == h.keywords);
                let authored = matching.next().filter(|_| matching.next().is_none());
                Some((&h.program, &d.program, authored))
            } else {
                None
            };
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
            let [vs, gs, ps] = stages.map(|v| &v.program);
            let mut sources = vec![vs, gs, ps];
            let (v, g, f) = (stage_input(vs)?, stage_input(gs)?, stage_input(ps)?);
            let mut tessellation = if let Some((hs, ds, _)) = pair {
                sources.extend([hs, ds]);
                let (h, d) = (stage_input(hs)?, stage_input(ds)?);
                Some(ir::lower_tessellated_geometry(&v, &h, &d, &g, &f)?)
            } else {
                ir::check_geometry_link(&v, &g, &f)?;
                None
            };
            let mut vertex_module = ir::lower(&v)?;
            let mut geometry_module = ir::lower_geometry(&g)?;
            self.point_only &= point_mesh::direct_input(
                integer(pass, "m_ProgramMask")?,
                tessellated,
                geometry_module.input,
            );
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
                    if let Some(tess) = &mut tessellation {
                        let stereo = pair
                            .and_then(|(_, _, hs)| hs)
                            .map(|hs| stage_input(&hs.program))
                            .transpose()?;
                        if ir::multiview_hull(tess, stereo.as_ref(), &CAMERA)? {
                            self.notes.insert("shared tessellation factors use the fixed camera index from the authored stereo hull");
                        }
                    }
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
                let options = Options {
                    es31: true,
                    multiview,
                };
                let linked = match &tessellation {
                    Some(tess) => glsl::write_tessellated_geometry(
                        &vertex_module,
                        tess,
                        &geometry_module,
                        &fragment_module,
                        options,
                    )?,
                    None => glsl::write_geometry(
                        &vertex_module,
                        &geometry_module,
                        &fragment_module,
                        options,
                    )?,
                };
                if tessellation.is_some()
                    && geometry_module.input == bundle_fairy_shader::sm5::InputPrimitive::Point
                {
                    self.notes.insert(
                        "inferred tessellation point mode from the geometry input topology",
                    );
                }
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
            ("progHull", &mut hulls),
            ("progDomain", &mut domains),
        ] {
            if variants.is_empty() {
                continue;
            }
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
