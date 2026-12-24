//! Draws D3D11 programs made from Quest ones and compares them with those, and
//! with the ones Unity made for PC from the same project.

use bundle_fairy::ShaderBlob;

use super::{
    quest::{Kind, QuestCase, Scores, Tools, by_keywords, closest, gles_runner},
    *,
};

const DIFFERENT: f32 = 0.02;

/// Variants that differ for a known reason, or are unexplained in both
/// directions, by part of their name.
const EXPECTED: [&str; 2] = [
    // A fractal that `render quest` cannot explain either.
    "4666 Custom/FusionIsRetarded pass 0 ",
    // The Quest version passes the eye's number interpolated and cuts off its
    // fraction, so some pixels of the right eye use the left one's camera. With
    // rounding added to it, 2 pixels differ in that eye instead of 422.
    "7949 Just_Ashtin_/FresnelAdvanced pass 0 [DIRECTIONAL LIGHTPROBE_SH STEREO",
];

/// Unity's Quest programs often differ from its PC ones, so this only informs.
pub fn run_unity() -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let folder = crate::pc::dir();
    let renderer = build(&root, &work)?;
    let (mut cases, mut seen) = (Vec::new(), HashSet::new());
    let mut paths: Vec<_> = fs::read_dir(&folder)
        .context("run `cargo xtask corpus pc` first")?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|name| name.to_str());
        let Some(id) = name.and_then(|name| name.strip_suffix("-unity.bundle")) else {
            continue;
        };
        let ours = folder.join(format!("{id}-pc-birp-spi.bundle"));
        if ours.exists() {
            collect(
                id,
                &fs::read(&path)?,
                &fs::read(ours)?,
                &mut seen,
                &mut cases,
            )?;
        }
    }
    println!("{} distinct variants to draw", cases.len());
    let mut results: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut left: Vec<usize> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        for (index, outcome) in draw_as(
            &renderer,
            &work,
            &cases,
            &left,
            seed,
            (Layout::Separate, Depth::Reversed, Comparison::ToInstanced),
        )? {
            results.insert(index, outcome);
        }
        left.retain(|index| {
            results
                .get(index)
                .is_some_and(|item| item.error.is_none() && item.covered.contains(&0))
        });
        if left.is_empty() {
            break;
        }
    }
    let (mut same, mut close, mut blank, mut differ, mut failed) = (0, 0, 0, 0, 0);
    let mut shaders: BTreeMap<&str, [usize; 2]> = BTreeMap::new();
    for (index, case) in cases.iter().enumerate() {
        let tally = shaders.entry(case.name.split(" pass ").next().unwrap_or_default());
        let tally = tally.or_default();
        tally[1] += 1;
        let Some(result) = results.get(&index) else {
            failed += 1;
            continue;
        };
        let share = |eye: usize| result.different[eye] as f32 / result.covered[eye].max(1) as f32;
        if let Some(error) = &result.error {
            failed += 1;
            println!(
                "{}: {}",
                case.name,
                error.lines().next().unwrap_or_default()
            );
        } else if result.covered.contains(&0) {
            blank += 1;
        } else if result.different == [0, 0] {
            same += 1;
            tally[0] += 1;
        } else if share(0) <= DIFFERENT && share(1) <= DIFFERENT {
            close += 1;
            tally[0] += 1;
        } else {
            differ += 1;
            println!(
                "{}: {:?} of {:?} differ, by up to {:?}",
                case.name, result.different, result.covered, result.largest
            );
        }
    }
    for (name, [good, all]) in shaders {
        println!("  {good} of {all} {name}");
    }
    println!(
        "{same} the same, {close} within 2% of pixels, {differ} differ, {blank} drew nothing, {failed} failed"
    );
    Ok(())
}

fn collect(
    id: &str,
    unity: &[u8],
    ours: &[u8],
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<Case>,
) -> Result<()> {
    let limits = Limits::default();
    let unity = BTreeMap::from_iter(shaders(unity)?);
    let ours = shaders(ours)?;
    for (path_id, old) in &unity {
        let new = ours.get(path_id).context("shader is missing")?;
        let name = old.field("m_ParsedForm")?.field("m_Name")?;
        let name = name.as_str().unwrap_or_default();
        let blobs = [
            ShaderBlob::read_player(old, 4, &limits)?,
            ShaderBlob::read_player(new, 4, &limits)?,
        ];
        for (index, (old, new)) in passes(old)?.into_iter().zip(passes(new)?).enumerate() {
            let old_vertices = by_keywords(old, "progVertex", &blobs[0])?;
            let old_pixels = by_keywords(old, "progFragment", &blobs[0])?;
            let new_pixels = by_keywords(new, "progFragment", &blobs[1])?;
            for (keywords, vertex) in by_keywords(new, "progVertex", &blobs[1])? {
                // Screen shadows are left out on purpose.
                if !keywords.contains("STEREO_INSTANCING_ON") || keywords.contains("SHADOWS_SCREEN")
                {
                    continue;
                }
                let mut plain = keywords.clone();
                plain.remove("STEREO_INSTANCING_ON");
                let Some(before) = old_vertices.get(&plain) else {
                    continue;
                };
                let before_pixel = closest(&old_pixels, &plain).context("no PC pixel variant")?;
                let pixel = closest(&new_pixels, &keywords).context("no pixel variant of ours")?;
                let mut hash = Vec::new();
                for part in [before, before_pixel, &vertex, pixel] {
                    hash.extend(Md5::digest(&part.code));
                }
                if seen.insert(hash) {
                    let words: Vec<_> = plain.iter().map(String::as_str).collect();
                    cases.push(Case {
                        name: format!("{id} {name} pass {index} [{}]", words.join(" ")),
                        mono: true,
                        before: [Some(before.clone()), None, None, Some(before_pixel.clone())],
                        after: [Some(vertex), None, None, Some(pixel.clone())],
                    });
                }
            }
        }
    }
    Ok(())
}

/// Compares with the GLES programs that were translated, or only with those
/// whose name contains `only`.
pub fn run(only: &str) -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let direct3d = build(&root, &work)?;
    let (runner, libraries) = gles_runner(&root, &work)?;
    let tools = Tools {
        work: &work,
        direct3d: &direct3d,
        runner: &runner,
        libraries: &libraries,
    };
    let (mut cases, mut seen) = (Vec::new(), HashSet::new());
    let mut paths: Vec<_> = fs::read_dir(crate::pc::dir())
        .context("run `cargo xtask corpus pc` first")?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    paths.sort();
    for path in paths {
        let name = path.file_name().and_then(|name| name.to_str());
        let Some(id) = name.and_then(|name| name.strip_suffix("-quest.bundle")) else {
            continue;
        };
        let quest = fs::read(&path)?;
        for (target, keyword) in [
            ("pc-birp-spi", "STEREO_INSTANCING_ON"),
            ("pc-birp-sp", "UNITY_SINGLE_PASS_STEREO"),
        ] {
            let ours = path.with_file_name(format!("{id}-{target}.bundle"));
            if ours.exists() {
                let ours = fs::read(ours)?;
                collect_sources(id, &quest, &ours, keyword, &mut seen, &mut cases)
                    .with_context(|| format!("{id} {target}"))?;
            }
        }
    }
    cases.retain(|case| case.name.contains(only));
    println!("{} distinct variants to draw", cases.len());
    let mut results: BTreeMap<usize, Scores> = BTreeMap::new();
    let mut left: Vec<usize> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        for (index, scores) in tools.draw_all(&cases, &left, seed)? {
            results.insert(index, scores);
        }
        left.retain(|index| {
            let ours = results.get(index).and_then(|scores| scores.ours.as_ref());
            matches!(ours, Some(Ok(score)) if score.drawn == 0 && score.edges == 0)
        });
        if left.is_empty() {
            break;
        }
    }
    let different: Vec<usize> = (0..cases.len())
        .filter(|index| {
            let ours = results.get(index).and_then(|scores| scores.ours.as_ref());
            matches!(ours, Some(Ok(score)) if !score.matches() && score.drawn + score.edges > 0)
        })
        .collect();
    let chosen: Vec<_> = different
        .iter()
        .map(|index| (&cases[*index], results[index].seed))
        .collect();
    let nudges = tools.nudge(&chosen)?;
    let nudges: BTreeMap<usize, _> = different.into_iter().zip(nudges).collect();
    // Matched, unstable or expected, blank, different and failed.
    let mut totals: BTreeMap<&str, [usize; 5]> = BTreeMap::new();
    for (index, case) in cases.iter().enumerate() {
        let scores = results.get(&index).context("no result")?;
        let target = case.name.split_whitespace().next().unwrap_or_default();
        let total = totals.entry(target).or_default();
        match &scores.ours {
            Some(Ok(score)) if score.matches() => total[0] += 1,
            Some(Ok(score)) if score.drawn == 0 && score.edges == 0 => total[2] += 1,
            Some(Ok(score)) => {
                let nudged = nudges.get(&index).context("not nudged")?;
                let unstable =
                    2 * (nudged.different + nudged.edges) >= score.different + score.edges;
                let expected = EXPECTED.iter().any(|name| case.name.contains(name));
                total[if unstable || expected { 1 } else { 3 }] += 1;
                println!(
                    "{}: {} of {} pixels differ, by up to {:.3}, {} at edges; {} with nudged settings",
                    case.name,
                    score.different,
                    score.drawn,
                    score.largest,
                    score.edges,
                    nudged.different + nudged.edges
                );
            }
            Some(Err(error)) => {
                total[4] += 1;
                println!("{}: failed: {error}", case.name);
            }
            None => total[4] += 1,
        }
    }
    let mut bad = 0;
    for (target, [same, unstable, blank, differ, failed]) in totals {
        println!(
            "{target}: {same} match, {unstable} unstable or listed in the code, {blank} drew nothing, {differ} differ, {failed} failed"
        );
        bad += differ + failed;
    }
    ensure!(bad == 0, "{bad} variants differ");
    Ok(())
}

fn collect_sources(
    id: &str,
    quest: &[u8],
    ours: &[u8],
    keyword: &str,
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<QuestCase>,
) -> Result<()> {
    let limits = Limits::default();
    let quest = BTreeMap::from_iter(shaders(quest)?);
    let ours = shaders(ours)?;
    for (path_id, old) in &quest {
        let new = ours.get(path_id).context("shader is missing")?;
        let name = old.field("m_ParsedForm")?.field("m_Name")?;
        let name = name.as_str().unwrap_or_default();
        let blobs = [
            ShaderBlob::read_player(old, 9, &limits)?,
            ShaderBlob::read_player(new, 4, &limits)?,
        ];
        for (index, (old, new)) in passes(old)?.into_iter().zip(passes(new)?).enumerate() {
            let sources = by_keywords(old, "progVertex", &blobs[0])?;
            let pixels = by_keywords(new, "progFragment", &blobs[1])?;
            for (keywords, vertex) in by_keywords(new, "progVertex", &blobs[1])? {
                // Screen shadows are left out on purpose.
                if keywords.contains("SHADOWS_SCREEN") {
                    continue;
                }
                let mut wanted = keywords.clone();
                let kind = match (wanted.remove(keyword), keyword) {
                    (false, _) => Kind::Mono,
                    (true, "STEREO_INSTANCING_ON") => Kind::Instanced,
                    (true, _) => Kind::Eyes,
                };
                if kind != Kind::Mono {
                    wanted.insert("STEREO_MULTIVIEW_ON".into());
                }
                let source = sources.get(&wanted).context("no such Quest variant")?;
                let pixel = closest(&pixels, &keywords).context("no pixel variant")?;
                let mut hash = vec![kind as u8];
                for part in [source, &vertex, pixel] {
                    hash.extend(Md5::digest(&part.code));
                }
                if seen.insert(hash) {
                    let words: Vec<_> = wanted.iter().map(String::as_str).collect();
                    let target = match kind {
                        Kind::Mono => "mono",
                        Kind::Instanced => "spi",
                        Kind::Eyes => "sp",
                    };
                    cases.push(QuestCase {
                        name: format!("{target} {id} {name} pass {index} [{}]", words.join(" ")),
                        kind,
                        before: [Some(vertex), None, None, Some(pixel.clone())],
                        ours: source.clone(),
                        unity: None,
                    });
                }
            }
        }
    }
    Ok(())
}
