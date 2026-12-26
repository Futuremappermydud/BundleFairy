# Contributing

## Before you push

```sh
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo xtask ffi            # C++ smoke test
cargo xtask corpus fetch   # after any manifest change; downloads real assets (670 MB)
cargo xtask corpus check   # after any parser or converter change

# After any change to how bundles are written; needs Unity, see harness/README.md
cargo xtask corpus rewrite
cargo xtask unity compare target/rewrite/original target/rewrite/lz4
cargo xtask unity compare target/rewrite/original target/rewrite/none

# After any change to shader conversion; needs Wine with D3D11, see harness/README.md
cargo xtask corpus convert
cargo xtask render
cargo xtask corpus quest
cargo xtask render quest
cargo xtask corpus pc
cargo xtask render pc
cargo xtask render pc original
cargo xtask render single-pass
cargo xtask corpus urp
```

`corpus` commands take ids or kinds, such as `corpus quest 7041 note_bloq`, and most image tests
take part of a printed name, such as `render only "7041 ossocore"`. Run them in full before you
push.

## Adding an asset

Add it to `corpus/manifest.toml`, whose first lines explain the fields. If it cannot be converted
to some target yet, `corpus` fails and names the reason. Put that under `[asset.refused]`, so that
the check fails again when it starts to work or fails differently. `docs/corpus.md` says how the
present assets were chosen.

## Rules

1. **Dependencies point one way:** heads -> engine -> formats -> core. Conversion
   logic never lives in a head, so every platform gets the same result.
2. **Library crates do no I/O.** No files, network, threads, clocks or logging
   under `crates/`.
3. **All input is hostile.** Library code must not panic: use checked reads, and
   check `Limits` before allocating. Clippy denies `unwrap`, `panic` and indexing.
4. **`unsafe` lives only in `heads/ffi`,** with a `SAFETY` comment each time.
5. **Never degrade silently.** Record anything short of exact in the `Report`.
   If output would be wrong, return `Unsupported`.
6. **Output is deterministic.** The same input, profile and translator revision
   give the same bytes on every platform.
7. **Bump `TRANSLATOR_REVISION`** whenever released output could change.
8. **Keep the C ABI stable.** Change `lib.rs`, `bundle_fairy.h` and `Converter.cs`
   together, and bump the ABI version in all three for a breaking change.
9. **Keep builds portable.** Libraries under `crates/` take pure Rust
   dependencies, so Quest builds stay simple.
10. **Never commit community assets.** Add them to `corpus/manifest.toml`.
    Prefer CC0 assets, and write synthetic bytes for unit tests.

Read code from other projects only if its license allows reuse under MPL-2.0,
and credit it. Do not copy decompiled Unity or Beat Saber code.
