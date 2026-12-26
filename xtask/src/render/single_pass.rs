//! Compares each native stereo variant with the result of targeting SP.

use super::*;

/// Draws the variants whose name contains `only`.
pub fn run(only: &str) -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    let dir = root.join("target/convert");
    let program = build(&root, &work)?;
    let mut round_trip = Vec::new();
    let mut reversed = Vec::new();
    let mut seen_round_trip = HashSet::new();
    let mut seen_reversed = HashSet::new();
    let mut native_shaders = 0;
    // Unity's own SPI version of these never says which eye it draws. So it
    // draws both into the left one's image, and there is no right picture.
    let mut blind = BTreeSet::new();
    if only.is_empty() {
        let wanted = crate::corpus::ids(Asset::has_pc_bundle)?;
        ensure_complete(&dir.join("original"), ".bundle", "convert", &wanted)?;
    }
    for (path, single_pass) in converted_pairs(&dir, "single-pass")? {
        let name = asset_id(&path)?.to_string();
        let before = shaders(&fs::read(&path)?)?;
        let after = shaders(&fs::read(single_pass)?)?;
        let twin = Twin::read(&path)?;
        let mut shaders: Vec<_> = before.iter().collect();
        shaders.sort_by_key(|(id, _)| *id);
        for (id, old) in shaders {
            let new = after.get(id).context("shader is missing")?;
            let (trip, native) = collect(
                &name,
                (old, new, twin.as_ref()),
                &mut seen_round_trip,
                &mut seen_reversed,
                &mut blind,
            )?;
            round_trip.extend(trip);
            native_shaders += usize::from(native.is_some());
            reversed.extend(native.into_iter().flatten());
        }
    }
    round_trip.retain(|case| case.name.contains(only));
    reversed.retain(|case| case.name.contains(only));
    blind.retain(|name| name.contains(only));
    ensure!(
        !round_trip.is_empty() || !reversed.is_empty(),
        "no variant's name contains {only:?}"
    );
    println!("SP → SPI → SP against Unity's SP variants");
    let trip = render_cases(
        &program,
        &work,
        &round_trip,
        Layout::Packed,
        Comparison::SinglePassRoundTrip,
    );
    println!("SPI → SP against Unity's SPI variants from {native_shaders} shaders");
    println!(
        "{} left out, because Unity's SPI version only draws to the left eye",
        blind.len()
    );
    for name in blind {
        println!("  {name}");
    }
    let reverse = render_cases(
        &program,
        &work,
        &reversed,
        Layout::Packed,
        Comparison::FromInstanced,
    );
    trip.and(reverse)
}

fn collect(
    file: &str,
    (old, new, twin): (&Value, &Value, Option<&Twin>),
    seen_round_trip: &mut HashSet<Vec<u8>>,
    seen_reversed: &mut HashSet<Vec<u8>>,
    blind: &mut BTreeSet<String>,
) -> Result<(Vec<Case>, Option<Vec<Case>>)> {
    let limits = &Limits::default();
    let shader = old
        .field("m_ParsedForm")?
        .field("m_Name")?
        .as_str()
        .context("shader name")?;
    let old = d3d11_variants(old, limits)?;
    let new = d3d11_variants(new, limits)?;
    ensure!(old.len() == new.len(), "pass count changed");
    let mut round_trip = Vec::new();
    let mut reverse = None;
    for (pass, (before, after)) in old.into_iter().zip(new).enumerate() {
        let has = |word| {
            before
                .iter()
                .flatten()
                .any(|program| program.has_keyword(word))
        };
        let (source, cases, seen) = if has(SP) {
            (SP, &mut round_trip, &mut *seen_round_trip)
        } else if has(SPI) {
            (
                SPI,
                reverse.get_or_insert_with(Vec::new),
                &mut *seen_reversed,
            )
        } else {
            continue;
        };
        let mut stages: [StageCases; 5] = Default::default();
        for (stage, (before, after)) in stages.iter_mut().zip(before.into_iter().zip(after)) {
            let target: BTreeMap<_, _> = after
                .into_iter()
                .filter(|program| program.has_keyword(SP))
                .map(|program| (words(&program), program))
                .collect();
            for program in before
                .into_iter()
                .filter(|program| program.has_keyword(source))
            {
                let keywords = words(&program);
                let converted = target.get(&keywords).with_context(|| {
                    format!("{file} {shader} pass {pass}: missing SP variant {keywords:?}")
                })?;
                stage.pairs.insert(keywords, (program, converted.clone()));
            }
        }
        let [vertex, .., pixel] = &stages;
        let combinations: BTreeSet<_> = vertex.pairs.keys().chain(pixel.pairs.keys()).collect();
        for keywords in combinations {
            let mut case = Case {
                name: format!("{file} {shader} pass {pass} [{}]", keywords.join(" ")),
                mono: false,
                before: Default::default(),
                after: Default::default(),
                unity: None,
            };
            for (index, stage) in stages.iter().enumerate() {
                if let Some((before, after)) = stage.closest(keywords) {
                    case.before[index] = Some(before.clone());
                    case.after[index] = Some(after.clone());
                }
            }
            ensure!(
                case.before[0].is_some() && case.before[PIXEL].is_some(),
                "{}: missing vertex or pixel program",
                case.name
            );
            // The last stage before the rasteriser.
            let last = case.before[..PIXEL].iter().flatten().next_back();
            if source == SPI && !says_which_eye(&last.context("no vertex program")?.code)? {
                blind.insert(case.name);
                continue;
            }
            // After a round trip, the original is what Unity made.
            if source == SPI {
                case.unity = twin.and_then(|twin| twin.find(shader, pass, &case.before));
            }
            let mut hash = Vec::new();
            for program in case.before.iter().chain(&case.after) {
                let bytes = program.as_ref().map(ShaderProgram::write).transpose()?;
                hash.extend(Md5::digest(bytes.unwrap_or_default()));
                // Player program entries write their parameter metadata separately.
                if let Some(program) = program {
                    hash.extend(Md5::digest(format!(
                        "{:?}{:?}",
                        program.buffers, program.bindings
                    )));
                }
            }
            if seen.insert(hash) {
                cases.push(case);
            }
        }
    }
    Ok((round_trip, reverse))
}

/// Whether a program that feeds the rasteriser picks the slice to draw to.
fn says_which_eye(code: &[u8]) -> Result<bool> {
    let start = code.windows(4).position(|bytes| bytes == b"DXBC");
    let chunks = dxbc::chunks(&code[start.context("not DXBC")?..])?;
    let outputs = chunks
        .iter()
        .find(|chunk| matches!(&chunk.tag, b"OSGN" | b"OSG1" | b"OSG5"))
        .context("no output signature")?;
    let outputs = Signature::decode(outputs.tag, outputs.data)?.elements;
    let slice = SignatureSemantic::RenderTargetArrayIndex;
    let Some(slice) = outputs.iter().find(|output| output.system == slice) else {
        return Ok(false);
    };
    let code = chunks
        .iter()
        .find(|chunk| matches!(&chunk.tag, b"SHDR" | b"SHEX"))
        .context("no program")?;
    // If the author left out Unity's stereo macros, it is always zero.
    Ok(Program::decode(code.data)?.instructions.iter().any(|item| {
        let Instruction::Operation(operation) = item else {
            return false;
        };
        let targets = operation.opcode.destinations();
        let is_slice = |target: &Operand| {
            target.register() == Some((RegisterFile::Output, slice.register))
                && matches!(target.components, Components::Mask(mask)
                    if slice.mask.components().any(|component| mask.contains(component)))
        };
        let is_zero = operation.opcode == Opcode::Mov
            && operation.operands.get(1).is_some_and(|source| {
                matches!(
                    source.kind,
                    OperandKind::Immediate(0) | OperandKind::Immediate4([0, 0, 0, 0])
                )
            });
        operation.operands.iter().take(targets).any(is_slice) && !is_zero
    }))
}

fn words(program: &ShaderProgram) -> Vec<String> {
    let mut words: Vec<_> = program
        .keywords
        .iter()
        .chain(program.local_keywords.iter().flatten())
        .filter(|word| !matches!(word.as_str(), SP | SPI))
        .cloned()
        .collect();
    words.sort_unstable();
    words
}

#[cfg(test)]
mod tests {
    use super::*;
    use bundle_fairy_shader::{
        dxbc::{ComponentType, SignatureElement, SignatureLayout},
        sm5::{
            Component, ComponentMask, Components, Index, Instruction, MinPrecision, Opcode,
            Operand, OperandKind, Operation, Program, RegisterFile, Stage,
        },
    };

    #[test]
    fn a_program_says_which_eye_it_draws_unless_the_slice_is_always_zero() {
        let number = |value| Operand {
            kind: OperandKind::Immediate(value),
            components: Components::Scalar,
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        };
        let program = |system, sources: &[Operand]| {
            let writes = sources.iter().map(|source| {
                let mut target = source.clone();
                target.kind = OperandKind::Register {
                    file: RegisterFile::Output,
                    indices: vec![Index::Immediate(3)],
                };
                target.components = Components::Mask(ComponentMask::from_bits(0b0010));
                let operands = vec![target, source.clone()];
                Instruction::Operation(Operation::new(Opcode::Mov, operands))
            });
            let program = Program {
                stage: Stage::Vertex,
                major: 4,
                minor: 0,
                instructions: writes.collect(),
            };
            let slice = SignatureElement {
                name: "SV_RenderTargetArrayIndex".into(),
                index: 0,
                system,
                component: ComponentType::Uint,
                register: Some(3),
                mask: ComponentMask::from_bits(0b0010),
                usage: ComponentMask::from_bits(0b1101),
                stream: 0,
                precision: MinPrecision::Default,
            };
            let signature = Signature {
                layout: SignatureLayout::Basic,
                elements: vec![slice],
            };
            let (signature, code) = (signature.encode().unwrap(), program.encode().unwrap());
            let container = dxbc::build(&[
                Chunk {
                    tag: *b"OSGN",
                    data: &signature,
                },
                Chunk {
                    tag: *b"SHDR",
                    data: &code,
                },
            ]);
            // Unity puts a few bytes of its own first.
            [&[2, 0, 0][..], &container.unwrap()].concat()
        };
        let vertex = |sources: &[_]| program(SignatureSemantic::RenderTargetArrayIndex, sources);
        let mut eye = number(0);
        eye.kind = OperandKind::Register {
            file: RegisterFile::Temp,
            indices: vec![Index::Immediate(0)],
        };
        eye.components = Components::Select(Component::X);
        assert!(!says_which_eye(&vertex(&[number(0)])).unwrap());
        assert!(says_which_eye(&vertex(&[number(1)])).unwrap());
        assert!(says_which_eye(&vertex(&[eye.clone()])).unwrap());
        // Unity clears every output first.
        assert!(says_which_eye(&vertex(&[number(0), eye.clone()])).unwrap());
        let position = program(SignatureSemantic::Position, &[eye]);
        assert!(!says_which_eye(&position).unwrap());
    }
}
