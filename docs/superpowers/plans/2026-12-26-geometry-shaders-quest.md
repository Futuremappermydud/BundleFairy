# Geometry shaders on Quest Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Convert PC passes with geometry shaders, with or without tessellation, to GLSL ES programs that draw both eyes on Quest without a mod patching them.

**Architecture:** The single-eye Direct3D programs become IR modules, as vertex and pixel programs do now. A new writer links up to five of them into one text. The geometry stage runs once for each eye (`invocations = 2`) and picks the layer. A vertex stage that depends on the eye works out both eyes' values.

**Tech Stack:** Rust, GLSL ES 3.10 and 3.20, C++ test runner on Apple's OpenGL 4.1, `glslangValidator`.

**Spec:** `docs/superpowers/specs/2026-12-26-geometry-and-tessellation-design.md`

## Global Constraints

- Everything in `CONTRIBUTING.md`: no panics, unwraps or indexing under `crates/`, `Limits`, never degrade silently, deterministic output, plain and short comments.
- vivify-quest has no licence. Facts from it are credited in the docs, and no code is copied.
- The geometry stage is `#version 320 es`. The others are `#version 310 es`, as Unity writes them. This is the mix that the mod's authors saw link on Quest 3.
- The eye is read from `gl_InvocationID & 1` once, at the start of `main`, into a variable. `gl_Layer` is set before every `EmitVertex`.
- Without tessellation the vertex stage has `GL_OVR_multiview2` and `num_views = 2`. With it, it has neither: Unity writes neither there, and the mod's authors saw that work.
- `Unsupported`: a hull, domain or tessellated vertex program that depends on the eye; several output streams; `dcl_gsinstances`; hull control point phases and patch data; domains other than triangles; `partitioning_pow2`; structured buffers in the new stages; more than OpenGL ES 3.2 guarantees (256 vertices, 1024 components in all, 64 components in or out).
- Program type is 2, GLES 3.1 with the Android extension pack. Requirements get `0xfeb` in single-eye variants too. The pass mask keeps its geometry and tessellation bits. Measured on maps 538b8, 512ea and 43999.
- Never widen a tolerance. Say which checks ran, and that nothing ran on a headset.

## Review Focus

1. A shader that returns before it emits, or emits inside a loop: both eyes must still get everything the original draws.
2. A vertex shader where only some outputs depend on the eye, or where one depends on it through a branch: the right eye must never get a value of the left one.
3. Clip-space positions that the geometry shader does arithmetic with (wireframes): Direct3D's and OpenGL's clip space differ, so the result must be as on PC.
4. A semantic that only one of two linked stages has, or that is wider in one of them.
5. Passes with tessellation and no geometry shader must convert exactly as before.

---

### Task 1: Geometry, hull and domain programs in the IR

**Files:**
- Create: `crates/shader/src/ir/lower/stages.rs`, `crates/shader/src/ir/eye.rs`
- Modify: `crates/shader/src/ir.rs`, `ir/lower.rs`, `ir/flow.rs`, `ir/multiview.rs`
- Test: `crates/shader/src/ir/tests/stages.rs` (declared in `ir/tests.rs`)

**Interfaces:**
- Consumes: `StageInput`, `Lower`, `Program::decode`, `sm5::Declaration`
- Produces:
  - `ir::Layout`: `Plain`, `Geometry { input: Primitive, output: Topology, max_vertices: u32 }`, `Hull { factors: [(u32, u8); 4] }` (register and component of the three edges and the inside), `Domain { spacing: Spacing }`; `Module.layout: Layout`
  - `Primitive { Point, Line, Triangle, LineAdjacency, TriangleAdjacency }` with `vertices() -> u32`; `Topology { Points, LineStrip, TriangleStrip }`; `Spacing { Equal, FractionalOdd, FractionalEven }`
  - `Place::VertexInput { vertex: Box<Expr>, input: usize }`, `Place::PrimitiveId`, `Place::DomainPoint`, `Place::Patch(Box<Expr>)`; `Statement::Emit`, `Statement::EndPrimitive`
  - `ir::lower_pipeline(vertex: &StageInput, patch: Option<(&StageInput, &StageInput)>, geometry: &StageInput) -> Result<Pipeline>` where `Pipeline { vertex: Module, patch: Option<(Module, Module)>, geometry: Module }`. Positions before the geometry stage are ordinary values named `SV_POSITION`. All modules have `uses_clip_space` set.
  - `ir::eye_outputs(module: &Module) -> Vec<bool>`, one for each output; `ir::reads_eye(module: &Module) -> bool`

- [ ] **Step 1: Write failing tests** with programs built from `sm5` types, as `ir/tests.rs` does: a triangle passthrough lowers to three `Emit`s and reads `VertexInput`; `v[r0.x][0]` keeps its computed vertex; `emit_stream m0` and `cut_stream m0` work, a second stream is refused; two semantics in one register stay apart; `SV_PrimitiveID` becomes `PrimitiveId`; a hull fork phase with three instances writes three factors through `o[r0.x]`; a control point phase is refused; a domain program reads `DomainPoint`; `eye_outputs` marks only the position of a vertex program that also passes on a world position through the same register; it marks everything after a branch on the eye, and in a program with a loop.
- [ ] **Step 2:** `cargo test -p bundle-fairy-shader stages` fails because the names do not exist.
- [ ] **Step 3: Implement.** Hull phases are separate programs in the bytecode, so each is lowered by itself, once for each instance with that number as a literal. `eye_outputs` follows straight code component by component, and treats all as dependent where there are loops or switches.
- [ ] **Step 4:** the tests pass, and `cargo test -p bundle-fairy-shader` and clippy are clean.
- [ ] **Step 5: Commit** `Translate geometry, hull and domain programs to the IR`.

### Task 2: One GLSL ES text for up to five stages

**Files:**
- Create: `crates/shader/src/glsl/pipeline.rs`
- Modify: `crates/shader/src/glsl.rs`
- Test: `crates/shader/src/glsl/pipeline/tests.rs`

**Interfaces:**
- Consumes: Task 1
- Produces: `glsl::write_pipeline(pipeline: &ir::Pipeline, fragment: &Module, multiview: bool) -> Result<Linked>`; `Linked.other_uniforms: Vec<Vec<Uniform>>` (hull, domain, geometry)

- [ ] **Step 1: Write failing tests** that check the text: the sections and their versions; `layout(triangles, invocations = 2) in;` only with multiview; the eye variable first in `main`; `gl_Layer` before each `EmitVertex` and nowhere else; no `num_views` with tessellation; names `vs_`, `hs_`, `ds_`, `gs_`; both eyes' positions from a vertex program that depends on the eye, and one from one that does not; the position converted at each `EmitVertex`; a missing input is a constant zero; too many output components are refused; a hull program that depends on the eye is refused.
- [ ] **Step 2:** they fail to compile.
- [ ] **Step 3: Implement**, sharing `Writer` and the resource lists with `write`.
- [ ] **Step 4:** tests, clippy, and `cargo test --workspace` pass. `write` gives the same text as before for every program (`cargo xtask corpus quest` output has the same checksums).
- [ ] **Step 5: Commit** `Write geometry and tessellation stages in GLSL ES`.

### Task 3: Convert the passes

**Files:**
- Modify: `crates/engine/src/multiview.rs`, `crates/engine/src/shader_object.rs` if `record` needs it
- Test: the unit tests in `crates/engine/src/multiview.rs`; `corpus/manifest.toml` for the refusals that go away

**Interfaces:**
- Consumes: `ir::lower_pipeline`, `glsl::write_pipeline`
- Produces: Quest passes whose vertex records hold all stages

- [ ] **Step 1: Write failing tests:** a pass with a geometry program converts to program type 2, keeps bit 8 of the mask and has `0xfeb` in both requirements; hull and domain bits stay with a geometry program and go without one; keywords that only geometry programs have are refused, as for tessellation.
- [ ] **Step 2:** they fail with `geometry shaders on Quest`.
- [ ] **Step 3: Implement.** Legacy records: empty programs for the other stages, as Unity 2019 writes for pixel programs. Unity 2021: no records for them, as in 538b8.
- [ ] **Step 4:** `cargo xtask corpus quest` and `corpus urp` convert the 12 assets, or say what else is in the way. Every other output is byte for byte as before.
- [ ] **Step 5: Commit** `Convert geometry shaders for Quest`.

### Task 4: Draw them

**Files:**
- Modify: `harness/gles/Runner.cpp`, `harness/gles/self-test.py`, `harness/gles/README.md`, `xtask/src/render.rs`, `xtask/src/render/quest.rs`
- Create: `harness/gles/geometry-test.glsl`

**Interfaces:**
- Consumes: Task 3's bundles
- Produces: `Runner - --backend opengl JOB`, which draws with Apple's OpenGL 4.1; `cargo xtask render quest` includes geometry shaders

- [ ] **Step 1:** the self-test gets a program with all five stages whose two eyes must differ. It fails, because the runner only knows two stages.
- [ ] **Step 2: Implement** the backend: context through CGL, `#version 410 core` in place of the ES versions, no extensions, a layered framebuffer for multiview, patches if there is a hull stage.
- [ ] **Step 3:** `render quest` draws every geometry variant with it. Each text must also pass `glslangValidator` for OpenGL ES 3.2 with all stages linked. Direct3D's image of each eye must match.
- [ ] **Step 4:** break it on purpose: leave out `gl_Layer`, and swap the two eyes' positions. Both must fail.
- [ ] **Step 5:** compare our single-eye versions of 538b8 and 512ea with Unity's own texts in the same renderer.
- [ ] **Step 6: Commit** `Draw Quest geometry shaders in the image tests`.

### Task 5: Corpus and docs

**Files:**
- Modify: `corpus/manifest.toml`, `docs/corpus.md`, `docs/shaders.md`, `docs/roadmap.md`, `README.md`, `harness/README.md`

- [ ] **Step 1:** measure the counts again with `corpus check`, `corpus convert`, `corpus quest`, `corpus urp`, `corpus pc`, `xtask glsl`, and all image tests.
- [ ] **Step 2:** load the converted bundles in the Unity editor. No new errors.
- [ ] **Step 3:** write down what was checked, that no headset has run them, and which bundle to try first.
- [ ] **Step 4: Commit** `Document geometry shader support on Quest`.
