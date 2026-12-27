//! Draws D3D11 programs made from Quest ones and compares them with those, and
//! with the PC version of the asset: Unity's, or what we made the Quest one from.

use bundle_fairy::ShaderBlob;

use super::{
    quest::{
        Kind, Listed, QuestCase, RENDERERS_DISAGREE, Score, Tools, Verdict, all_stages,
        by_keywords, gles_runner, programs_for,
    },
    *,
};

const DIFFERENT: f32 = 0.02;

/// The Quest version of this passes the eye's number interpolated and cuts off
/// its fraction, so some pixels of the right eye use the left one's camera. With
/// rounding added to it, 2 pixels differ in that eye instead of 422.
const INTERPOLATED_EYE: Listed = &[(
    "7949 Just_Ashtin_/FresnelAdvanced pass 0 [DIRECTIONAL LIGHTPROBE_SH STEREO",
    450,
)];

/// Shaders that magnify rounding: fractals, and one that hides pixels by noise.
/// [`run`] shows that they also change when only their settings move a little.
const CHAOTIC: [&str; 2] = [" All4thlulz/StarNest/", " Urki/NoteSimple "];

/// Compares with the PC version of each asset. What went through our own Quest
/// version has to look the same again. For the rest this only informs, because
/// Unity's Quest programs often differ from its PC ones.
pub fn run_original() -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let renderer = build(&root, &work)?;
    ensure_all_saved()?;
    let (mut cases, mut seen, mut by_unity) = (Vec::new(), HashSet::new(), Vec::new());
    for (id, path) in converted("pc-birp-spi")? {
        let (original, is_unitys) = pc_version(&id)?;
        collect(&id, &original, &fs::read(&path)?, &mut seen, &mut cases)
            .with_context(|| path.display().to_string())?;
        by_unity.resize(cases.len(), is_unitys);
    }
    println!("{} distinct variants to draw", cases.len());
    let mut results: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut left: Vec<usize> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        let look = (
            seed,
            Layout::Separate,
            Depth::Reversed,
            Comparison::ToInstanced,
        );
        for (index, outcome) in draw(&renderer, &work, &cases, &left, look, Pair::Ours)? {
            results.insert(index, outcome);
        }
        left.retain(|index| results.get(index).is_some_and(is_blank));
        if left.is_empty() {
            break;
        }
    }
    // The same, close, blank, different and failed.
    let mut totals = [[0; 5]; 2];
    let mut bad = 0;
    for (index, (case, is_unitys)) in cases.iter().zip(by_unity).enumerate() {
        let result = results.get(&index).context("no result")?;
        let share = |eye: usize| result.different[eye] as f32 / result.covered[eye].max(1) as f32;
        let place = if let Some(error) = &result.error {
            let error = error.lines().next().unwrap_or_default();
            println!("{}: {error}", case.name);
            4
        } else if is_blank(result) {
            2
        } else if result.different == [0, 0] {
            0
        } else {
            println!(
                "{}: {:?} of {:?} pixels differ, by up to {:?}",
                case.name, result.different, result.covered, result.largest
            );
            let is_close = share(0) <= DIFFERENT && share(1) <= DIFFERENT;
            if is_close { 1 } else { 3 }
        };
        totals[usize::from(is_unitys)][place] += 1;
        bad += usize::from(place > 3 || place == 3 && has_to_match(&case.name, is_unitys));
    }
    for (whose, [same, close, blank, differ, failed]) in ["our own", "Unity's"].iter().zip(totals) {
        println!(
            "From {whose} Quest version: {same} the same, {close} in all but 2% of pixels, {differ} differ, {blank} drew nothing, {failed} failed"
        );
    }
    ensure!(
        bad == 0,
        "{bad} variants look different after going to Quest and back"
    );
    Ok(())
}

/// Fails if `corpus pc` did not get every asset that has a Quest version.
fn ensure_all_saved() -> Result<()> {
    let wanted = crate::corpus::ids(|asset| !asset.refuses(QUEST))?;
    ensure_complete(&crate::pc::dir(), "-quest.bundle", "pc", &wanted)
}

/// Whether a variant has to look like the PC version of its asset.
fn has_to_match(name: &str, is_unitys: bool) -> bool {
    !is_unitys && !CHAOTIC.iter().any(|shader| name.contains(shader))
}

/// The bundles that `corpus pc` converted to a target, with the ids of their
/// assets.
fn converted(target: &str) -> Result<Vec<(String, PathBuf)>> {
    let suffix = format!("-{target}.bundle");
    let mut found = Vec::new();
    for entry in fs::read_dir(crate::pc::dir()).context("run `cargo xtask corpus pc` first")? {
        let path = entry?.path();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(id) = name.strip_suffix(&suffix) {
            found.push((id.to_owned(), path.clone()));
        }
    }
    found.sort();
    Ok(found)
}

/// The shaders in the PC version of an asset, and whether its Quest version is
/// Unity's.
fn pc_version(id: &str) -> Result<(BTreeMap<i64, Value>, bool)> {
    let path = |kind: &str| crate::pc::dir().join(format!("{id}-{kind}.bundle"));
    let unity = path("unity");
    let is_unitys = unity.exists();
    let bytes = fs::read(if is_unitys { unity } else { path("original") })?;
    Ok((shaders(&bytes)?, is_unitys))
}

fn collect(
    id: &str,
    original: &BTreeMap<i64, Value>,
    ours: &[u8],
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<Case>,
) -> Result<()> {
    let limits = Limits::default();
    let ours = shaders(ours)?;
    for (path_id, new) in &ours {
        let old = original.get(path_id).context("shader is missing")?;
        let name = old.field("m_ParsedForm")?.field("m_Name")?;
        let name = name.as_str().unwrap_or_default();
        let blobs = [
            ShaderBlob::read_player(old, 4, &limits)?,
            ShaderBlob::read_player(new, 4, &limits)?,
        ];
        for (index, (old, new)) in paired_passes(old, new)?.into_iter().enumerate() {
            let old = all_stages(old, &blobs[0])?;
            let new = all_stages(new, &blobs[1])?;
            for keywords in new[0].keys() {
                // Screen shadows are left out on purpose.
                if !keywords.contains(SPI) || keywords.contains("SHADOWS_SCREEN") {
                    continue;
                }
                let mut plain = keywords.clone();
                plain.remove(SPI);
                let (before, after) = (programs_for(&old, &plain)?, programs_for(&new, keywords)?);
                let mut hash = Vec::new();
                for part in before.iter().chain(&after) {
                    hash.extend(Md5::digest(
                        part.as_ref().map_or(&[][..], |part| &part.code),
                    ));
                }
                if seen.insert(hash) {
                    let words: Vec<_> = plain.iter().map(String::as_str).collect();
                    cases.push(Case {
                        name: format!("{id} {name} pass {index} [{}]", words.join(" ")),
                        mono: true,
                        before,
                        after,
                        unity: None,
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
    if only.is_empty() {
        ensure_all_saved()?;
    }
    let (mut cases, mut seen) = (Vec::new(), HashSet::new());
    for (id, path) in converted("pc-birp-spi")? {
        let quest = shaders(&fs::read(
            path.with_file_name(format!("{id}-quest.bundle")),
        )?)?;
        let (original, _) = pc_version(&id)?;
        for (target, keyword) in [("pc-birp-spi", SPI), ("pc-birp-sp", SP)] {
            let ours = fs::read(path.with_file_name(format!("{id}-{target}.bundle")))?;
            let versions = (&quest, &original, &ours[..]);
            collect_sources(&id, versions, keyword, &mut seen, &mut cases)
                .with_context(|| format!("{id} {target}"))?;
        }
    }
    cases.retain(|case| case.name.contains(only));
    ensure!(!cases.is_empty(), "no variant's name contains {only:?}");
    println!("{} distinct variants to draw", cases.len());
    let results = tools.judge(&cases)?;
    // Matched, unstable, listed, blank, different and failed.
    let mut totals: BTreeMap<&str, [usize; 6]> = BTreeMap::new();
    for (index, case) in cases.iter().enumerate() {
        let scores = results.get(&index).context("no result")?;
        let target = case.name.split_whitespace().next().unwrap_or_default();
        let total = totals.entry(target).or_default();
        let score = match &scores.ours {
            Ok(score) if score.matches() => {
                total[0] += 1;
                continue;
            }
            Ok(score) => score,
            Err(error) => {
                total[5] += 1;
                println!("{}: failed: {error}", case.name);
                continue;
            }
        };
        let is_listed = |score: &Score| {
            let mut lists = [RENDERERS_DISAGREE, INTERPOLATED_EYE].into_iter();
            lists.any(|list| score.is_listed(&case.name, list))
        };
        let (place, what) = match scores.verdict() {
            Verdict::Blank => (3, "drew nothing"),
            Verdict::Unstable => (1, "unstable, as the PC version is"),
            Verdict::Clear if is_listed(score) => (2, "as expected"),
            Verdict::Clear => (4, "DIFFERS"),
        };
        total[place] += 1;
        println!(
            "{}: {what}: {} of {} pixels differ, by up to {:.3}, {} at edges; {} differ when the \
             PC version is nudged",
            case.name,
            score.different,
            score.drawn,
            score.largest,
            score.edges,
            scores.nudged.as_ref().map_or(0, Score::pixels)
        );
    }
    let mut bad = 0;
    for (target, [same, unstable, listed, blank, differ, failed]) in totals {
        println!(
            "{target}: {same} match, {unstable} unstable, {listed} listed in the code, {blank} drew nothing, {differ} differ, {failed} failed"
        );
        bad += differ + failed;
    }
    ensure!(bad == 0, "{bad} variants differ");
    Ok(())
}

fn collect_sources(
    id: &str,
    (quest, original, ours): (&BTreeMap<i64, Value>, &BTreeMap<i64, Value>, &[u8]),
    keyword: &str,
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<QuestCase>,
) -> Result<()> {
    let limits = Limits::default();
    let ours = shaders(ours)?;
    for (path_id, new) in &ours {
        let old = quest.get(path_id).context("shader is missing")?;
        let original = original.get(path_id).context("shader is missing")?;
        let name = old.field("m_ParsedForm")?.field("m_Name")?;
        let name = name.as_str().unwrap_or_default();
        let blobs = [
            ShaderBlob::read_player(old, 9, &limits)?,
            ShaderBlob::read_player(new, 4, &limits)?,
            ShaderBlob::read_player(original, 4, &limits)?,
        ];
        let translated = paired_passes(old, new)?.into_iter();
        let pairs = translated.zip(paired_passes(old, original)?);
        for (index, ((old, new), (_, original))) in pairs.enumerate() {
            let sources = by_keywords(old, "progVertex", &blobs[0])?;
            let new = all_stages(new, &blobs[1])?;
            let originals = all_stages(original, &blobs[2])?;
            for keywords in new[0].keys() {
                // Screen shadows are left out on purpose.
                if keywords.contains("SHADOWS_SCREEN") {
                    continue;
                }
                let mut plain = keywords.clone();
                let kind = match (plain.remove(keyword), keyword) {
                    (false, _) => Kind::Mono,
                    (true, SPI) => Kind::Instanced,
                    (true, _) => Kind::Eyes,
                };
                let mut wanted = plain.clone();
                if kind != Kind::Mono {
                    wanted.insert("STEREO_MULTIVIEW_ON".into());
                }
                let source = sources.get(&wanted).context("no such Quest variant")?;
                let before = programs_for(&new, keywords)?;
                let mut hash = vec![kind as u8];
                for part in before.iter().flatten().chain([source]) {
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
                        before,
                        ours: source.clone(),
                        unity: None,
                        single: None,
                        original: Some(programs_for(&originals, &plain)?),
                    });
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_we_translated_twice_has_to_look_the_same_again() {
        let name = "7041 ossocore/Dots pass 0 []";
        assert!(has_to_match(name, false));
        assert!(!has_to_match(name, true), "Unity's own versions differ");
        let fractal = "3976 All4thlulz/StarNest/Original pass 0 []";
        assert!(!has_to_match(fractal, false));
    }
}
