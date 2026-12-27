//! Draws every translated shader variant with D3D11 and compares both eyes with
//! the original. See `harness/README.md`.

// A failed index here is a bug in a test tool, not a way to crash a host.
#![allow(clippy::indexing_slicing)]

mod emit;
mod pc;
mod quest;
mod single_pass;
mod urp;

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    env,
    fmt::Write as _,
    fs,
    path::{Path, PathBuf},
    process::{Child, Command, ExitStatus},
    sync::atomic::{AtomicUsize, Ordering},
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Limits, d3d11_variants};
use bundle_fairy_shader::{
    dxbc::{self, Chunk, Signature, SignatureSemantic},
    sm5::{
        Component, ComponentMask, Components, Declaration, Dimension, Index, InputPrimitive,
        Instruction, MinPrecision, Opcode, Operand, OperandKind, Operation, Program, RegisterFile,
        SamplerMode,
    },
};
use bundle_fairy_unity::{
    Bundle, ConstantBufferInfo, SerializedFile, ShaderBindingKind, ShaderParameter, ShaderProgram,
    ShaderPrograms, Value,
};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::json;

use crate::{corpus::Asset, quest::TARGET as QUEST};

pub use emit::run as run_emit;
pub use pc::{run as run_pc, run_original as run_pc_original};
pub use quest::run as run_quest;
pub use quest::run_glsl;
pub use single_pass::run as run_single_pass;
pub use urp::run as run_urp;

const WORKERS: usize = 4;
/// A shader can discard everything for some inputs, so blank images are tried
/// again with other values.
const SEEDS: u64 = 12;
/// Width and height of test textures.
const TEXELS: u32 = 8;
pub(crate) const STAGES: [&str; 5] = [
    "progVertex",
    "progHull",
    "progDomain",
    "progGeometry",
    "progFragment",
];
/// The places of two of [`STAGES`].
const GEOMETRY: usize = 3;
const PIXEL: usize = 4;
const SP: &str = "UNITY_SINGLE_PASS_STEREO";
const SPI: &str = "STEREO_INSTANCING_ON";

/// The program of each of [`STAGES`], where a pass has one.
type Stages = [Option<ShaderProgram>; 5];

/// One variant of one pass, before and after.
struct Case {
    name: String,
    mono: bool,
    before: Stages,
    after: Stages,
    /// What Unity made in place of `after`, if the corpus has that.
    unity: Option<Stages>,
}

impl Case {
    /// The same variant with Unity's version in place of ours.
    fn by_unity(&self) -> Option<Self> {
        Some(Self {
            name: self.name.clone(),
            mono: self.mono,
            before: self.before.clone(),
            after: self.unity.clone()?,
            unity: None,
        })
    }
}

/// Unity's own version of a bundle for the other stereo mode.
struct Twin {
    /// The programs of every pass, by shader.
    shaders: HashMap<String, Vec<[Vec<ShaderProgram>; 5]>>,
}

impl Twin {
    /// The twin of a bundle that `corpus convert` saved, if it has one.
    fn read(bundle: &Path) -> Result<Option<Self>> {
        let id = asset_id(bundle)?;
        let Some(twin) = crate::corpus::twins()?.get(&id).copied() else {
            return Ok(None);
        };
        let limits = Limits::default();
        let mut found = HashMap::new();
        let name = bundle.file_name().unwrap_or_default().to_string_lossy();
        let path = bundle.with_file_name(name.replacen(&id.to_string(), &twin.to_string(), 1));
        for shader in shaders(&fs::read(path)?)?.values() {
            let name = shader.field("m_ParsedForm")?.field("m_Name")?;
            let name = name.as_str().context("no shader name")?;
            found.insert(name.to_owned(), d3d11_variants(shader, &limits)?);
        }
        Ok(Some(Self { shaders: found }))
    }

    /// Unity's version of `stages`, a variant of one pass. `None` unless all of
    /// it is there.
    fn find(&self, shader: &str, pass: usize, stages: &Stages) -> Option<Stages> {
        let mut found = Stages::default();
        for (slot, programs) in self.shaders.get(shader)?.get(pass)?.iter().enumerate() {
            if let Some(stage) = &stages[slot] {
                let words = all_keywords(stage);
                let mut programs = programs.iter();
                let twin = programs.find(|program| are_twins(&words, &all_keywords(program)))?;
                found[slot] = Some(twin.clone());
            }
        }
        Some(found)
    }
}

fn all_keywords(program: &ShaderProgram) -> BTreeSet<String> {
    let local = program.local_keywords.iter().flatten();
    program.keywords.iter().chain(local).cloned().collect()
}

/// Whether two variants only differ in how they draw both eyes, by all their
/// keywords.
fn are_twins(one: &BTreeSet<String>, other: &BTreeSet<String>) -> bool {
    let different: BTreeSet<_> = one
        .symmetric_difference(other)
        .map(String::as_str)
        .collect();
    different == BTreeSet::from([SP, SPI])
}

/// The conversion to test.
#[derive(Clone, Copy)]
enum Comparison {
    ToInstanced,
    FromInstanced,
    SinglePassRoundTrip,
}

impl Comparison {
    /// Whether the original draws both eyes at once, and whether ours does.
    fn at_once(self) -> (bool, bool) {
        match self {
            Self::ToInstanced => (false, true),
            Self::FromInstanced => (true, false),
            Self::SinglePassRoundTrip => (false, false),
        }
    }
}

/// Which two versions to draw and compare.
#[derive(Clone, Copy)]
enum Pair {
    /// The original and ours.
    Ours,
    /// The original and itself after [`Nudge::Settings`].
    Nudged,
    /// Unity's own version for the stereo mode of ours, and ours.
    Unity,
}

#[derive(Deserialize)]
struct Outcome {
    name: String,
    error: Option<String>,
    covered: [u32; 2],
    different: [u32; 2],
    largest: [f32; 2],
    between_eyes: u32,
    /// How many draws were lost at first, and came out when drawn again.
    #[serde(default)]
    redrawn: u32,
}

/// `packed` draws the originals as single-pass stereo does, with both eyes'
/// screen textures side by side. Shaders that use screen positions for anything
/// else then differ, because instanced stereo does not squeeze them. Only
/// variants whose name contains `only` are drawn.
pub fn run(packed: bool, only: &str) -> Result<()> {
    let layout = if packed {
        Layout::Packed
    } else {
        Layout::Separate
    };
    let root = crate::root().canonicalize()?;
    let converted = root.join("target/convert");
    let work = root.join("target/render");
    fs::create_dir_all(&work)?;
    let program = build(&root, &work)?;

    if only.is_empty() {
        let wanted = crate::corpus::ids(Asset::has_pc_bundle)?;
        ensure_complete(&converted.join("original"), ".bundle", "convert", &wanted)?;
    }
    let mut cases = Vec::new();
    let mut seen = HashSet::new();
    for (before, after) in converted_pairs(&converted, "converted")? {
        let twin = Twin::read(&before)?;
        collect(&before, &after, twin.as_ref(), &mut seen, &mut cases)
            .with_context(|| before.display().to_string())?;
    }
    cases.retain(|case| case.name.contains(only));
    ensure!(!cases.is_empty(), "no variant's name contains {only:?}");
    render_cases(&program, &work, &cases, layout, Comparison::ToInstanced)
}

/// The asset that a corpus command saved a file for.
fn asset_id(path: &Path) -> Result<u32> {
    let name = path.file_name().unwrap_or_default().to_string_lossy();
    let id = name.split('-').next().unwrap_or_default();
    id.parse().with_context(|| format!("no asset id in {name}"))
}

/// Fails if a corpus command has not saved a file with this ending for each of
/// some assets. Such a command empties its folder first, even if it is then only
/// run on a few.
fn ensure_complete(dir: &Path, ending: &str, command: &str, wanted: &[u32]) -> Result<()> {
    let command = format!("`cargo xtask corpus {command}`");
    let mut saved = BTreeSet::new();
    for entry in fs::read_dir(dir).with_context(|| format!("run {command} first"))? {
        let path = entry?.path();
        if path.to_string_lossy().ends_with(ending) {
            saved.insert(asset_id(&path)?);
        }
    }
    let missing: Vec<_> = wanted.iter().filter(|id| !saved.contains(id)).collect();
    ensure!(
        missing.is_empty(),
        "{} assets are missing, such as {}; run {command} on the whole corpus, or add `only NAME`",
        missing.len(),
        missing[0]
    );
    Ok(())
}

/// The bundles that `corpus convert` saved before and after a conversion. It
/// fails if one is missing for a reason that the manifest does not give.
fn converted_pairs(dir: &Path, kind: &str) -> Result<Vec<(PathBuf, PathBuf)>> {
    // Single-pass bundles are made from the instanced ones.
    let targets: &[&str] = match kind {
        "converted" => &["pc-birp-spi"],
        "single-pass" => &["pc-birp-spi", "pc-birp-sp"],
        other => bail!("no such folder: {other}"),
    };
    let assets = crate::corpus::assets()?;
    let mut paths: Vec<_> = fs::read_dir(dir.join("original"))
        .context("run `cargo xtask corpus convert` first")?
        .map(|entry| Ok(entry?.path()))
        .collect::<Result<_>>()?;
    paths.sort();
    let mut pairs = Vec::new();
    let mut refused = 0;
    for before in paths {
        let after = dir
            .join(kind)
            .join(before.file_name().context("no file name")?);
        if after.exists() {
            pairs.push((before, after));
            continue;
        }
        let id = asset_id(&before)?;
        let asset = assets.iter().find(|asset| asset.id == id);
        ensure!(
            asset.is_some_and(|asset| targets.iter().any(|target| asset.refuses(target))),
            "{id} is not in {kind}; did `cargo xtask corpus convert` fail?"
        );
        refused += 1;
    }
    let all = assets.iter().filter(|asset| asset.has_pc_bundle()).count();
    println!(
        "{} of the {all} PC bundles, and {refused} left out because they cannot be converted",
        pairs.len()
    );
    Ok(pairs)
}

fn render_cases(
    program: &Path,
    work: &Path,
    cases: &[Case],
    layout: Layout,
    comparison: Comparison,
) -> Result<()> {
    println!("{} distinct variants to draw", cases.len());
    let mut results: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut nudges: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut unitys: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut apart: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut unitys_apart: BTreeMap<usize, Outcome> = BTreeMap::new();
    let mut left: Vec<usize> = (0..cases.len()).collect();
    for seed in 0..SEEDS {
        let look = (seed, layout, Depth::Forward, comparison);
        let drawn = draw(program, work, cases, &left, look, Pair::Ours)?;
        let different = drawn.iter().filter(|(_, item)| item.different != [0, 0]);
        let mut different: Vec<_> = different.map(|(index, _)| *index).collect();
        nudges.extend(draw(program, work, cases, &different, look, Pair::Nudged)?);
        let with_unity = |chosen: &[usize]| -> Vec<usize> {
            let has_unity = |index: &usize| cases[*index].unity.is_some();
            chosen.iter().copied().filter(has_unity).collect()
        };
        let chosen = with_unity(&different);
        unitys.extend(draw(program, work, cases, &chosen, look, Pair::Unity)?);
        different.retain(|index| {
            let nudged = nudges.get(index);
            let result = drawn.iter().find(|(found, _)| found == index);
            result.zip(nudged).is_some_and(|((_, result), nudged)| {
                excuse(result, nudged, unitys.get(index)).is_none()
            })
        });
        let look = (seed, Layout::Separate, Depth::Forward, comparison);
        apart.extend(draw(program, work, cases, &different, look, Pair::Ours)?);
        let chosen = with_unity(&different);
        unitys_apart.extend(draw(program, work, cases, &chosen, look, Pair::Unity)?);
        results.extend(drawn);
        left.retain(|index| results.get(index).is_some_and(is_blank));
        if left.is_empty() {
            break;
        }
    }
    summarize(cases, &results, &nudges, &unitys, (&apart, &unitys_apart))
}

/// Why a variant may differ from the original in a few pixels.
#[derive(Debug, PartialEq)]
enum Excuse {
    /// So does the original from itself, with barely changed settings.
    Rounding,
    /// Unity made a version for the same stereo mode, and it looks like ours.
    SameAsUnity,
    /// It reads past its eye's half of a texture that both eyes share.
    OtherHalf,
    /// It is in [`LISTED`].
    Listed,
}

/// Shaders whose SPI and SP versions by Unity differ in more pixels than usual,
/// with the most that may differ in both eyes and the reason. Ours has to equal
/// the one that Unity made for the same stereo mode in every pixel.
const LISTED: [(&str, u32, &str); 3] = [
    (
        "Chaim/fogSphere",
        532,
        "Unity's SPI version reads the left eye's depth for both",
    ),
    (
        "Poiyomi Pro/51e32f5bc32f0674695fbdabb5ba768f",
        19,
        "cause unknown",
    ),
    (
        "Poiyomi Pro/d05b1f37460b88541bd68e7641de2905",
        16,
        "cause unknown",
    ),
];

/// Shaders whose originals crash Apple's Metal compiler, and in how many variants
/// at most. Ours of the same variants do not.
const UNCOMPILED: [(&str, usize); 1] = [("Hidden/lilToonFurTwoPass", 18)];

/// Whether nothing was compared for a reason that [`UNCOMPILED`] has. `found`
/// counts the variants of each shader there.
fn is_uncompiled(name: &str, error: &str, found: &mut [usize; UNCOMPILED.len()]) -> bool {
    let is_listed = |(shader, _): &(&str, usize)| name.contains(&format!(" {shader} pass "));
    let Some(place) = UNCOMPILED.iter().position(is_listed) else {
        return false;
    };
    if error != ORIGINAL_NOT_COMPILED {
        return false;
    }
    found[place] += 1;
    found[place] <= UNCOMPILED[place].1
}

/// `nudged` compares the original with itself, and `unity` ours with Unity's.
fn excuse(result: &Outcome, nudged: &Outcome, unity: Option<&Outcome>) -> Option<Excuse> {
    let sum = |pixels: [u32; 2]| pixels[0] + pixels[1];
    if sum(result.different) > sum(result.covered) / 1000 {
        return None;
    }
    if nudged.error.is_none() && sum(result.different) <= 2 * sum(nudged.different) {
        return Some(Excuse::Rounding);
    }
    unity.is_some_and(is_same).then_some(Excuse::SameAsUnity)
}

/// Whether both versions look the same in every pixel, and not empty.
fn is_same(result: &Outcome) -> bool {
    result.error.is_none() && result.different == [0, 0] && !result.covered.contains(&0)
}

/// For what [`excuse`] does not explain. `unity` compares ours with Unity's, and
/// `apart` holds both comparisons again, with a screen texture for each eye.
fn excuse_apart(
    name: &str,
    result: &Outcome,
    unity: Option<&Outcome>,
    (ours, unity_apart): (&Outcome, Option<&Outcome>),
) -> Option<Excuse> {
    let sum = |pixels: [u32; 2]| pixels[0] + pixels[1];
    // Only the edges can reach the other half. Reading that alone would also
    // look right with separate textures, but it changes nearly every pixel.
    if is_same(ours) && sum(result.different) <= sum(result.covered) / 20 {
        return Some(Excuse::OtherHalf);
    }
    let is_listed = LISTED
        .iter()
        .any(|(shader, most, _)| name.contains(shader) && sum(result.different) <= *most);
    let like_unity = unity.is_some_and(is_same) || unity_apart.is_some_and(is_same);
    (is_listed && like_unity).then_some(Excuse::Listed)
}

/// Whether both versions drew nothing in an eye. Other settings may show more.
fn is_blank(result: &Outcome) -> bool {
    result.error.is_none() && result.different == [0, 0] && result.covered.contains(&0)
}

fn summarize(
    cases: &[Case],
    results: &BTreeMap<usize, Outcome>,
    nudges: &BTreeMap<usize, Outcome>,
    unitys: &BTreeMap<usize, Outcome>,
    (apart, unitys_apart): (&BTreeMap<usize, Outcome>, &BTreeMap<usize, Outcome>),
) -> Result<()> {
    let (mut matched, mut blank, mut failed, mut flat) = (0, 0, 0, 0);
    let (mut rounded, mut same, mut halves, mut listed) = (0, 0, 0, 0);
    let mut uncompiled = [0; UNCOMPILED.len()];
    let mut skipped = 0;
    for (index, case) in cases.iter().enumerate() {
        let Some(result) = results.get(&index) else {
            failed += 1;
            println!("{}: no result", case.name);
            continue;
        };
        if let Some(error) = &result.error {
            if is_uncompiled(&case.name, error, &mut uncompiled) {
                skipped += 1;
            } else {
                failed += 1;
            }
            println!(
                "{}: {}",
                case.name,
                error.lines().next().unwrap_or_default()
            );
        } else if result.different != [0, 0] {
            let nudged = nudges.get(&index).context("not nudged")?;
            let unity = unitys.get(&index);
            let excuse = excuse(result, nudged, unity).or_else(|| {
                let apart = (apart.get(&index)?, unitys_apart.get(&index));
                excuse_apart(&case.name, result, unity, apart)
            });
            match excuse {
                Some(Excuse::Rounding) => rounded += 1,
                Some(Excuse::SameAsUnity) => same += 1,
                Some(Excuse::OtherHalf) => halves += 1,
                Some(Excuse::Listed) => listed += 1,
                None => failed += 1,
            }
            println!(
                "{}: {:?} of {:?} pixels differ, by up to {:?}; {:?} with nudged settings; \
                 {:?} from Unity's version{}",
                case.name,
                result.different,
                result.covered,
                result.largest,
                nudged.different,
                unity.map(|unity| unity.different),
                if excuse.is_some() {
                    ""
                } else {
                    ": NOT EXPLAINED"
                }
            );
        } else if is_blank(result) {
            blank += 1;
            println!("{}: drew nothing", case.name);
        } else {
            matched += 1;
            flat += usize::from(result.between_eyes == 0);
        }
    }
    let mono = cases.iter().filter(|case| case.mono).count();
    println!(
        "{matched} of {} variants match in both eyes ({mono} from single-eye variants)",
        cases.len()
    );
    println!(
        "{rounded} differ in at most 0.1% of pixels, as they do from themselves with barely changed settings"
    );
    println!(
        "{same} differ in at most 0.1% of pixels, and are the same as Unity's own version for that stereo mode"
    );
    println!(
        "{halves} read the other eye's half of a shared texture, and match with separate textures"
    );
    println!("{listed} are listed in the code, and are the same as Unity's own version");
    println!("{skipped} not compared, because the original crashes Metal's compiler, as listed");
    println!("{blank} drew nothing, {failed} failed, {flat} look the same from both eyes");
    ensure!(failed == 0, "{failed} variants failed");
    Ok(())
}

/// Builds the renderer, a Windows program.
fn build(root: &Path, work: &Path) -> Result<PathBuf> {
    let output = work.join("app");
    crate::run(
        Command::new("dotnet")
            .args(["publish", "-c", "Release", "-v", "q", "--nologo", "-o"])
            .arg(&output)
            .current_dir(root.join("harness/d3d11")),
    )?;
    Ok(output.join("StereoRender.exe"))
}

type Look = (u64, Layout, Depth, Comparison);

/// Draws the chosen cases in several processes at once.
fn draw(
    program: &Path,
    work: &Path,
    cases: &[Case],
    chosen: &[usize],
    look: Look,
    pair: Pair,
) -> Result<Vec<(usize, Outcome)>> {
    let chunks = chosen.chunks(chosen.len().div_ceil(WORKERS).max(1));
    thread::scope(|scope| {
        let workers: Vec<_> = chunks
            .enumerate()
            .map(|(worker, chunk)| {
                scope.spawn(move || draw_chunk(program, work, cases, chunk, (look, pair), worker))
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

fn draw_chunk(
    program: &Path,
    work: &Path,
    cases: &[Case],
    chunk: &[usize],
    ((seed, layout, depth, comparison), pair): (Look, Pair),
    worker: usize,
) -> Result<Vec<(usize, Outcome)>> {
    let mut jobs = String::new();
    for index in chunk {
        let case = cases.get(*index).context("no such case")?;
        // One draw for both eyes, or one for each.
        let draws = |stages, case, at_once, nudge| -> Result<_> {
            let look = |view| draw_json(stages, view, case, seed, (depth, nudge));
            Ok(if at_once {
                look(View::Both)?
            } else {
                json!([look(View::Eye(0, layout))?, look(View::Eye(1, layout))?])
            })
        };
        let (original, ours) = comparison.at_once();
        let nothing = Nudge::Nothing;
        let (expected, actual) = match pair {
            Pair::Ours => (
                (original, draws(&case.before, case, original, nothing)?),
                (ours, draws(&case.after, case, ours, nothing)?),
            ),
            Pair::Nudged => (
                (original, draws(&case.before, case, original, nothing)?),
                (
                    original,
                    draws(&case.before, case, original, Nudge::Settings)?,
                ),
            ),
            Pair::Unity => {
                let unity = case.by_unity().context("no version by Unity")?;
                (
                    (ours, draws(&unity.after, &unity, ours, nothing)?),
                    (ours, draws(&case.after, case, ours, nothing)?),
                )
            }
        };
        let mut job = json!({
            "name": index.to_string(), "reversed": depth == Depth::Reversed,
        });
        job[if expected.0 { "both" } else { "eyes" }] = expected.1;
        job[if actual.0 { "stereo" } else { "separate" }] = actual.1;
        writeln!(jobs, "{job}")?;
    }
    let input = work.join(format!("jobs-{worker}.jsonl"));
    let output = work.join(format!("results-{worker}.jsonl"));
    fs::write(&input, jobs)?;
    start(program, work, &input, &output)?
        .into_iter()
        .map(|outcome| Ok((outcome.name.parse()?, outcome)))
        .collect()
}

/// Does `work` for a few cases at a time on several threads, each of which has a
/// number.
fn in_batches<T: Send>(
    chosen: &[usize],
    size: usize,
    work: impl Fn(&[usize], usize) -> Result<Vec<T>> + Sync,
) -> Result<Vec<T>> {
    let batches: Vec<_> = chosen.chunks(size).collect();
    let next = AtomicUsize::new(0);
    thread::scope(|scope| {
        let workers: Vec<_> = (0..WORKERS)
            .map(|worker| {
                let (batches, next, work) = (&batches, &next, &work);
                scope.spawn(move || {
                    let mut all = Vec::new();
                    while let Some(batch) = batches.get(next.fetch_add(1, Ordering::Relaxed)) {
                        all.extend(work(batch, worker)?);
                    }
                    Ok::<_, anyhow::Error>(all)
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

/// How long the renderer may take for one result.
const PATIENCE: Duration = Duration::from_secs(60);
/// How much of what it printed goes into an error.
const LOG_LINES: usize = 20;

/// Runs the renderer, through Wine unless this is Windows. Game Porting Toolkit
/// sometimes waits forever for a geometry shader to compile, so if nothing
/// happens for a while it is started again. What it prints goes beside `input`.
fn start(program: &Path, work: &Path, input: &Path, output: &Path) -> Result<Vec<Outcome>> {
    let log = input.with_extension("log");
    for _ in 0..3 {
        if output.exists() {
            fs::remove_file(output)?;
        }
        let mut command = if cfg!(windows) {
            Command::new(program)
        } else {
            let wine = env::var_os("WINE64").unwrap_or_else(|| {
                "/Applications/Game Porting Toolkit.app/Contents/Resources/wine/bin/wine64".into()
            });
            let mut command = Command::new(wine);
            command
                .arg(program)
                .env("WINEPREFIX", work.join("prefix"))
                .env("WINEDEBUG", "-all,err+all");
            command
        };
        let printed = fs::File::create(&log)?;
        let child = command
            .arg(input)
            .arg(output)
            .stdout(printed.try_clone()?)
            .stderr(printed)
            .spawn()
            .context("starting the renderer")?;
        let written = || fs::metadata(output).map_or(0, |file| file.len());
        if let Some(status) = watch(child, written, PATIENCE)? {
            if status.success() {
                let printed = fs::read(&log)?;
                return outcomes(
                    &fs::read_to_string(output)?,
                    &String::from_utf8_lossy(&printed),
                );
            }
            // The next run replaces these files, so the error says what they hold.
            let done = fs::read_to_string(output).unwrap_or_default();
            let done = done.lines().count();
            let printed = String::from_utf8_lossy(&fs::read(&log)?).into_owned();
            let printed: Vec<_> = printed.lines().collect();
            let last = printed[printed.len().saturating_sub(LOG_LINES)..].join("\n");
            bail!(
                "the renderer failed with {status} after {done} results from {}. It printed:\n{last}",
                input.display()
            );
        }
        println!("a renderer made no progress and was stopped");
    }
    bail!("the renderer hangs; its jobs are in {}", input.display())
}

/// The errors of a job with a draw that Game Porting Toolkit left out.
const ORIGINAL_NOT_COMPILED: &str = "not compared, because Metal could not compile the original";
const OTHER_NOT_COMPILED: &str =
    "not compared, because Metal could not compile what the original is compared with";

/// Reads the results. Game Porting Toolkit leaves out draws that Metal cannot
/// compile, and tells only the log. An image without them proves nothing. The
/// log has each pipeline once, so a later job with the same one just looks
/// blank. Blank ones are drawn again without those found here, which finds them.
fn outcomes(results: &str, printed: &str) -> Result<Vec<Outcome>> {
    let mut job = None;
    let mut skipped = BTreeMap::new();
    for line in printed.lines() {
        if let Some(name) = line.strip_prefix("job: ") {
            job = Some((name.trim_end(), ORIGINAL_NOT_COMPILED));
        } else if line.starts_with("compared with:") {
            job = job.map(|(name, _)| (name, OTHER_NOT_COMPILED));
        } else if line.contains("marking PSO") && line.contains("as no-op") {
            let (name, error) = job.context("a draw was left out before the first job")?;
            skipped.insert(name, error);
        }
    }
    let read = |line| {
        let mut outcome: Outcome = serde_json::from_str(line)?;
        if let Some(error) = skipped.get(outcome.name.as_str()) {
            outcome.error.get_or_insert_with(|| (*error).into());
        }
        Ok(outcome)
    };
    let found: Vec<_> = results.lines().map(read).collect::<Result<_>>()?;
    let redrawn: u32 = found.iter().map(|outcome| outcome.redrawn).sum();
    if redrawn > 0 {
        println!("{redrawn} draws came out empty at first, and were drawn again");
    }
    Ok(found)
}

/// Waits for a process to end. Stops it and returns nothing if `progress` stays
/// the same for as long as `patience`.
fn watch(
    mut child: Child,
    progress: impl Fn() -> u64,
    patience: Duration,
) -> Result<Option<ExitStatus>> {
    let mut last = (progress(), Instant::now());
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        let now = progress();
        if now != last.0 {
            last = (now, Instant::now());
        } else if last.1.elapsed() > patience {
            child.kill()?;
            child.wait()?;
            return Ok(None);
        }
        thread::sleep(Duration::from_millis(20));
    }
}

// Pairing variants

fn collect(
    before: &Path,
    after: &Path,
    twin: Option<&Twin>,
    seen: &mut HashSet<Vec<u8>>,
    cases: &mut Vec<Case>,
) -> Result<()> {
    let limits = Limits::default();
    let asset = asset_id(before)?;
    let (before_bytes, after_bytes) = (fs::read(before)?, fs::read(after)?);
    if before_bytes == after_bytes {
        return Ok(());
    }
    let (old, new) = (shaders(&before_bytes)?, shaders(&after_bytes)?);
    for (id, old) in &old {
        let new = new.get(id).context("shader is missing")?;
        if old == new {
            continue;
        }
        let name = old
            .field("m_ParsedForm")?
            .field("m_Name")?
            .as_str()
            .unwrap_or_default();
        let (old_programs, new_programs) = (programs(old, &limits)?, programs(new, &limits)?);
        for (index, (old, new)) in paired_passes(old, new)?.into_iter().enumerate() {
            let stages = STAGES.map(|stage| {
                stage_cases(old, new, stage, &old_programs, &new_programs).unwrap_or_default()
            });
            let [vertex, .., pixel] = &stages;
            // A keyword can matter to one stage only, so start from both ends.
            let combinations: BTreeSet<_> = vertex.pairs.keys().chain(pixel.pairs.keys()).collect();
            for keywords in combinations {
                let mut case = Case {
                    name: format!("{asset} {name} pass {index} [{}]", keywords.join(" ")),
                    mono: vertex.mono,
                    before: Default::default(),
                    after: Default::default(),
                    unity: None,
                };
                for (slot, stage) in stages.iter().enumerate() {
                    if let Some((old, new)) = stage.closest(keywords) {
                        case.before[slot] = Some(old.clone());
                        case.after[slot] = Some(new.clone());
                    }
                }
                ensure!(
                    case.before[PIXEL].is_some(),
                    "{}: no pixel program",
                    case.name
                );
                case.unity = twin.and_then(|twin| twin.find(name, index, &case.before));
                let mut hash = Vec::new();
                for program in case.before.iter().chain(&case.after) {
                    let bytes = program.as_ref().map(ShaderProgram::write).transpose()?;
                    hash.extend(Md5::digest(bytes.unwrap_or_default()));
                }
                if seen.insert(hash) {
                    cases.push(case);
                }
            }
        }
    }
    Ok(())
}

#[derive(Default)]
struct StageCases {
    mono: bool,
    pairs: BTreeMap<Vec<String>, (ShaderProgram, ShaderProgram)>,
}

impl StageCases {
    /// The variant with the most keywords in common and the fewest others.
    fn closest(&self, keywords: &[String]) -> Option<&(ShaderProgram, ShaderProgram)> {
        let score = |found: &[String]| {
            let common = found.iter().filter(|item| keywords.contains(item)).count() as i32;
            2 * common - found.len() as i32
        };
        let best = self.pairs.iter().max_by_key(|(found, _)| score(found));
        best.map(|(_, pair)| pair)
    }
}

/// Matches the variants of a stage, following how the converter orders them.
fn stage_cases(
    old: &Value,
    new: &Value,
    stage: &str,
    old_programs: &[ShaderProgram],
    new_programs: &[ShaderProgram],
) -> Result<StageCases> {
    let list = |pass: &Value, programs: &[ShaderProgram]| -> Result<Vec<ShaderProgram>> {
        let parsed = pass.field(stage)?.field("m_SubPrograms")?;
        let parsed = parsed.as_array().context("no programs")?;
        parsed
            .iter()
            .map(|item| {
                let index = item.field("m_BlobIndex")?.as_u64().context("index")?;
                programs
                    .get(index as usize)
                    .cloned()
                    .context("no such program")
            })
            .collect()
    };
    let (old, new) = (list(old, old_programs)?, list(new, new_programs)?);
    let mono = !old.iter().any(|program| program.has_keyword(SP));
    let skip = if mono { old.len() } else { 0 };
    let mut pairs = BTreeMap::new();
    let mut originals = old
        .into_iter()
        .filter(|program| mono || program.has_keyword(SP));
    for new in new.into_iter().skip(skip) {
        if !new.has_keyword(SPI) {
            continue;
        }
        let old = originals
            .next()
            .context("instanced variant without an original")?;
        let mut keywords = new.keywords.clone();
        keywords.extend(new.local_keywords.iter().flatten().cloned());
        pairs.insert(keywords, (old, new));
    }
    Ok(StageCases { mono, pairs })
}

/// The shaders of a bundle by path id. Of variants with the same programs only the
/// first is drawn, so a fixed order keeps the names in the results the same.
pub(crate) fn shaders(bundle: &[u8]) -> Result<BTreeMap<i64, Value>> {
    let limits = Limits::default();
    let bundle = Bundle::parse(bundle, &limits)?;
    let mut found = BTreeMap::new();
    for entry in &bundle.files {
        if entry.flags & crate::serialized::IS_SERIALIZED == 0 {
            continue;
        }
        let file = SerializedFile::parse(bundle.contents(entry), &limits)?;
        for object in &file.objects {
            if file.object_type(object)?.class_id == 48 {
                found.insert(object.path_id, file.read_object(object, &limits)?);
            }
        }
    }
    Ok(found)
}

/// The programs of a shader that only has them for one graphics API.
fn programs(shader: &Value, limits: &Limits) -> Result<Vec<ShaderProgram>> {
    let api = shader.field("platforms")?.as_array();
    let api = api.and_then(|apis| apis.first()?.as_u64());
    let (data, segmented) = program_data(shader, api.context("no programs")?)?;
    Ok(ShaderPrograms::parse(&data, segmented, limits)?.programs)
}

/// The unpacked programs for one graphics API, and whether they name segments.
pub(crate) fn program_data(shader: &Value, api: u64) -> Result<(Vec<u8>, bool)> {
    let apis = shader.field("platforms")?.as_array().unwrap_or_default();
    let index = apis.iter().position(|found| found.as_u64() == Some(api));
    let index = index.context("no programs for this API")?;
    let number = |field: &str| -> Result<(usize, bool)> {
        let list = shader.field(field)?.as_array();
        let item = list.and_then(|list| list.get(index));
        let item = item.context("no programs")?;
        let nested = item.as_array().and_then(|list| list.first());
        let value = nested.unwrap_or(item).as_u64().context("not a number")?;
        Ok((value as usize, nested.is_some()))
    };
    let ((start, segmented), (length, _)) = (number("offsets")?, number("compressedLengths")?);
    let (size, _) = number("decompressedLengths")?;
    let blob = shader.field("compressedBlob")?.as_bytes();
    let data = blob.and_then(|blob| blob.get(start..start + length));
    let data = lz4_flex::block::decompress(data.context("no blob")?, size)?;
    Ok((data, segmented))
}

pub(crate) fn passes(shader: &Value) -> Result<Vec<&Value>> {
    let mut found = Vec::new();
    let form = shader.field("m_ParsedForm")?;
    for sub_shader in form.field("m_SubShaders")?.as_array().unwrap_or_default() {
        found.extend(sub_shader.field("m_Passes")?.as_array().unwrap_or_default());
    }
    Ok(found)
}

/// The passes of two versions of a shader, which have to have the same number.
fn paired_passes<'a>(old: &'a Value, new: &'a Value) -> Result<Vec<(&'a Value, &'a Value)>> {
    let (old, new) = (passes(old)?, passes(new)?);
    ensure!(
        old.len() == new.len(),
        "{} passes became {}",
        old.len(),
        new.len()
    );
    Ok(old.into_iter().zip(new).collect())
}

// Inputs. Both versions of a program must see the same values.

#[derive(Clone, Copy, PartialEq)]
enum Layout {
    Separate,
    Packed,
}

#[derive(Clone, Copy, PartialEq)]
enum View {
    /// One eye of the original.
    Eye(usize, Layout),
    Both,
}

/// How projection matrices map depth.
#[derive(Clone, Copy, PartialEq)]
enum Depth {
    /// 0 to 1, as Direct3D defines it.
    Forward,
    /// 1 to 0, as Unity uses Direct3D. It also draws into textures upside down.
    Reversed,
    /// -1 to 1, as OpenGL defines it.
    Gl,
}

/// What to move a little, to see whether a shader magnifies rounding.
#[derive(Clone, Copy, PartialEq)]
enum Nudge {
    Nothing,
    /// Every setting and position by [`NUDGE`], and what is computed from them
    /// as [`nudge_arithmetic`] does.
    Settings,
    /// Those, but positions by [`SHIFT`], and textures.
    SettingsAndImage,
}

impl Nudge {
    /// How far to move positions, from -1 to 1 on the screen.
    fn shift(self) -> f32 {
        match self {
            Self::Nothing => 0.0,
            Self::Settings => NUDGE,
            Self::SettingsAndImage => SHIFT,
        }
    }
}

#[derive(Clone, Copy)]
struct Scene {
    view: View,
    seed: u64,
    depth: Depth,
    nudge: Nudge,
    /// Whether tessellation splits anything. Renderers start the pieces at
    /// different vertices, and a geometry shader can tell.
    split: bool,
}

/// Relative change that a stable shader should not show: some 16 times the
/// precision of a float.
const NUDGE: f32 = 2e-6;
/// Changes float arithmetic by about as much as GPUs may differ in it. One may
/// round every result up and another down, or not round a product before it is
/// added to something. Sine and cosine may be 0.0008 off, and many shaders make
/// noise from their last digits.
fn nudge_arithmetic(program: &mut Program) {
    const ROUNDED: [Opcode; 8] = [
        Opcode::Add,
        Opcode::Mul,
        Opcode::Div,
        Opcode::Exp,
        Opcode::Log,
        Opcode::Sqrt,
        Opcode::Rsq,
        Opcode::Rcp,
    ];
    let all = || Components::Swizzle(Component::ALL);
    let scale = |target: &Operand, source: Operand, factors: [f32; 4], saturate| {
        let factors = Operand {
            kind: OperandKind::Immediate4(factors.map(f32::to_bits)),
            components: all(),
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        };
        Instruction::Operation(Operation {
            saturate,
            ..Operation::new(Opcode::Mul, vec![target.clone(), source, factors])
        })
    };
    // A register of our own, if the program has any.
    let spare = program.instructions.iter_mut().find_map(|item| match item {
        Instruction::Declaration(Declaration::Temps(count)) => {
            *count += 1;
            Some(*count - 1)
        }
        _ => None,
    });
    let spare = |components| {
        spare.map(|index| Operand {
            kind: OperandKind::Register {
                file: RegisterFile::Temp,
                indices: vec![Index::Immediate(index)],
            },
            components,
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        })
    };
    let mut nudged = Vec::with_capacity(program.instructions.len());
    for (index, mut instruction) in program.instructions.drain(..).enumerate() {
        // Up or down, without a pattern that unrolled loops could repeat.
        let is_up = (index as u32).wrapping_mul(0x9e37_79b9) >> 31 == 0;
        let direction = if is_up { 1.0 } else { -1.0 };
        let (rounded, opposite) = (
            1.0 + direction * f32::EPSILON,
            1.0 - direction * f32::EPSILON,
        );
        let mut after = Vec::new();
        if let Instruction::Operation(operation) = &mut instruction {
            let targets = operation.opcode.destinations();
            // The components that a sum of products reads.
            let products = match (operation.opcode, operation.operands.first()) {
                (Opcode::Mad, Some(target)) => Some(target.components),
                (Opcode::Dp2, _) => Some(Components::Mask(ComponentMask::from_bits(0b11))),
                (Opcode::Dp3, _) => Some(Components::Mask(ComponentMask::from_bits(0b111))),
                (Opcode::Dp4, _) => Some(Components::Mask(ComponentMask::ALL)),
                _ => None,
            };
            let factor = match operation.opcode {
                Opcode::Sincos => Some(1.0 + direction * NUDGE),
                opcode if products.is_some() || ROUNDED.contains(&opcode) => Some(rounded),
                _ => None,
            };
            for target in &operation.operands[..targets] {
                // A program cannot read its outputs again.
                if let Some(factor) = factor
                    && matches!(target.register(), Some((RegisterFile::Temp, _)))
                {
                    let source = Operand {
                        components: all(),
                        ..target.clone()
                    };
                    after.push(scale(target, source, [factor; 4], operation.saturate));
                }
            }
            if let Some(products) = products
                && let Some(target) = spare(products)
                && let Some(source) = spare(all())
            {
                let mut factor = std::mem::replace(&mut operation.operands[targets], source);
                if let Components::Select(component) = factor.components {
                    factor.components = Components::Swizzle([component; 4]);
                }
                let factors = [rounded, opposite, rounded, opposite];
                nudged.push(scale(&target, factor, factors, false));
            }
        }
        nudged.push(instruction);
        nudged.extend(after);
    }
    program.instructions = nudged;
}

/// Moves the layers of a texture by a 256th of a texel in both directions,
/// which is how exactly Direct3D has to filter them.
fn nudge_texels(data: &mut [f32], width: usize, height: usize) {
    let row = 4 * width;
    for layer in data.chunks_mut(row * height) {
        for i in 0..layer.len() {
            let right = if i % row + 4 < row {
                layer[i + 4] - layer[i]
            } else {
                0.0
            };
            let below = layer.get(i + row).map_or(0.0, |below| below - layer[i]);
            layer[i] += (right + below) / 256.0;
        }
    }
}

/// The container with [`nudge_arithmetic`] applied to its program.
fn nudge_program(container: &[u8]) -> Result<Vec<u8>> {
    let chunks = dxbc::chunks(container)?;
    let mut code = Vec::new();
    for chunk in &chunks {
        if matches!(&chunk.tag, b"SHDR" | b"SHEX") {
            let mut program = Program::decode(chunk.data)?;
            nudge_arithmetic(&mut program);
            code = program.encode()?;
        }
    }
    let chunks: Vec<_> = chunks
        .iter()
        .map(|chunk| Chunk {
            tag: chunk.tag,
            data: match &chunk.tag {
                b"SHDR" | b"SHEX" => &code,
                _ => chunk.data,
            },
        })
        .collect();
    Ok(dxbc::build(&chunks)?)
}

/// A 256th of a pixel in clip space, which is how exactly Direct3D places
/// vertices.
const SHIFT: f32 = 2.0 / 128.0 / 256.0;

fn draw_json(
    stages: &Stages,
    view: View,
    case: &Case,
    seed: u64,
    (depth, nudge): (Depth, Nudge),
) -> Result<serde_json::Value> {
    let scene = Scene {
        view,
        seed,
        depth,
        nudge,
        split: true,
    };
    let is_screen = |stage: usize, _: u32, name: &str| {
        let changed = screen_textures(case, stage);
        changed.iter().any(|changed| changed == name)
    };
    describe(stages, scene, case.mono, &is_screen)
}

/// Which vertex data a semantic asks for. HLSL ignores its case.
fn vertex_attribute(name: &str, index: u32) -> u32 {
    match name.to_ascii_uppercase().as_str() {
        "POSITION" => 0,
        "NORMAL" => 1,
        "TANGENT" => 2,
        "COLOR" => 3,
        _ => 4 + index.min(7),
    }
}

/// Everything a draw needs. `is_screen` tells which textures differ by eye,
/// from the stage, slot and name.
fn describe(
    stages: &Stages,
    scene: Scene,
    mono: bool,
    is_screen: &dyn Fn(usize, u32, &str) -> bool,
) -> Result<serde_json::Value> {
    let Scene { view, seed, .. } = scene;
    let mut inputs = Vec::new();
    let mut described = Vec::new();
    let mut points = 3;
    for (index, program) in stages.iter().enumerate() {
        let Some(program) = program else {
            described.push(serde_json::Value::Null);
            continue;
        };
        let start = program.code.windows(4).position(|bytes| bytes == b"DXBC");
        let mut container = program.code[start.context("not DXBC")?..].to_vec();
        if scene.nudge != Nudge::Nothing {
            container = nudge_program(&container)?;
        }
        let mut code = None;
        for chunk in dxbc::chunks(&container)? {
            match &chunk.tag {
                b"SHDR" | b"SHEX" => code = Some(Program::decode(chunk.data)?),
                b"ISGN" if index == 0 => {
                    for item in Signature::decode(chunk.tag, chunk.data)?.elements {
                        if item.system == SignatureSemantic::None {
                            inputs.push(json!({
                                "name": item.name, "index": item.index,
                                "attribute": vertex_attribute(&item.name, item.index),
                            }));
                        }
                    }
                }
                _ => {}
            }
        }
        let code = code.context("no program")?;
        if index == GEOMETRY {
            points = input_points(&code)?;
        }
        let (mut buffers, mut textures, mut samplers) = (Vec::new(), Vec::new(), Vec::new());
        for instruction in &code.instructions {
            let Instruction::Declaration(declaration) = instruction else {
                continue;
            };
            match declaration {
                Declaration::ConstantBuffer { register, .. } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("buffer slot")?;
                    let data = buffer(program, slot as i32, scene)?;
                    buffers.push(json!({ "slot": slot, "data": base64(&data) }));
                }
                Declaration::Sampler { mode, register } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("sampler slot")? as usize;
                    samplers.resize(samplers.len().max(slot + 1), 0);
                    samplers[slot] = i32::from(*mode == SamplerMode::Comparison);
                }
                Declaration::Resource {
                    dimension,
                    register,
                    ..
                } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("texture slot")?;
                    let name = texture_name(program, slot);
                    let is_screen = is_screen(index, slot, &name);
                    let mut described = texture(&name, slot, *dimension, is_screen, scene, mono)?;
                    if name == "_ShadowMapTexture" && samplers.contains(&1) {
                        described["single"] = true.into();
                        // Unity reverses depth here too. A shader compares
                        // with a reversed value of its own for point lights,
                        // and with one from a matrix for others, so only the
                        // first can be tested with the same settings.
                        if scene.depth == Depth::Reversed && *dimension == Dimension::TextureCube {
                            for sampler in &mut samplers {
                                *sampler *= 2;
                            }
                            let value = |i| 1.0 - (0.2 + 0.8 * noise(&name, i, seed));
                            let data = floats((0..TEXELS * TEXELS * 6 * 4).map(value));
                            described["data"] = base64(&data).into();
                        }
                    }
                    textures.push(described);
                }
                Declaration::ResourceStructured { register, stride } => {
                    let slot = register.register().and_then(|item| item.1);
                    let slot = slot.context("buffer slot")?;
                    let name = texture_name(program, slot);
                    let data = floats((0..64 * stride / 4).map(|i| noise(&name, i, seed)));
                    textures.push(json!({
                        "slot": slot, "kind": "structured", "stride": stride, "width": 1,
                        "height": 1, "depth": 1, "data": base64(&data),
                    }));
                }
                _ => {}
            }
        }
        described.push(json!({
            "code": base64(&container), "buffers": buffers, "textures": textures,
            "samplers": samplers,
        }));
    }
    // Two instances of everything, so instanced variants are tested properly.
    let instances = if view == View::Both { 4 } else { 2 };
    Ok(json!({
        "instances": instances, "points": points, "stages": described, "inputs": inputs,
    }))
}

/// How many vertices of the mesh a geometry shader takes in at a time.
fn input_points(program: &Program) -> Result<u32> {
    let mut declarations = program.instructions.iter();
    let primitive = declarations.find_map(|item| match item {
        Instruction::Declaration(Declaration::GsInputPrimitive(primitive)) => Some(*primitive),
        _ => None,
    });
    match primitive.context("no input primitive")? {
        InputPrimitive::Point => Ok(1),
        InputPrimitive::Triangle => Ok(3),
        other => bail!("cannot draw for a geometry shader that takes in {other:?}"),
    }
}

/// The textures that became arrays.
fn screen_textures(case: &Case, stage: usize) -> Vec<String> {
    let dimensions = |program: &Option<ShaderProgram>| -> HashMap<String, i32> {
        let bindings = program.iter().flat_map(|program| &program.bindings);
        bindings
            .filter_map(|binding| match binding.kind {
                ShaderBindingKind::Texture { dimension, .. } => {
                    Some((binding.name.clone(), dimension))
                }
                _ => None,
            })
            .collect()
    };
    let (old, new) = (
        dimensions(&case.before[stage]),
        dimensions(&case.after[stage]),
    );
    let changed = new
        .into_iter()
        .filter(|(name, new)| old.get(name).is_some_and(|old| old != new));
    changed.map(|(name, _)| name).collect()
}

fn texture_name(program: &ShaderProgram, slot: u32) -> String {
    let mut bindings = program.bindings.iter();
    let found = bindings.find(|binding| {
        !matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_))
            && binding.register == slot as i32
    });
    found.map_or_else(|| format!("t{slot}"), |binding| binding.name.clone())
}

fn texture(
    name: &str,
    slot: u32,
    dimension: Dimension,
    is_screen: bool,
    scene: Scene,
    mono: bool,
) -> Result<serde_json::Value> {
    const N: u32 = TEXELS;
    let Scene {
        view, seed, nudge, ..
    } = scene;
    let texels =
        |layer: u32, x: u32, y: u32| (0..4).map(move |c| (layer * N * N + y * N + x) * 4 + c);
    let pixels = |width: u32, layers: u32, layer_of: &dyn Fn(u32, u32) -> (u32, u32)| {
        let mut data = Vec::new();
        for layer in 0..layers {
            for y in 0..N {
                for x in 0..width {
                    let (source, x) = layer_of(layer, x);
                    data.extend(texels(source, x, y).map(|i| 0.2 + 0.8 * noise(name, i, seed)));
                }
            }
        }
        data
    };
    let same = |layer, x| (layer, x);
    let (kind, width, layers, mut data) = match (dimension, is_screen, view) {
        (Dimension::Texture2dArray, true, View::Both) | (Dimension::Texture2dArray, false, _) => {
            ("2darray", N, 2, pixels(N, 2, &same))
        }
        // Single-pass stereo keeps both eyes side by side in one texture.
        (Dimension::Texture2d, true, View::Eye(_, Layout::Packed)) if !mono => {
            ("2d", 2 * N, 1, pixels(2 * N, 1, &|_, x| (x / N, x % N)))
        }
        (Dimension::Texture2d, true, View::Eye(eye, _)) => {
            ("2d", N, 1, pixels(N, 1, &|_, x| (eye as u32, x)))
        }
        (Dimension::Texture2d, false, _) => ("2d", N, 1, pixels(N, 1, &same)),
        (Dimension::Texture3d, false, _) => ("3d", N, N, pixels(N, N, &same)),
        (Dimension::TextureCube, false, _) => ("cube", N, 6, pixels(N, 6, &same)),
        _ => bail!("cannot draw with a {dimension} for {name}"),
    };
    if nudge == Nudge::SettingsAndImage {
        nudge_texels(&mut data, width as usize, N as usize);
    }
    Ok(json!({
        "slot": slot, "kind": kind, "width": width, "height": N, "depth": layers,
        "stride": 0, "data": base64(&floats(data)),
    }))
}

fn buffer(program: &ShaderProgram, slot: i32, scene: Scene) -> Result<Vec<u8>> {
    let binding = program.bindings.iter().find(|binding| {
        matches!(binding.kind, ShaderBindingKind::ConstantBuffer(_)) && binding.register == slot
    });
    let name = &binding
        .with_context(|| format!("cb{slot} is not bound"))?
        .name;
    let info = program.buffers.iter().find(|buffer| buffer.name == *name);
    contents(
        info.with_context(|| format!("no contents for {name}"))?,
        scene,
    )
}

fn contents(info: &ConstantBufferInfo, scene: Scene) -> Result<Vec<u8>> {
    // An array element always starts on a new row, whatever size Unity gives.
    let stride = |size: i32| (size as u32).next_multiple_of(16) as i32;
    let ends = info.structs.iter().map(|group| {
        let elements = group.array_size.max(1);
        group.offset + elements * stride(group.size)
    });
    let size = ends.fold(info.size, i32::max);
    let mut data = vec![0; (size as usize).next_multiple_of(16)];
    // An instancing buffer holds a struct for each instance, all with other values.
    let mut put = |item: &ShaderParameter, base: i32, instance: i32| -> Result<()> {
        let is_matrix = item.is_matrix != 0;
        let stride = if is_matrix { 64 } else { 16 };
        let count = item.array_size.max(1);
        for element in 0..count {
            let values = values(item, (instance * count + element) as usize, scene);
            let start = (base + item.offset + element * stride) as usize;
            let target = data.get_mut(start..start + values.len());
            target
                .context("parameter out of range")?
                .copy_from_slice(&values);
        }
        Ok(())
    };
    for item in &info.parameters {
        put(item, 0, 0)?;
    }
    for group in &info.structs {
        for element in 0..group.array_size.max(1) {
            for member in &group.members {
                put(member, group.offset + element * stride(group.size), element)?;
            }
        }
    }
    Ok(data)
}

/// One element of a parameter, as it lies in memory.
fn values(item: &ShaderParameter, element: usize, scene: Scene) -> Vec<u8> {
    let Scene {
        view,
        seed,
        depth,
        nudge,
        split,
    } = scene;
    let count = if item.is_matrix != 0 {
        16
    } else {
        item.columns as usize
    };
    // A translated program must not read these single-eye values any more, so
    // it gets a third eye that matches neither.
    let eye = match view {
        View::Eye(eye, _) => eye,
        View::Both => 2,
    };
    if item.name == "unity_StereoEyeIndex" {
        return (eye as i32).to_le_bytes().to_vec();
    }
    // How Unity's own multiview programs learn the eye.
    if item.name == "unity_StereoEyeIndices" {
        return floats([element as f32, 0.0, 0.0, 0.0]);
    }
    if item.name == "unity_BaseInstanceID" {
        return 0i32.to_le_bytes().to_vec();
    }
    if item.name == "unity_StereoScaleOffset" {
        return if matches!(view, View::Eye(_, Layout::Packed)) {
            floats([0.5, 1.0, 0.5 * element as f32, 0.0])
        } else {
            floats([1.0, 1.0, 0.0, 0.0])
        };
    }
    let known = match item.name.strip_prefix("unity_Stereo") {
        Some(name) => camera(name, element, depth),
        None => match item.name.as_str() {
            "glstate_matrix_projection" => camera("MatrixP", eye, depth),
            "_WorldSpaceCameraPos" => camera("WorldSpaceCameraPos", eye, depth),
            name => name
                .strip_prefix("unity_")
                .and_then(|name| camera(name, eye, depth)),
        },
    };
    let known = known.or_else(|| match item.name.as_str() {
        "unity_ObjectToWorld" => Some(OBJECT_TO_WORLD.to_vec()),
        "unity_WorldToObject" => Some(WORLD_TO_OBJECT.to_vec()),
        // Each instance is above and behind the one before. In the same place, one
        // would hide the other, and with it any mix-up of their settings.
        "unity_ObjectToWorldArray" => {
            let mut values = OBJECT_TO_WORLD.to_vec();
            values[13] += 0.8 * element as f32;
            values[14] -= 0.5 * element as f32;
            Some(values)
        }
        "unity_WorldToObjectArray" => {
            let mut values = WORLD_TO_OBJECT.to_vec();
            values[12] -= 0.5 * element as f32;
            values[13] -= 0.8 * element as f32;
            Some(values)
        }
        "_ProjectionParams" => {
            let flip = if depth == Depth::Reversed { -1.0 } else { 1.0 };
            Some(vec![flip, 0.3, 100.0, 0.01])
        }
        "_ScreenParams" => Some(vec![128.0, 128.0, 1.0 + 1.0 / 128.0, 1.0 + 1.0 / 128.0]),
        // Into how many pieces to split each edge. Others are left at random
        // values below 1, which split nothing.
        "_TessellationUniform" if split => Some(vec![1.5 + noise(&item.name, 0, seed)]),
        "_TessellationUniform" => Some(vec![1.0]),
        _ => None,
    });
    match known {
        Some(mut values) => {
            let shift = nudge.shift();
            // Clip-space w is minus the view depth, from a camera at z = 4.
            match item.name.as_str() {
                "unity_MatrixVP" | "unity_StereoMatrixVP" => {
                    values[8] -= shift;
                    values[9] -= shift;
                    values[12] += 4.0 * shift;
                    values[13] += 4.0 * shift;
                }
                "glstate_matrix_projection" | "unity_StereoMatrixP" => {
                    values[8] -= shift;
                    values[9] -= shift;
                }
                _ => {}
            }
            values.truncate(count);
            floats(values)
        }
        // Never zero, which some shaders divide by.
        None if item.component != 0 => (0..count)
            .flat_map(|i| (1 + i32::from(noise(&item.name, i as u32, seed) > 0.5)).to_le_bytes())
            .collect(),
        None => floats((0..count).map(|i| {
            let value = noise(&item.name, (element * 16 + i) as u32, seed);
            // Some shaders discard everything unless a setting is outside 0..=1.
            let value = if seed < 4 { value } else { value * 6.0 - 3.0 };
            if nudge == Nudge::Nothing {
                value
            } else {
                value * (1.0 + NUDGE)
            }
        })),
    }
}

// A quarter turn about Y with a small move, and its inverse, by columns.
const OBJECT_TO_WORLD: [f32; 16] = [
    0.0, 0.0, -1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.1, 0.2, 0.3, 1.0,
];
const WORLD_TO_OBJECT: [f32; 16] = [
    0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, -1.0, 0.0, 0.0, 0.0, 0.3, -0.2, -0.1, 1.0,
];

/// Camera values for an eye, by columns. The camera looks down -Z from z = 4.
fn camera(name: &str, eye: usize, depth: Depth) -> Option<Vec<f32>> {
    let x = [-0.4, 0.4, 7.0].get(eye).copied()?;
    let z = 4.0;
    let shift = [0.1, -0.1, 0.5].get(eye).copied()?;
    let (near, far) = (0.3f32, 100.0f32);
    // Unity gives `CameraProjection` the same way everywhere, so it only
    // follows `depth` where the test has no reference made by Unity.
    let is_adapted = matches!(name, "MatrixP" | "MatrixVP");
    let (a, b) = match depth {
        Depth::Reversed if is_adapted => (near / (far - near), near * far / (far - near)),
        Depth::Gl if is_adapted => ((far + near) / (near - far), 2.0 * near * far / (near - far)),
        _ => (far / (near - far), near * far / (near - far)),
    };
    let scale = 2.0;
    let up = if depth == Depth::Reversed && is_adapted {
        -scale
    } else {
        scale
    };
    #[rustfmt::skip]
    let values = match name {
        "MatrixV" | "WorldToCamera" => vec![
            1.0, 0.0, 0.0, 0.0,  0.0, 1.0, 0.0, 0.0,  0.0, 0.0, 1.0, 0.0,  -x, 0.0, -z, 1.0,
        ],
        "MatrixInvV" | "CameraToWorld" => vec![
            1.0, 0.0, 0.0, 0.0,  0.0, 1.0, 0.0, 0.0,  0.0, 0.0, 1.0, 0.0,  x, 0.0, z, 1.0,
        ],
        "MatrixP" | "CameraProjection" => vec![
            scale, 0.0, 0.0, 0.0,  0.0, up, 0.0, 0.0,  shift, 0.0, a, -1.0,  0.0, 0.0, b, 0.0,
        ],
        "CameraInvProjection" => vec![
            1.0 / scale, 0.0, 0.0, 0.0,  0.0, 1.0 / scale, 0.0, 0.0,
            0.0, 0.0, 0.0, 1.0 / b,  shift / scale, 0.0, -1.0, a / b,
        ],
        "MatrixVP" => vec![
            scale, 0.0, 0.0, 0.0,  0.0, up, 0.0, 0.0,  shift, 0.0, a, -1.0,
            -x * scale - z * shift, 0.0, -z * a + b, z,
        ],
        "WorldSpaceCameraPos" => vec![x, 0.0, z],
        "ScaleOffset" => vec![0.5, 1.0, 0.5 * eye as f32, 0.0],
        _ => return None,
    };
    Some(values)
}

/// A value from 0 to 1 that depends only on its arguments.
fn noise(name: &str, index: u32, seed: u64) -> f32 {
    let mut hash = 0xcbf2_9ce4_8422_2325u64 ^ seed.wrapping_mul(0x9e37_79b9_7f4a_7c15);
    for byte in name.bytes().chain(index.to_le_bytes()) {
        hash = (hash ^ u64::from(byte)).wrapping_mul(0x0100_0000_01b3);
    }
    hash ^= hash >> 33;
    hash = hash.wrapping_mul(0xff51_afd7_ed55_8ccd);
    ((hash >> 48) as f32) / 65535.0
}

fn floats(values: impl IntoIterator<Item = f32>) -> Vec<u8> {
    values.into_iter().flat_map(f32::to_le_bytes).collect()
}

fn base64(data: &[u8]) -> String {
    const DIGITS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for chunk in data.chunks(3) {
        let byte = |index: usize| u32::from(chunk.get(index).copied().unwrap_or(0));
        let bits = byte(0) << 16 | byte(1) << 8 | byte(2);
        for index in 0..4 {
            if index <= chunk.len() {
                let digit = bits >> (18 - 6 * index) & 0x3f;
                out.push(char::from(DIGITS[digit as usize]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use bundle_fairy_shader::sm5::Stage;
    use bundle_fairy_unity::StructParameter;

    #[test]
    fn vertex_data_is_found_by_its_name_in_any_case() {
        assert_eq!(vertex_attribute("NORMAL", 0), 1);
        assert_eq!(vertex_attribute("normal", 0), 1);
        assert_eq!(vertex_attribute("Color", 0), 3);
        assert_eq!(vertex_attribute("TexCoord", 2), 6);
    }

    #[test]
    fn a_pass_that_got_lost_is_not_skipped() {
        let fields = |fields: Vec<(&str, Value)>| {
            let fields = fields.into_iter();
            Value::Struct(fields.map(|(name, value)| (name.into(), value)).collect())
        };
        let shader = |passes: std::ops::Range<i32>| {
            let passes = Value::Array(passes.map(Value::I32).collect());
            let sub_shaders = Value::Array(vec![fields(vec![("m_Passes", passes)])]);
            fields(vec![(
                "m_ParsedForm",
                fields(vec![("m_SubShaders", sub_shaders)]),
            )])
        };
        let (old, new) = (shader(0..2), shader(10..12));
        let pairs = paired_passes(&old, &new).unwrap();
        let numbers = pairs
            .iter()
            .map(|(old, new)| (old.as_i64(), new.as_i64()))
            .collect::<Vec<_>>();
        assert_eq!(numbers, [(Some(0), Some(10)), (Some(1), Some(11))]);
        assert!(paired_passes(&old, &shader(10..11)).is_err());
        assert!(paired_passes(&old, &shader(10..13)).is_err());
    }

    #[test]
    fn twins_differ_only_in_how_they_draw_both_eyes() {
        let twins = |one: &str, other: &str| {
            let words = |text: &str| text.split(' ').map(str::to_owned).collect();
            are_twins(&words(one), &words(other))
        };
        assert!(twins(
            "FOG UNITY_SINGLE_PASS_STEREO",
            "FOG STEREO_INSTANCING_ON"
        ));
        assert!(twins("STEREO_INSTANCING_ON", "UNITY_SINGLE_PASS_STEREO"));
        assert!(!twins(
            "FOG UNITY_SINGLE_PASS_STEREO",
            "STEREO_INSTANCING_ON"
        ));
        assert!(!twins("FOG UNITY_SINGLE_PASS_STEREO", "FOG"));
    }

    fn outcome(covered: [u32; 2], different: [u32; 2]) -> Outcome {
        Outcome {
            name: String::new(),
            error: None,
            covered,
            different,
            largest: [1.0; 2],
            between_eyes: 1,
            redrawn: 0,
        }
    }

    #[test]
    fn a_few_pixels_may_differ_for_a_reason() {
        const ALL: [u32; 2] = [4000; 2];
        let differs = outcome(ALL, [1, 2]);
        let (steady, shaky) = (outcome(ALL, [0, 1]), outcome(ALL, [1, 1]));
        assert_eq!(excuse(&differs, &shaky, None), Some(Excuse::Rounding));
        assert_eq!(excuse(&differs, &steady, None), None);
        let unity =
            |covered, different| excuse(&differs, &steady, Some(&outcome(covered, different)));
        assert_eq!(unity(ALL, [0, 0]), Some(Excuse::SameAsUnity));
        assert_eq!(unity(ALL, [0, 1]), None, "not quite what Unity made");
        assert_eq!(unity([4000, 0], [0, 0]), None, "both drew nothing");
        // No reason is good enough for a wrong eye.
        let wrong = outcome(ALL, [0, 3900]);
        assert_eq!(excuse(&wrong, &wrong, Some(&outcome(ALL, [0, 0]))), None);
        let failed = || Outcome {
            error: Some("no such texture".into()),
            ..outcome(ALL, [0, 0])
        };
        assert_eq!(excuse(&differs, &failed(), Some(&failed())), None);
    }

    #[cfg(unix)]
    #[test]
    fn stops_a_renderer_that_makes_no_progress() {
        let patience = Duration::from_millis(200);
        let sleep = |seconds: &str| Command::new("sleep").arg(seconds).spawn().unwrap();
        let started = Instant::now();
        assert!(watch(sleep("60"), || 0, patience).unwrap().is_none());
        assert!(started.elapsed() < Duration::from_secs(30), "still waited");
        // It may take longer than that as long as something happens.
        let calls = std::cell::Cell::new(0);
        let progress = || {
            calls.set(calls.get() + 1);
            calls.get()
        };
        let status = watch(sleep("0.6"), progress, patience).unwrap();
        assert!(status.unwrap().success());
    }

    #[test]
    fn a_shared_texture_explains_what_separate_ones_make_equal() {
        const ALL: [u32; 2] = [4000; 2];
        let (differs, equal) = (outcome(ALL, [300, 0]), outcome(ALL, [0, 0]));
        let close = outcome(ALL, [1, 0]);
        let check = |apart| excuse_apart("any", &differs, None, apart);
        assert_eq!(check((&equal, None)), Some(Excuse::OtherHalf));
        assert_eq!(check((&close, None)), None);
        let failed = Outcome {
            error: Some("no such texture".into()),
            ..outcome(ALL, [0, 0])
        };
        assert_eq!(check((&failed, None)), None);
        // Reading only the wrong half also looks right with separate textures.
        let wrong = outcome(ALL, [3900, 0]);
        assert_eq!(excuse_apart("any", &wrong, None, (&equal, None)), None);
        // An empty eye proves nothing.
        let empty = outcome([4000, 0], [0, 0]);
        assert_eq!(check((&empty, None)), None);
    }

    #[test]
    fn a_listed_shader_has_to_look_like_unitys() {
        const ALL: [u32; 2] = [4000; 2];
        let (name, most, _) = LISTED[0];
        let name = format!("123 {name} pass 0 []");
        let equal = outcome(ALL, [0, 0]);
        let check = |name: &str, pixels, unity: Option<&Outcome>| {
            let differs = outcome(ALL, [pixels, 0]);
            excuse_apart(name, &differs, unity, (&differs, None))
        };
        assert_eq!(check(&name, most, Some(&equal)), Some(Excuse::Listed));
        assert_eq!(check(&name, most + 1, Some(&equal)), None);
        assert_eq!(check(&name, most, Some(&outcome(ALL, [1, 0]))), None);
        assert_eq!(check(&name, most, None), None);
        assert_eq!(check("123 another pass 0 []", most, Some(&equal)), None);
        // It may only look like Unity's with separate textures.
        let differs = outcome(ALL, [most, 0]);
        let apart = (&differs, Some(&equal));
        assert_eq!(
            excuse_apart(&name, &differs, None, apart),
            Some(Excuse::Listed)
        );
    }

    #[test]
    fn other_settings_never_replace_a_difference() {
        assert!(is_blank(&outcome([0, 0], [0, 0])));
        assert!(is_blank(&outcome([0, 4000], [0, 0])), "one eye is enough");
        assert!(!is_blank(&outcome([0, 4000], [30, 0])));
        assert!(!is_blank(&outcome([4000, 4000], [0, 0])));
    }

    #[test]
    fn only_a_recorded_refusal_leaves_a_bundle_out() {
        let dir = env::temp_dir().join(format!("bundle-fairy-pairs-{}", std::process::id()));
        for kind in ["original", "converted", "single-pass"] {
            fs::create_dir_all(dir.join(kind)).unwrap();
        }
        let save = |kind: &str, name: &str| fs::write(dir.join(kind).join(name), b"").unwrap();
        save("original", "7041-0.bundle");
        save("converted", "7041-0.bundle");
        // It has several graphics APIs.
        save("original", "5033-0.bundle");
        assert_eq!(converted_pairs(&dir, "converted").unwrap().len(), 1);
        let missing = converted_pairs(&dir, "single-pass");
        fs::remove_dir_all(&dir).unwrap();
        let error = missing.unwrap_err().to_string();
        assert!(error.contains("7041"), "{error}");
    }

    #[test]
    fn a_full_test_needs_every_asset() {
        let dir = env::temp_dir().join(format!("bundle-fairy-complete-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        for name in ["1-ours.bundle", "2-pc.bundle", "3-ours.bundle", "4.whacker"] {
            fs::write(dir.join(name), b"").unwrap();
        }
        let check = |wanted: &[u32]| ensure_complete(&dir, "-ours.bundle", "quest", wanted);
        let (complete, partial) = (check(&[1, 3]), check(&[1, 2, 3, 4]));
        fs::remove_dir_all(&dir).unwrap();
        complete.unwrap();
        let error = partial.unwrap_err().to_string();
        assert!(error.contains("2 assets"), "{error}");
        assert!(
            error.contains("corpus quest` on the whole corpus"),
            "{error}"
        );
    }

    #[test]
    fn instances_have_settings_of_their_own() {
        let member = |name: &str, columns, offset| ShaderParameter {
            name: name.into(),
            component: 0,
            rows: 1,
            columns,
            is_matrix: 0,
            array_size: 0,
            offset,
        };
        let info = ConstantBufferInfo {
            name: "UnityInstancing_Props".into(),
            size: 64,
            parameters: Vec::new(),
            structs: vec![StructParameter {
                name: "PropsArray".into(),
                offset: 0,
                array_size: 2,
                size: 32,
                members: vec![member("_Color", 4, 0), member("_Glow", 1, 16)],
            }],
        };
        let scene = Scene {
            view: View::Both,
            seed: 0,
            depth: Depth::Forward,
            nudge: Nudge::Nothing,
            split: true,
        };
        let data = contents(&info, scene).unwrap();
        assert_ne!(data[..16], data[32..48], "_Color");
        assert_ne!(data[16..20], data[48..52], "_Glow");
    }

    #[test]
    fn each_instance_starts_on_a_row_of_its_own() {
        let glow = ShaderParameter {
            name: "_Glow".into(),
            component: 0,
            rows: 1,
            columns: 1,
            is_matrix: 0,
            array_size: 0,
            offset: 0,
        };
        // As Unity 2021 describes a struct of one number on Quest.
        let info = ConstantBufferInfo {
            name: "UnityInstancing_Props".into(),
            size: 8,
            parameters: Vec::new(),
            structs: vec![StructParameter {
                name: "PropsArray".into(),
                offset: 0,
                array_size: 2,
                size: 4,
                members: vec![glow],
            }],
        };
        let scene = Scene {
            view: View::Both,
            seed: 0,
            depth: Depth::Forward,
            nudge: Nudge::Nothing,
            split: true,
        };
        let data = contents(&info, scene).unwrap();
        assert_eq!(data.len(), 32);
        assert_eq!(data[4..16], [0; 12]);
        assert_ne!(data[16..20], [0; 4]);
    }

    #[test]
    fn instances_do_not_hide_each_other() {
        let matrix = |name: &str, instance| {
            let item = ShaderParameter {
                name: name.into(),
                component: 0,
                rows: 4,
                columns: 4,
                is_matrix: 1,
                array_size: 2,
                offset: 0,
            };
            let scene = Scene {
                view: View::Both,
                seed: 0,
                depth: Depth::Forward,
                nudge: Nudge::Nothing,
                split: true,
            };
            let bytes = values(&item, instance, scene);
            let words = bytes.as_chunks::<4>().0;
            words
                .iter()
                .copied()
                .map(f32::from_le_bytes)
                .collect::<Vec<_>>()
        };
        let first = matrix("unity_ObjectToWorldArray", 0);
        assert_eq!(first, matrix("unity_ObjectToWorld", 0));
        for instance in 0..2 {
            let to_world = matrix("unity_ObjectToWorldArray", instance);
            let to_object = matrix("unity_WorldToObjectArray", instance);
            for (row, column) in (0..4).flat_map(|row| (0..4).map(move |column| (row, column))) {
                let cell = |i: usize| to_object[i * 4 + row] * to_world[column * 4 + i];
                let sum: f32 = (0..4).map(cell).sum();
                let identity = f32::from(u8::from(row == column));
                assert!((sum - identity).abs() < 1e-6, "{instance}: {row}, {column}");
            }
        }
        let second = matrix("unity_ObjectToWorldArray", 1);
        // Another depth too, or faces towards the camera would still coincide.
        assert!((first[13] - second[13]).abs() > 0.5);
        assert!((first[14] - second[14]).abs() > 0.1);
    }

    #[test]
    fn a_draw_that_was_left_out_is_an_error_of_its_own_job() {
        let result = |name| {
            json!({"name": name, "error": null, "covered": [0, 0], "different": [0, 0],
                "largest": [0.0, 0.0], "between_eyes": 0})
        };
        let results = format!("{}\n{}\n{}\n", result("6"), result("7"), result("8"));
        let skipped = "[ERROR] Failed to create pipeline state: ..., marking PSO(8) as no-op";
        let printed = format!(
            "device: some\njob: 6\ncompared with:\njob: 7\r\n{skipped}\ncompared with:\r\n\
             job: 8\ncompared with:\n{skipped}\n"
        );
        let found = outcomes(&results, &printed).unwrap();
        let errors: Vec<_> = found.iter().map(|item| item.error.as_deref()).collect();
        let expected = [None, Some(ORIGINAL_NOT_COMPILED), Some(OTHER_NOT_COMPILED)];
        assert_eq!(errors, expected);
        assert!(outcomes(&results, skipped).is_err());
    }

    #[test]
    fn only_listed_originals_may_fail_to_compile() {
        let (shader, most) = UNCOMPILED[0];
        let name = format!("1 {shader} pass 1 []");
        let mut found = [0; UNCOMPILED.len()];
        assert!(!is_uncompiled(&name, OTHER_NOT_COMPILED, &mut found));
        assert!(!is_uncompiled(
            "1 Other pass 1 []",
            ORIGINAL_NOT_COMPILED,
            &mut found
        ));
        for _ in 0..most {
            assert!(is_uncompiled(&name, ORIGINAL_NOT_COMPILED, &mut found));
        }
        assert!(!is_uncompiled(&name, ORIGINAL_NOT_COMPILED, &mut found));
    }

    #[test]
    fn draws_the_primitive_that_a_geometry_shader_takes_in() {
        let takes = |primitive| Program {
            stage: Stage::Geometry,
            major: 4,
            minor: 0,
            instructions: vec![Instruction::Declaration(Declaration::GsInputPrimitive(
                primitive,
            ))],
        };
        assert_eq!(input_points(&takes(InputPrimitive::Point)).unwrap(), 1);
        assert_eq!(input_points(&takes(InputPrimitive::Triangle)).unwrap(), 3);
        assert!(input_points(&takes(InputPrimitive::Line)).is_err());
    }

    #[test]
    fn splits_triangles_only_where_one_renderer_draws_both_images() {
        let item = ShaderParameter {
            name: "_TessellationUniform".into(),
            component: 0,
            rows: 1,
            columns: 1,
            is_matrix: 0,
            array_size: 0,
            offset: 0,
        };
        let value = |seed, split| {
            let scene = Scene {
                view: View::Both,
                seed,
                depth: Depth::Reversed,
                nudge: Nudge::Nothing,
                split,
            };
            f32::from_le_bytes(values(&item, 0, scene)[..4].try_into().unwrap())
        };
        for seed in 0..8 {
            assert_eq!(value(seed, false), 1.0);
            assert!(value(seed, true) > 1.0);
        }
    }

    #[test]
    fn moves_the_image_of_single_eye_and_stereo_programs_alike() {
        let matrix = |name: &str, element, view, nudge| {
            let item = ShaderParameter {
                name: name.into(),
                component: 0,
                rows: 4,
                columns: 4,
                is_matrix: 1,
                array_size: 2,
                offset: 0,
            };
            let scene = Scene {
                view,
                seed: 0,
                depth: Depth::Reversed,
                nudge,
                split: true,
            };
            values(&item, element, scene)
        };
        // Where a point lands on the screen, from -1 to 1.
        let place = |matrix: &[u8], point: [f64; 4]| {
            let cell = |i: usize| f32::from_le_bytes(matrix[4 * i..4 * i + 4].try_into().unwrap());
            let row = |row| {
                (0..4)
                    .map(|i| f64::from(cell(4 * i + row)) * point[i])
                    .sum::<f64>()
            };
            [row(0) / row(3), row(1) / row(3)]
        };
        for eye in 0..2 {
            let single = View::Eye(eye, Layout::Separate);
            for (both, one, point) in [
                (
                    "unity_StereoMatrixVP",
                    "unity_MatrixVP",
                    [0.3, -0.2, 0.5, 1.0],
                ),
                (
                    "unity_StereoMatrixP",
                    "glstate_matrix_projection",
                    [0.3, -0.2, -3.5, 1.0],
                ),
            ] {
                let still = matrix(one, 0, single, Nudge::Nothing);
                assert_eq!(matrix(both, eye, View::Both, Nudge::Nothing), still);
                for (nudge, shift) in [
                    (Nudge::Settings, f64::from(NUDGE)),
                    (Nudge::SettingsAndImage, f64::from(SHIFT)),
                ] {
                    let moved = matrix(one, 0, single, nudge);
                    assert_eq!(matrix(both, eye, View::Both, nudge), moved);
                    // Renderers that draw upside down also round upside down.
                    let (from, to) = (place(&still, point), place(&moved, point));
                    for i in 0..2 {
                        let change = to[i] - from[i];
                        assert!((change - shift).abs() < shift / 10.0, "{one}: {change}");
                    }
                }
            }
        }
    }

    fn register(file: RegisterFile, components: Components) -> Operand {
        Operand {
            kind: OperandKind::Register {
                file,
                indices: match file {
                    RegisterFile::Null => Vec::new(),
                    _ => vec![Index::Immediate(3)],
                },
            },
            components,
            negate: false,
            absolute: false,
            precision: MinPrecision::Default,
        }
    }

    #[test]
    fn nudges_arithmetic_as_far_as_gpus_may_round_it() {
        let yz = Components::Mask(ComponentMask::from_bits(0b110));
        let target = || register(RegisterFile::Temp, yz);
        let source = || register(RegisterFile::Temp, Components::Swizzle(Component::ALL));
        let output = || register(RegisterFile::Output, yz);
        let null = || register(RegisterFile::Null, Components::None);
        let operation = |opcode, operands, saturate| {
            Instruction::Operation(Operation {
                saturate,
                ..Operation::new(opcode, operands)
            })
        };
        let temps = |count| Instruction::Declaration(Declaration::Temps(count));
        let scale = |target: Operand, value: Operand, by: [f32; 4], saturate| {
            let factor = Operand {
                kind: OperandKind::Immediate4(by.map(f32::to_bits)),
                ..source()
            };
            operation(Opcode::Mul, vec![target, value, factor], saturate)
        };
        let (up, down) = (1.0 + f32::EPSILON, 1.0 - f32::EPSILON);
        let spare = |components| Operand {
            kind: OperandKind::Register {
                file: RegisterFile::Temp,
                indices: vec![Index::Immediate(4)],
            },
            ..register(RegisterFile::Temp, components)
        };
        // Whether products are rounded before they are added is up to the GPU.
        // The program may only declare the components that the sum reads.
        let products = |source, read, by| {
            let target = spare(Components::Mask(ComponentMask::from_bits(read)));
            scale(target, source, by, false)
        };
        let nudged = || spare(Components::Swizzle(Component::ALL));

        let sine = operation(Opcode::Sincos, vec![target(), null(), source()], false);
        let cosine = operation(Opcode::Sincos, vec![null(), target(), source()], false);
        // As in `r3.yyyy`. Only a scalar operation can take `r3.y`.
        let scalar = register(RegisterFile::Temp, Components::Select(Component::Y));
        let repeated = register(RegisterFile::Temp, Components::Swizzle([Component::Y; 4]));
        let whole = operation(Opcode::Iadd, vec![target(), source(), source()], false);
        let dot = |first| operation(Opcode::Dp3, vec![target(), first, source()], true);
        let mad = |first| {
            operation(
                Opcode::Mad,
                vec![output(), first, source(), source()],
                false,
            )
        };
        let mut program = Program {
            stage: Stage::Pixel,
            major: 4,
            minor: 0,
            instructions: vec![
                temps(4),
                sine.clone(),
                cosine.clone(),
                dot(source()),
                whole.clone(),
                mad(scalar),
            ],
        };
        nudge_arithmetic(&mut program);
        let trigonometry = |nudge| scale(target(), source(), [1.0 + nudge; 4], false);
        let expected = [
            temps(5),
            // Instructions round in different directions, or the difference of
            // two results would not change.
            sine,
            trigonometry(-NUDGE),
            cosine,
            trigonometry(NUDGE),
            products(source(), 0b111, [down, up, down, up]),
            dot(nudged()),
            // Still at most 1, or `sqrt(1 - x)` would not be a number.
            scale(target(), source(), [down; 4], true),
            whole,
            products(repeated, 0b110, [up, down, up, down]),
            mad(nudged()),
        ];
        assert_eq!(program.instructions, expected);
        // Direct3D has to be able to read the result.
        let encoded = program.encode().unwrap();
        assert_eq!(Program::decode(&encoded).unwrap(), program);
    }

    #[test]
    fn nudges_textures_by_a_256th_of_a_texel() {
        // Two layers of two by two texels, which use two components.
        let layer = [[0.0, 0.0], [256.0, 0.0], [512.0, 0.0], [0.0, 256.0]];
        let layers = [layer, layer].concat();
        let mut data: Vec<f32> = layers
            .iter()
            .flat_map(|[r, g]| [*r, *g, 0.0, 0.0])
            .collect();
        nudge_texels(&mut data, 2, 2);
        let found: Vec<_> = data.chunks(4).map(|texel| [texel[0], texel[1]]).collect();
        // Each moves towards the texels to its right and below, if there are any.
        let layer = [[3.0, 0.0], [255.0, 1.0], [510.0, 1.0], [0.0, 256.0]];
        assert_eq!(found, [layer, layer].concat());
    }
}
