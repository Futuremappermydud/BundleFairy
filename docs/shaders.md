# Shader translation

Bundles hold compiled shaders, so BundleFairy translates bytecode. This is the
hardest part of the project and most of its value.

## Routes

| From | To | Work |
| --- | --- | --- |
| D3D11 SP | D3D11 SPI | Rewrite stereo, write DXBC |
| D3D11 | GLES3 multiview | Rewrite stereo, write GLSL ES |
| GLES3 | D3D11 | Parse GLSL ES, write DXBC |
| BiRP | URP | Change passes, tags and constant buffers |
| URP | BiRP | Reverse tags/passes, remap `UnityStereoViewBuffer`, fold URP-only constants |

GLES3 to D3D11 comes last. Every `.whacker` measured so far also has a PC bundle,
which is a better source.

## Design

```
DXBC --> decode --\                         /--> DXBC
                   IR --> stereo, pipeline -
GLSL ES > parse --/         passes          \--> GLSL ES
                                             \-> SPIR-V (if Vulkan is needed)
```

D3D11 SP to SPI does not use the IR:
that pass edits decoded bytecode, so instructions it has no reason to touch stay exact.

One typed IR sits between readers and writers. Stereo and pipeline changes are IR
passes, so each is written once. The IR covers only what the corpus uses, and an
unknown instruction is an error, never a guess.

Unity also stores reflection data (constant buffers, bindings, channels, keywords)
beside each program. It must be rewritten to match, or the shader loads and
renders incorrectly.

### D3D11 bytecode

`crates/shader` has two layers, and both write back exactly what they read:

- `dxbc`: the container and its checksum, signatures, and `RDEF` (read only)
- `sm5`: `SHDR` and `SHEX` programs for Shader Models 4.0, 4.1 and 5.0

Printing a `Program` gives text close to Direct3D assembly. `cargo xtask dxbc DIR`
round-trips every `.dxbc` file in a directory and lists the features used.

These are `Unsupported`: Shader Model 5.1, dynamic linkage (interfaces),
tiled-resource feedback opcodes, 64-bit immediates and indices, and any reserved
bit. The corpus has none of them.

Token values and layouts come from Microsoft's
[DirectX-Headers](https://github.com/microsoft/DirectX-Headers) (MIT). The
checksum follows
[INF-0004](https://github.com/microsoft/hlsl-specs/blob/main/proposals/infra/INF-0004-validator-hashing.md)
in Microsoft's hlsl-specs (MIT).

### Where Unity keeps it

This is what the corpus shows for Unity 2017.3 to 6000.0. All values are
little-endian. Strings and byte arrays have a 32-bit length first and are padded to
4 bytes.

A `Shader` object has parallel arrays `platforms`, `offsets`, `compressedLengths`
and `decompressedLengths`. D3D11 is platform 4, GLES3 is 9 and Vulkan is 18. Each range
of `compressedBlob` is one raw LZ4 block. From 2019.3 the last three arrays are nested,
with one item per segment. Every corpus shader has one segment for each platform.

The first segment starts with an entry count, then a table:

| Unity | Table entry |
| --- | --- |
| Before 2019.3 | offset, length |
| 2019.3 and later | offset, length, segment |

Each program entry holds:

1. Blob version: 201708220 (2017.3 to 2018.1), 201802150 (2018.2 to 2018.4), 201806140
   (2019.3, 2019.4) or 202012090 (2021.3, 6000.0). Two sabers from 2017.2 have 201609010,
   which is `Unsupported`.
2. Program type: 15 and 16 are vertex, 17 and 18 pixel, 19 and 20 geometry (each
   Shader Model 4 then 5), 21 hull, 22 domain. On Quest, 4 is GLES3, 3 is GLES3.1 and
   25 is Vulkan's SPIR-V.
3. Four 32-bit values we have not decoded (instruction statistics)
4. Keywords: a count, then strings. They are sorted from 2019.3 on.
5. Local keywords in the same form, in version 201806140 only
6. The code, as a byte array
7. Metadata, all 32-bit values and strings:
   - a source map and a list of channel pairs
   - constant buffers: name, size, parameters, structs. The first has no name.
   - parameters: name, component type, rows, columns, is matrix, array size, offset
   - structs: name, offset, array size, size, parameters
   - bindings: name, kind, register, value. Kind 0 is a texture, 1 a constant buffer
     and 2 a structured buffer. A texture has one more value. In 201708220 the pair is
     `sampler << 8 | dimension` and a multisample flag; later it is the sampler, then
     `dimension << 1 | multisampled`.

`ShaderPrograms` in `crates/unity` reads and writes all four versions. The parsed
form repeats all of this for each program, so both copies must change together.

In version 202012090 some entries are not programs. They hold only constant buffers
and bindings (`ShaderParameters`), and `m_ParameterBlobIndices` in the parsed form
refers to them. Use `m_BlobIndex` to find programs, because an entry does not say
which kind it is. `ShaderPrograms::parse_with_parameters` separates the two kinds.

**On Quest**, a GLES3 program is linked: the vertex entry holds the whole program, with both
stages in one text. `STEREO_MULTIVIEW_ON` marks the multiview variants. In 2019.3 `platforms` is
9 and the fragment entry is there, but empty.

For 2021.3 the corpus has seven Quest bundles made by Unity, from Vivify maps. This compares one of
them (2158164444) with what we write for shaders of that age:

| | Unity | BundleFairy |
| --- | --- | --- |
| `platforms`, and `m_Platforms` of each pass | 9 and 18 | 9 |
| `m_CommonParameters` | empty | the same |
| `STEREO_MULTIVIEW_ON` in `m_KeywordNames` | yes, with flag 0 | the same |
| Fragment entries | none | two for each of the PC version, without code |
| Groups of `m_PlayerSubPrograms` used | 0 to 2, and 3 is empty | 3, as in PC bundles |
| `stageCounts` | 1 for each API | 2, or 3 with a geometry shader, as in PC bundles |

Whether a Quest player minds the last three has not been checked.

Unity puts GLES3 and Vulkan programs in separate blobs, and `m_BlobIndex` and
`m_ParameterBlobIndices` count within the blob of the variant's own API. `m_GpuProgramType` tells
which that is: 2 to 4 for GLES3, 25 for Vulkan.

The code is a short prefix and then the DXBC container, with nothing after it:

| Byte | Meaning |
| --- | --- |
| 0 | Prefix version: 1 up to 2019.4.3, and 2 from 2019.4.28 on |
| 1 | Number of `t#` registers declared |
| 2 | Number of constant buffers declared |
| 3 | Number of samplers declared |
| 4 | Probably the number of UAVs. Always 0 in the corpus. |
| 5 | What a geometry program takes in: 3 is triangles, the only kind here. 0 for other stages. |
| 6 to 37 | Version 2 only. Unknown. Always 0. |

Bytes 1 to 3 match the declarations in every corpus program, so a pass that
adds or removes a binding must update them. Containers hold `ISGN`, `OSGN`, `PCSG`
for tessellation, `SHDR` or `SHEX`, and sometimes `SFI0`. Unity strips `RDEF`, so
names come only from its own metadata.

### SP to SPI

SP shaders pick the eye from a per-draw constant and squeeze both eyes into one
wide target. SPI takes the eye from the instance id and writes it as the output slice.
`crates/shader/src/stereo.rs` rewrites the bytecode, and `crates/engine/src/shader/stereo.rs`
keeps Unity's metadata in step. The result has the shape of the SPI variants that Unity
2021.3 compiled in the corpus: Shader Model 4.0, `SV_RenderTargetArrayIndex` written by
the vertex shader, and feature bit 0x2000 in `SFI0`.

**With SP variants** (`UNITY_SINGLE_PASS_STEREO`), those are rewritten in place and the
keyword becomes `STEREO_INSTANCING_ON`. Reads of `UnityStereoEyeIndex` become the eye.
`UnityStereoGlobals` has the same layout in both modes, so matrix reads stay as they are.

**Without them**, each program is copied, and reads of single-eye camera values such as
`unity_MatrixVP` move to `UnityStereoGlobals`. The originals stay for non-stereo cameras.

In both cases:

- Programs that use instancing get `id >> 1` as their instance id. With more stages than a vertex and
  a pixel shader, the raw id goes from stage to stage as an ordinary value, as in Unity's own SPI
  variants, and each stage takes the eye and the instance from it.
- Pixel shaders read the eye from `SV_RenderTargetArrayIndex`, which the last stage before them
  writes: the geometry shader, else the domain shader, else the vertex shader.
- A geometry shader writes it again before every vertex it emits, because Direct3D leaves all outputs
  undefined after an emit. Every vertex then goes to the eye of the first vertex that came in.
- The new input comes before inputs without a register, such as `SV_PrimitiveID`. Otherwise Game
  Porting Toolkit crashes on large geometry shaders.
- Grab-pass, camera depth and screen-space shadow textures become arrays. They are
  recognised by name, so a grab texture set up by another shader is missed.
- `unity_StereoScaleOffset` becomes the identity, as in Unity's own SPI variants. Screen-space
  patterns and distortion are then up to twice as wide as in SP. The report says so for
  every shader that uses this value, 419 of them in the corpus.

These are `Unsupported`: geometry shaders with several output streams or instances of their own
(`dcl_gsinstances`), or with more output values than Direct3D allows once the slice is added, hull
control point phases, computed indices near a camera value or that may reach the instance id, and
passes with no free register for the eye. So are shaders that pick an output slice themselves, or pass
on something else as the instance id. The corpus has none of these.

**Post-processing.** `Uber` and `FinalPass` of Unity's post-processing package do pick a slice, in
variants with the keyword `STEREO_INSTANCING_ENABLED`. In instanced stereo the package's script turns
that on and gives the slice of each eye. With `STEREO_INSTANCING_ON` variants beside them Unity could
pick either, so passes that have them stay as they are, and the report says so. Another variant of such
a pass that picks a slice is `Unsupported`.

### SPI to SP

`pc-birp-sp` reverses the rewrite for PC bundles whose shaders lack `UNITY_SINGLE_PASS_STEREO`
variants (including Unity 2021.3 and 6000.0 player blobs). `crates/shader/src/stereo/single_pass.rs`
rewrites the bytecode, and `crates/engine/src/shader/stereo/` updates the metadata and keywords.

- `SV_InstanceID` eye reads become `UnityStereoEyeIndex`, including `and dst, id, 1`,
  `ishl dst, id, k; and dst, dst, 1 << k`, and `bfi dst, 1, k, id, 0`. `id >> 1` becomes `id`.
- `SV_RenderTargetArrayIndex` and the interstage eye are removed, and single-component bitwise
  or move writes directly to the output eye are dropped. A slice from a temporary is taken to be the
  eye, and one from a constant or another input is refused. Between stages, the raw instance id becomes
  the plain one, so that every stage still finds its own settings with GPU instancing.
- Screen textures become 2D again with UVs mapped by `unity_StereoScaleOffset`.
- Feature bit `0x2000` in `SFI0` is cleared when no viewport array index remains.
- Shaders with SP variants already come back unchanged. Shaders with single-eye variants only
  gain SP variants derived from them.
- In Unity 2021+ shaders (`m_KeywordNames` / blob version 202012090), new program entries and
  parameter-blob deltas are appended and `m_SerializedKeywordStateMask` is updated.

These are `Unsupported`: screen textures in hull shaders, hull control point phases, computing with
the instance id in a hull shader, multisampled stereo screen textures, combined reads/writes of the
stereo eye, output slices other than the eye, and computed indices that may reach the eye or the
instance id. So are geometry shaders with several output streams or instances of their own.

### D3D11 to GLSL ES

`ir/lower.rs` turns programs into the IR, `ir/multiview.rs` holds the
passes for Quest, and `glsl.rs` writes all stages as one program.
`crates/engine/src/shader/api/to_gles3.rs` picks the variants and writes Unity's metadata. The result has the shape of what Unity
2019.3 compiled for the Quest half of each pair:

- `platforms` is 9, and program types are 4 (GLES3) and 3 (GLES3.1, from Shader Model 5).
  The vertex entry holds the whole program and the fragment entry is empty.
- `STEREO_MULTIVIEW_ON` variants use `GL_OVR_multiview2`. Single-eye camera values
  become those of `UnityStereoGlobals`, picked with `gl_ViewID_OVR`.

Variants are translated from the single-eye ones on PC. DXBC registers have no types, so
def-use analysis (`ir/flow.rs`) decides which hold integers. Everything is `highp`, because
bytecode does not say what the author wrote as `half`. That is slower than Unity's own
output; how much has not been measured.

**Constants** are written with their final type, never as `floatBitsToInt(vec4(1.0, 2.0, 3.0, 4.0))`.
ANGLE, which some devices use as their OpenGL ES driver, makes that 1 in all four components. Google's
version 2.1.1 (git hash fbf66f49c7cc) did so on 2026-12-26, with its Vulkan and Metal back ends.

**Keywords.** Direct3D picks a variant for each stage by itself, so Unity leaves out of a stage the
keywords it does not use. A linked GLES program needs those of both stages. As Unity does, we link a
vertex and a fragment variant if Direct3D would use exactly these two for the keywords they have
between them. If a variant ends up in no program, the shader is refused, because something would
then look different without a warning. That does not happen in the corpus.

Several pixel variants can fit all keywords of a vertex variant equally well. Unity draws with one of
them, but we cannot tell which, so we link the first. The report says so if their programs differ.

Linking compares sets of keywords, and stops with `too many shader variants` after a fixed amount of
work or at 4,096 programs for one pass.

Unity's post-processing package has stereo modes of its own, which its script turns on with
`STEREO_INSTANCING_ENABLED` and `STEREO_DOUBLEWIDE_TARGET`. Neither is used with multiview, so those
variants are left out, and the report says so.

We compared the result with Unity's Quest bundle of the map above, after taking the geometry shaders
and 3D textures out of its PC bundle, which could not be converted otherwise. 89 of its 90 passes get
the same sets of keywords. The other has no programs in Unity's.

**Screen textures** become arrays with a slice for each eye. Besides those recognised by name, these
are the 2D textures that are arrays in the same variant for instanced stereo, such as the `_MainTex` of
an image effect. Bundles without such variants give no hint, so there a texture like that stays 2D.

**Names.** GLSL reserves names with two underscores in a row, so a value with a semantic such as
`_COLOR` is passed on as `vs_bf_5f434f4c4f52_0`, which has its letters as hexadecimal numbers. Vertex
attributes keep their names, as Unity looks for them.

**Logarithms** of negative numbers are NaN in Direct3D and undefined in OpenGL. According to #3, Adreno
GPUs can use the absolute value, which fills gaps between highlights with colour. So `log` checks a
component that had a negative constant added to it just before, as `pow(x - 0.5, y)` does. Others are
not checked.

**Clip space.** On D3D11, Unity draws into textures upside down with reversed depth, and
sets `_ProjectionParams.x` to -1. Authors' code and Unity's macros can compile that into
the way they find screen positions. So:

- A vertex program that uses clip-space height or depth for more than its position gets
  matrices in Direct3D's form, and its position is converted back at the end.
- Reads of `_ProjectionParams` have their first component negated.
- Point light shadows compare with `1 - depth` in D3D11 code, so that is undone. Other
  lights get this from a matrix.

**Main light shadows are left out.** On Android the `SHADOWS_SCREEN` variants read the
light's shadow map directly, so the PC code would read the wrong image. We use the
matching variant without shadows, and the report says so. Unity does not build some keywords without
these shadows, such as `LIGHTMAP_SHADOW_MIXING` without a lightmap. For those we take the vertex variant
that Direct3D would use without shadows, if the missing keywords change nothing in the program with
shadows, and refuse the shader otherwise.

**More bindings than Unity's.** PC variants also read desktop-only values that Unity strips
for mobile: light probe volumes, a second reflection probe and box projection. Whether
the Quest player gives these harmless defaults has not been checked.

**Geometry shaders.** What Unity compiles for Quest is wrong in the right eye: its geometry stage always
reads the left eye's matrices and never picks a layer.
[vivify-quest](https://github.com/bsq-ports/vivify-quest) patches such shaders in the game to run once
for each eye, which its authors say works on Quest 2 and 3. We write programs that already do. The
technique and what is known to work on a headset come from there. The code is ours, since that
project has no licence.

- The geometry stage has `invocations = 2`. It reads the eye from `gl_InvocationID` once, at the
  start, and sets `gl_Layer` before every vertex it emits. A geometry shader that returns early or
  emits in a loop then does so for each eye by itself.
- A vertex program that depends on the eye runs twice, and hands on both eyes' values of the outputs
  that differ. The geometry stage picks. Its other outputs are written once.
- Hull and domain programs are kept if there is a geometry shader, with real tessellation. They have to
  be the same for both eyes. Without tessellation the vertex stage asks for multiview with
  `num_views = 2`. With it, no stage does, as in Unity's own output.
- Positions that the geometry shader calculates with are in Direct3D's form up to the emit.
- The geometry stage is `#version 320 es` and the others are `#version 310 es`, as Unity writes them.
  The program type is 2, GLES 3.1 with extensions, and the pass keeps its geometry and tessellation
  bits. In the Unity 2021 form only the vertex stage has entries that matter, and the
  parameters of the others are removed.
- The report calls such a shader a `fallback`, because none has run on a headset yet.

[OpenGL ES](https://registry.khronos.org/OpenGL/specs/es/3.2/es_spec_3.2.pdf) leaves the order of the
vertices in each triangle that tessellation makes to the driver (page 337), and the renderers of the
image tests do differ in it. `Roystan/Grass` plants a blade at the first vertex of each triangle, so on
Quest some of its blades can stand at other points than on PC.

**Tessellation fallback.** A pass with hull and domain shaders but no geometry shader has them
folded into the vertex shader instead. For clockwise triangular patches with no hull control-point
phase and no side effects, `ir::lower_tessellation` composes the vertex and domain stages when the
domain shader reads each control point only through its matching barycentric weight (`mul` + `mad` +
`mad`) and no patch constants. The hull shader may still write some. The shader is reported as
`fallback` because displacement between vertices and patch culling are lost. All other tessellation
forms return `Unsupported`.

**Stereo-only 2021+ passes.** When a 2021+ pass has no single-eye variants, `multiview.rs`
uses its `UNITY_SINGLE_PASS_STEREO` ones. Those pick matrices and the camera position from arrays
by `unity_StereoEyeIndex`, which becomes the eye being drawn. `unity_StereoScaleOffset` becomes
`(1, 1, 0, 0)`, because each eye has its own image on Quest. A program that reads window
coordinates, `_ScreenParams`, any other stereo value or that of a fixed eye is `Unsupported`.
Without such variants either, it falls back to `STEREO_INSTANCING_ON` ones if they do not read
stereo or instance inputs. The report notes both.

**Structured buffers** can have another register in each stage in Direct3D. All stages of a GLSL program
use the one that the pixel stage has, or else they would not link.

**Texture sizes.** Compilers ask `resinfo` for all four values even if only the width is used. GLSL
ES cannot count mip levels, so a program is only `Unsupported` if it reads that value.

These are `Unsupported`: ray tracing shaders, more than 16 textures in one stage (OpenGL ES 3 guarantees
no more, Direct3D 11 allows 128), non-triangular or side-effecting tessellation, keywords that a
tessellation or geometry stage has and the vertex and pixel stages lack, the opcode `bfi`, and shaders
whose version precedes 201708220. So are geometry shaders with several output streams, instances of
their own (`dcl_gsinstances`), structured buffers, or more output than OpenGL ES 3.2 guarantees (256
vertices and 1,024 components), and, together with one, hull or domain programs that depend on the eye,
counter-clockwise patches, hull control point phases and `pow2` partitioning.

Buffers for GPU instancing are written as HLSLcc does: an array of structures under Unity's own names,
such as `unity_Builtins0Array[id].hlslcc_mtx4x4unity_ObjectToWorldArray`. Up to translator revision 11
they were a plain `vec4` array instead. On a Steam Frame's OpenGL driver, a test that fills the buffer
by those names drew nothing with such programs, and draws them now. Direct3D reads these buffers by row, so
`ir/instances.rs` checks that each computed row starts from a whole instance, and refuses the program
if it cannot tell. OpenGL can place a vector later than Direct3D does; the stored offsets are then
OpenGL's.

### GLSL ES to IR

`glsl/parse.rs` (with `lexer.rs`, `preprocess.rs`, and `parse/`) parses combined
`#ifdef VERTEX` / `#ifdef FRAGMENT` GLSL ES 3.00 and 3.10 programs into two `ir::Module`s. It refuses
programs with more stages than those.
It drops precision qualifiers, undoes HLSLcc's `hlslcc_mtx4x4` prefix, maps
`gl_ViewID_OVR` to `Place::Eye`, `gl_FragCoord` to `Place::GlFragCoord`,
`UnityStereoGlobals` members to `Place::StereoMatrix` / `StereoPosition` /
`StereoPositionAt`, instancing blocks to `Block` with `std140` member layout, and storage
buffers to `Word`. It sets `uses_clip_space` when clip-space `y` or `z` feeds anything
besides `gl_Position`, and recognizes `bf_toDirect3d` from our own writer.

Reads of `unity_StereoScaleOffset`, unknown functions, unknown types, and unknown
qualifiers return `Unsupported`.

### IR to D3D11

`emit/` turns a vertex and a pixel IR module into Shader Model 4.0 (5.0 when requested or
when structured buffers need it) DXBC containers with `ISGN`, `OSGN`, `SHDR` or `SHEX`, and
`SFI0` on instanced vertex shaders, with no `RDEF` chunk. Shared Unity constant buffers take
exact offsets and declared sizes from `Options::layouts`; remaining uniforms pack into
`$Globals`. `Instanced` takes the eye from `SV_InstanceID & 1`, halves `SV_InstanceID` for
instancing, writes `SV_RenderTargetArrayIndex`, and sets `unity_StereoScaleOffset` to the
identity. `SinglePass` reads the eye from `UnityStereoEyeIndex` and turns listed screen
texture arrays into 2D textures scaled and offset by `unity_StereoScaleOffset`.

Where Direct3D and GLSL differ:

- Shifts emit `ishl`/`ishr`/`ushr` (D3D11 masks the count to 0..31; GLSL shifts outside that are undefined).
- Float `%` emits `a - floor(a / b) * b` (GLSL `mod`); signed integer `%` keeps the dividend's sign.
- Float `min`/`max` emit D3D11 `min`/`max`, which return the non-NaN operand.
- Float-to-int emits `ftoi`/`ftou`, which truncate, map NaN to 0 and clamp overflow.
- Integer division emits `udiv` (directly or on magnitudes), returning `0xFFFFFFFF` and the dividend on zero.
- A minus sign or `abs` on a literal is worked out here, because drivers may ignore modifiers
  on immediates.
- `GlFragCoord` converts `SV_Position` with `y = _ScreenParams.y - y`, `z = 1 - z` and `w = 1 / w`; `FragDepth` writes `1 - depth`.

`Mono` rejects leftover `Place::Eye`, `Place::StereoMatrix` and `Place::StereoPosition`.

### Quest to PC

`crates/engine/src/shader/api/to_d3d11.rs` makes `pc-birp-sp` and `pc-birp-spi` shaders from Quest ones, by
way of the parser and `emit/` above, and `data.rs` converts the rest of the bundle. This is
only for assets without a PC bundle: Quest shaders often have less detail than PC ones, and
the report says so for each shader. The result has the shape of the PC half of each pair:

- `platforms` is 4, the only hardware tier is 3, and the two stages have entries of their own.
- `STEREO_MULTIVIEW_ON` becomes `STEREO_INSTANCING_ON` or `UNITY_SINGLE_PASS_STEREO`.
- Records for GLES2 and `STEREO_INSTANCING_ON` are left out. Some Quest bundles have these besides
  the GLES3 multiview ones, and GLES2 records count in a blob of their own. A pass that has nothing
  else is `Unsupported`, as it would become invisible.
- Fragment variants with a keyword that no vertex variant has are left out, with a note. Quest links
  both stages under the vertex variant's keywords, so there they are never used either.
- Unity's own constant buffers have the layouts measured in PC bundles from 2017.3 to 2021.3.
- A pixel program is made with one vertex program but may run with several. If they do not
  pass values in the same registers, the shader is `Unsupported`.

**From Unity 2021 on** the storage differs, as measured in the seven Quest map bundles and the PC
bundles of the same maps:

- Unity builds Quest shaders for Vulkan too, in a blob of its own. Only the GLES3 programs are read,
  which the program type tells apart, and the rest is left out.
- Only the vertex stage has entries, once for each hardware tier. `m_ProgramMask` alone says which
  stages a pass has. The fragment stage gets the same variants as the vertex stage.
- On PC, the entries are in the last of four groups, buffers and bindings are in entries of their
  own, and `stageCounts` is 2 instead of 1.
- The stereo keyword is added to the shader's table if it is not there.

GLSL from Unity has two forms that only some shaders need. Arrays in a function, such as `ImmCB_0`
and `TempArray0`, become indexable registers. `int_bitfieldInsert` is the one function that is read
besides `main` and our own, and only with exactly the text that Unity writes.

**Clip space** (`ir/opengl.rs`) is the reverse of the above. A program that uses clip space for
more than its position, or a pixel program that reads a projection, gets matrices in OpenGL's
form. `_ProjectionParams.x` is negated and point light shadows are reversed. Window coordinates
keep their direction, since the first row is the bottom one with both.

**The eye's number.** Unity passes it between stages as an interpolated float taken from
`UnityStereoEyeIndices`, which PC does not have. We use the eye itself, without interpolation.
In the Quest original, rounding can make some pixels of the right eye use the left one's camera.

**Main light shadows are left out**, for the same reason as in the other direction.

Stages other than vertex and pixel are `Unsupported`.

### BiRP to URP

`crates/engine/src/shader/pipeline/to_urp.rs` rewrites Built-in Render Pipeline shaders for URP
(`pc-urp-spi` and `quest-urp-multiview`), running *after* stereo/multiview conversion so `GrabPass` screen
textures are already promoted to texture arrays before the `GrabPass` is removed. Its rules
come from paired BiRP/URP demo bundles built in `harness/urp` (Unity 6000.4.7f1, URP 17.4.0)
for both D3D11 and GLES3:

- Adds `RenderPipeline = UniversalPipeline` to every SubShader and kept Pass.
- Gives forward passes (`FORWARDBASE`, `ALWAYS`, `VERTEX` or untagged) light modes that keep their order.
  See below.
- Keeps `ShadowCaster`, and drops BiRP-only passes (`FORWARDADD`, `DEFERRED`, `META`, `PREPASSBASE`,
  `PREPASSFINAL`, `VERTEXLM`, `VERTEXLMRGBM`) and `NEVER`.
  It also drops passes that BiRP never draws in a game: `SceneSelectionPass` and `Picking`, which
  are for the editor, and `DepthOnly`, which URP would start to draw.
- Leaves out GLES2 and Vulkan programs that a Quest bundle has besides its GLES3 ones.
- Compacts Unity 2021+ player blobs when passes are dropped so no orphaned `Parameters`
  entries remain.
- Drops `GrabPass` (`m_Type == 2`) and renames the grabbed texture (default `_GrabTexture` or
  custom name such as `_SceneColor` / `_Refraction`) and its `_TexelSize`/`_ST` uniforms to
  `_CameraOpaqueTexture`, noting in the report that `_CameraOpaqueTexture` captures opaques only.
  URP makes it after queue 2500. What reads it in an earlier queue finds it empty, and is not changed.
  For D3D11 it also turns the sign of the size's height. See below.
- Moves render queues that URP does not draw to the nearest one that it does. See below.
- Renames `_WorldSpaceLightPos0` → `_MainLightPosition`, `_LightColor0` → `_MainLightColor`,
  and the `UnityLighting` cbuffer → `UnityUrpLighting` (so Unity populates `_MainLightPosition`
  from URP's global shader property), updating both metadata and GLES3 GLSL identifiers.

**Order of passes.** On 2026-12-28 small shaders in Unity 6000.4.7f1 (URP 17.4.0, Metal) showed that:

- On an object, URP draws one pass for each light mode: first `SRPDefaultUnlit`, then `UniversalForward`,
  then `UniversalForwardOnly`. The order in the shader does not matter, nor does the SRP batcher. A
  pass without a light mode counts as `SRPDefaultUnlit`. One with `Always` is drawn as an error.
- In a skybox, a pass with any of those three light modes is not drawn. One without is.
- A pass that a script draws by its number is drawn whatever its light mode.

So the passes get those three places in their own order, and the first place is left without a light
mode. `FORWARDBASE` avoids the first place if it can, because converting back makes the other two
`FORWARDBASE` again. Up to revision 12, the first pass got `UniversalForward` and the second
`SRPDefaultUnlit`, so URP drew them the wrong way round, and skyboxes not at all. In the corpus that
was 51 SubShaders in 15 assets, and one skybox.

Two kinds of SubShader keep all passes without a light mode, however many there are: those with
`PreviewType` `Skybox`, and those with more than three forward passes that all have `Cull Off`,
`ZTest Always`, `ZWrite Off` and no light mode. Scripts draw the second kind by number.

**Vertex lights.** On 2026-12-29 small shaders in the same Unity showed what BiRP's forward path does:

- It draws a `Vertex` pass, unless the SubShader also has a `ForwardBase` or `ForwardAdd` pass. It never
  draws `VertexLM` or `VertexLMRGBM`, which are for objects with a lightmap.
- It treats a pass without a light mode as a `Vertex` pass if it has `Lighting On`, even if it has
  programs. With `Always` or `ForwardBase`, `Lighting On` changes nothing.

URP draws neither kind, but `Lighting On` does not stop it from drawing its own three light modes. So
these passes are kept or dropped by BiRP's rule, and the ones that stay without a light mode lose
`Lighting On`. URP does not fill in BiRP's vertex lights, so they can look darker. The report says so.

**Render queues.** The same test showed that URP only draws queues 0 to 5000, and BiRP all of them. A
`Queue` tag above that becomes `Overlay+1000`, and one below it `Background-1000`. The report says so. A
queue that a material sets itself is left as it is, because none was found outside that range.

**Height of the screen copy.** In a Unity 6000.4.7f1 player on Direct3D 11, the `y` of the grabbed
texture's `_TexelSize` is negative in BiRP, and that of `_CameraOpaqueTexture_TexelSize` is positive in
URP. Shaders use it to tell which way up the image is, so glass bent the wrong way. A D3D11 program that
reads it now starts by copying that row of the constant buffer with the height negated, and reads the
copy. Hull shaders that read it are `Unsupported`, and so are programs with no register left for it. On
desktop OpenGL the height is positive in both pipelines, so GLES programs stay as they are. That was
not measured on a Quest.

Up to revision 13, `Vertex` passes were dropped, and `Lighting On`, queues and the height stayed as they
were.

**`UsePass`** stays if the pass it names does. A pass from the same bundle takes the place that its own
shader gave it, and the passes around it have to fit. The only other one that is kept is the shadow
pass of a legacy shader that comes with Unity, which the game may not have. The report says so.

These are `Unsupported`: any other `UsePass`, shaders targeting another non-URP `RenderPipeline`, more
than three forward passes in one SubShader, and unknown `LightMode` tags.

`crates/engine/src/shader/pipeline/bytecode.rs` edits D3D11 programs in both directions. It finds the
constants by name, so it runs before the renaming. Variants can share a program. If they need different
edits, each gets a copy.

`crates/engine/src/shader/pipeline/rename.rs` does the renaming in both directions, and only for
programs that a kept pass uses. Two old names can become one, such as two grab textures in a pass:

- The pass keeps one number for the name, and everything that had the other number gets that one.
- GLSL refuses a second declaration, and does not link stages that give a uniform another
  precision or location. All stages get the declaration with the lowest location, and texture
  bindings for other locations are removed. If types or array sizes differ, or a uniform is in a
  block, the shader is `Unsupported`.
- D3D11 bytecode still reads both registers, so both keep a binding with the new name. No corpus
  asset has this, and nobody has tested it in Unity.

### URP to BiRP

`crates/engine/src/shader/pipeline/to_built_in.rs` and `crates/shader/src/urp.rs` reverse the
rewrite when a shader has no built-in SubShader of its own (every SubShader targets `UniversalPipeline`), running
*before* stereo/multiview conversion:

- Removes `RenderPipeline = UniversalPipeline` from SubShaders and kept Passes, maps
  `UniversalForward` / `UniversalForwardOnly` → `FORWARDBASE`, drops `LIGHTMODE` from
  `SRPDefaultUnlit` (so BiRP draws it as an untagged pass), keeps `ShadowCaster`, and drops
  URP-only passes (`DepthOnly`, `DepthNormals`, `DepthNormalsOnly`, `UniversalGBuffer`,
  `Universal2D`, `MotionVectors`, `XRMotionVectors`, `Meta`, `SceneSelectionPass`, `Picking`,
  `ScenePickingPass`).
- Inserts a `GrabPass` (for `_GrabTexture`, or `_CameraOpaqueTexture` if `_GrabTexture` is already
  in use) when a SubShader samples `_CameraOpaqueTexture`, and renames `_CameraOpaqueTexture`
  (with `_TexelSize` / `_ST`) to `_GrabTexture` so stereo passes recognise it as a screen texture.
  For D3D11 it turns the sign of the size's height back, for the reason given above.
- Renames `_MainLightPosition` → `_WorldSpaceLightPos0`, `_MainLightColor` → `_LightColor0`,
  `UnityUrpLighting` → `UnityLighting`, and `_ScaledScreenParams` → `_ScreenParams`, which can
  already be present.
- Remaps URP's `UnityStereoViewBuffer` (66 rows, measured in Unity 6000.4.7f1 / URP 17.4.0) into
  BiRP's `UnityStereoGlobals` (68 rows) in both metadata and D3D11 bytecode, shifting
  `unity_StereoMatrixV` / `unity_StereoMatrixInvV` / `unity_StereoMatrixVP` (-8 rows) and
  `unity_StereoCameraProjection` / `unity_StereoCameraInvProjection` (-16 rows).
- Folds URP-only uniforms that BiRP leaves zeroed (`_GlobalMipBias`, `_RTHandleScale`,
  `_ScaleBiasRt`, `_ScaleBias`) to their BiRP fallback constants in D3D11 bytecode (and as GLSL
  `const` declarations on GLES3).
- Allows single-eye camera values (`unity_MatrixVP`, `unity_MatrixV`, `_WorldSpaceCameraPos`, etc.)
  stored in `$Globals` when generating stereo variants from mono URP shaders.

`UsePass` is kept by the same rule as in the other direction.

These are `Unsupported`: any other `UsePass`, shaders targeting another non-URP `RenderPipeline` (such as
`HDRenderPipeline`), unknown `LightMode` tags, URP shaders with no built-in-compatible passes,
`UnityStereoViewBuffer` on GLES3, and reads of `unity_StereoMatrixInvP` or
`unity_StereoMatrixInvVP` (which BiRP's `UnityStereoGlobals` does not provide). Shaders that
already have an untagged built-in SubShader are left unchanged.

## Order of preference

1. **Reuse** a program in the asset that already suits the target.
2. **Replace** a known shader with a hand-made equivalent.
3. **Translate** the bytecode.
4. **Fall back** to a generic shader that keeps main texture, colour and blending.

Replacement matches on a hash of the program, not the shader's name, because
authors edit shaders without renaming them.

## Checking translations

1. Unit tests on small programs for each instruction.
2. Every corpus shader decodes, translates and compiles in the target's compiler.
3. Pixels: render source and translation in the same scene and compare both eyes.
4. The game, then a headset.

Unity's own compiled variants in the PC/Quest pairs show the expected structure.
Existing translators such as HLSLcc can be test comparisons, not dependencies.
