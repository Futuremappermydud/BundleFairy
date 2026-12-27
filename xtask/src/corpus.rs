//! The assets pinned in `corpus/manifest.toml`, and what to expect of them.

use std::{
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    fmt::Write,
    fs,
    io::{Cursor, Read},
    path::PathBuf,
    process::Command,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Container, Conversion, Error, Limits, Platform, TargetProfile, inspect};
use bundle_fairy_unity::Bundle;
use md5::{Digest, Md5};
use serde::Deserialize;
use toml::value::Datetime;
use zip::ZipArchive;

use crate::{convert, pc, quest, rewrite, serialized, urp};

/// More would run out of memory before it ran out of processors.
const WORKERS: usize = 8;
/// Fewer, so as not to burden the sites that host the assets.
const DOWNLOADS: usize = 4;
/// The largest bundle to take out of a map.
const MAX_BUNDLE: u64 = 512 << 20;

#[derive(Deserialize)]
struct Manifest {
    asset: Vec<Asset>,
}

#[derive(Deserialize)]
pub struct Asset {
    /// BeatMods' number, or the CRC of a Vivify bundle's contents.
    pub id: u32,
    name: String,
    pub kind: String,
    uploaded: Datetime,
    #[serde(default)]
    rendering: String,
    md5: String,
    url: String,
    /// The bundle's name, if `url` is the zip of a whole map.
    inside: Option<String>,
    /// The BeatSaver key of the map that a bundle belongs to.
    map: Option<String>,
    /// Part of the reason why it cannot be converted, by target.
    #[serde(default)]
    refused: BTreeMap<String, String>,
}

impl Asset {
    fn path(&self) -> PathBuf {
        let files = crate::root().join("corpus/files");
        files.join(self.id.to_string())
    }

    fn is_chosen(&self, only: &[&str]) -> bool {
        let id = self.id.to_string();
        only.is_empty()
            || only
                .iter()
                .any(|name| [&id, &self.kind].contains(&&(*name).into()))
    }

    /// Whether it has a bundle for Quest.
    pub fn is_for_quest(&self) -> bool {
        self.kind == "saber_whacker" || self.rendering == "birp_multiview"
    }

    pub fn has_pc_bundle(&self) -> bool {
        self.rendering != "birp_multiview"
    }

    /// Whether the manifest says that it cannot be converted to a target.
    pub fn refuses(&self, target: &str) -> bool {
        self.refused.contains_key(target)
    }

    /// The file, if it is the one that was pinned.
    pub fn read(&self) -> Result<Vec<u8>> {
        let bytes = fs::read(self.path()).context("not fetched; run `cargo xtask corpus fetch`")?;
        let actual = format!("{:x}", Md5::digest(&bytes));
        ensure!(
            actual == self.md5,
            "hash is {actual}, expected {}",
            self.md5
        );
        Ok(bytes)
    }

    /// Converts `input`, which is this asset or was made from it. `None` if the
    /// manifest says that this target refuses it, and why.
    pub fn convert(&self, input: &[u8], target: &TargetProfile) -> Result<Option<Conversion>> {
        let result = bundle_fairy::convert(input, target, &Limits::default());
        let refusal = self.refused.get(target.id).map(String::as_str);
        let output = expect(result, refusal).context(target.id)?;
        if let Some(output) = &output {
            serialized::check_components(&output.bytes).context(target.id)?;
        }
        let outcome = output.as_ref().map_or("refused", |_| "converted");
        count(format!("{} {} {outcome}", target.id, self.kind));
        Ok(output)
    }
}

/// Counts by what they count, and notes about single assets.
static SUMMARY: Mutex<(BTreeMap<String, usize>, BTreeSet<String>)> =
    Mutex::new((BTreeMap::new(), BTreeSet::new()));

pub fn count(what: impl Into<String>) {
    if let Ok(mut summary) = SUMMARY.lock() {
        *summary.0.entry(what.into()).or_default() += 1;
    }
}

pub fn note(what: String) {
    if let Ok(mut summary) = SUMMARY.lock() {
        summary.1.insert(what);
    }
}

fn print_summary() {
    if let Ok(summary) = SUMMARY.lock() {
        for (what, count) in &summary.0 {
            println!("{count:6} {what}");
        }
        for note in &summary.1 {
            println!("  {note}");
        }
    }
}

/// Runs a corpus command on the assets that `only` names by id or kind, or on
/// all of them.
pub fn run(command: &str, only: &[&str]) -> Result<()> {
    let work: fn(&Asset, &[u8]) -> Result<()> = match command {
        "bench" => return bench(only),
        "fetch" => return for_each(only, DOWNLOADS, fetch),
        "describe" => {
            let only = if only.is_empty() {
                &["avatar_avatar"]
            } else {
                only
            };
            return for_each(only, WORKERS, describe);
        }
        "check" => check,
        "rewrite" => rewrite::save,
        "convert" => convert::save,
        "quest" => quest::check,
        "pc" => pc::check,
        "urp" => urp::check,
        other => bail!("unknown corpus command {other}"),
    };
    match command {
        "rewrite" => rewrite::prepare()?,
        "convert" => convert::prepare()?,
        "quest" => quest::prepare()?,
        "pc" => pc::prepare()?,
        "urp" => urp::prepare()?,
        _ => {}
    }
    let result = for_each(only, WORKERS, |asset| work(asset, &asset.read()?));
    print_summary();
    if command == "check" {
        serialized::print_summary();
    }
    result
}

/// Describes a PC avatar, and says how a mod would drive it.
fn describe(asset: &Asset) -> Result<()> {
    let avatar = bundle_fairy::describe_avatar(&asset.read()?, &Limits::default())?;
    let found = avatar.description;
    let rig = found.rig.map_or("floating".to_string(), |rig| {
        let targets = rig.targets.len();
        format!("rigged, {} bones, {targets} targets", rig.bones.len())
    });
    let cover = if avatar.cover_png.is_some() {
        "cover"
    } else {
        "no cover"
    };
    println!("{} {}: {rig}, {cover}", asset.id, found.name);
    Ok(())
}

/// Measure the engine alone, one conversion at a time so other workers
/// cannot affect the timings or the process's peak resident size.
fn bench(args: &[&str]) -> Result<()> {
    let [target, only @ ..] = args else {
        bail!("usage: cargo xtask corpus bench TARGET [ID or KIND...]");
    };
    let target = TargetProfile::by_id(target)?;
    let assets = choose(assets()?, only)?;
    let limits = Limits::default();
    let (mut count, mut elapsed, mut bytes) = (0, Duration::ZERO, 0u64);
    println!("id\tms\tinput_bytes\toutput_bytes\tresult");
    for asset in assets {
        let input = asset.read()?;
        let start = Instant::now();
        let result = bundle_fairy::convert(&input, target, &limits);
        let took = start.elapsed();
        let refusal = asset.refused.get(target.id).map(String::as_str);
        let (size, status) = match expect(result, refusal).with_context(|| asset.id.to_string())? {
            Some(output) => {
                count += 1;
                elapsed += took;
                bytes += output.bytes.len() as u64;
                let status = if input == output.bytes {
                    "unchanged"
                } else {
                    "converted"
                };
                (output.bytes.len(), status)
            }
            None => (0, "refused"),
        };
        let ms = took.as_secs_f64() * 1000.0;
        println!("{}\t{ms:.3}\t{}\t{size}\t{status}", asset.id, input.len());
    }
    eprintln!("{count} successful, including unchanged, in {elapsed:.3?}, {bytes} bytes");
    Ok(())
}

pub fn assets() -> Result<Vec<Asset>> {
    let manifest = fs::read_to_string(crate::root().join("corpus/manifest.toml"))?;
    Ok(toml::from_str::<Manifest>(&manifest)?.asset)
}

/// The ids of some assets.
pub fn ids(is_wanted: impl Fn(&Asset) -> bool) -> Result<Vec<u32>> {
    let assets = assets()?.into_iter().filter(is_wanted);
    Ok(assets.map(|asset| asset.id).collect())
}

/// The PC bundle for instanced stereo that Unity made from the same project as a
/// Quest bundle of a map.
pub fn unitys_pc_version(quest: &Asset) -> Result<Option<Asset>> {
    if quest.map.is_none() || quest.rendering != "birp_multiview" {
        return Ok(None);
    }
    let mut others = assets()?.into_iter();
    Ok(others.find(|other| other.map == quest.map && other.rendering == "birp_spi"))
}

/// Pairs of PC bundles that Unity made from one project, one for single-pass
/// and one for instanced stereo. Both ways round, by id.
pub fn twins() -> Result<BTreeMap<u32, u32>> {
    let assets = assets()?;
    let mut found = BTreeMap::new();
    for one in assets.iter().filter(|one| one.rendering == "birp_sp") {
        let mut others = assets.iter().filter(|other| other.rendering == "birp_spi");
        if one.map.is_some()
            && let Some(other) = others.find(|other| other.map == one.map)
        {
            found.extend([(one.id, other.id), (other.id, one.id)]);
        }
    }
    Ok(found)
}

/// The assets that `only` names by id or kind, or all of them.
fn choose(mut assets: Vec<Asset>, only: &[&str]) -> Result<Vec<Asset>> {
    for name in only {
        let is_known = assets.iter().any(|asset| asset.is_chosen(&[name]));
        ensure!(is_known, "no asset is {name}");
    }
    assets.retain(|asset| asset.is_chosen(only));
    Ok(assets)
}

/// Runs `work` on several assets at a time, and reports all failures.
fn for_each(
    only: &[&str],
    workers: usize,
    work: impl Fn(&Asset) -> Result<()> + Sync,
) -> Result<()> {
    let mut assets = choose(assets()?, only)?;
    // Largest first, so that no thread is left alone with a big one at the end.
    assets.sort_by_key(|asset| Reverse(fs::metadata(asset.path()).map_or(0, |file| file.len())));
    let workers = thread::available_parallelism().map_or(workers, |count| count.get().min(workers));
    let (next, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    thread::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(|| {
                while let Some(asset) = assets.get(next.fetch_add(1, Ordering::Relaxed)) {
                    if let Err(error) = work(asset) {
                        failed.fetch_add(1, Ordering::Relaxed);
                        eprintln!("{} {}: {error:#}", asset.id, asset.name);
                    }
                }
            });
        }
    });
    let failed = failed.into_inner();
    println!("{} of {} assets ok", assets.len() - failed, assets.len());
    ensure!(failed == 0, "{failed} assets failed");
    Ok(())
}

fn fetch(asset: &Asset) -> Result<()> {
    if asset.read().is_ok() {
        return Ok(());
    }
    let path = asset.path();
    fs::create_dir_all(path.with_file_name(""))?;
    let download = match asset.inside {
        Some(_) => path.with_extension("zip"),
        None => path.clone(),
    };
    let status = Command::new("curl")
        .args(["-sSfLg", "--max-time", "300", "--retry", "2", "-o"])
        .arg(&download)
        .arg(escape(&asset.url))
        .status()?;
    ensure!(status.success(), "curl failed with {status}");
    if let Some(name) = &asset.inside {
        let bundle = unzip(&fs::read(&download)?, name, MAX_BUNDLE);
        fs::remove_file(&download)?;
        fs::write(&path, bundle?)?;
    }
    asset.read().map(drop)
}

/// One file out of a zip, if it is no larger than `limit`.
fn unzip(archive: &[u8], name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut archive = ZipArchive::new(Cursor::new(archive))?;
    let file = archive.by_name(name).with_context(|| name.to_owned())?;
    let mut data = Vec::new();
    file.take(limit + 1).read_to_end(&mut data)?;
    ensure!(data.len() as u64 <= limit, "{name} is over {limit} bytes");
    Ok(data)
}

fn check(asset: &Asset, bytes: &[u8]) -> Result<()> {
    let found = inspect(bytes, &Limits::default())?;
    ensure!(
        found.container == container(&asset.kind)?,
        "unexpected {found:?}"
    );
    let year = asset.uploaded.date.context("no upload date")?.year;
    count(format!("{} uploaded in {year}", asset.kind));
    for bundle in &found.bundles {
        let platform = bundle.platform.context("unknown platform")?;
        let mut version = bundle.unity_version.split('.');
        let family = [version.next(), version.next()].map(Option::unwrap_or_default);
        let family = family.join(".");
        count(format!("{} {platform:?} Unity {family}", asset.kind));
    }
    let mut platforms = found.bundles.iter().map(|bundle| bundle.platform);
    ensure!(
        asset.is_for_quest() == platforms.any(|found| found == Some(Platform::Android)),
        "the manifest is wrong about whether it is for Quest"
    );
    if asset.kind == "map_vivify" {
        let crc = crc(bytes)?;
        ensure!(crc == asset.id, "the CRC of its contents is {crc}");
    }
    let rewritten = rewrite::check(bytes)?;
    ensure!(
        rewritten == found.bundles.len(),
        "rewrote {rewritten} bundles of {found:?}"
    );
    serialized::check(bytes)
}

/// The CRC that Unity checks when it loads a bundle, over what is in it. How the
/// bundle is compressed does not matter.
fn crc(bundle: &[u8]) -> Result<u32> {
    let bundle = Bundle::parse(bundle, &Limits::default())?;
    let mut crc = crc32fast::Hasher::new();
    for file in &bundle.files {
        crc.update(bundle.contents(file));
    }
    Ok(crc.finalize())
}

fn container(kind: &str) -> Result<Container> {
    Ok(match kind {
        "saber_saber" | "note_bloq" | "platform_plat" | "avatar_avatar" => Container::Bundle,
        "saber_whacker" => Container::Archive,
        // One bundle out of a map. The others are BeatMods' names.
        "map_vivify" => Container::Bundle,
        other => bail!("unknown kind {other}"),
    })
}

/// Tells a refusal that `refusal` describes from anything unexpected, which
/// includes a conversion that starts to work.
pub fn expect<T>(result: Result<T, Error>, refusal: Option<&str>) -> Result<Option<T>> {
    match (result, refusal) {
        (Ok(output), None) => Ok(Some(output)),
        (Ok(_), Some(refusal)) => bail!("converts now, but should be refused: {refusal}"),
        (Err(Error::Unsupported(why) | Error::LimitExceeded(why)), Some(refusal))
            if why.contains(refusal) =>
        {
            Ok(None)
        }
        (Err(error), _) => Err(error.into()),
    }
}

/// BeatMods gives addresses with spaces and other characters left as they are.
fn escape(url: &str) -> String {
    let mut escaped = String::new();
    for byte in url.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:!$&'()*+,;=@".contains(&byte) {
            escaped.push(byte.into());
        } else {
            // Writing to a string cannot fail.
            let _ = write!(escaped, "%{byte:02X}");
        }
    }
    escaped
}

#[cfg(test)]
mod tests {
    use bundle_fairy::TargetProfile;

    use super::*;

    #[test]
    fn the_manifest_is_valid() {
        let assets = assets().unwrap();
        let ids: BTreeSet<_> = assets.iter().map(|asset| asset.id).collect();
        assert_eq!(ids.len(), assets.len(), "an id appears twice");
        for asset in &assets {
            container(&asset.kind).unwrap();
            for target in asset.refused.keys() {
                TargetProfile::by_id(target).unwrap();
            }
        }
    }

    #[test]
    fn a_map_has_a_pc_bundle_for_each_stereo_mode() {
        let twins = twins().unwrap();
        assert_eq!(twins.get(&1425085518), Some(&4138626019));
        assert_eq!(twins.get(&4138626019), Some(&1425085518));
        assert_eq!(twins.get(&78650609), None, "that one is for Quest");
    }

    #[test]
    fn only_the_recorded_refusal_is_expected() {
        let refused = |why: &str| Err::<(), _>(Error::Unsupported(why.into()));
        assert!(matches!(expect(Ok(()), None), Ok(Some(()))));
        let known = Some("geometry shader");
        assert!(matches!(
            expect(refused("a geometry shader"), known),
            Ok(None)
        ));
        assert!(expect(refused("tessellation"), known).is_err());
        assert!(expect(refused("a geometry shader"), None).is_err());
        assert!(expect(Ok(()), known).is_err(), "it works now");
        let broken = Err::<(), _>(Error::Malformed("geometry shader".into()));
        assert!(
            expect(broken, known).is_err(),
            "that is a bug, not a refusal"
        );
    }

    #[test]
    fn chooses_assets_by_id_or_kind() {
        let asset: Asset = toml::from_str(
            "id = 7\nname = ''\nkind = 'note_bloq'\nuploaded = 2020-01-01\nmd5 = ''\nurl = ''",
        )
        .unwrap();
        assert!(asset.is_chosen(&[]));
        assert!(asset.is_chosen(&["saber_saber", "7"]));
        assert!(asset.is_chosen(&["note_bloq"]));
        assert!(!asset.is_chosen(&["77", "note"]));
    }

    #[test]
    fn every_name_must_match_an_asset() {
        let count = |only: &[&str]| choose(assets().unwrap(), only).map(|found| found.len());
        assert_eq!(count(&["7041", "7919"]).unwrap(), 2);
        assert!(count(&["note_bloq"]).unwrap() > 1);
        let error = count(&["7041", "note_blok"]).unwrap_err().to_string();
        assert!(error.contains("note_blok"), "{error}");
    }

    #[test]
    fn takes_one_bundle_out_of_a_map() {
        let mut zip = zip::ZipWriter::new(std::io::Cursor::new(Vec::new()));
        let options = zip::write::SimpleFileOptions::default();
        for (name, data) in [("Info.dat", b"{}".as_slice()), ("a.vivify", b"bundle")] {
            zip.start_file(name, options).unwrap();
            std::io::Write::write_all(&mut zip, data).unwrap();
        }
        let archive = zip.finish().unwrap().into_inner();
        assert_eq!(unzip(&archive, "a.vivify", 6).unwrap(), b"bundle");
        assert!(unzip(&archive, "a.vivify", 5).is_err(), "too large");
        assert!(unzip(&archive, "b.vivify", 6).is_err());
    }

    #[test]
    fn escapes_what_an_address_cannot_hold() {
        assert_eq!(
            escape("https://beatmods.com/files/1/T&R [é] #1?50%.saber"),
            "https://beatmods.com/files/1/T&R%20%5B%C3%A9%5D%20%231%3F50%25.saber"
        );
    }
}
