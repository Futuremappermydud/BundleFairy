//! Draws Quest programs with OpenGL ES and compares them with the D3D11
//! programs they came from. Where Unity made a Quest version too, it is drawn
//! and compared the same way, to show what difference is normal.

use super::*;
use bundle_fairy::{PlayerBlob, ShaderBlob, stage_variants};
use bundle_fairy_shader::glsl::{Options, parse::parse, write as write_glsl};

const MULTIVIEW: &str = "STEREO_MULTIVIEW_ON";
/// Cases in each batch, since images take half a megabyte.
const BATCH: usize = 24;
const SIZE: usize = 128;
const CLEAR: f32 = -1234.0;
/// Relative difference allowed in a pixel. The two renderers filter textures
/// and interpolate with different precision.
const TOLERANCE: f32 = 0.02;
/// Share of drawn pixels that may differ by more, or be drawn by only one.
const ALLOWED: f32 = 0.02;
/// Bytes given to a structured buffer, enough for the instances drawn.
const STORAGE_WORDS: u32 = 1024;

/// Variants that differ for a known reason, by a part of their name, and in how
/// many pixels at most.
pub(super) type Listed = &'static [(&'static str, usize)];

/// Two march rays through fractals, and one is a thin, twisted ribbon seen from
/// its edge, with many layers in a pixel. A nudge does not change as much as the
/// other renderer does. The translation is hardly to blame: after going to Quest
/// and back, they look like the original again. See `render pc original`.
///
/// The two of map 43999 make noise from the fraction of a sine times 43758, which
/// depends on how exact a GPU's sines are. Written again for Direct3D, the first
/// looks like the original, and the second differs no more than the original does
/// from itself. See `render emit`.
pub(super) const RENDERERS_DISAGREE: Listed = &[
    // 4666 has it too.
    ("3976 Custom/Fractal pass 0 ", 1600),
    (
        "5656 All4thlulz/StarNest/2D Double Sided (ViewDir) pass 5 [",
        1300,
    ),
    ("2512046672 You/SaberGuide pass 0 [INSTANCING_ON", 70),
    // The Quest bundle of the same map. Ours differs from Unity's PC version in
    // one pixel, by 0.03, if one renderer draws both.
    ("1563550775 You/SaberGuide pass 0 [INSTANCING_ON", 70),
    ("1446668609 BlackHole/Screen pass 0 []", 260),
    ("1446668609 PostProcessing/TVDistort pass 0 []", 5000),
];

pub(super) struct QuestCase {
    pub name: String,
    /// How to draw the D3D11 version.
    pub kind: Kind,
    pub before: Stages,
    pub ours: ShaderProgram,
    /// Our version for one eye, if there is a geometry stage. Many of those
    /// scatter things at random, which no two renderers do alike.
    pub single: Option<ShaderProgram>,
    pub unity: Option<ShaderProgram>,
    /// The PC version of the asset, for one eye, if `before` is not it.
    pub original: Option<Stages>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Kind {
    /// Once for each eye, against a multiview version.
    Eyes,
    /// Both eyes at once, against a multiview version.
    Instanced,
    /// Once for each eye, against a version that also draws one.
    Mono,
}

/// How an image compares with D3D11's.
#[derive(Clone)]
pub(super) struct Score {
    pub drawn: usize,
    /// Pixels drawn by only one renderer.
    pub edges: usize,
    pub different: usize,
    pub largest: f32,
}

impl Score {
    pub fn matches(&self) -> bool {
        let allowed = (self.drawn as f32 * ALLOWED) as usize;
        self.drawn > 0 && self.edges <= allowed.max(8) && self.different <= allowed
    }

    /// How many pixels differ in any way.
    pub fn pixels(&self) -> usize {
        self.edges + self.different
    }

    /// Whether neither version drew anything.
    fn is_blank(&self) -> bool {
        self.drawn == 0 && self.edges == 0
    }

    pub fn is_listed(&self, name: &str, list: Listed) -> bool {
        let mut list = list.iter();
        list.any(|(part, most)| name.contains(part) && self.pixels() <= *most)
    }
}

pub(super) struct Scores {
    pub ours: Result<Score, String>,
    unity: Option<Result<Score, String>>,
    /// Ours against our version for one eye, both drawn with OpenGL.
    single: Option<Result<Score, String>>,
    /// The PC version against itself after [`Nudge::SettingsAndImage`]. Only if
    /// ours differs.
    pub nudged: Option<Score>,
}

/// What the images of a variant say.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(super) enum Verdict {
    /// Neither version draws anything.
    Blank,
    /// They differ, but the PC version magnifies rounding until its image is
    /// arbitrary: it also changes when its own settings move a little. Unity's
    /// Quest version differs too, if there is one.
    Unstable,
    /// They match, or differ for another reason.
    Clear,
}

impl Scores {
    /// Whether an eye does not look like the version for one eye.
    pub fn eye_differs(&self) -> bool {
        let good = |score: &Result<Score, _>| matches!(score, Ok(s) if s.matches() || s.is_blank());
        self.single.as_ref().is_some_and(|single| !good(single))
    }

    pub fn verdict(&self) -> Verdict {
        let Ok(ours) = &self.ours else {
            return Verdict::Clear;
        };
        if self.eye_differs() {
            return Verdict::Clear;
        }
        let nudged = self.nudged.as_ref().map_or(0, Score::pixels);
        let unity = self.unity.as_ref().and_then(|unity| unity.as_ref().ok());
        if ours.is_blank() {
            Verdict::Blank
        } else if !ours.matches()
            && 2 * nudged >= ours.pixels()
            && !unity.is_some_and(Score::matches)
        {
            Verdict::Unstable
        } else {
            Verdict::Clear
        }
    }
}

/// Draws the variants whose name contains `only`.
pub fn run(only: &str) -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let direct3d = build(&root, &work)?;
    let (runner, libraries) = gles_runner(&root, &work)?;

    if only.is_empty() {
        let is_converted = |asset: &Asset| asset.has_pc_bundle() && !asset.refuses(QUEST);
        let wanted = crate::corpus::ids(is_converted)?;
        ensure_complete(&crate::quest::dir(), "-ours.bundle", "quest", &wanted)?;
    }
    let mut cases = Vec::new();
    let mut seen = HashSet::new();
    let mut shadows = 0;
    let mut paths: Vec<_> = fs::read_dir(crate::quest::dir())
        .context("run `cargo xtask corpus quest` first")?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    paths.sort();
    for path in paths {
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if let Some(id) = name.strip_suffix("-ours.bundle") {
            collect_quest(id, &path, &mut seen, &mut cases, &mut shadows)
                .with_context(|| path.display().to_string())?;
        }
    }
    cases.retain(|case| case.name.contains(only));
    ensure!(!cases.is_empty(), "no variant's name contains {only:?}");
    println!("{} distinct multiview variants to draw", cases.len());
    let mut calmed = 0;
    for case in cases.iter_mut().filter(|case| case.single.is_some()) {
        calmed += usize::from(calm(case)?);
    }
    println!("{calmed} of them drawn with calmer random numbers, in every version");
    let texts = cases.iter().flat_map(|case| {
        let texts = [Some(&case.ours), case.single.as_ref()];
        texts.into_iter().flatten().map(|text| (&*case.name, text))
    });
    let valid = validate(texts, &work.join("quest-texts"))?;
    println!("{valid} texts with a geometry stage are valid OpenGL ES 3.2, linked");
    println!("{shadows} left out, because we drop their shadows on purpose");

    let tools = Tools {
        work: &work,
        direct3d: &direct3d,
        runner: &runner,
        libraries: &libraries,
    };
    report(&cases, &tools.judge(&cases)?)
}

fn report(cases: &[QuestCase], results: &BTreeMap<usize, Scores>) -> Result<()> {
    let describe = |score: Option<&Result<Score, String>>| match score {
        None => "none".to_owned(),
        Some(Err(error)) => format!("failed: {error}"),
        Some(Ok(score)) => format!(
            "{} of {} pixels differ, by up to {:.3}, {} at edges",
            score.different, score.drawn, score.largest, score.edges
        ),
    };
    let good =
        |score: Option<&Result<Score, String>>| matches!(score, Some(Ok(score)) if score.matches());
    let (mut matched, mut both, mut unity_only, mut neither, mut alone) = (0, 0, 0, 0, 0);
    let (mut blank, mut shaky, mut listed, mut split) = (0, 0, 0, 0);
    for (index, case) in cases.iter().enumerate() {
        let scores = results.get(&index).context("no result")?;
        let (ours, unity) = (Some(&scores.ours), scores.unity.as_ref());
        let is_listed = |score: &Score| score.is_listed(&case.name, RENDERERS_DISAGREE);
        let (count, what) = match (good(ours), good(unity), scores.verdict()) {
            _ if scores.eye_differs() => (&mut split, "NOT LIKE OUR VERSION FOR ONE EYE"),
            (true, true, _) => (&mut both, ""),
            (true, false, _) if unity.is_none() => (&mut matched, ""),
            (true, false, _) => (&mut alone, "only Unity's differs"),
            (false, _, Verdict::Blank) => (&mut blank, "drew nothing"),
            (false, _, Verdict::Unstable) => (&mut shaky, "unstable, as the D3D11 version is"),
            (false, true, _) => (&mut unity_only, "ONLY OURS DIFFERS"),
            _ if scores.ours.as_ref().is_ok_and(is_listed) => (&mut listed, "as expected"),
            _ => (&mut neither, "DIFFERS"),
        };
        *count += 1;
        if !what.is_empty() {
            println!(
                "{}: {what}: {}; Unity's: {}; our version for one eye: {}; {} pixels differ when \
                 the D3D11 version is nudged",
                case.name,
                describe(ours),
                describe(unity),
                describe(scores.single.as_ref()),
                scores.nudged.as_ref().map_or(0, Score::pixels)
            );
        }
    }
    println!(
        "{} of {} variants match D3D11 in both eyes",
        matched + both + alone,
        cases.len()
    );
    println!("  {both} where Unity's Quest version does too");
    println!("  {alone} where Unity's Quest version does not");
    println!("  {matched} with no Quest version by Unity");
    println!(
        "{shaky} differ, but so does the D3D11 version from itself with barely changed settings"
    );
    println!("{listed} differ for a reason given in the code");
    println!(
        "{unity_only} differ where Unity's matches, {neither} differ otherwise, {blank} drew nothing"
    );
    let staged = results.values().filter(|scores| scores.single.is_some());
    println!(
        "{} of {} with a geometry stage look like our version for one eye, in both eyes",
        staged
            .clone()
            .filter(|scores| !scores.eye_differs())
            .count(),
        staged.count()
    );
    ensure!(unity_only + neither + split == 0, "some variants differ");
    Ok(())
}

// Pairing variants

fn collect_quest(
    id: &str,
    ours: &Path,
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<QuestCase>,
    shadows: &mut usize,
) -> Result<()> {
    let limits = Limits::default();
    let other = |kind: &str| ours.with_file_name(format!("{id}-{kind}.bundle"));
    let before = shaders(&fs::read(other("pc"))?)?;
    let after = shaders(&fs::read(ours)?)?;
    let unity = match fs::read(other("unity")) {
        Ok(bytes) => shaders(&bytes)?,
        Err(_) => BTreeMap::new(),
    };
    for (path_id, old) in &before {
        let new = after.get(path_id).context("shader is missing")?;
        let unity = unity.get(path_id);
        let name = old.field("m_ParsedForm")?.field("m_Name")?;
        let name = name.as_str().unwrap_or_default();
        let old_programs = ShaderBlob::read_player(old, 4, &limits)?;
        let new_programs = ShaderBlob::read_player(new, 9, &limits)?;
        let unity_programs = unity
            .map(|shader| ShaderBlob::read_player(shader, 9, &limits))
            .transpose()?;
        for (index, (old, new)) in paired_passes(old, new)?.into_iter().enumerate() {
            let variants = all_stages(old, &old_programs)?;
            let theirs = match (unity, &unity_programs) {
                (Some(shader), Some(programs)) => {
                    let pass = passes(shader)?.get(index).copied().context("no pass")?;
                    by_keywords(pass, "progVertex", programs)?
                }
                _ => BTreeMap::new(),
            };
            let made = by_keywords(new, "progVertex", &new_programs)?;
            // On PC, Unity picks a program for each stage by itself. So also start
            // from what can run there, to notice a variant that we did not make.
            let [vertices, .., fragments] = variants
                .each_ref()
                .map(|stage| stage.keys().cloned().collect());
            let mut wanted = combinations(&vertices, &fragments);
            for keywords in made.keys() {
                let mut plain = keywords.clone();
                if plain.remove(MULTIVIEW) {
                    wanted.insert(plain);
                }
            }
            for plain in wanted {
                if plain.contains("SHADOWS_SCREEN") {
                    *shadows += 1;
                    continue;
                }
                let mut keywords = plain.clone();
                keywords.insert(MULTIVIEW.into());
                let program = closest(&made, &keywords)
                    .filter(|program| program.has_keyword(MULTIVIEW))
                    .with_context(|| format!("{name}: no Quest variant for {plain:?}"))?;
                let before = programs_for(&variants, &plain)?;
                let theirs = theirs.get(&keywords).cloned();
                let mut single = None;
                if std::str::from_utf8(&program.code)?.contains(GEOMETRY) {
                    let mono = closest(&made, &plain).cloned();
                    single = Some(mono.with_context(|| format!("{name}: only for both eyes"))?);
                }
                let mut hash = Vec::new();
                let parts = before.iter().map(Option::as_ref);
                for part in parts.chain([Some(program), theirs.as_ref()]) {
                    hash.extend(Md5::digest(part.map_or(&[][..], |part| &part.code)));
                }
                if seen.insert(hash) {
                    let words: Vec<_> = plain.iter().map(String::as_str).collect();
                    cases.push(QuestCase {
                        kind: Kind::Eyes,
                        name: format!("{id} {name} pass {index} [{}]", words.join(" ")),
                        before,
                        ours: program.clone(),
                        single,
                        unity: theirs,
                        original: None,
                    });
                }
            }
        }
    }
    Ok(())
}

/// The keywords of every vertex and fragment variant for one eye that can run
/// together on PC, which are those that agree on the keywords both stages have.
fn combinations(
    vertices: &BTreeSet<BTreeSet<String>>,
    fragments: &BTreeSet<BTreeSet<String>>,
) -> BTreeSet<BTreeSet<String>> {
    // The last two are of Unity's post-processing package. We leave them out.
    const STEREO: [&str; 4] = [
        "UNITY_SINGLE_PASS_STEREO",
        "STEREO_INSTANCING_ON",
        "STEREO_INSTANCING_ENABLED",
        "STEREO_DOUBLEWIDE_TARGET",
    ];
    let mono = |words: &&BTreeSet<String>| STEREO.iter().all(|word| !words.contains(*word));
    let known: BTreeSet<_> = fragments.iter().flatten().collect();
    let shared: BTreeSet<_> = vertices.iter().flatten().cloned().collect();
    let shared: BTreeSet<_> = shared
        .into_iter()
        .filter(|word| known.contains(word))
        .collect();
    let mut found = BTreeSet::new();
    for vertex in vertices.iter().filter(mono) {
        for fragment in fragments.iter().filter(mono) {
            if vertex & &shared == fragment & &shared {
                found.insert(vertex | fragment);
            }
        }
    }
    found
}

/// The variants of one stage.
type Variants<T = ShaderProgram> = BTreeMap<BTreeSet<String>, T>;

/// The variants of each of [`STAGES`].
pub(super) fn all_stages(pass: &Value, programs: &PlayerBlob) -> Result<[Variants; 5]> {
    let mut found: [Variants; 5] = Default::default();
    for (found, stage) in found.iter_mut().zip(STAGES) {
        *found = by_keywords(pass, stage, programs)?;
    }
    Ok(found)
}

/// The programs that Direct3D uses for some keywords.
pub(super) fn programs_for<T: Clone>(
    variants: &[Variants<T>; 5],
    keywords: &BTreeSet<String>,
) -> Result<[Option<T>; 5]> {
    let found = variants
        .each_ref()
        .map(|stage| closest(stage, keywords).cloned());
    for (stage, name) in STAGES.iter().enumerate() {
        let is_needed = matches!(stage, 0 | PIXEL) || !variants[stage].is_empty();
        ensure!(
            found[stage].is_some() || !is_needed,
            "no {name} variant on PC for {keywords:?}"
        );
    }
    Ok(found)
}

/// Unity's number for a Vulkan program.
const SPIRV_PROGRAM: i64 = 25;

pub(super) fn by_keywords(pass: &Value, stage: &str, programs: &PlayerBlob) -> Result<Variants> {
    let mut found = BTreeMap::new();
    for item in stage_variants(pass, stage)? {
        // Vulkan programs are in a blob of their own.
        if item.record.field("m_GpuProgramType")?.as_i64() == Some(SPIRV_PROGRAM) {
            continue;
        }
        let program = programs.resolve(pass, stage, &item)?;
        let local = program.local_keywords.iter().flatten();
        let keywords = program.keywords.iter().chain(local).cloned().collect();
        found.insert(keywords, program);
    }
    Ok(found)
}

fn closest<'a, T>(variants: &'a Variants<T>, keywords: &BTreeSet<String>) -> Option<&'a T> {
    variants
        .iter()
        .filter(|(words, _)| words.is_subset(keywords))
        .max_by_key(|(words, _)| words.len())
        .map(|(_, program)| program)
}

// Drawing

pub(super) struct Tools<'a> {
    pub work: &'a Path,
    pub direct3d: &'a Path,
    pub runner: &'a Path,
    pub libraries: &'a Path,
}

impl Tools<'_> {
    /// Draws every case, and again with other settings while that says nothing.
    pub fn judge(&self, cases: &[QuestCase]) -> Result<BTreeMap<usize, Scores>> {
        let mut found: BTreeMap<usize, Scores> = BTreeMap::new();
        let mut left: Vec<usize> = (0..cases.len()).collect();
        for seed in 0..SEEDS {
            let mut drawn: BTreeMap<_, _> =
                self.draw_all(cases, &left, seed)?.into_iter().collect();
            let differs = |scores: &Scores| scores.ours.as_ref().is_ok_and(|s| !s.matches());
            let different = drawn.iter().filter(|(_, scores)| differs(scores));
            let different: Vec<_> = different.map(|(index, _)| *index).collect();
            for (index, nudged) in self.nudge(cases, &different, seed)? {
                drawn.get_mut(&index).context("not drawn")?.nudged = Some(nudged);
            }
            for (index, scores) in drawn {
                let old = found.get(&index);
                if old.is_none_or(|old| old.verdict() < scores.verdict()) {
                    found.insert(index, scores);
                }
            }
            left.retain(|index| found[index].verdict() != Verdict::Clear);
            if left.is_empty() {
                break;
            }
        }
        Ok(found)
    }

    fn draw_all(
        &self,
        cases: &[QuestCase],
        chosen: &[usize],
        seed: u64,
    ) -> Result<Vec<(usize, Scores)>> {
        in_batches(chosen, BATCH, |batch, worker| {
            self.draw(cases, batch, seed, worker)
        })
    }

    /// Compares GLES programs with what they became.
    fn draw_glsl(
        &self,
        cases: &[GlslCase],
        batch: &[usize],
        seed: u64,
        worker: usize,
    ) -> Result<Vec<(usize, Result<Score, String>)>> {
        let dir = self.work.join(worker.to_string());
        empty(&dir)?;
        let path = |index: usize, kind: &str| dir.join(format!("{index}-{kind}"));
        let mut draws = Draws::default();
        for &index in batch {
            let case = &cases[index];
            for (kind, program) in [("original", &case.original), ("rewritten", &case.rewritten)] {
                gles_draws(
                    &mut draws,
                    case.kind,
                    program,
                    &path(index, kind),
                    (seed, false),
                )?;
            }
        }
        let log = self.run_gles(&dir, &draws)?;
        let score = |&index: &usize| {
            let read = |kind| gles_image(&path(index, kind), cases[index].kind, (&draws, &log));
            let score = || Ok(compare(&read("original")?, &read("rewritten")?));
            (index, score())
        };
        Ok(batch.iter().map(score).collect())
    }

    /// Compares the PC version of each case with itself after a nudge.
    fn nudge(
        &self,
        cases: &[QuestCase],
        chosen: &[usize],
        seed: u64,
    ) -> Result<Vec<(usize, Score)>> {
        let dir = self.work.join("quest-nudged");
        empty(&dir)?;
        let path = |index: usize, nudged: bool| dir.join(format!("{index}-{nudged}"));
        let mut jobs = String::new();
        for &index in chosen {
            let case = &cases[index];
            // Not a translation of ours. A wrong one could excuse itself.
            let stages = case.original.as_ref().unwrap_or(&case.before);
            for (nudged, nudge) in [(false, Nudge::Nothing), (true, Nudge::SettingsAndImage)] {
                let path = path(index, nudged);
                let version = (stages, Kind::Eyes, &case.ours);
                let job = direct3d_job(&index.to_string(), version, (seed, nudge), &path)?;
                writeln!(jobs, "{job}")?;
            }
        }
        if let Some((index, error)) = self.run_direct3d(&dir, &jobs)?.iter().next() {
            bail!("{}, nudged: {error}", cases[index.parse::<usize>()?].name);
        }
        let read = |index, nudged| image(&path(index, nudged));
        let scores = chosen
            .iter()
            .map(|&index| Ok((index, compare(&read(index, false)?, &read(index, true)?))));
        scores.collect()
    }

    /// Runs jobs with Direct3D, and returns the errors by job.
    fn run_direct3d(&self, dir: &Path, jobs: &str) -> Result<BTreeMap<String, String>> {
        let mut errors = BTreeMap::new();
        if jobs.is_empty() {
            return Ok(errors);
        }
        let (input, output) = (dir.join("jobs.jsonl"), dir.join("results.jsonl"));
        fs::write(&input, jobs)?;
        for outcome in start(self.direct3d, self.work, &input, &output)? {
            if let Some(error) = outcome.error {
                errors.insert(outcome.name, error);
            }
        }
        Ok(errors)
    }

    /// Runs the draws of each backend. One that fails leaves no proper image,
    /// and the reason is in the logs that this returns.
    fn run_gles(&self, dir: &Path, draws: &Draws) -> Result<Draws> {
        let mut logs = Draws::default();
        for (index, (draws, log)) in draws.0.iter().zip(&mut logs.0).enumerate() {
            if draws.is_empty() {
                continue;
            }
            let input = dir.join(format!("draws-{index}.txt"));
            fs::write(&input, draws)?;
            let output = Command::new(self.runner)
                .arg(self.libraries)
                .args(BACKENDS[index])
                .arg(&input)
                .output()
                .context("starting the GLES renderer")?;
            let output = [output.stdout, output.stderr].concat();
            *log = String::from_utf8_lossy(&output).into_owned();
            fs::write(dir.join(format!("log-{index}.txt")), &*log)?;
        }
        Ok(logs)
    }

    fn draw(
        &self,
        cases: &[QuestCase],
        batch: &[usize],
        seed: u64,
        worker: usize,
    ) -> Result<Vec<(usize, Scores)>> {
        let dir = self.work.join(format!("quest-{worker}"));
        empty(&dir)?;
        let (mut jobs, mut draws) = (String::new(), Draws::default());
        for index in batch {
            let case = &cases[*index];
            let path = dir.join(format!("{index}-d3d11"));
            let version = (&case.before, case.kind, &case.ours);
            let look = (seed, Nudge::Nothing);
            let job = direct3d_job(&index.to_string(), version, look, &path)
                .with_context(|| case.name.clone())?;
            writeln!(jobs, "{job}")?;
            for (kind, program) in [("ours", Some(&case.ours)), ("unity", case.unity.as_ref())] {
                if let Some(program) = program {
                    let path = dir.join(format!("{index}-{kind}"));
                    gles_draws(&mut draws, case.kind, program, &path, (seed, false))?;
                }
            }
            if let Some(single) = &case.single {
                // Here the same renderer draws both, so it may split triangles.
                for (name, kind, program) in [
                    ("split", case.kind, &case.ours),
                    ("single", Kind::Mono, single),
                ] {
                    let path = dir.join(format!("{index}-{name}"));
                    gles_draws(&mut draws, kind, program, &path, (seed, true))?;
                }
            }
        }
        if let Some((index, error)) = self.run_direct3d(&dir, &jobs)?.iter().next() {
            bail!("{}: D3D11: {error}", cases[index.parse::<usize>()?].name);
        }
        let log = self.run_gles(&dir, &draws)?;

        let mut results = Vec::new();
        for index in batch {
            let case = &cases[*index];
            let expected = image(&dir.join(format!("{index}-d3d11")))?;
            let read = |name: &str, kind| {
                let path = dir.join(format!("{index}-{name}"));
                gles_image(&path, kind, (&draws, &log))
            };
            let score = |name: &str| Ok(compare(&expected, &read(name, case.kind)?));
            let single = || {
                Ok(compare(
                    &read("single", Kind::Mono)?,
                    &read("split", case.kind)?,
                ))
            };
            results.push((
                *index,
                Scores {
                    ours: score("ours"),
                    unity: case.unity.as_ref().map(|_| score("unity")),
                    single: case.single.as_ref().map(|_| single()),
                    nudged: None,
                },
            ));
        }
        let failed = results.iter().any(|(_, scores)| {
            let others = [&scores.unity, &scores.single];
            scores.ours.is_err() || others.iter().any(|other| matches!(other, Some(Err(_))))
        });
        if failed {
            // Keep the evidence from the next batch.
            let kept = self.work.join(format!("quest-failed-{}", batch[0]));
            if kept.exists() {
                fs::remove_dir_all(&kept)?;
            }
            fs::rename(&dir, kept)?;
        }
        Ok(results)
    }
}

/// Makes an empty folder, so that no old image can pass for a new one.
fn empty(dir: &Path) -> Result<()> {
    if dir.exists() {
        fs::remove_dir_all(dir)?;
    }
    Ok(fs::create_dir_all(dir)?)
}

/// What to draw with each of [`BACKENDS`], or what they said about it.
#[derive(Default)]
struct Draws([String; 2]);

/// Options of `harness/gles`. OpenGL ES on the CPU has no geometry shaders, so
/// they run in Apple's OpenGL 4.1.
const BACKENDS: [&[&str]; 2] = [&[], &["--backend", "opengl"]];

const GEOMETRY: &str = "#ifdef GEOMETRY";

/// Adds the draws of a GLES program, whose text it saves beside the images.
fn gles_draws(
    draws: &mut Draws,
    kind: Kind,
    program: &ShaderProgram,
    path: &Path,
    look: (u64, bool),
) -> Result<()> {
    let text = path.with_extension("glsl");
    let code = std::str::from_utf8(&program.code)?;
    fs::write(&text, spell_out_tiny_floats(code))?;
    let draws = &mut draws.0[usize::from(code.contains(GEOMETRY))];
    if kind != Kind::Mono {
        return draw_text(draws, program, &text, path, look, View::Both);
    }
    for eye in 0..2 {
        let output = path.with_extension(eye.to_string());
        let view = View::Eye(eye, Layout::Separate);
        draw_text(draws, program, &text, &output, look, view)?;
    }
    Ok(())
}

/// Grass and the like scatter with `frac(sin(x) * 43758.5)`, where the last bit
/// of `x` decides everything. No two renderers round alike, and Apple's OpenGL
/// does not even do so twice. A smaller factor leaves the rest of the shader as
/// it is, and lets the images be compared.
const RANDOM: f32 = 43758.547;
const CALM: f32 = 43.75;

/// Replaces [`RANDOM`] by [`CALM`] in a program, if it has it.
fn calm_code(code: &[u8]) -> Result<Option<Vec<u8>>> {
    let Some(start) = code.windows(4).position(|bytes| bytes == b"DXBC") else {
        let text = std::str::from_utf8(code)?;
        let word = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '.');
        let mut out = String::with_capacity(text.len());
        for part in text.split_inclusive(|c| !word(c)) {
            let number = part.trim_end_matches(|c| !word(c));
            if number.parse() == Ok(RANDOM) {
                out.push_str(&CALM.to_string());
                out.push_str(&part[number.len()..]);
            } else {
                out.push_str(part);
            }
        }
        return Ok((out != text).then(|| out.into_bytes()));
    };
    let mut out = code.to_vec();
    let mut found = false;
    for word in out[start..].as_chunks_mut::<4>().0 {
        if *word == RANDOM.to_le_bytes() {
            *word = CALM.to_le_bytes();
            found = true;
        }
    }
    let sum = dxbc::checksum(&out[start..])?;
    out[start + 4..start + 20].copy_from_slice(&sum);
    Ok(found.then_some(out))
}

/// Calms every version of a case alike. Says whether there was anything to do.
fn calm(case: &mut QuestCase) -> Result<bool> {
    let change = |program: &mut ShaderProgram| -> Result<bool> {
        let calmed = calm_code(&program.code)?;
        let found = calmed.is_some();
        program.code = calmed.unwrap_or_else(|| std::mem::take(&mut program.code));
        Ok(found)
    };
    let mut before = false;
    for program in case.before.iter_mut().flatten() {
        before |= change(program)?;
    }
    let ours = change(&mut case.ours)?;
    ensure!(ours == before, "{}: only one has random numbers", case.name);
    for program in case.single.iter_mut().chain(&mut case.unity) {
        change(program)?;
    }
    Ok(ours)
}

/// The text of each stage in a program that we wrote, with the file ending that
/// `glslangValidator` knows it by.
fn stage_texts(code: &str) -> Vec<(&'static str, &str)> {
    let stages = [
        ("VERTEX", "vert"),
        ("HULL", "tesc"),
        ("DOMAIN", "tese"),
        ("GEOMETRY", "geom"),
        ("FRAGMENT", "frag"),
    ];
    let start = |name: &str| Some(code.find(&format!("#ifdef {name}\n"))? + 8 + name.len());
    let found = stages.iter().filter_map(|(name, ending)| {
        let text = &code[start(name)?..];
        // Up to the next stage, and without the end of this one.
        let next = stages
            .iter()
            .filter_map(|(name, _)| text.find(&format!("#ifdef {name}\n")));
        let text = &text[..next.min().unwrap_or(text.len())];
        Some((*ending, text.rsplit_once("#endif")?.0))
    });
    found.collect()
}

/// Checks the texts with a geometry stage as OpenGL ES, since they are drawn
/// with another OpenGL. Returns how many there are.
fn validate<'a>(
    programs: impl Iterator<Item = (&'a str, &'a ShaderProgram)>,
    dir: &Path,
) -> Result<usize> {
    empty(dir)?;
    let mut seen = HashSet::new();
    for (name, program) in programs {
        let code = std::str::from_utf8(&program.code)?;
        if !code.contains(GEOMETRY) || !seen.insert(code) {
            continue;
        }
        let mut command = Command::new("glslangValidator");
        command.arg("-l");
        for (ending, text) in stage_texts(code) {
            let path = dir.join(format!("{}.{ending}", seen.len()));
            fs::write(&path, text)?;
            command.arg(path);
        }
        let output = command
            .output()
            .context("starting glslangValidator, which `brew install glslang` installs")?;
        let said = String::from_utf8_lossy(&output.stdout);
        ensure!(output.status.success(), "{name} is not valid: {said}");
    }
    Ok(seen.len())
}

/// Reads both eyes of what [`gles_draws`] drew. If that failed, says why.
fn gles_image(
    path: &Path,
    kind: Kind,
    (draws, logs): (&Draws, &Draws),
) -> Result<Vec<[f32; 4]>, String> {
    let read = |path: &Path, eyes| {
        read_image(path, eyes).map_err(|_| {
            let line = format!("output \"{}\"", path.display());
            let reason = draws.0.iter().zip(&logs.0).find_map(|(draws, log)| {
                let mut outputs = draws.lines().filter(|line| line.starts_with("output "));
                let number = outputs.position(|output| output == line)? + 1;
                let message = format!("draw {number}: ");
                log.lines().find_map(|line| line.strip_prefix(&message))
            });
            reason.unwrap_or("no image").to_owned()
        })
    };
    if kind != Kind::Mono {
        return read(path, 2);
    }
    let eye = |eye: &str| read(&path.with_extension(eye), 1);
    Ok([eye("0")?, eye("1")?].concat())
}

/// A job for `harness/d3d11` that draws both eyes of a D3D11 version, with the
/// inputs that `gles` gets.
fn direct3d_job(
    name: &str,
    (stages, kind, gles): (&Stages, Kind, &ShaderProgram),
    (seed, nudge): (u64, Nudge),
    pixels: &Path,
) -> Result<serde_json::Value> {
    let is_array = |program: &ShaderProgram, name: &str| {
        program.bindings.iter().any(|binding| {
            let is_array = matches!(
                binding.kind,
                ShaderBindingKind::Texture { dimension: 5, .. }
            );
            binding.name == name && is_array
        })
    };
    // The textures that became arrays. Others were arrays before.
    let is_screen = |stage: usize, _: u32, name: &str| {
        let before = stages[stage].as_ref();
        is_array(gles, name) && !before.is_some_and(|before| is_array(before, name))
    };
    let eye = |eye| {
        let scene = Scene {
            view: View::Eye(eye, Layout::Separate),
            seed,
            depth: Depth::Reversed,
            nudge,
            split: false,
        };
        describe(stages, scene, true, &is_screen)
    };
    if kind == Kind::Instanced {
        let scene = Scene {
            view: View::Both,
            seed,
            depth: Depth::Reversed,
            nudge,
            split: false,
        };
        let both = describe(stages, scene, true, &is_screen)?;
        return Ok(json!({
            "name": name, "both": both, "reversed": true, "linear": true, "pixels": pixels,
        }));
    }
    Ok(json!({
        "name": name, "eyes": [eye(0)?, eye(1)?], "reversed": true, "linear": true,
        "pixels": pixels,
    }))
}

/// Reads both eyes. D3D11's first row is the top one, but it draws upside down.
fn image(path: &Path) -> Result<Vec<[f32; 4]>> {
    read_image(path, 2)
}

fn read_image(path: &Path, eyes: usize) -> Result<Vec<[f32; 4]>> {
    let bytes = fs::read(path)?;
    ensure!(
        bytes.len() == eyes * SIZE * SIZE * 16,
        "image has the wrong size"
    );
    let pixels: Vec<[f32; 4]> = bytes
        .as_chunks::<16>()
        .0
        .iter()
        .map(|pixel| {
            std::array::from_fn(|c| {
                f32::from_le_bytes([
                    pixel[4 * c],
                    pixel[4 * c + 1],
                    pixel[4 * c + 2],
                    pixel[4 * c + 3],
                ])
            })
        })
        .collect();
    Ok(pixels)
}

fn compare(expected: &[[f32; 4]], actual: &[[f32; 4]]) -> Score {
    let mut score = Score {
        drawn: 0,
        edges: 0,
        different: 0,
        largest: 0.0,
    };
    let is_drawn = |pixel: &[f32; 4]| *pixel != [CLEAR; 4];
    for (a, b) in expected.iter().zip(actual) {
        score.drawn += usize::from(is_drawn(a));
        if is_drawn(a) != is_drawn(b) {
            score.edges += 1;
        } else if is_drawn(a) {
            let worst = a.iter().zip(b).map(|(a, b)| difference(*a, *b));
            let worst = worst.fold(0.0, f32::max);
            score.different += usize::from(worst > TOLERANCE);
            score.largest = score.largest.max(worst);
        }
    }
    score
}

fn difference(a: f32, b: f32) -> f32 {
    if a == b || !a.is_finite() && !b.is_finite() {
        return 0.0;
    }
    if !a.is_finite() || !b.is_finite() {
        return f32::MAX;
    }
    (a - b).abs() / a.abs().max(b.abs()).max(1.0)
}

pub(super) fn gles_runner(root: &Path, work: &Path) -> Result<(PathBuf, PathBuf)> {
    let runner = work.join("gles_runner");
    crate::run(
        Command::new("clang++")
            .args(["-std=c++17", "-O2"])
            .arg(root.join("harness/gles/Runner.cpp"))
            .arg("-o")
            .arg(&runner),
    )?;
    let libraries = env::var_os("ANGLE_DIR").map_or_else(
        || {
            let home = env::var_os("HOME").unwrap_or_default();
            Path::new(&home).join("Library/Android/sdk/emulator/lib64/gles_angle")
        },
        PathBuf::from,
    );
    Ok((runner, libraries))
}

struct GlslCase {
    name: String,
    original: ShaderProgram,
    rewritten: ShaderProgram,
    kind: Kind,
}

/// Draws every Quest program whose name contains `only`, before and after
/// reading and writing it.
pub fn run_glsl(only: &str) -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render/glsl");
    fs::create_dir_all(&work)?;
    let (runner, libraries) = gles_runner(&root, &work)?;
    let tools = Tools {
        work: &work,
        direct3d: Path::new(""),
        runner: &runner,
        libraries: &libraries,
    };
    let mut programs = crate::glsl::programs()?;
    programs.retain(|_, (name, _)| name.contains(only));
    ensure!(!programs.is_empty(), "no program's name contains {only:?}");
    let (total, mut refused) = (programs.len(), 0);
    let limits = Limits::default();
    let mut cases = Vec::new();
    for (name, original) in programs.into_values() {
        let parsed = match parse(std::str::from_utf8(&original.code)?, &limits) {
            Ok(parsed) => parsed,
            Err(error) if crate::glsl::refusal(&error.to_string()).is_some() => {
                refused += 1;
                continue;
            }
            Err(error) => return Err(error).context(name),
        };
        let options = Options {
            multiview: parsed.multiview,
            es31: parsed.es31,
        };
        let written = write_glsl(&parsed.vertex, &parsed.fragment, options);
        let mut rewritten = original.clone();
        rewritten.code = written.with_context(|| name.clone())?.source.into_bytes();
        cases.push(GlslCase {
            name,
            original,
            rewritten,
            kind: if parsed.multiview {
                Kind::Eyes
            } else {
                Kind::Mono
            },
        });
    }
    println!(
        "{total} distinct programs, and {refused} of them left out because we cannot read them"
    );
    let mut scores = BTreeMap::new();
    let mut left: Vec<_> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        scores.extend(in_batches(&left, BATCH, |batch, worker| {
            tools.draw_glsl(&cases, batch, seed, worker)
        })?);
        left.retain(|index| scores[index].as_ref().is_ok_and(Score::is_blank));
        if left.is_empty() {
            break;
        }
    }
    let (mut matches, mut blank, mut different, mut failed) = (0, 0, 0, 0);
    for (index, score) in &scores {
        let name = &cases[*index].name;
        match score {
            Ok(score) if score.is_blank() => {
                blank += 1;
                println!("{name}: drew nothing");
            }
            Ok(score) if score.matches() => matches += 1,
            Ok(score) => {
                different += 1;
                println!(
                    "{name}: {} of {} pixels differ, by up to {:.3}, {} at edges",
                    score.different, score.drawn, score.largest, score.edges
                );
            }
            Err(error) => {
                failed += 1;
                println!("{name}: {error}");
            }
        }
    }
    println!("{matches} match, {blank} drew nothing, {different} differ, {failed} failed");
    ensure!(
        different + failed == 0,
        "{different} programs differ, and {failed} could not be drawn"
    );
    Ok(())
}

/// Unity keeps integers in float variables, so it writes 1 as `1.40129846e-45`.
/// ANGLE reads that as 0, and then loops that count this way never end.
fn spell_out_tiny_floats(code: &str) -> String {
    let mut out = String::with_capacity(code.len());
    let mut rest = code;
    while let Some(first) = rest.chars().next() {
        // Take a whole word, or a number with its exponent.
        let is_number = first.is_ascii_digit() || first == '.';
        let mut before = first;
        let is_over = |c: char| {
            let is_sign = matches!(c, '+' | '-') && matches!(before, 'e' | 'E');
            before = c;
            let is_word = c.is_ascii_alphanumeric() || c == '_';
            !(is_word || is_number && (c == '.' || is_sign))
        };
        let end = rest.find(is_over).unwrap_or(rest.len());
        let (word, after) = rest.split_at(end.max(first.len_utf8()));
        match word.parse::<f32>() {
            Ok(value) if is_number && value.is_subnormal() => {
                out.push_str(&format!("uintBitsToFloat({}u)", value.to_bits()));
            }
            _ => out.push_str(word),
        }
        rest = after;
    }
    out
}

/// The type of value to give a uniform, if the program declares it. Unity's
/// records do not always tell signed integers from others.
fn uniform_type(source: &str, name: &str) -> Option<&'static str> {
    source.lines().find_map(|line| {
        let mut words = line.trim_end_matches(';').split_whitespace().rev();
        let is_it = words.next()?.split('[').next() == Some(name);
        let kind = words.next()?;
        (is_it && words.any(|word| word == "uniform")).then(|| match kind.chars().next() {
            Some('u') => "uint",
            Some('i' | 'b') => "int",
            _ => "float",
        })
    })
}

/// Describes a draw for `harness/gles`, whose source documents the format.
fn draw_text(
    out: &mut String,
    program: &ShaderProgram,
    path: &Path,
    output: &Path,
    (seed, split): (u64, bool),
    view: View,
) -> Result<()> {
    let scene = Scene {
        view,
        seed,
        depth: Depth::Gl,
        nudge: Nudge::Nothing,
        split,
    };
    let source = std::str::from_utf8(&program.code)?;
    writeln!(out, "draw\nprogram \"{}\"", path.display())?;
    writeln!(out, "output \"{}\"", output.display())?;
    let multiview = u8::from(matches!(view, View::Both));
    writeln!(
        out,
        "size {SIZE} {SIZE}\nmultiview {multiview}\ninstances 2"
    )?;
    let (vertices, indices) = mesh();
    write!(out, "indices {}", indices.len())?;
    for index in indices {
        write!(out, " {index}")?;
    }
    writeln!(out)?;
    let declared = source.lines().filter_map(|line| {
        let name = line.trim_end_matches(';').rsplit(' ').next()?;
        let is_input = line.split_whitespace().any(|word| word == "in");
        (is_input && name.starts_with("in_")).then_some(name)
    });
    for name in declared.collect::<BTreeSet<_>>() {
        let semantic = name.trim_start_matches("in_");
        let letters = semantic.trim_end_matches(|c: char| c.is_ascii_digit());
        let index = semantic[letters.len()..].parse().unwrap_or(0);
        let attribute = vertex_attribute(letters, index) as usize;
        write!(out, "attr {name} {}", vertices.len())?;
        for vertex in &vertices {
            for value in vertex[attribute.min(4)] {
                write!(out, " {value}")?;
            }
        }
        writeln!(out)?;
    }
    writeln!(out, "clear {CLEAR} {CLEAR} {CLEAR} {CLEAR}\ndepth lequal 1")?;

    let mut known = BTreeSet::new();
    for buffer in &program.buffers {
        if buffer.name.is_empty() {
            continue;
        }
        if buffer.name != "$Globals" {
            writeln!(
                out,
                "block {} {}",
                buffer.name,
                hex(&contents(buffer, scene)?)
            )?;
            continue;
        }
        for item in &buffer.parameters {
            if !known.insert(&item.name) {
                continue;
            }
            let (prefix, rows) = match item.is_matrix {
                0 => ("", 1),
                _ => ("hlslcc_mtx4x4", 4),
            };
            let name = format!("{prefix}{}", item.name);
            let Some(kind) = uniform_type(source, &name) else {
                continue;
            };
            let elements = item.array_size.max(1);
            write!(
                out,
                "uniform {name} {kind} {} {}",
                item.columns,
                elements * rows
            )?;
            for element in 0..elements {
                for word in values(item, element as usize, scene).as_chunks::<4>().0 {
                    let word = u32::from_le_bytes(*word);
                    write!(out, " {word:08x}")?;
                }
            }
            writeln!(out)?;
        }
    }
    for binding in &program.bindings {
        let name = &binding.name;
        match binding.kind {
            ShaderBindingKind::ConstantBuffer(_) => {}
            ShaderBindingKind::Other { .. } => {
                let data = floats((0..STORAGE_WORDS).map(|i| noise(name, i, seed)));
                writeln!(out, "ssbo {} {}", binding.register, hex(&data))?;
            }
            ShaderBindingKind::Texture { dimension, .. } => {
                let (kind, layers) = match dimension {
                    2 => ("2d", 1),
                    3 => ("3d", TEXELS),
                    4 => ("cube", 6),
                    5 => ("2darray", 2),
                    other => bail!("texture dimension {other}"),
                };
                let texels = TEXELS * TEXELS * layers;
                let value = |i| 0.2 + 0.8 * noise(name, i, seed);
                let shape = format!("{TEXELS} {TEXELS} {layers}");
                let data = floats((0..texels * 4).map(value));
                writeln!(
                    out,
                    "texture {name} {kind} RGBA32F {shape} linear clamp plain {}",
                    hex(&data)
                )?;
                if source.contains(&format!("hlslcc_zcmp{name}")) {
                    let data = floats((0..texels).map(|i| value(4 * i)));
                    writeln!(
                        out,
                        "texture hlslcc_zcmp{name} {kind} DEPTH32F {shape} point clamp compare {}",
                        hex(&data)
                    )?;
                }
            }
        }
    }
    writeln!(out, "end")?;
    Ok(())
}

/// The mesh that `harness/d3d11` draws: position, normal, tangent, colour and
/// texture coordinates.
fn mesh() -> (Vec<[[f32; 4]; 5]>, Vec<u32>) {
    use std::f32::consts::{PI, TAU};
    const N: u32 = 32;
    let mut vertices = Vec::new();
    for y in 0..=N {
        for x in 0..=N {
            let (u, v) = (x as f32 / N as f32, y as f32 / N as f32);
            let (a, b) = (u * TAU, v * PI);
            let r = 1.0 + 0.1 * (5.0 * a).sin() * (3.0 * b).sin();
            let n = [b.sin() * a.cos(), b.cos(), b.sin() * a.sin()];
            vertices.push([
                [n[0] * r, n[1] * r, n[2] * r, 1.0],
                [n[0], n[1], n[2], 0.0],
                [-a.sin(), 0.0, a.cos(), 1.0],
                [0.5 + 0.5 * u, 0.5 + 0.5 * v, 1.0 - 0.5 * u, 1.0],
                [u, v, 0.5, 0.5],
            ]);
        }
    }
    let mut indices = Vec::new();
    for y in 0..N {
        for x in 0..N {
            let i = y * (N + 1) + x;
            let j = i + N + 1;
            indices.extend([i, i + 1, j, j, i + 1, j + 1]);
        }
    }
    (vertices, indices)
}

fn hex(data: &[u8]) -> String {
    let mut out = String::with_capacity(data.len() * 2);
    for byte in data {
        let _ = write!(out, "{byte:02x}");
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn integers_written_as_tiny_floats_are_spelled_out() {
        let code = "x1 = 1.40129846e-45; y = vec2(-2.80259693e-45, 1.5e-5); z.x = 0.0 + 4e-2;";
        let expected = "x1 = uintBitsToFloat(1u); y = vec2(-uintBitsToFloat(2u), 1.5e-5); \
                        z.x = 0.0 + 4e-2;";
        assert_eq!(spell_out_tiny_floats(code), expected);
        let name = "f(u_xlat1.x, x2e-45, 16u, 0x1e-4)";
        assert_eq!(spell_out_tiny_floats(name), name);
    }

    fn score(drawn: usize, edges: usize, different: usize) -> Score {
        Score {
            drawn,
            edges,
            different,
            largest: 1.0,
        }
    }

    #[test]
    fn only_the_original_can_show_that_a_variant_is_unstable() {
        let verdict = |ours: Score, unity: Option<Score>, nudged: Option<Score>| {
            let scores = Scores {
                ours: Ok(ours),
                unity: unity.map(Ok),
                single: None,
                nudged,
            };
            scores.verdict()
        };
        let matching = || score(8000, 5, 20);
        assert_eq!(verdict(matching(), None, None), Verdict::Clear);
        let differs = || score(8000, 5, 995);
        let shaky = || Some(score(8000, 0, 500));
        assert_eq!(verdict(differs(), None, shaky()), Verdict::Unstable);
        assert_eq!(
            verdict(differs(), Some(differs()), shaky()),
            Verdict::Unstable
        );
        // Unity's version shows that it can be done.
        assert_eq!(
            verdict(differs(), Some(matching()), shaky()),
            Verdict::Clear
        );
        let steady = || Some(score(8000, 0, 499));
        assert_eq!(verdict(differs(), None, steady()), Verdict::Clear);
        let nothing = || score(0, 0, 0);
        assert_eq!(verdict(nothing(), None, Some(nothing())), Verdict::Blank);
        // Only ours drew something, and no other settings can excuse that.
        assert_eq!(
            verdict(score(0, 900, 0), None, Some(nothing())),
            Verdict::Clear
        );
    }

    #[test]
    fn a_listed_variant_may_not_get_worse() {
        const LIST: Listed = &[("3976 Custom/Fractal pass 0 ", 1600)];
        let name = "spi 3976 Custom/Fractal pass 0 []";
        assert!(score(8898, 5, 1595).is_listed(name, LIST));
        assert!(!score(8898, 6, 1595).is_listed(name, LIST));
        assert!(!score(8898, 5, 1595).is_listed("4666 Custom/Fractal pass 0 []", LIST));
    }

    #[test]
    fn an_eye_unlike_the_version_for_one_eye_is_never_excused() {
        let verdict = |single: Result<Score, String>| {
            let scores = Scores {
                ours: Ok(score(8000, 5, 995)),
                unity: None,
                single: Some(single),
                nudged: Some(score(8000, 0, 5000)),
            };
            (scores.eye_differs(), scores.verdict())
        };
        assert_eq!(verdict(Ok(score(8000, 5, 20))), (false, Verdict::Unstable));
        assert_eq!(verdict(Ok(score(8000, 5, 995))), (true, Verdict::Clear));
        assert_eq!(verdict(Err("no image".into())), (true, Verdict::Clear));
    }

    #[test]
    fn random_numbers_are_calmed_in_bytecode_and_text() {
        let blob = |factor: f32| {
            let data = [&[7; 4][..], &factor.to_le_bytes(), &[1; 5]].concat();
            let chunk = dxbc::Chunk {
                tag: *b"SHEX",
                data: &data,
            };
            dxbc::build(&[chunk]).unwrap()
        };
        // Unity's prefix need not end at a multiple of four bytes.
        let program = |factor| [&[9; 38][..], &blob(factor)].concat();
        let calmed = |code: &[u8]| calm_code(code).unwrap();
        assert_eq!(calmed(&program(RANDOM)), Some(program(CALM)));
        assert_eq!(calmed(&program(2.0)), None);
        assert_eq!(
            calmed(b"a = (b * 43758.547);\nc = 143758.547;"),
            Some(b"a = (b * 43.75);\nc = 143758.547;".to_vec())
        );
        assert_eq!(calmed(b"a = (b * 4.0);"), None);
    }

    #[test]
    fn stages_are_told_apart() {
        let code = "#ifdef VERTEX\n#version 310 es\n#if A\n#endif\nv\n#endif\n\
                    #ifdef FRAGMENT\nf\n\n#endif\n#ifdef GEOMETRY\ng\n#endif\n";
        assert_eq!(
            stage_texts(code),
            [
                ("vert", "#version 310 es\n#if A\n#endif\nv\n"),
                ("geom", "g\n"),
                ("frag", "f\n\n"),
            ]
        );
    }

    #[test]
    fn a_missing_image_is_explained_by_the_log_of_its_own_draw() {
        let dir = Path::new("/nowhere");
        let draw = |name| format!("draw\noutput \"{}\"\nend\n", dir.join(name).display());
        let draws = Draws([
            ["7-ours.0", "7-ours.1", "8-ours"].map(draw).concat(),
            draw("6-ours"),
        ]);
        let logs = Draws([
            "draw 1 mode=single_eye\ndraw 1: no link\ndraw 3 mode=emulated\ndraw 3: no buffer\n"
                .into(),
            "draw 1 mode=layered_geometry\ndraw 1: no layer\n".into(),
        ]);
        let error =
            |name: &str, kind| gles_image(&dir.join(name), kind, (&draws, &logs)).unwrap_err();
        assert_eq!(error("6-ours", Kind::Eyes), "no layer");
        assert_eq!(error("7-ours", Kind::Mono), "no link");
        assert_eq!(error("8-ours", Kind::Eyes), "no buffer");
        assert_eq!(error("9-ours", Kind::Eyes), "no image");
    }

    #[test]
    fn uniforms_get_values_of_their_declared_type() {
        let source = "uniform \tvec4 _Color;\nuniform \tuint _Rows;\nuniform int _RowsY;\n\
                      uniform highp uvec4 _Masks[3];\nuniform mediump ivec2 _Size;";
        assert_eq!(uniform_type(source, "_Color"), Some("float"));
        assert_eq!(uniform_type(source, "_Rows"), Some("uint"));
        assert_eq!(uniform_type(source, "_RowsY"), Some("int"));
        assert_eq!(uniform_type(source, "_Masks"), Some("uint"));
        assert_eq!(uniform_type(source, "_Size"), Some("int"));
        assert_eq!(uniform_type(source, "_Unused"), None);
    }

    #[test]
    fn each_stage_uses_the_variant_with_most_of_the_keywords() {
        let words = |text: &str| -> BTreeSet<String> {
            text.split_whitespace().map(str::to_owned).collect()
        };
        let stage = |list: &[&'static str]| -> Variants<&'static str> {
            list.iter().map(|text| (words(text), *text)).collect()
        };
        let none = || stage(&[]);
        let vertices = stage(&["", "A", "A UNITY_SINGLE_PASS_STEREO"]);
        let fragments = stage(&["", "A", "A F", "G"]);
        let found = programs_for(
            &[vertices, none(), none(), none(), fragments],
            &words("A F V"),
        );
        assert_eq!(found.unwrap(), [Some("A"), None, None, None, Some("A F")]);
        // Every stage that a pass has is needed.
        let missing = [
            stage(&[""]),
            stage(&["T"]),
            stage(&["T"]),
            none(),
            stage(&[""]),
        ];
        let error = programs_for(&missing, &words("A")).unwrap_err();
        assert!(error.to_string().contains("progHull"), "{error}");
        let missing = [stage(&[""]), none(), none(), stage(&["G"]), stage(&[""])];
        let error = programs_for(&missing, &words("A")).unwrap_err();
        assert!(error.to_string().contains("progGeometry"), "{error}");
        let error = programs_for(&[none(), none(), none(), none(), stage(&[""])], &words("A"));
        assert!(error.is_err(), "no vertex stage");
    }

    #[test]
    fn pairs_agree_on_the_keywords_that_both_stages_have() {
        let sets = |list: &[&str]| -> BTreeSet<BTreeSet<String>> {
            let words = |text: &&str| text.split_whitespace().map(str::to_owned).collect();
            list.iter().map(words).collect()
        };
        // `V` only matters to the vertex stage, and `F` to the fragment stage.
        let vertices = sets(&["", "A", "A V", "A STEREO_INSTANCING_ON"]);
        let fragments = sets(&["", "A", "A F", "A UNITY_SINGLE_PASS_STEREO"]);
        assert_eq!(
            combinations(&vertices, &fragments),
            sets(&["", "A", "A F", "A V", "A F V"])
        );
    }
}
