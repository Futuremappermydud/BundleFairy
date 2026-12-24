# Corpus and findings

`corpus/manifest.toml` pins 68 BeatMods sabers by id and MD5: 14 linked PC/Quest
pairs (all CC0) and 40 randomly chosen PC sabers. Files are downloaded, not
committed.

Measured on 2026-12-23:

**Catalogue (2,214 verified sabers)**

- 2,198 `.saber` and 16 `.whacker`
- Of the `.saber` files, 2,184 are labelled `birp_sp` and 14 `birp_spi`
- None are labelled `urp_u6`
- 2,161 `.saber` files point to ModelSaber's "unknown license" page; one is
  CC BY-NC-ND

**Pinned files**

- Unity versions run from 2017.3.0f3 to 6000.0.40f1. In the random sample, 25 of 40
  are 2018.1.6f1.
- All PC shaders are D3D11. All Quest shaders are GLES3 and list
  `STEREO_MULTIVIEW_ON`.
- All 14 paired `.whacker` files hold both a PC and an Android bundle. Shaders in
  those PC bundles list no stereo keywords.
- The random sample uses 69 distinct shader names, so a replacement table alone
  will not cover the catalogue.
- PC textures are mostly DXT1 and DXT5. Quest textures are mostly ETC and ETC2.

**Serialized files** (82, one per bundle, holding 15,595 objects)

- Formats are 17 (27 files), 21 (49) and 22 (6). All are little-endian and have
  type trees. Formats 18 to 20, big-endian files and files without type trees are
  tested only with synthetic bytes.
- Unity 6000.0 aligns objects to 16 bytes. Every older version here uses 8, including
  2021.3, which has the same format number.
- Object data is not stored in table order, which is by path id.
- No object uses managed references (`SerializeReference`), so reading one through
  its type tree is `Unsupported`. Its raw bytes are still kept.

**PC shader programs**

The PC bundles hold 8,693 D3D11 programs, of which 1,151 are unique by container.
All 1,151 decode and re-encode exactly, including their checksums.

| Stage | SM 4.0 | SM 5.0 |
| --- | --- | --- |
| Vertex | 497 | 59 |
| Pixel | 488 | 79 |
| Hull | | 6 |
| Domain | | 22 |

There are no geometry or compute programs. The counts below are unique programs.

- **Opcodes:** 54 distinct, not counting declarations. `mad`, `mul`, `add`, `mov`
  and `dp3` are the most used. 245 programs branch and 72 loop.
- **Rare opcodes** (12 programs or fewer): `ld_structured`, `imul`, `itof`, `utof`,
  `rcp`, `ubfe`, `round_pi`, `round_ne`, `break`, `sample_b` and the hull phases.
- **Textures:** 471 programs declare a 2D texture, 224 a 3D texture and 150 a cube
  map. None declares a texture array or multisampled texture. 12 read a structured
  buffer.
- **Texture access:** only `sample`, `sample_l`, `sample_b` and `sample_c_lz`.
- **Stereo:** Unity's metadata lists a stereo constant buffer for 413 programs: 280
  vertex, 119 pixel and 14 hull or domain.
- **Instancing:** 62 programs read the instance id, and 43 of those also use a
  stereo buffer. 35 already write the render target array index from the vertex
  shader, as SPI needs.
- **Constant buffers:** 427 programs compute an index into one.

`cargo xtask dxbc` prints all of these except the stereo count, which needs Unity's
metadata.

**Loading in Unity**

Measured with the [Unity harness](../harness/README.md) in the 6000.4.7f1 editor on
macOS (Metal). The 68 files hold 82 bundles.

| Unity version | Windows | Android |
| --- | --- | --- |
| 2017.3.0f3 | 1 of 1 | |
| 2018.1.6f1 | 25 of 25 | |
| 2018.4.14f1 | 1 of 1 | |
| 2019.3.1f1 | 1 of 1 | |
| 2019.3.2f1 | 1 of 1 | |
| 2019.3.15f1 | 33 of 33 | 14 of 14 |
| 2021.3.16f1 | 5 of 5 | |
| 6000.0.40f1 | 1 of 1 | |

- All 82 load, and their saber prefabs instantiate, with no errors logged. This does
  not show that they render.
- Two bundles (4388 and 5656) log a warning that a texture wrap mode is not supported
  on this GPU.
- All 82 have missing scripts, as expected without game code.
- No shader runs its own code here. Of 409 shaders in the bundles, 98 count as
  supported, and all 98 name a fallback.

**Converting to single-pass instanced**

All 68 files convert to `pc-birp-spi`. Of their 329 PC shaders:

| Shaders | Result |
| --- | --- |
| 220 | translated from their SP variants |
| 78 | translated from single-eye variants, having no stereo ones |
| 29 | already SPI (Unity 2021.3 and 6000.0), unchanged |
| 2 | no programs, unchanged |

- **Images:** the 298 translated shaders have 1,282 distinct variants. Drawn with D3D11
  (D3DMetal) and made-up inputs, all 1,282 match the original in both eyes to within
  0.1%, and in every one the two eyes differ. See the
  [harness](../harness/README.md) for what that leaves out.
- **Double-wide originals:** 1,090 of the 1,282 also match when the originals share one
  wide target as in SP. The other 192 all work with screen positions, and the report
  notes each of their shaders.
- **Unity:** all 68 Windows bundles load and instantiate in the editor with no errors.
  Only the 298 translated shaders changed.
- **Not tested:** the game, a headset, or any Unity player drawing in SPI.

**Converting to single-pass**

- **Round trip (SP → SPI → SP):** all 966 distinct variants drawn with D3D11 (`cargo xtask render single-pass`)
  match Unity's SP originals in both eyes.
- **Unity-made SPI shaders (29 in Unity 2021.3 and 6000.0):** all 29 convert to `pc-birp-sp`.
  Of 136 distinct variants drawn against the SPI originals slice by slice, 127 match in both eyes.
  The 9 that differ are `BeatSaber/Unlit Glow` (1 variant, eye 1 empty) and
  `Just_Ashtin_/FresnelAdvanced` (8 variants, eye 1 empty and eye 0 overdrawn) in `7919-0.bundle`,
  whose Unity-compiled SPI vertex shaders do not output `SV_RenderTargetArrayIndex`.
- **Extra `birp_spi` survey files (14):** 13 convert to `pc-birp-sp` (including `7930` and `7892`,
  which use `bfi` and direct `and` writes to the eye output). `8155` (`Custom/rsih saber mat`) is
  `Unsupported` because it uses an unshifted `iadd` on the raw instance id.

**PC/Quest pairs**

The two halves of all 14 pairs have the same objects, path ids and type trees. They
differ only in shaders, textures, the bundle's name and the build target.

- Unity turned DXT1 into ETC (34) and DXT5 into ETC2 RGBA8 (47), and left RGBA32 alone.
- Every Quest shader has three copies of each variant, one for each hardware tier.
- PC variants compiled for `SHADOWS_SCREEN` read a screen texture. The Quest ones read
  the light's shadow map.

**Converting to Quest**

All 68 files convert to `quest-birp-multiview`, 54 of them from `.saber` to `.whacker`
(including 7061 via the tessellation fallback and 7919, 7928, 7940, 7976, 8122, 8167 from
Unity 2021.3 or 6000.0).

For the 14 pairs, the PC half was converted and compared with Unity's Quest half:

- **Objects:** the 2,641 that are not shaders or textures are equal, apart from the
  bundle's name and texture stream positions. Render state is equal in all 80 shaders.
- **Variants:** 8,610 are in both. We lack 96, all fragment programs in one pass of
  `BeatSaber/Uber` (7885 and 8121) for which Unity's version has no vertex programs.
- **Textures:** 201 are at least as close to the PC original as Unity's. Nine are further
  off, two of them by more than 1 dB: 49.1 against 52.1 dB, and 42.1 against 43.5 dB.

**Images:** all 68 files together have 608 distinct multiview variants (up from 562). Each
was drawn with GLES and compared with the PC version drawn with D3D11, using made-up
inputs:

| Variants | Result |
| --- | --- |
| 589 | match in both eyes (all 46 new variants match). Unity's version also matches for 103, does not for 15, and does not exist for 471. |
| 8 | differ, but no more than Unity's: `Urki/NoteSimple`, which cuts pixels at a threshold |
| 10 | differ, but so does the D3D11 version from itself when its settings move by 0.0002% and its image by a 256th of a pixel: `StarNest` (5656) |
| 1 | differs for an unknown reason: `Custom/FusionIsRetarded` (4666), a ray-marched fractal, in 17% of its pixels |

There is no variant where Unity's version matches and ours does not.

**Sabers to whackers:** 84 of the 86 trails in the 54 `.saber` files map to whacker trails.
The other two (3968) are disabled by their author. 19 sabers have neither a description nor
a cover image. One published whacker (7908) names a cover image it does not contain.

**Unity:** all 122 bundles in the 61 converted files load and instantiate in the editor
with no errors. The Quest shaders do not run there.

**Not tested:** a headset, the Quest game or its mods, and speed or memory use there. All
Quest references are from Unity 2019.3, so nothing shows that a Quest player accepts
the output for older versions. No reference has a grab pass.

**Parsing Quest GLSL ES**

- `cargo xtask glsl` parses 306 of 306 distinct GLES3 programs from the 14 Android
  bundles (154 multiview).
- `cargo xtask render glsl` parses each program, writes it back with `glsl::write`, and
  draws both with ANGLE on SwiftShader. 306 of 306 match in both eyes (0 clear in both
  eyes, 0 differ, 0 draw errors).

**Round-tripping IR to DXBC**

`cargo xtask render emit` lowered 1,035 distinct D3D11 vertex and pixel pairs from the
corpus (29 Unity 2021/6000 shader blobs excluded as version `202012090`) and re-emitted
them through `emit`:

| Mode | Tried | Emitted | Accepted | Matched (0.1%) | Differed |
| --- | --- | --- | --- | --- | --- |
| `Mono` | 1,035 | 1,030 | 1,030 | 990 | 40 |
| `Instanced` | 552 | 547 | 547 | 523 | 24 |
| `SinglePass` | 552 | 547 | 547 | 517 | 30 |

All 5 unemitted pairs in each mode are `7061 ossocore/DistortionFlow` (tessellation). No
emitted pair was rejected or blank. All 40 `Mono` and 24 `Instanced` diffs are `5656
All4thlulz/StarNest/2D Double Sided (ViewDir)` (32/16) and `8121 Urki/NoteSimple` (8/8).
`SinglePass` has 6 additional diffs (`5319 BeatSaber/Standard`, `5656 Olanigan/IceBreak`,
`5968 N5KK7/Grabpass :3`, `7257 Alasta/Refraction`) from packed screen textures compared
against separate-eye originals.

**Converting Quest to PC**

`cargo xtask corpus pc` takes the PC half away from the 14 pairs and makes it again from
Unity's Quest half. The other 54 files have no Quest half, so they go to Quest and back.

- **Pairs:** all 14 convert to both `pc-birp-spi` and `pc-birp-sp`. Every object that is not a
  shader or texture equals the one in Unity's PC half, apart from the bundle's name.
- **The others:** 48 of 54 convert. The other six are from Unity 2021 or later.
- **Textures:** 209 of 210 in the pairs get the format Unity used. The other stays RGB24, where
  Unity has DXT1. Compressing twice costs quality: 76 are within 1 dB of the Quest texture's
  distance to Unity's PC one, 125 are 1 to 3 dB further and 9 more than that. One texture, in
  7949 and 7977, falls below 30 dB: 28.3, where the Quest one has 29.5.
- **Unity:** all 124 converted bundles load and instantiate in the editor with no errors.
- **Images:** drawn with D3D11 and compared with the GLES programs they came from
  (`cargo xtask render pc`), by the same rule as above:

| Variants | Mono | SPI | SP |
| --- | --- | --- | --- |
| match | 551 | 552 | 552 |
| differ, but the shader is unstable (`StarNest`), or listed with a reason | 11 | 12 | 12 |
| differ otherwise | 0 | 0 | 0 |

The two that are listed are `FusionIsRetarded` (4666), unexplained in both directions, and
one variant of `FresnelAdvanced` (7949), where the Quest original picks the wrong eye for some
pixels. With rounding added to that original, 2 pixels of the right eye differ instead of 422.

**Compared with Unity's own PC shaders** (`cargo xtask render pc unity`), 103 of 126 variants from
the pairs draw the same. The other 23 are in shaders whose Quest version by Unity differs too.
Quest shaders are not always the same as PC ones, so an asset's own PC bundle is always kept.

**Sabers outside the corpus**

254 more PC sabers from the BeatMods listing were converted, without drawing them:

| Target | Converted | Refused |
| --- | --- | --- |
| `pc-birp-spi` | 252 | 5033 (several graphics APIs), 5940 (geometry shader) |
| `pc-birp-sp` | 253 | 8155 (unrecognised use of the instance id) |
| `quest-birp-multiview` | 251 | 4829 (crunched texture), 5033 (old shader format), 5940 (geometry shader) |

**Gaps:** no URP references, and only sabers have been examined.
