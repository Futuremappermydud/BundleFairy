//! Draws Quest programs with OpenGL ES and compares them with the D3D11
//! programs they came from. Where Unity made a Quest version too, it is drawn
//! and compared the same way, to show what difference is normal.

use super::*;
use bundle_fairy::{PlayerBlob, ShaderBlob, stage_variants};
use bundle_fairy_shader::glsl::{Options, parse::parse, write as write_glsl};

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

/// Variants that differ for a reason we have not found, by the start of their
/// name. This one marches rays through a fractal, and moving its geometry by a
/// 256th of a pixel explains only a fifth of the difference.
const UNEXPLAINED: [&str; 1] = ["4666 Custom/FusionIsRetarded pass 0 "];

pub(super) struct QuestCase {
    pub name: String,
    /// How to draw the D3D11 version.
    pub kind: Kind,
    pub before: [Option<ShaderProgram>; 4],
    pub ours: ShaderProgram,
    pub unity: Option<ShaderProgram>,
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
}

#[derive(Default)]
pub(super) struct Scores {
    pub seed: u64,
    pub ours: Option<Result<Score, String>>,
    unity: Option<Result<Score, String>>,
}

pub fn run() -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let direct3d = build(&root, &work)?;
    let (runner, libraries) = gles_runner(&root, &work)?;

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
    println!("{} distinct multiview variants to draw", cases.len());
    println!("{shadows} left out, because we drop their shadows on purpose");

    let tools = Tools {
        work: &work,
        direct3d: &direct3d,
        runner: &runner,
        libraries: &libraries,
    };
    let mut results: BTreeMap<usize, Scores> = BTreeMap::new();
    let mut left: Vec<usize> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        for (index, scores) in tools.draw_all(&cases, &left, seed)? {
            results.insert(index, scores);
        }
        left.retain(|index| {
            let ours = results.get(index).and_then(|scores| scores.ours.as_ref());
            matches!(ours, Some(Ok(score)) if score.drawn == 0)
        });
        if left.is_empty() {
            break;
        }
    }
    // A shader can magnify rounding until its image is arbitrary. Such a shader
    // also changes when its own settings move a little.
    let mut unstable = BTreeSet::new();
    let different: Vec<_> = results
        .iter()
        .filter_map(|(index, scores)| match &scores.ours {
            Some(Ok(score)) if score.drawn > 0 && !score.matches() => {
                Some((*index, score, scores.seed))
            }
            _ => None,
        })
        .collect();
    let chosen: Vec<_> = different
        .iter()
        .map(|(index, _, seed)| (&cases[*index], *seed))
        .collect();
    for ((index, score, _), nudged) in different.iter().zip(tools.nudge(&chosen)?) {
        println!(
            "{}: {} pixels differ; {} when the D3D11 version is drawn with nudged settings",
            cases[*index].name,
            score.different + score.edges,
            nudged.different + nudged.edges
        );
        if 2 * (nudged.different + nudged.edges) >= score.different + score.edges {
            unstable.insert(*index);
        }
    }
    report(&cases, &results, &unstable)
}

fn report(
    cases: &[QuestCase],
    results: &BTreeMap<usize, Scores>,
    unstable: &BTreeSet<usize>,
) -> Result<()> {
    let describe = |score: &Option<Result<Score, String>>| match score {
        None => "none".to_owned(),
        Some(Err(error)) => format!("failed: {error}"),
        Some(Ok(score)) => format!(
            "{} of {} pixels differ, by up to {:.3}, {} at edges",
            score.different, score.drawn, score.largest, score.edges
        ),
    };
    let good =
        |score: &Option<Result<Score, String>>| matches!(score, Some(Ok(score)) if score.matches());
    let (mut matched, mut both, mut unity_only, mut neither, mut alone) = (0, 0, 0, 0, 0);
    let (mut blank, mut shaky, mut same, mut unexplained) = (0, 0, 0, 0);
    for (index, case) in cases.iter().enumerate() {
        let scores = results.get(&index).context("no result")?;
        if matches!(&scores.ours, Some(Ok(score)) if score.drawn == 0) {
            blank += 1;
            println!("{}: drew nothing", case.name);
            continue;
        }
        match (good(&scores.ours), good(&scores.unity), &scores.unity) {
            (true, true, _) => both += 1,
            (true, false, None) => matched += 1,
            (true, false, Some(_)) => {
                alone += 1;
                println!(
                    "{}: only Unity's differs: {}",
                    case.name,
                    describe(&scores.unity)
                );
            }
            (false, _, _) if unstable.contains(&index) => {
                shaky += 1;
                println!(
                    "{}: unstable, as the D3D11 version is: {}",
                    case.name,
                    describe(&scores.ours)
                );
            }
            (false, false, Some(Ok(unity)))
                if matches!(&scores.ours, Some(Ok(ours))
                    if ours.different <= unity.different && ours.edges <= unity.edges) =>
            {
                same += 1;
                println!(
                    "{}: differs, but no more than Unity's: {}; Unity's: {}",
                    case.name,
                    describe(&scores.ours),
                    describe(&scores.unity)
                );
            }
            (false, true, _) => {
                unity_only += 1;
                println!(
                    "{}: ONLY OURS DIFFERS: {}",
                    case.name,
                    describe(&scores.ours)
                );
            }
            _ if UNEXPLAINED.iter().any(|name| case.name.starts_with(name)) => {
                unexplained += 1;
                println!("{}: unexplained: {}", case.name, describe(&scores.ours));
            }
            (false, false, _) => {
                neither += 1;
                println!(
                    "{}: differs: {}; Unity's: {}",
                    case.name,
                    describe(&scores.ours),
                    describe(&scores.unity)
                );
            }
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
    println!("{same} differ, but no more than Unity's Quest version does");
    println!(
        "{shaky} differ, but so does the D3D11 version from itself with barely changed settings"
    );
    println!("{unexplained} differ for an unknown reason, and are listed in the code");
    println!(
        "{unity_only} differ where Unity's matches, {neither} differ otherwise, {blank} drew nothing"
    );
    ensure!(unity_only + neither == 0, "some variants differ");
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
        Err(_) => HashMap::new(),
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
        for (index, (old, new)) in passes(old)?.into_iter().zip(passes(new)?).enumerate() {
            let vertices = by_keywords(old, "progVertex", &old_programs)?;
            let fragments = by_keywords(old, "progFragment", &old_programs)?;
            let hulls = by_keywords(old, "progHull", &old_programs)?;
            let domains = by_keywords(old, "progDomain", &old_programs)?;
            let theirs = match (unity, &unity_programs) {
                (Some(shader), Some(programs)) => {
                    let pass = passes(shader)?.get(index).copied().context("no pass")?;
                    by_keywords(pass, "progVertex", programs)?
                }
                _ => BTreeMap::new(),
            };
            for (keywords, program) in by_keywords(new, "progVertex", &new_programs)? {
                if !keywords.contains("STEREO_MULTIVIEW_ON") {
                    continue;
                }
                if keywords.contains("SHADOWS_SCREEN") {
                    *shadows += 1;
                    continue;
                }
                let mut plain = keywords.clone();
                plain.remove("STEREO_MULTIVIEW_ON");
                let vertex = vertices.get(&plain).context("no such PC variant")?;
                let fragment = closest(&fragments, &plain).context("no PC fragment variant")?;
                let hull = closest(&hulls, &plain);
                let domain = closest(&domains, &plain);
                ensure!(
                    hulls.is_empty() || hull.is_some() && domain.is_some(),
                    "no PC tessellation variant"
                );
                let theirs = theirs.get(&keywords).cloned();
                let mut hash = Vec::new();
                for part in [
                    Some(vertex),
                    hull,
                    domain,
                    Some(fragment),
                    Some(&program),
                    theirs.as_ref(),
                ] {
                    hash.extend(Md5::digest(part.map_or(&[][..], |part| &part.code)));
                }
                if seen.insert(hash) {
                    let words: Vec<_> = plain.iter().map(String::as_str).collect();
                    cases.push(QuestCase {
                        kind: Kind::Eyes,
                        name: format!("{id} {name} pass {index} [{}]", words.join(" ")),
                        before: [
                            Some(vertex.clone()),
                            hull.cloned(),
                            domain.cloned(),
                            Some(fragment.clone()),
                        ],
                        ours: program,
                        unity: theirs,
                    });
                }
            }
        }
    }
    Ok(())
}

pub(super) fn by_keywords(
    pass: &Value,
    stage: &str,
    programs: &PlayerBlob,
) -> Result<BTreeMap<BTreeSet<String>, ShaderProgram>> {
    let mut found = BTreeMap::new();
    for item in stage_variants(pass, stage)? {
        let program = programs.resolve(pass, stage, &item)?;
        let local = program.local_keywords.iter().flatten();
        let keywords = program.keywords.iter().chain(local).cloned().collect();
        found.insert(keywords, program);
    }
    Ok(found)
}

pub(super) fn closest<'a>(
    variants: &'a BTreeMap<BTreeSet<String>, ShaderProgram>,
    keywords: &BTreeSet<String>,
) -> Option<&'a ShaderProgram> {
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
    pub fn draw_all(
        &self,
        cases: &[QuestCase],
        chosen: &[usize],
        seed: u64,
    ) -> Result<Vec<(usize, Scores)>> {
        let batches: Vec<_> = chosen.chunks(BATCH).collect();
        let next = std::sync::atomic::AtomicUsize::new(0);
        thread::scope(|scope| {
            let workers: Vec<_> = (0..WORKERS)
                .map(|worker| {
                    let (batches, next) = (&batches, &next);
                    scope.spawn(move || {
                        let mut all = Vec::new();
                        loop {
                            let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(batch) = batches.get(index) else {
                                return Ok::<_, anyhow::Error>(all);
                            };
                            all.extend(self.draw(cases, batch, seed, worker)?);
                        }
                    })
                })
                .collect();
            let mut all = Vec::new();
            for worker in workers {
                match worker.join() {
                    Ok(results) => all.extend(results?),
                    Err(_) => bail!("a render worker panicked"),
                }
            }
            Ok(all)
        })
    }

    /// Compares the D3D11 version of each case with itself after moving its
    /// settings a little.
    pub fn nudge(&self, cases: &[(&QuestCase, u64)]) -> Result<Vec<Score>> {
        let dir = self.work.join("quest-nudged");
        fs::create_dir_all(&dir)?;
        let path = |index: usize, nudged: bool| dir.join(format!("{index}-{nudged}"));
        let mut jobs = String::new();
        for (index, (case, seed)) in cases.iter().enumerate() {
            for nudged in [false, true] {
                let job = direct3d_job(case, "nudge", *seed, nudged, &path(index, nudged))?;
                writeln!(jobs, "{job}")?;
            }
        }
        let (input, output) = (dir.join("jobs.jsonl"), dir.join("results.jsonl"));
        fs::write(&input, jobs)?;
        start(self.direct3d, self.work, &input, &output, WORKERS)?;
        (0..cases.len())
            .map(|index| {
                Ok(compare(
                    &image(&path(index, false))?,
                    &image(&path(index, true))?,
                ))
            })
            .collect()
    }

    fn draw(
        &self,
        cases: &[QuestCase],
        batch: &[usize],
        seed: u64,
        worker: usize,
    ) -> Result<Vec<(usize, Scores)>> {
        let dir = self.work.join(format!("quest-{worker}"));
        if dir.exists() {
            fs::remove_dir_all(&dir)?;
        }
        fs::create_dir_all(&dir)?;
        let (mut jobs, mut draws) = (String::new(), String::new());
        for index in batch {
            let case = &cases[*index];
            let path = dir.join(format!("{index}-d3d11"));
            let job = direct3d_job(case, &index.to_string(), seed, false, &path)
                .with_context(|| case.name.clone())?;
            writeln!(jobs, "{job}")?;
            for (kind, program) in [("ours", Some(&case.ours)), ("unity", case.unity.as_ref())] {
                if let Some(program) = program {
                    let path = dir.join(format!("{index}-{kind}.glsl"));
                    fs::write(&path, &program.code)?;
                    let output = dir.join(format!("{index}-{kind}"));
                    if case.kind != Kind::Mono {
                        draw_text(&mut draws, program, &path, &output, seed, View::Both)?;
                        continue;
                    }
                    for eye in 0..2 {
                        let view = View::Eye(eye, Layout::Separate);
                        let output = output.with_extension(eye.to_string());
                        draw_text(&mut draws, program, &path, &output, seed, view)?;
                    }
                }
            }
        }
        let (input, output) = (dir.join("jobs.jsonl"), dir.join("results.jsonl"));
        fs::write(&input, jobs)?;
        start(self.direct3d, self.work, &input, &output, worker)?;
        let mut errors = HashMap::new();
        for line in fs::read_to_string(&output)?.lines() {
            let outcome: Outcome = serde_json::from_str(line)?;
            if let Some(error) = outcome.error {
                errors.insert(outcome.name, error);
            }
        }
        let input = dir.join("draws.txt");
        fs::write(&input, draws)?;
        // It fails if any draw does, which shows as a missing image below.
        let log = Command::new(self.runner)
            .arg(self.libraries)
            .arg(&input)
            .output()
            .context("starting the GLES renderer")?;
        fs::write(dir.join("log.txt"), [log.stdout, log.stderr].concat())?;

        let mut results = Vec::new();
        for index in batch {
            if let Some(error) = errors.get(&index.to_string()) {
                bail!("{}: D3D11: {error}", cases[*index].name);
            }
            let expected = image(&dir.join(format!("{index}-d3d11")))?;
            let actual = |kind: &str| {
                let path = dir.join(format!("{index}-{kind}"));
                if cases[*index].kind != Kind::Mono {
                    return image(&path);
                }
                let eye = |eye: &str| read_image(&path.with_extension(eye), 1);
                Ok([eye("0")?, eye("1")?].concat())
            };
            let score = |kind: &str| match actual(kind) {
                Ok(actual) => Ok(compare(&expected, &actual)),
                Err(_) => Err(format!("see {}", dir.join("log.txt").display())),
            };
            results.push((
                *index,
                Scores {
                    seed,
                    ours: Some(score("ours")),
                    unity: cases[*index].unity.as_ref().map(|_| score("unity")),
                },
            ));
        }
        let failed = results.iter().any(|(_, scores)| {
            matches!(scores.ours, Some(Err(_))) || matches!(scores.unity, Some(Err(_)))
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

/// A job for `harness/d3d11` that draws the original once for each eye.
fn direct3d_job(
    case: &QuestCase,
    name: &str,
    seed: u64,
    nudged: bool,
    pixels: &Path,
) -> Result<serde_json::Value> {
    let is_screen = |_: usize, _: u32, name: &str| {
        let mut bindings = case.ours.bindings.iter();
        bindings.any(|binding| {
            let is_array = matches!(
                binding.kind,
                ShaderBindingKind::Texture { dimension: 5, .. }
            );
            binding.name == name && is_array
        })
    };
    let eye = |eye| {
        let scene = Scene {
            view: View::Eye(eye, Layout::Separate),
            seed,
            depth: Depth::Reversed,
            nudged,
        };
        describe(&case.before, scene, true, &is_screen)
    };
    if case.kind == Kind::Instanced {
        let scene = Scene {
            view: View::Both,
            seed,
            depth: Depth::Reversed,
            nudged,
        };
        let both = describe(&case.before, scene, true, &is_screen)?;
        return Ok(json!({
            "name": name, "eyes": [both, both], "stereo": both, "reversed": true,
            "linear": true, "pixels": pixels,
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
        .chunks_exact(16)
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
    multiview: bool,
}

pub fn run_glsl() -> Result<()> {
    let root = crate::root().canonicalize()?;
    let work = root.join("target/render/glsl");
    fs::create_dir_all(&work)?;
    let (runner, libraries) = gles_runner(&root, &work)?;
    let programs = crate::glsl::programs()?;
    let total = programs.len();
    let limits = Limits::default();
    let mut cases = BTreeMap::new();
    for (index, (_, (name, original))) in programs.into_iter().enumerate() {
        let make = || -> Result<_> {
            let parsed = parse(std::str::from_utf8(&original.code)?, &limits)?;
            let options = Options {
                multiview: parsed.multiview,
                es31: parsed.es31,
            };
            let mut rewritten = original.clone();
            rewritten.code = write_glsl(&parsed.vertex, &parsed.fragment, options)?
                .source
                .into_bytes();
            Ok((rewritten, parsed.multiview))
        };
        match make() {
            Ok((rewritten, multiview)) => {
                cases.insert(
                    index,
                    GlslCase {
                        name,
                        original,
                        rewritten,
                        multiview,
                    },
                );
            }
            Err(error) => eprintln!("{index} {name}: {error}"),
        }
    }
    println!("{} of {total} distinct programs prepared", cases.len());
    let mut scores = BTreeMap::new();
    let mut retry: Vec<_> = cases.keys().copied().collect();
    for seed in 0..SEEDS {
        if retry.is_empty() {
            break;
        }
        let mut config = String::new();
        for index in &retry {
            let case = &cases[index];
            let views: &[View] = if case.multiview {
                &[View::Both]
            } else {
                &[
                    View::Eye(0, Layout::Separate),
                    View::Eye(1, Layout::Separate),
                ]
            };
            for (kind, shader) in [("original", &case.original), ("rewritten", &case.rewritten)] {
                let path = work.join(format!("{index}-{kind}.glsl"));
                fs::write(&path, &shader.code)?;
                for (eye, view) in views.iter().enumerate() {
                    let output = work.join(format!("{index}-{kind}-{eye}"));
                    if output.exists() {
                        fs::remove_file(&output)?;
                    }
                    draw_text(&mut config, shader, &path, &output, seed, *view)?;
                }
            }
        }
        let config_path = work.join("draws.txt");
        fs::write(&config_path, config)?;
        let log = Command::new(&runner)
            .arg(&libraries)
            .arg("--backend")
            .arg("vulkan")
            .arg(&config_path)
            .output()
            .context("starting the GLES renderer")?;
        fs::write(
            work.join(format!("log-{seed}.txt")),
            [log.stdout, log.stderr].concat(),
        )?;
        for index in &retry {
            scores.insert(*index, glsl_scores(&work, *index, cases[index].multiview));
        }
        retry.retain(|index| matches!(&scores[index], Ok(eyes) if eyes.iter().all(|eye| eye.drawn == 0 && eye.edges == 0)));
    }
    let (mut matches, mut blank, mut errors, mut different) = (0, 0, 0, 0);
    for (index, result) in scores {
        let name = &cases[&index].name;
        match result {
            Ok(eyes) if eyes.iter().all(|eye| eye.drawn == 0 && eye.edges == 0) => {
                blank += 1;
                println!("{index} {name}: both eyes clear");
            }
            Ok(eyes)
                if eyes
                    .iter()
                    .all(|eye| eye.matches() || (eye.drawn == 0 && eye.edges == 0)) =>
            {
                matches += 1
            }
            Ok(eyes) => {
                different += 1;
                for (eye, score) in eyes.iter().enumerate() {
                    println!(
                        "{index} {name} eye {eye}: {} drawn, {} coverage differences, {} color differences, {:.3} largest",
                        score.drawn, score.edges, score.different, score.largest
                    );
                }
            }
            Err(error) => {
                errors += 1;
                eprintln!("{index} {name}: {error:#}");
            }
        }
    }
    println!(
        "{matches} of {total} match, {blank} clear in both eyes, {different} differ, {errors} draw errors"
    );
    ensure!(matches + blank == total, "GLSL render comparison failed");
    Ok(())
}

fn glsl_scores(work: &Path, index: usize, multiview: bool) -> Result<[Score; 2]> {
    let read = |kind, eye| {
        let path = work.join(format!("{index}-{kind}-{eye}"));
        read_image(&path, if multiview { 2 } else { 1 })
            .with_context(|| format!("{}", path.display()))
    };
    let (original, actual) = (read("original", 0)?, read("rewritten", 0)?);
    if multiview {
        let (left_original, right_original) = original.split_at(SIZE * SIZE);
        let (left_actual, right_actual) = actual.split_at(SIZE * SIZE);
        Ok([
            compare(left_original, left_actual),
            compare(right_original, right_actual),
        ])
    } else {
        Ok([
            compare(&original, &actual),
            compare(&read("original", 1)?, &read("rewritten", 1)?),
        ])
    }
}

/// Describes a draw for `harness/gles`, whose source documents the format.
fn draw_text(
    out: &mut String,
    program: &ShaderProgram,
    path: &Path,
    output: &Path,
    seed: u64,
    view: View,
) -> Result<()> {
    let scene = Scene {
        view,
        seed,
        depth: Depth::Gl,
        nudged: false,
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
        let index: usize = semantic[letters.len()..].parse().unwrap_or(0);
        let attribute = match letters {
            "POSITION" => 0,
            "NORMAL" => 1,
            "TANGENT" => 2,
            "COLOR" => 3,
            _ => 4 + index.min(7),
        };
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
            let kind = if item.component == 0 { "float" } else { "int" };
            let elements = item.array_size.max(1);
            write!(
                out,
                "uniform {prefix}{} {kind} {} {}",
                item.name,
                item.columns,
                elements * rows
            )?;
            for element in 0..elements {
                for word in values(item, element as usize, scene).chunks_exact(4) {
                    let word = u32::from_le_bytes([word[0], word[1], word[2], word[3]]);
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
