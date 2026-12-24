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

**Gaps:** no URP references, and only sabers have been examined.
