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

**Gaps:** no URP references, and only sabers have been examined.
