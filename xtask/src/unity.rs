//! Loads bundles in a real Unity editor. See `harness/README.md`.

use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs,
    io::{Cursor, Read},
    path::{Path, PathBuf},
    process::Command,
    thread,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Limits, inspect};
use serde::Serialize;
use serde_json::{Value, json};
use zip::ZipArchive;

const USAGE: &str = "usage: cargo xtask unity <files or dirs...>
       cargo xtask unity compare <original> <rewritten>";

/// The first import of the project can take minutes, and so can a huge bundle.
const STALL: Duration = Duration::from_secs(600);

/// One bundle to load, and in time what Unity made of it.
#[derive(Serialize)]
struct Entry {
    source: PathBuf,
    /// Path inside a `.whacker`.
    #[serde(skip_serializing_if = "Option::is_none")]
    member: Option<String>,
    #[serde(skip)]
    bundle: PathBuf,
    /// Read by BundleFairy, not Unity. Null if BundleFairy cannot parse the bundle.
    unity_version: Value,
    platform: Value,
    /// Null if the editor crashed or hung on this bundle.
    result: Value,
}

impl Entry {
    fn label(&self) -> String {
        let source = self.source.file_name().unwrap_or_default();
        let source = source.to_string_lossy();
        match &self.member {
            Some(member) => format!("{source}:{member}"),
            None => source.into_owned(),
        }
    }

    /// Why this bundle did not fully load, if it did not.
    fn failure(&self) -> Option<String> {
        let result = &self.result;
        if result.is_null() {
            return Some("the editor crashed or hung".into());
        }
        let exception = result["exception"].as_str().unwrap_or_default();
        if !exception.is_empty() {
            return Some(exception.lines().next().unwrap_or_default().into());
        }
        if result["loaded"] != true {
            return Some(format!("did not load: {}", result["errors"]));
        }
        let count = |field: &str| result[field].as_array().map_or(0, Vec::len);
        if count("assets") == 0 {
            return Some("has no assets".into());
        }
        let (prefabs, instantiated) = (count("prefabs"), &result["instantiated"]);
        if *instantiated != prefabs {
            return Some(format!(
                "{instantiated} of {prefabs} prefabs could be instantiated"
            ));
        }
        None
    }

    /// The first line of each error that Unity logged.
    fn errors(&self) -> BTreeSet<&str> {
        let errors = self.result.get("errors").and_then(Value::as_array);
        let errors = errors.into_iter().flatten().filter_map(Value::as_str);
        errors.filter_map(|error| error.lines().next()).collect()
    }

    fn compared(&self) -> Value {
        let mut result = self.result.clone();
        if let Some(fields) = result.as_object_mut() {
            fields.remove("path");
        }
        json!({
            "unity_version": self.unity_version,
            "platform": self.platform,
            "result": result,
        })
    }
}

pub fn run(args: &[&str]) -> Result<()> {
    match args {
        [] => bail!(USAGE),
        ["compare", original, rewritten] => compare(original.as_ref(), rewritten.as_ref()),
        ["compare", ..] => bail!(USAGE),
        inputs => {
            let work = work_dir()?;
            let mut entries = Vec::new();
            for input in inputs {
                collect(input.as_ref(), &work, &mut entries)?;
            }
            load(&mut entries, &work, "report.json")?;
            summarize(&entries)
        }
    }
}

fn compare(original: &Path, rewritten: &Path) -> Result<()> {
    let work = work_dir()?;
    let mut entries = Vec::new();
    collect(original, &work, &mut entries)?;
    let split = entries.len();
    collect(rewritten, &work, &mut entries)?;
    load(&mut entries, &work, "compare.json")?;

    let (originals, rewrites) = entries.split_at(split);
    let failed = if original.is_file() && rewritten.is_file() {
        // The two files may have different names, but not their members.
        pair(originals, rewrites, |entry| {
            entry.member.clone().unwrap_or_default()
        })
    } else {
        pair(originals, rewrites, Entry::label)
    };
    println!("{} of {split} bundles match", split - failed.min(split));
    ensure!(
        failed == 0,
        "{failed} bundles differ or could not be compared"
    );
    Ok(())
}

/// Prints the differences between bundles with equal keys, and counts failures.
fn pair(originals: &[Entry], rewrites: &[Entry], key: fn(&Entry) -> String) -> usize {
    let mut rewrites: BTreeMap<String, &Entry> =
        rewrites.iter().map(|entry| (key(entry), entry)).collect();
    let mut failed = 0;
    for original in originals {
        let mut problems = Vec::new();
        match rewrites.remove(&key(original)) {
            None => problems.push("no rewritten bundle".into()),
            Some(rewritten) => {
                // Two bundles that fail alike would otherwise count as equal.
                if let Some(failure) = original.failure() {
                    problems.push(format!("original: {failure}"));
                }
                if let Some(failure) = rewritten.failure() {
                    problems.push(format!("rewritten: {failure}"));
                }
                differences(
                    "",
                    &original.compared(),
                    &rewritten.compared(),
                    &mut problems,
                );
            }
        }
        if !problems.is_empty() {
            failed += 1;
            println!("{}", original.label());
            for problem in problems.iter().take(20) {
                println!("  {problem}");
            }
            if problems.len() > 20 {
                println!("  and {} more", problems.len() - 20);
            }
        }
    }
    for label in rewrites.keys() {
        println!("{label}\n  no original bundle");
    }
    failed + rewrites.len()
}

fn differences(path: &str, a: &Value, b: &Value, found: &mut Vec<String>) {
    match (a, b) {
        (Value::Object(a), Value::Object(b)) => {
            let mut keys: Vec<_> = a.keys().chain(b.keys()).collect();
            keys.sort();
            keys.dedup();
            for key in keys {
                let (a, b) = (a.get(key), b.get(key));
                let path = format!("{path}.{key}");
                differences(
                    &path,
                    a.unwrap_or(&Value::Null),
                    b.unwrap_or(&Value::Null),
                    found,
                );
            }
        }
        (Value::Array(a), Value::Array(b)) if a.len() == b.len() => {
            for (index, (a, b)) in a.iter().zip(b).enumerate() {
                differences(&format!("{path}[{index}]"), a, b, found);
            }
        }
        (Value::Array(a), Value::Array(b)) => {
            found.push(format!("{path}: {} items became {}", a.len(), b.len()));
        }
        _ if a != b => found.push(format!("{path}: {a} became {b}")),
        _ => {}
    }
}

fn work_dir() -> Result<PathBuf> {
    let work = crate::root().canonicalize()?.join("target/unity");
    let bundles = work.join("bundles");
    if bundles.exists() {
        fs::remove_dir_all(&bundles)?;
    }
    fs::create_dir_all(&bundles)?;
    Ok(work)
}

/// Adds the bundles in a file, or in every file of a directory.
fn collect(input: &Path, work: &Path, entries: &mut Vec<Entry>) -> Result<()> {
    let input = input
        .canonicalize()
        .with_context(|| input.display().to_string())?;
    let mut files = vec![input.clone()];
    if input.is_dir() {
        files.clear();
        for item in fs::read_dir(&input)? {
            let path = item?.path();
            let hidden = path.file_name().and_then(OsStr::to_str);
            if path.is_file() && !hidden.is_some_and(|name| name.starts_with('.')) {
                files.push(path);
            }
        }
        files.sort();
    }
    ensure!(!files.is_empty(), "{} has no files", input.display());
    for file in files {
        let bytes = fs::read(&file)?;
        if bytes.starts_with(b"PK\x03\x04") {
            unpack(&file, &bytes, work, entries)
                .with_context(|| format!("cannot unpack {}", file.display()))?;
        } else {
            entries.push(entry(file.clone(), None, file, &bytes));
        }
    }
    Ok(())
}

/// Copies the bundles out of a `.whacker`. Member names are never used as paths.
fn unpack(file: &Path, bytes: &[u8], work: &Path, entries: &mut Vec<Entry>) -> Result<()> {
    let mut archive = ZipArchive::new(Cursor::new(bytes))?;
    let mut remaining = Limits::default().max_unpacked_bytes;
    let before = entries.len();
    for index in 0..archive.len() {
        let member = archive.by_index(index)?;
        let name = member.name().to_owned();
        let mut bytes = Vec::new();
        member
            .take(remaining.saturating_add(1))
            .read_to_end(&mut bytes)?;
        remaining = remaining
            .checked_sub(bytes.len() as u64)
            .context("archive is too large")?;
        if bytes.starts_with(b"Unity") {
            let bundle = work.join("bundles").join(entries.len().to_string());
            fs::write(&bundle, &bytes)?;
            entries.push(entry(file.to_owned(), Some(name), bundle, &bytes));
        }
    }
    ensure!(entries.len() > before, "archive contains no Unity bundle");
    Ok(())
}

fn entry(source: PathBuf, member: Option<String>, bundle: PathBuf, bytes: &[u8]) -> Entry {
    let info = inspect(bytes, &Limits::default())
        .ok()
        .and_then(|found| found.bundles.into_iter().next());
    Entry {
        source,
        member,
        bundle,
        unity_version: json!(info.as_ref().map(|info| &info.unity_version)),
        platform: json!(info.as_ref().map(|info| info.platform)),
        result: Value::Null,
    }
}

/// Fills in every result, and writes them to `target/unity/<name>`. If a bundle
/// takes the editor down, a new one carries on with the next bundle.
fn load(entries: &mut [Entry], work: &Path, name: &str) -> Result<()> {
    let start = Instant::now();
    let editor = editor()?;
    let mut environment = Value::Null;
    let mut done = 0;
    while let Some(pending) = entries.get_mut(done..).filter(|rest| !rest.is_empty()) {
        let output = launch(&editor, pending, work)?;
        environment = output.environment;
        let finished = output.results.len();
        for (entry, result) in pending.iter_mut().zip(output.results) {
            ensure!(
                result.get("path").and_then(Value::as_str).map(Path::new) == Some(&entry.bundle),
                "results are out of order"
            );
            entry.result = result;
        }
        // The next bundle was started but not finished, so it stays null.
        done += finished + usize::from(finished < pending.len());
    }
    let report = work.join(name);
    let json = json!({ "environment": environment, "bundles": entries });
    fs::write(&report, serde_json::to_string_pretty(&json)?)?;
    println!(
        "{} bundles in {:.0}s; details in {}",
        entries.len(),
        start.elapsed().as_secs_f32(),
        report.display()
    );
    Ok(())
}

struct Output {
    environment: Value,
    results: Vec<Value>,
    started: usize,
}

fn launch(editor: &Path, pending: &[Entry], work: &Path) -> Result<Output> {
    let (input, output, log) = (
        work.join("input.txt"),
        work.join("output.jsonl"),
        work.join("editor.log"),
    );
    let mut list = String::new();
    for entry in pending {
        let path = entry.bundle.to_str().context("path is not UTF-8")?;
        ensure!(!path.contains(['\n', '\r']), "path has a line break");
        list.push_str(path);
        list.push('\n');
    }
    fs::write(&input, list)?;
    fs::write(&output, "")?;

    let mut child = Command::new(editor)
        .arg("-batchmode")
        .arg("-projectPath")
        .arg(project())
        .args(["-executeMethod", "BundleHarness.Run", "-harnessInput"])
        .arg(&input)
        .arg("-harnessOutput")
        .arg(&output)
        .arg("-logFile")
        .arg(&log)
        .spawn()
        .with_context(|| editor.display().to_string())?;
    let (mut size, mut progress) = (0, Instant::now());
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status.to_string();
        }
        let now = fs::metadata(&output)?.len();
        if now != size {
            (size, progress) = (now, Instant::now());
        }
        if progress.elapsed() > STALL {
            child.kill()?;
            child.wait()?;
            break format!("no progress for {}s", STALL.as_secs());
        }
        thread::sleep(Duration::from_millis(200));
    };

    let parsed = parse(&String::from_utf8_lossy(&fs::read(&output)?));
    if parsed.results.len() == pending.len() {
        return Ok(parsed);
    }
    if parsed.started == parsed.results.len() {
        // Not a bundle's fault: a licence, compile error or project lock.
        let text = String::from_utf8_lossy(&fs::read(&log).unwrap_or_default()).into_owned();
        let lines: Vec<_> = text.lines().collect();
        let tail = lines.get(lines.len().saturating_sub(20)..).unwrap_or(&[]);
        bail!(
            "the editor stopped ({status}) without starting a bundle; see {}\n{}",
            log.display(),
            tail.join("\n")
        );
    }
    let kept = log.with_file_name(format!("crash-{}.log", pending.len()));
    fs::copy(&log, &kept)?;
    eprintln!("the editor stopped ({status}); log in {}", kept.display());
    Ok(parsed)
}

fn parse(output: &str) -> Output {
    let mut parsed = Output {
        environment: Value::Null,
        results: Vec::new(),
        started: 0,
    };
    // A crash can cut the last line short, so skip what does not parse.
    for line in output.lines() {
        let Ok(value) = serde_json::from_str::<Value>(line) else {
            continue;
        };
        match value.get("kind").and_then(Value::as_str) {
            Some("environment") => parsed.environment = value,
            Some("begin") => parsed.started += 1,
            Some("result") => parsed.results.push(value),
            _ => {}
        }
    }
    parsed
}

fn project() -> PathBuf {
    let root = crate::root();
    root.canonicalize().unwrap_or(root).join("harness/unity")
}

/// `UNITY_EDITOR`, or the project's version in Unity Hub's default folder.
fn editor() -> Result<PathBuf> {
    if let Some(editor) = env::var_os("UNITY_EDITOR") {
        return Ok(editor.into());
    }
    let versions = fs::read_to_string(project().join("ProjectSettings/ProjectVersion.txt"))?;
    let version = versions
        .lines()
        .find_map(|line| line.strip_prefix("m_EditorVersion: "))
        .context("ProjectVersion.txt has no version")?
        .trim();
    let editor = if cfg!(target_os = "macos") {
        PathBuf::from("/Applications/Unity/Hub/Editor")
            .join(version)
            .join("Unity.app/Contents/MacOS/Unity")
    } else if cfg!(windows) {
        PathBuf::from("C:/Program Files/Unity/Hub/Editor")
            .join(version)
            .join("Editor/Unity.exe")
    } else {
        PathBuf::from(env::var_os("HOME").unwrap_or_default())
            .join("Unity/Hub/Editor")
            .join(version)
            .join("Editor/Unity")
    };
    ensure!(
        editor.is_file(),
        "no editor at {}; install Unity {version} or set UNITY_EDITOR",
        editor.display()
    );
    Ok(editor)
}

fn summarize(entries: &[Entry]) -> Result<()> {
    let mut groups: BTreeMap<(&str, &str), (usize, usize)> = BTreeMap::new();
    let (mut failed, mut errors, mut warnings, mut missing) = (0, 0, 0, 0);
    let mut shaders = (0, 0);
    let len = |value: &Value| value.as_array().map_or(0, Vec::len);
    for entry in entries {
        let failure = entry.failure();
        let group = groups
            .entry((
                entry.platform.as_str().unwrap_or("unknown"),
                entry.unity_version.as_str().unwrap_or("unknown"),
            ))
            .or_default();
        group.0 += usize::from(failure.is_none());
        group.1 += 1;
        if let Some(failure) = failure {
            failed += 1;
            println!("FAILED {}: {failure}", entry.label());
        }
        // Some originals log errors as well, so this is no failure by itself.
        for error in entry.errors() {
            println!("logged by {}: {error}", entry.label());
        }
        let result = &entry.result;
        errors += usize::from(len(&result["errors"]) > 0);
        warnings += usize::from(len(&result["warnings"]) > 0);
        let scripts = result.pointer("/hierarchy/missingScripts");
        missing += usize::from(scripts.and_then(Value::as_u64) > Some(0));
        for shader in result["shaders"].as_array().into_iter().flatten() {
            shaders.0 += usize::from(shader["isSupported"] == true);
            shaders.1 += 1;
        }
    }
    for ((platform, version), (loaded, total)) in groups {
        println!("{platform:<8} {version:<14} {loaded} of {total} loaded");
    }
    println!(
        "bundles with errors: {errors}, warnings: {warnings}, missing scripts: {missing}\n\
         shaders with a usable subshader here: {} of {} (fallbacks count; not a rendering test)",
        shaders.0, shaders.1
    );
    println!("{} of {} loaded", entries.len() - failed, entries.len());
    ensure!(failed == 0, "{failed} bundles failed");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bundle_without_a_result_is_seen_as_started() {
        let output = parse(
            "{\"kind\":\"environment\"}\n{\"kind\":\"begin\"}\n{\"kind\":\"result\"}\n\
             {\"kind\":\"begin\"}\n{\"kind\":\"resu",
        );
        assert_eq!((output.started, output.results.len()), (2, 1));
    }

    #[test]
    fn differences_name_the_field() {
        let mut found = Vec::new();
        let a = json!({ "same": 1, "list": [1, 2], "gone": "x", "sized": [1] });
        let b = json!({ "same": 1, "list": [1, 3], "sized": [] });
        differences("", &a, &b, &mut found);
        assert_eq!(
            found,
            [
                ".gone: \"x\" became null",
                ".list[1]: 2 became 3",
                ".sized: 1 items became 0"
            ]
        );
    }

    fn entry_with(result: Value) -> Entry {
        let mut entry = entry("a".into(), None, "a".into(), b"");
        entry.result = result;
        entry
    }

    fn loaded(prefabs: &[&str], instantiated: usize) -> Value {
        json!({
            "loaded": true, "assets": [{ "type": "Material" }],
            "prefabs": prefabs, "instantiated": instantiated,
        })
    }

    #[test]
    fn every_prefab_must_be_instantiated() {
        let failure = |result| entry_with(result).failure();
        assert_eq!(failure(loaded(&["_CustomSaber"], 1)), None);
        assert_eq!(
            failure(loaded(&["Sky", "Floor"], 1)).unwrap(),
            "1 of 2 prefabs could be instantiated"
        );
        // Some bundles of Vivify maps only have materials.
        assert_eq!(failure(loaded(&[], 0)), None);
        let empty = json!({ "loaded": true, "assets": [], "prefabs": [], "instantiated": 0 });
        assert_eq!(failure(empty).unwrap(), "has no assets");
    }

    #[test]
    fn lists_each_logged_error_once() {
        let entry = entry_with(json!({ "errors": ["b\nat x", "a", "b\nat y"] }));
        assert_eq!(entry.errors(), BTreeSet::from(["a", "b"]));
        assert!(entry_with(json!({})).errors().is_empty());
    }

    #[test]
    fn only_the_path_may_differ() {
        let result = |path: &str, bundle: &str| {
            let mut result = loaded(&["_CustomSaber"], 1);
            result["path"] = path.into();
            result["bundleName"] = bundle.into();
            entry_with(result)
        };
        let count = |a, b| pair(&[a], &[b], Entry::label);
        assert_eq!(count(result("a", "x"), result("b", "x")), 0);
        assert_eq!(count(result("a", "x"), result("a", "y")), 1);
    }

    #[test]
    fn equal_failures_do_not_match() {
        let count = |result: Value| {
            let (a, b) = (entry_with(result.clone()), entry_with(result));
            pair(&[a], &[b], Entry::label)
        };
        assert_eq!(count(Value::Null), 1);
        assert_eq!(count(json!({ "loaded": false })), 1);
    }
}
