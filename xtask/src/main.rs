mod convert;
mod corpus;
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
    env,
    path::{Path, PathBuf},
    process::Command,
};

use anyhow::{Context, Result, bail, ensure};

fn main() -> Result<()> {
    let args: Vec<String> = env::args().skip(1).collect();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    match args.as_slice() {
        ["corpus", command, only @ ..] => corpus::run(command, only),
        ["ffi"] => ffi(),
        ["dxbc", dir] => dxbc::check(Path::new(dir)),
        ["glsl"] => glsl::check(),
        ["render"] => render::run(false, ""),
        ["render", "only", name] => render::run(false, name),
        ["render", "pc"] => render::run_pc(""),
        ["render", "pc", "original"] => render::run_pc_original(),
        ["render", "pc", "only", name] => render::run_pc(name),
        ["render", "quest"] => render::run_quest(""),
        ["render", "quest", "only", name] => render::run_quest(name),
        ["render", "emit"] => render::run_emit(""),
        ["render", "emit", "only", name] => render::run_emit(name),
        ["render", "glsl"] => render::run_glsl(""),
        ["render", "glsl", "only", name] => render::run_glsl(name),
        ["render", "packed"] => render::run(true, ""),
        ["render", "single-pass"] => render::run_single_pass(""),
        ["render", "single-pass", "only", name] => render::run_single_pass(name),
        ["render", "urp"] => render::run_urp(),
        ["unity", rest @ ..] => unity::run(rest),
        ["urp", "inspect"] => urp::inspect_demo(),
        ["urp", "inspect", path] => urp::inspect_bundle(Path::new(path)),
        ["urp", "survey"] => urp::survey_corpus(),
        _ => bail!(
            "usage: cargo xtask <corpus <fetch | check | describe | bench TARGET | rewrite | convert | quest | pc | urp> [ID or KIND...] | ffi | dxbc DIR | glsl | render [only NAME | packed | pc [original | only NAME] | quest [only NAME] | emit [only NAME] | glsl [only NAME] | single-pass [only NAME]] | unity>"
        ),
    }
}

fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("..")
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
