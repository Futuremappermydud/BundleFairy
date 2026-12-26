# Geometry Shaders on PC Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Convert passes with geometry shaders between single-pass (SP) and single-pass instanced (SPI) stereo, in both directions.

**Architecture:** `crates/shader` rewrites the bytecode: the eye travels through every stage, and the last one before the rasteriser writes the slice. `crates/engine` tells it which stages a pass has. `xtask` and the D3D11 renderer learn to draw a fifth stage, so the result is compared with the original and with Unity's own bundles.

**Tech Stack:** Rust workspace, `harness/d3d11` (C#, Vortice, run through Game Porting Toolkit's Wine).

**Spec:** `docs/superpowers/specs/2026-12-26-geometry-and-tessellation-design.md`

## Global Constraints

- No I/O, panics, `unwrap` or indexing in library code under `crates/`. Clippy denies the last three.
- Output that would be wrong is `Error::Unsupported`. Anything short of exact goes in the `Report`.
- Output is deterministic. `TRANSLATOR_REVISION` goes from 5 to 6 in this change.
- Still `Unsupported`: several output streams, `dcl_gsinstances`, hull control point phases.
- Never commit community assets. Unit tests use synthetic bytes.
- Work only in this worktree. `corpus/files` is a symlink to the main checkout's copy and stays ignored.
- About 12 GB of disk is free. Do not copy the main checkout's `target`.
- Commit by path. Trailer: `Co-Authored-By: Claude Opus 5.6 <noreply@anthropic.com>`

## Review Focus

1. An emit inside a loop or branch must have its own slice write, or later vertices go to the left eye. (Task 3)
2. A shader near Direct3D's limit of 1024 output values must be refused, not turned into one that cannot be created. (Task 3)
3. An author's shader that already picks a slice must be refused. (Task 3)
4. A slice written in the same instruction as another output must be refused, not dropped with it. (Task 4)
5. With GPU instancing, each instance must keep its own settings after SPI to SP. (Task 4)

---

### Task 1: Corpus bundles from BeatSaver zips

**Files:**
- Modify: `xtask/src/corpus.rs` (`Asset`, `fetch`, tests), `corpus/manifest.toml`, `docs/corpus.md`

**Interfaces:**
- Produces: `Asset.inside: Option<String>`, the name of the bundle in the zip at `url`; and `fn unzip(archive: &[u8], name: &str, limit: u64) -> Result<Vec<u8>>`.

- [ ] **Step 1: Write the failing test** in `corpus.rs`

```rust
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
```

- [ ] **Step 2:** Run `cargo test -p xtask takes_one_bundle`. Expected: it does not compile, `unzip` not found.
- [ ] **Step 3:** Implement `unzip`, reading at most `limit + 1` bytes and failing if there are more. In `fetch`, if `inside` is set, download to `corpus/files/<id>.zip`, write the unzipped bundle to `path()` with a limit of 512 MiB, and delete the zip.
- [ ] **Step 4:** Run the test again. Expected: PASS.
- [ ] **Step 5:** Add these to the manifest, sorted as the other maps are. All have `kind = "map_vivify"` and `license = "none stated"`. `inside` is `bundle<Platform>.vivify`. Explain the field in the manifest's header.

| id | map | inside | rendering | md5 |
| --- | --- | --- | --- | --- |
| 4044840886 | 538b8 | Windows2019 | birp_sp | f085c25900caf132d4fbaa34e1e940d1 |
| 2783364766 | 538b8 | Windows2021 | birp_spi | 383f952f0d959b9b66a44b3d4c9d7c93 |
| 1537606531 | 538b8 | Android2021 | birp_multiview | 6f0601eb9a93332b01d6d9fdd467d353 |
| 3571597221 | 512ea | Windows2019 | birp_sp | 95da26ee303fa2f450f53cb84de5a358 |
| 2703028256 | 512ea | Windows2021 | birp_spi | 13eb727f980b72eab4d9bcb6bb3e9703 |
| 2625965631 | 512ea | Android2021 | birp_multiview | 790f6a092ec657b36a7e347da63abda8 |
| 4108798413 | 50158 | Windows2019 | birp_sp | b7889774ae064b726a11f1faa247b498 |
| 3450104893 | 50158 | Windows2021 | birp_spi | 9f59b770709c82cb5ae9e634b5559424 |
| 3819234534 | 44384 | Windows2019 | birp_sp | 81ed71c644dd3629d0b8184a98f79e31 |
| 419054867 | 44384 | Windows2021 | birp_spi | 7d7b50c4e9a249e1bd6451dbd6132615 |

| map | name | uploaded | url: `https://r2cdn.beatsaver.com/` + |
| --- | --- | --- | --- |
| 538b8 | Worlds A Fuck | 2026-08-12 | f74c5ca27069817584a42a46e0b7902b1d3968ae.zip |
| 512ea | [RSIH] Sweet Memories | 2026-05-10 | 0ecd340d4775da37d997266f1d87d14212362975.zip |
| 50158 | [Vivify] acloudyskye - Algae | 2026-04-05 | 561aada75837f2a0929bea01720a73c0f4935146.zip |
| 44384 | ゼウシくん - おにくじゃぽねすく! | 2025-02-13 | 41e9168933103f2fd2b0e27fa0f3ae8c85410b0d.zip |

- [ ] **Step 6:** Run `cargo xtask corpus fetch`, then `cargo xtask corpus check map_vivify`. Expected: all ok, which also checks each id against the CRC of the contents.
- [ ] **Step 7:** Run `corpus convert`, `corpus quest` and `corpus urp` on the ten ids. Record each refusal under `[asset.refused]` with the reason printed. A reason other than a known one from `docs/corpus.md` is a finding: report it, do not only record it.
- [ ] **Step 8:** Say in `docs/corpus.md` how these were chosen: at least 12 of the 172 Vivify maps on BeatSaver have geometry shaders, and 14 others keep no bundles in their zip and were not checked. Update the counts that the corpus commands print.
- [ ] **Step 9:** Commit: `Add maps with geometry shaders to the corpus`.

### Task 2: Draw geometry shaders in the D3D11 image test

**Files:**
- Modify: `harness/d3d11/Program.cs`, `xtask/src/render.rs`, `xtask/src/render/{single_pass,quest,emit}.rs`, `xtask/src/glsl.rs`

**Interfaces:**
- Produces: `STAGES: [&str; 5]` in the engine's order (vertex, hull, domain, geometry, fragment), `const PIXEL: usize = 4`, `type Stages = [Option<ShaderProgram>; 5]`, and `fn input_points(program: &Program) -> Result<u32>`. In a job, `Draw.stages` has five entries and `Draw.points` is 1 or 3.

- [ ] **Step 1: Write the failing test** in `render.rs`

```rust
#[test]
fn draws_the_primitive_that_a_geometry_shader_takes_in() {
    let takes = |primitive| Program {
        stage: Stage::Geometry,
        major: 4,
        minor: 0,
        instructions: vec![Instruction::Declaration(Declaration::GsInputPrimitive(primitive))],
    };
    assert_eq!(input_points(&takes(InputPrimitive::Point)).unwrap(), 1);
    assert_eq!(input_points(&takes(InputPrimitive::Triangle)).unwrap(), 3);
    assert!(input_points(&takes(InputPrimitive::Line)).is_err());
}
```

- [ ] **Step 2:** Run `cargo test -p xtask draws_the_primitive`. Expected: it does not compile.
- [ ] **Step 3:** Implement `input_points`, and move every four-stage array and every pixel index `3` to the names above. `Twin::find` and `single_pass::collect` stop dropping geometry. In `single_pass::collect`, the stage that must say which eye it draws is geometry, else domain, else vertex. `programs_for` needs stages `0 | PIXEL`. `glsl.rs` no longer chains `progGeometry`.
- [ ] **Step 4:** In `emit.rs`, refuse a pass with a geometry stage where it already refuses tessellation, naming the stage.
- [ ] **Step 5:** In `Program.cs`, create and bind the geometry shader with its buffers, textures and samplers, and unbind it after each draw. The topology is a 3-point patch list with a hull shader, else a point list if `points` is 1, else a triangle list.
- [ ] **Step 6:** Run `cargo test -p xtask`. Expected: PASS.
- [ ] **Step 7:** Run `cargo xtask corpus convert`, then `cargo xtask render` and `cargo xtask render single-pass`. Expected: 0 failed. Nothing with a geometry shader converts yet, so this only shows that the other stages still draw as before.
- [ ] **Step 8:** Commit: `Draw geometry shaders in the D3D11 image test`.

### Task 3: SP to SPI bytecode

**Files:**
- Modify: `crates/shader/src/stereo.rs`

**Interfaces:**
- Produces: `StereoInput.geometry: bool`, true if the pass has a geometry stage. `instance()` accepts `Stage::Geometry`.

- [ ] **Step 1: Write the failing tests.** Add a test helper `geometry(code: Vec<Instruction>) -> Vec<u8>`: a `gs_4_0` container that takes in triangles, declares one float4 output and `dcl_maxout 3`, then runs `code`. Match the operand spelling to what `Program`'s `Display` prints.

```rust
#[test]
fn a_geometry_shader_writes_the_slice_before_every_emit() {
    // code: loop { mov o0, cb0[0].x; emit; endloop } mov o0, cb0[0].x; emit
    // with eye_register 1, geometry, and eye_buffer Some(0)
    assert_eq!(text.matches("mov o1.x, r0.x").count(), 2);
    for (line, next) in lines.iter().zip(&lines[1..]) {
        assert!(*next != "emit" || *line == "mov o1.x, r0.x");
    }
    assert!(text.contains("dcl_input v[3][1].x"));
    assert!(text.contains("mov r0.x, v[0][1].x"));
    // Direct3D assigns an output to the stream declared before it.
    assert!(position("dcl_output_siv o1.x, rendertarget_array_index") > position("dcl_output o0.xyzw"));
    assert!(!has_chunk(b"SFI0"));
}

#[test]
fn stages_before_a_geometry_shader_only_pass_the_eye_on() {
    // A vertex and a domain container, each with geometry: true.
    assert!(text.contains("dcl_output o1.x"));
    assert!(!text.contains("rendertarget_array_index"));
    assert!(!has_chunk(b"SFI0"));
}

#[test]
fn refuses_geometry_shaders_it_cannot_make_instanced() {
    // Each is Error::Unsupported, and its text contains the words given.
    // dcl_maxout 256 with 4 values out, so 5 * 256 > 1024: "too many output values"
    // dcl_stream m1:                                        "several output streams"
    // dcl_gsinstances 2:                                    "geometry shader instances"
    // an output declared as rendertarget_array_index:       "already uses render target slices"
}
```

- [ ] **Step 2:** Run `cargo test -p bundle-fairy-shader stereo`. Expected: the new tests fail with `stereo for gs programs`.
- [ ] **Step 3:** Implement:
  - `selects_slice` is true for geometry, for domain without geometry, and for vertex with neither.
  - Geometry reads `v[0][eye]` from `RegisterFile::Input` and declares `v[points][eye]`. The points come from `GsInputPrimitive`: 1, 2, 3, 4 (line adjacency), 6 (triangle adjacency) or the patch size.
  - Its prologue does not write the slice. Insert the write before each `Emit`, `Emitthencut`, `EmitStream` and `EmitthencutStream`, and declare the output right after the last declared output.
  - In its signatures, the input is `STEREOEYE` and the output `SV_RenderTargetArrayIndex`. `SFI0` is kept as it was.
  - Output values are the components of the output signature plus one, times `GsMaxOutputVertices`.
- [ ] **Step 4:** Run the tests again. Expected: PASS, including the old ones and `never_panics_on_damaged_input`, to which the geometry container is added.
- [ ] **Step 5:** Commit: `Make geometry shaders instanced`.

### Task 4: SPI to SP bytecode

**Files:**
- Modify: `crates/shader/src/stereo/single_pass.rs`; tests in `crates/shader/src/stereo.rs`

**Interfaces:**
- Consumes: Task 3's `geometry` test helper and `StereoInput.geometry`.
- Produces: `single_pass()` accepts `Stage::Geometry`, and follows `SV_InstanceID` through the inputs of hull, domain and geometry shaders and the outputs of vertex, domain and geometry shaders. After conversion that value is the instance id without the eye.

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn takes_unitys_eye_out_of_a_geometry_shader() {
    // SV_InstanceID in v[3][1].x, the slice in o1.y beside another value in o1.x:
    //   and r0.x, l(1), v[0][1].x
    //   bfi r0.y, l(1), l(2), v[0][1].x, l(0)
    //   ushr r0.z, v[0][1].x, l(1)
    //   mov o0, r0.xyzx;  mov o1.x, v[0][1].x;  mov o1.y, r0.x;  emit
    assert!(text.contains("mov r0.x, cb0[0].x"));
    assert!(text.contains("ishl r0.y, cb0[0].x, l(2)"));
    assert!(text.contains("mov r0.z, v[0][1].x"));
    assert!(text.contains("mov o1.x, v[0][1].x"), "still the instance");
    assert!(!text.contains("o1.y"));
    assert!(!text.contains("rendertarget_array_index"));
}

#[test]
fn a_domain_shader_passes_the_instance_on() {
    // mov o1.x, vicp[0][1].x with SV_InstanceID on both sides
    assert!(text.contains("mov o1.x, vicp[0][1].x"));
    assert!(!text.contains("cb0"), "no eye is needed");
}

#[test]
fn geometry_shaders_survive_a_round_trip() {
    // instance() on a program that emits cb0[0].x, then single_pass()
    assert_eq!(sp.added_eye, Some(0));
    assert!(!text.contains("v[0][1]"));
    assert_eq!(text.matches("emit").count(), 1);
}

#[test]
fn refuses_a_slice_written_together_with_another_output() {
    // mov o1.xy, r0.xyxx where o1.y is the slice
    assert!(matches!(result, Err(Error::Unsupported(why)) if why.contains("combined output write")));
}
```

- [ ] **Step 2:** Run `cargo test -p bundle-fairy-shader stereo`. Expected: the new tests fail with `single-pass stereo for gs`.
- [ ] **Step 3:** Implement. Replace each comparison with `read(RegisterFile::Input, lane.0, lane.1)` by one check that accepts the stage's input file with one or two indices, whose last is the lane's register. Accept `and` with its operands either way round. A rebuilt raw id reads `v[0][n]` or `vicp[0][n]` in stages with two indices. Only vertex and pixel shaders lose an unused instance input, because other stages must keep matching the stage before.
- [ ] **Step 4:** Run the tests again. Expected: PASS, including the old ones. Add the new containers to `never_panics_on_damaged_input`.
- [ ] **Step 5:** Commit: `Convert instanced geometry shaders to single-pass`.

### Task 5: Convert whole passes, and compare images

**Files:**
- Modify: `crates/engine/src/stereo.rs`, `crates/engine/src/stereo/{player,single_pass}.rs`, `crates/core/src/lib.rs`, `corpus/manifest.toml`, `xtask/src/render.rs` (one test)

**Interfaces:**
- Consumes: `StereoInput.geometry` (Task 3), `single_pass()` (Task 4), the five-stage image test (Task 2).
- Produces: `#[derive(Clone, Copy)] struct Interstage { eye_register: u32, tessellated: bool, geometry: bool }`, which replaces the first two arguments after `program` of `convert_program`.

- [ ] **Step 1:** Remove the refusal `stereo with a geometry shader`, fill `Interstage` in all three callers, and set `TRANSLATOR_REVISION` to 6.
- [ ] **Step 2:** `only_a_recorded_refusal_leaves_a_bundle_out` uses 3940, which converts now. Use 5033, which has several graphics APIs.
- [ ] **Step 3:** Run `cargo test --workspace`. Expected: PASS.
- [ ] **Step 4:** Run `cargo xtask corpus convert`. Expected: it fails, naming each asset with `converts now, but should be refused`. Remove exactly those `pc-birp-spi` and `pc-birp-sp` entries and run it again. Expected: all ok.
- [ ] **Step 5:** Run `cargo xtask render only ID` for each SP asset with a geometry shader (3940, 6781, 3360852256, 2592651210, 4044840886, 3571597221, 4108798413, 3819234534). Then run `cargo xtask render single-pass only ID` for those and for the SPI ones (2608972127, 1446668609, 2783364766, 2703028256, 3450104893, 419054867). A name that matches no variant is an error, so none can be skipped unnoticed. Expected: 0 failed. For any difference, find the cause with superpowers:systematic-debugging. Never widen a tolerance.
- [ ] **Step 6: Prove that the test can fail.** Temporarily leave out the slice write before the last emit, convert and render 3360852256, and confirm that it fails. Undo that and confirm that it passes. Note both numbers for the docs.
- [ ] **Step 7:** Count the variants with a geometry shader that `drew nothing` or `look the same from both eyes`. The image test says nothing about those, so list them in the docs.
- [ ] **Step 8:** Commit: `Convert passes with geometry shaders between PC stereo modes`.

### Task 6: URP, full checks and docs

**Files:**
- Modify: `corpus/manifest.toml`, `docs/shaders.md`, `docs/corpus.md`, `docs/roadmap.md`, `harness/README.md`

- [ ] **Step 1:** Run `cargo xtask corpus urp`. Remove `pc-urp-spi` refusals that no longer hold, and replace those that now fail for another reason. 2592651210 is expected to become `more than two forward passes`.
- [ ] **Step 2:** Run everything in `CONTRIBUTING.md` under "Before you push" in full, except the `rewrite` and `unity compare` lines, since nothing about writing bundles changed. Run independent commands side by side, but only one `render` at a time, because they share `target/render`.
- [ ] **Step 3:** Load the converted bundles of the eight assets of Task 5 with `cargo xtask unity`. Expected: all load. This does not show that they draw correctly.
- [ ] **Step 4:** Update the docs from what the commands printed. `shaders.md`: how the eye crosses a geometry shader, and the new refusals. `corpus.md`: the stage table and what converts. `roadmap.md`: milestone 2. `harness/README.md`: the fifth stage and the deliberate mistake of Task 5. Say that nothing was drawn in Unity or in the game.
- [ ] **Step 5:** Commit: `Document geometry shader support on PC`.
