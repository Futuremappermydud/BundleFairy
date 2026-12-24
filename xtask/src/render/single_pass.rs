//! Compares each native stereo variant with the result of targeting SP.

use bundle_fairy::{TargetProfile, convert, d3d11_variants};

use super::*;

const SP: &str = "UNITY_SINGLE_PASS_STEREO";
const SPI: &str = "STEREO_INSTANCING_ON";

pub fn run() -> Result<()> {
    let limits = Limits::default();
    let sp = TargetProfile::by_id("pc-birp-sp")?;
    let spi = TargetProfile::by_id("pc-birp-spi")?;
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    let dir = root.join("target/convert");
    let program = build(&root, &work)?;
    let mut originals: Vec<_> = fs::read_dir(dir.join("original"))
        .context("run cargo xtask corpus convert first")?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    originals.sort();
    let mut round_trip = Vec::new();
    let mut reversed = Vec::new();
    let mut seen_round_trip = HashSet::new();
    let mut seen_reversed = HashSet::new();
    let mut native_shaders = 0;
    let mut failures = Vec::new();
    for path in originals {
        let file = path.file_name().context("missing bundle file name")?;
        let original = fs::read(&path)?;
        let spi_bytes = fs::read(dir.join("converted").join(file))?;
        ensure!(
            convert(&spi_bytes, spi, &limits)?.bytes == spi_bytes,
            "unstable SPI bundle"
        );
        match convert(&spi_bytes, sp, &limits) {
            Ok(sp_bytes) => {
                let sp_bytes = sp_bytes.bytes;
                ensure!(
                    convert(&sp_bytes, sp, &limits)?.bytes == sp_bytes,
                    "unstable SP bundle"
                );
                let name = file.to_string_lossy();
                let before = shaders(&original)?;
                let after = shaders(&sp_bytes)?;
                let mut shaders: Vec<_> = before.iter().collect();
                shaders.sort_by_key(|(id, _)| *id);
                for (id, old) in shaders {
                    let new = after.get(id).context("shader is missing")?;
                    let (trip, native) = collect(
                        &name,
                        old,
                        new,
                        &mut seen_round_trip,
                        &mut seen_reversed,
                        &limits,
                    )?;
                    round_trip.extend(trip);
                    native_shaders += usize::from(native.is_some());
                    reversed.extend(native.into_iter().flatten());
                }
            }
            Err(error) => {
                let message = format!("{}: {error}", path.display());
                eprintln!("{message}");
                failures.push(message);
            }
        }
    }
    println!("SP → SPI → SP against Unity's SP variants");
    let trip = render_cases(
        &program,
        &work,
        &round_trip,
        Layout::Packed,
        Comparison::SinglePassRoundTrip,
    );
    println!("SPI → SP against Unity's SPI variants from {native_shaders} shaders");
    let reverse = render_cases(
        &program,
        &work,
        &reversed,
        Layout::Packed,
        Comparison::FromInstanced,
    );
    ensure!(
        failures.is_empty(),
        "{} bundles could not convert to SP",
        failures.len()
    );
    trip.and(reverse)
}

fn collect(
    file: &str,
    old: &Value,
    new: &Value,
    seen_round_trip: &mut HashSet<Vec<u8>>,
    seen_reversed: &mut HashSet<Vec<u8>>,
    limits: &Limits,
) -> Result<(Vec<Case>, Option<Vec<Case>>)> {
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
        let [
            vertex_before,
            hull_before,
            domain_before,
            geometry_before,
            pixel_before,
        ] = before;
        let [
            vertex_after,
            hull_after,
            domain_after,
            geometry_after,
            pixel_after,
        ] = after;
        ensure!(
            geometry_before.is_empty() && geometry_after.is_empty(),
            "{file} {shader}: geometry stage"
        );
        let mut stages: [StageCases; 4] = Default::default();
        for (stage, (before, after)) in stages.iter_mut().zip([
            (vertex_before, vertex_after),
            (hull_before, hull_after),
            (domain_before, domain_after),
            (pixel_before, pixel_after),
        ]) {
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
            };
            for (index, stage) in stages.iter().enumerate() {
                if let Some((before, after)) = stage.closest(keywords) {
                    case.before[index] = Some(before.clone());
                    case.after[index] = Some(after.clone());
                }
            }
            ensure!(
                case.before[0].is_some() && case.before[3].is_some(),
                "{}: missing vertex or pixel program",
                case.name
            );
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
