mod convert;
mod dxbc;
mod glsl;
mod pc;
mod quest;
mod render;
mod rewrite;
mod serialized;
mod unity;
mod urp;

use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::atomic::{AtomicUsize, Ordering},
    thread,
};

use anyhow::{Context, Result, bail, ensure};
use bundle_fairy::{Container, Limits, inspect};
use md5::{Digest, Md5};
use serde::Deserialize;

#[derive(Deserialize)]
struct Manifest {
    asset: Vec<Asset>,
}

#[derive(Deserialize)]
struct Asset {
    id: u32,
    name: String,
    kind: String,
    md5: String,
    url: String,
}

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["corpus", "fetch"] => for_each_asset(fetch),
        ["corpus", "check"] => {
            let result = for_each_asset(check);
            serialized::print_summary();
            result
        }
        ["ffi"] => ffi(),
        ["corpus", "rewrite"] => {
            rewrite::prepare()?;
            for_each_asset(|asset| rewrite::save(asset.id, &verified(asset)?))
        }
        ["corpus", "convert"] => {
            convert::prepare()?;
            let result = for_each_asset(|asset| convert::save(asset.id, &verified(asset)?));
            convert::print_summary();
            result
        }
        ["corpus", "quest"] => {
            quest::prepare()?;
            let result = for_each_asset(|asset| quest::check(asset.id, &verified(asset)?));
            quest::print_summary();
            result
        }
        ["corpus", "pc"] => {
            pc::prepare()?;
            let result = for_each_asset(|asset| pc::check(asset.id, &verified(asset)?));
            quest::print_summary();
            result
        }
        ["corpus", "urp"] => {
            urp::prepare()?;
            let result = for_each_asset(|asset| urp::check_asset(asset.id, &verified(asset)?));
            urp::print_summary();
            result
        }
        ["dxbc", dir] => dxbc::check(Path::new(dir)),
        ["glsl"] => glsl::check(),
        ["render"] => render::run(false),
        ["render", "pc"] => render::run_pc(""),
        ["render", "pc", "unity"] => render::run_pc_unity(),
        ["render", "pc", "only", name] => render::run_pc(name),
        ["render", "quest"] => render::run_quest(),
        ["render", "emit"] => render::run_emit(),
        ["render", "glsl"] => render::run_glsl(),
        ["render", "packed"] => render::run(true),
        ["render", "single-pass"] => render::run_single_pass(),
        ["unity", rest @ ..] => unity::run(rest),
        ["urp", "inspect"] => urp::inspect_demo(),
        ["urp", "survey"] => urp::survey_corpus(),
        _ => bail!(
            "usage: cargo xtask <corpus fetch | corpus check | corpus rewrite | corpus convert | corpus quest | corpus pc | ffi | dxbc DIR | glsl | render [packed | pc [unity | only NAME] | quest | emit | glsl | single-pass] | unity>"
        ),
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
}

fn path(asset: &Asset) -> PathBuf {
    root().join("corpus/files").join(asset.id.to_string())
}

/// Runs `work` on every asset, four at a time, and reports all failures.
fn for_each_asset(work: fn(&Asset) -> Result<()>) -> Result<()> {
    let manifest = fs::read_to_string(root().join("corpus/manifest.toml"))?;
    let assets = toml::from_str::<Manifest>(&manifest)?.asset;
    let (next, failed) = (AtomicUsize::new(0), AtomicUsize::new(0));
    thread::scope(|scope| {
        for _ in 0..4 {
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

fn verified(asset: &Asset) -> Result<Vec<u8>> {
    let bytes = fs::read(path(asset)).context("not fetched; run `cargo xtask corpus fetch`")?;
    let actual = format!("{:x}", Md5::digest(&bytes));
    ensure!(
        actual == asset.md5,
        "hash is {actual}, expected {}",
        asset.md5
    );
    Ok(bytes)
}

fn fetch(asset: &Asset) -> Result<()> {
    if verified(asset).is_ok() {
        return Ok(());
    }
    let path = path(asset);
    fs::create_dir_all(path.with_file_name(""))?;
    let status = Command::new("curl")
        .args(["-sSfLg", "--max-time", "60", "--retry", "2", "-o"])
        .arg(&path)
        .arg(asset.url.replace(' ', "%20").replace('#', "%23"))
        .status()?;
    ensure!(status.success(), "curl failed with {status}");
    verified(asset).map(drop)
}

fn check(asset: &Asset) -> Result<()> {
    let bytes = verified(asset)?;
    let found = inspect(&bytes, &Limits::default())?;
    let expected = match asset.kind.as_str() {
        "saber_saber" => Container::Bundle,
        "saber_whacker" => Container::Archive,
        other => bail!("unknown kind {other}"),
    };
    ensure!(found.container == expected, "unexpected {found:?}");
    ensure!(
        found.bundles.iter().all(|bundle| bundle.platform.is_some()),
        "unknown platform in {found:?}"
    );
    let rewritten = rewrite::check(&bytes)?;
    ensure!(
        rewritten == found.bundles.len(),
        "rewrote {rewritten} bundles of {found:?}"
    );
    serialized::check(&bytes)
}

/// Compiles and runs the C++ smoke test against the static library.
fn ffi() -> Result<()> {
    let root = root();
    run(Command::new("cargo")
        .args(["build", "--package", "bundle-fairy-ffi"])
        .current_dir(&root))?;
    let binary = root.join("target/debug/ffi-smoke");
    let mut compile = Command::new(env::var("CXX").unwrap_or_else(|_| "c++".into()));
    compile
        .args(["-std=c++17", "-Wall", "-Wextra", "-Werror", "-I"])
        .arg(root.join("heads/ffi/include"))
        .arg(root.join("heads/ffi/tests/smoke.cpp"))
        .arg(root.join("target/debug/libbundle_fairy.a"));
    if cfg!(target_os = "linux") {
        compile.args(["-lpthread", "-ldl", "-lm"]);
    }
    run(compile.arg("-o").arg(&binary))?;
    run(&mut Command::new(binary))
}

fn run(command: &mut Command) -> Result<()> {
    let status = command.status().with_context(|| format!("{command:?}"))?;
    ensure!(status.success(), "{command:?} failed with {status}");
    Ok(())
}
