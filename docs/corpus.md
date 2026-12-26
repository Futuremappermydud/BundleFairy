# Corpus and findings

`corpus/manifest.toml` pins 202 assets by id and checksum. `cargo xtask corpus fetch` downloads
them (670 MB). They are never committed.

| Kind | Assets | Uploaded | Unity |
| --- | --- | --- | --- |
| Sabers, `.saber` | 107 | 2018 to 2024, 2026 | 2017.2 to 2019.4, 2021.3, 6000.0 |
| Sabers, `.whacker` | 14 | 2026 | 2019.3, for PC and Quest |
| Notes, `.bloq` | 21 | 2020 to 2024, 2026 | 2018.1, 2018.4, 2019.3 |
| Platforms, `.plat` | 25 | 2018 to 2024 | 2017.3 to 2019.3 |
| Avatars, `.avatar` | 18 | 2018 to 2021, 2023, 2024 | 2017.3 to 2019.3 |
| Vivify map bundles | 17, from 6 maps | 2025, 2026 | 2019.4 and 2021.3 for PC, 2021.3 for Quest |

Everything here was measured on 2026-12-25 unless it says otherwise. Nothing has been tested in the
game or on a headset.

## Where the assets come from

**BeatMods** has everything but the map bundles.

- 14 sabers are linked to a `.whacker` of the same saber. All 28 files are CC0.
- 40 sabers were picked at random.
- 117 assets (53 sabers, 21 notes, 25 platforms, 18 avatars) were picked by a rule, to cover as
  many Unity versions and years as possible. Only verified assets count, without an NSFW tag or a
  placeholder date. In the order of their MD5, take two sabers and one of each other kind for
  every Unity `major.minor`, then go on to 12 sabers and four of each other kind for every year.
  Take at most one per uploader, kind and year, except from "ModelSaber Importer", which holds
  many people's work. One is CC0; the other 116 have the licence `custom`.

**LunarRepo** (`https://repo.totalbs.dev`) is where Vivify gets bundles by default. The 17 here
belong to 6 of its 15 maps, chosen by hand. It states no licences, and its terms forbid data
mining, so do not mirror it. A bundle's id is the CRC of its unpacked contents, which is what a
map's `Info.dat` lists.

Verified assets on BeatMods by year of upload. No upload is dated 2025, and three avatars with a
placeholder date are left out:

| | 2018 | 2019 | 2020 | 2021 | 2022 | 2023 | 2024 | 2026 | All |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| `.saber` | 21 | 716 | 399 | 440 | 269 | 225 | 91 | 37 | 2,198 |
| Notes | | | 118 | 40 | 6 | 7 | 5 | 1 | 177 |
| Platforms | 3 | 105 | 30 | 31 | 23 | 12 | 18 | | 222 |
| Avatars | 12 | 337 | 46 | 59 | | 2 | 4 | | 460 |

- The PC sabers come from 49 exact Unity versions, but 2018.1.6f1 made 1,392 of them (63%).
- There are 16 `.whacker` files, all sabers. Nothing else has a Quest version, and there are no
  walls or health bars.
- Of the `.saber` files, 14 are labelled `birp_spi`, the rest `birp_sp`. None is `urp_u6`.

## What the files hold

**Serialized files.** The 202 assets hold 216, one per bundle, with 118,649 objects. All read back
equal after being written.

- Formats are 17 (101 files), 21 (103) and 22 (12), from 27 exact Unity versions. All are
  little-endian and have type trees. Formats 18 to 20, big-endian files and files without type
  trees are tested only with synthetic bytes.
- Unity 6000.0 aligns objects to 16 bytes. Every older version here uses 8, including 2021.3,
  which has the same format number.
- Object data is not stored in table order, which is by path id.
- In type trees from Unity 2021.3, a name can point into the middle of a common string.
- No object uses managed references (`SerializeReference`), so reading one through its type tree
  is `Unsupported`. Its raw bytes are still kept.

**Other kinds than sabers** have one prefab, as sabers do. Its name and its main script are what a
mod looks for:

| Kind | Prefab | Scripts |
| --- | --- | --- |
| Notes | `_customnote` | `NoteDescriptor` in all 21, `DisableNoteColorOnGameobject` in 11 |
| Platforms | `_customplatform` | `CustomPlatform` in all 25, `TubeLight` in 11, `TrackMirror` and `TrackRings` in 4 each |
| Avatars | `_customavatar` | `AvatarDescriptor` in all 18, `VRIK` in 14, `DynamicBone` in 11 |

Vivify bundles have any number of prefabs and materials, and no fixed names. Some hold 3D textures,
texture arrays, fonts and video, which nothing else here has. Cameras and render textures are also
in one saber (6568) and one platform (6781).

**Graphics APIs.** PC bundles hold D3D11 programs, and in the two from Unity 2017.2 (5016, 5033)
also some for a second API. Quest bundles hold GLES3 programs, and those from Unity 2021.3 Vulkan
as well.

### PC shader programs

The 197 PC bundles hold 40,465 D3D11 programs in 1,214 shaders, of which 6,336 are unique by
container. All 6,336 decode and re-encode exactly, including their checksums. Another 6 shaders,
in 5016 and 5033, have a program format older than any we read (201609010), and 3 have no programs.

| Stage | SM 4.0 | SM 5.0 |
| --- | --- | --- |
| Vertex | 1,608 | 333 |
| Pixel | 1,894 | 2,405 |
| Hull | | 14 |
| Domain | | 50 |
| Geometry | 20 | 12 |

The counts below are unique programs. `cargo xtask dxbc` prints them.

- **Opcodes:** 79 distinct, not counting declarations. `mul`, `mad`, `add`, `mov` and `dp3` are
  the most used. 3,133 programs branch and 675 loop.
- **Textures:** 3,902 programs declare a 2D texture, 2,903 a 3D texture, 1,753 a cube map and 166 a
  texture array. None declares a multisampled texture. 18 read a structured buffer.
- **Stereo and instancing:** 493 programs read the instance id. 339 write the render target array
  index, as SPI needs.
- **Constant buffers:** 3,096 programs compute an index into one.
- **Geometry shaders** are in 6 assets: an avatar (3940), a platform (6781) and four map bundles.

## What converts

On 2026-12-26, 182 of the 202 assets converted to every target.

| Kind | SPI | Quest | PC URP | Quest URP |
| --- | --- | --- | --- | --- |
| `.saber` | 105 of 107 | 105 | 105 | 105 |
| `.whacker` | 14 of 14 | 14 | 14 | 14 |
| Notes | 21 of 21 | 21 | 21 | 21 |
| Platforms | 24 of 25 | 24 | 21 | 21 |
| Avatars | 17 of 18 | 17 | 17 | 17 |
| Vivify, PC | 10 of 12 | 6 | 7 | 4 |
| Vivify, Quest | 0 of 5 | 5, unchanged | 0 | 0 |

What converts to SPI also converts from there to SP, except two map bundles with geometry shaders
(1446668609, 2608972127). An asset that is already made for a target comes back unchanged.

The other 20 are refused for at least one target. The manifest lists each refusal with the first
reason found, and `cargo xtask corpus` fails if one changes. The 3D textures and the texture array
below come after another reason, and were found by looking for them.

| Reason | Assets | Targets |
| --- | --- | --- |
| Geometry shaders | 3940, 6781 and the PC bundles of maps 43999 and 43a4b | Quest, the other PC stereo mode, and PC URP from SP |
| 3D textures | the PC bundles of map 43999 | Quest |
| Quest shaders from Unity 2021 or later | the five Quest map bundles | PC |
| Several graphics APIs, and program format 201609010 | 5016, 5033 | all but SP, which they are |
| Several graphics APIs | the five Quest map bundles | Quest URP |
| The `bfi` instruction, and a texture array | both PC bundles of map 51304 | Quest |
| More than two forward passes, `UsePass`, or an unknown `LightMode` | 5610, 6319, 7151 and three map bundles | URP |

**Notes, platforms and avatars become a bare Android bundle.** Their shaders, textures and meshes
are converted, but their scripts stay those of the PC mods, so no Quest mod is known to load them.
Only sabers get a package that one reads, `.whacker`. For notes, Qosmetics has a similar one,
[`.cyoob`](https://github.com/Qosmetics/UnityProject/wiki/Layout), but the corpus has no example.

**A Vivify map cannot be converted as an archive.** Its `Info.dat` lists the CRC of each bundle, and
Vivify refuses one that does not match. Convert a bundle by itself and update `Info.dat`. That gives
the map another hash, because [SongCore](https://github.com/Kylemc1413/SongCore) computes it from
`Info.dat` and the difficulty files.

## Translation cost

On 2026-12-26 we ran revisions 6 and 7 of the release CLI on all 202 pinned inputs for
the two profiles below, alternating which ran first. Each conversion ran in a fresh
process on an Apple M4 Pro with macOS and Rust 1.95.0. Time includes startup and file I/O.
Peak RSS is the largest per-process resident set reported by `/usr/bin/time -l`. Other
checks ran on the same machine, so timings and memory are approximate.

| Profile | Common successes | Total time | Peak RSS | Total output |
| --- | ---: | ---: | ---: | ---: |
| `pc-birp-spi` | 191 | 92.7 → 43.3 s | 870 → 482 MiB | 1,089.3 → 1,032.8 MB |
| `quest-birp-multiview` | 191 | 284.8 → 135.9 s | 1,455 → 658 MiB | 1,199.9 → 1,181.5 MB |

These totals include 15 PC and 19 Quest inputs already suitable for their targets. Counting
only inputs that needed translation, PC time fell from 85.8 to 41.0 seconds and Quest time
from 276.7 to 130.6 seconds. Median peak RSS per input fell from 30.6 to 19.9 MiB for PC
and from 53.4 to 31.3 MiB for Quest. Peak RSS rose for 17 individual inputs, each by less
than 1 MiB. In a second run on the asset with the highest peak (5690), PC peak RSS went
from 926 to 483 MiB and Quest from 1,758 to 659 MiB.

Across all five profiles, 943 input and profile combinations succeeded in both revisions.
Of these, 482 outputs were byte-identical and 461 shrank. None grew. Together they saved
155.5 MB (3.0%). The smaller files matched their previous SHA-256 digests after unpacking
and rewriting with the previous LZ4 encoder. All 943 reports matched apart from the
translator revision. The same 65 combinations were refused in both revisions.

Avatar 5985 now converts to both Quest profiles under the default 1 GiB limit. Expanding one
mesh into a tree of values used to exceed that limit. Reading just the resource fields and
checking the other data in place avoids the expansion. Its two new Quest results are excluded
from the comparison. The selected fields matched a full decode across all 118,649 objects.

Measured separately on the 216 original bundles, rewriting with denser LZ4 reduced the total
from 1,244 MB to 1,167 MB (6.2%). Of those rewrites, 212 shrank and four were the same size.
The originals together were only 653 MB. Changing a bundle from LZMA to independently
readable LZ4 chunks can still make it larger. ZIP packages keep the fast LZ4 encoder because
better compression inside the archive sometimes increased its final size.

To time the engine on the pinned inputs, run the benchmark in release mode.

```sh
cargo run --quiet --release -p xtask -- corpus bench pc-birp-spi
cargo run --quiet --release -p xtask -- corpus bench quest-birp-multiview 5985 7041
```

The benchmark checks each input hash, runs one conversion at a time and prints milliseconds,
input bytes, output bytes and status per asset. It excludes file I/O from the timer, checks
expected refusals and counts unchanged assets as successes. Omit the ids for the whole corpus
or supply a kind such as `saber_saber`.

For peak memory on macOS, build once with `cargo build --release -p xtask`, then run
`/usr/bin/time -l target/release/xtask corpus bench quest-birp-multiview 5690`. Use one id
per process to measure assets separately.

## Loading in Unity

Measured on 2026-12-26 with the [Unity harness](../harness/README.md) in the 6000.4.7f1 editor
on macOS (Metal).

- All 216 original bundles loaded, and every prefab in them instantiated.
- All 216 rewritten copies matched their originals, both with LZ4 and without compression.
- All 1,548 bundles in the conversion outputs loaded and all 2,198 prefabs instantiated. The
  harness loaded 191 for SPI, 189 for SP, 306 for Quest, 362 from Quest back to PC, 199 for
  PC URP and 301 for Quest URP. It counted both halves of each output archive.
- Seven originals logged errors, a platform (6781) and six map bundles. Seven loads from the
  conversion outputs logged errors, all also seen in the corresponding originals.

This does not show that they render. No shader runs its own code there, and scripts are missing,
as expected without game code.

## Images

On 2026-12-26 the [standalone harness](../harness/README.md) drew distinct variants with
made-up inputs before and after conversion. Its README explains the rules and omissions.

| Conversion | Compared with | Variants | Match | Unstable | Other |
| --- | --- | --- | --- | --- | --- |
| SP or one eye to SPI | the original | 4,252 | 4,202 | 20 | 30 as Unity's |
| SP to SPI and back | the original | 3,886 | 3,886 | | |
| Unity's own SPI to SP | the original | 1,825 | 1,777 | 19 | 29 as Unity's |
| PC to Quest | the PC original | 1,644 | 1,621 | 21 | 2 listed |
| Quest to SPI | the Quest version | 1,520 | 1,496 | 21 | 3 listed |
| Quest to SP | the Quest version | 1,520 | 1,496 | 21 | 3 listed |
| Quest to PC, one eye | the Quest version | 1,518 | 1,495 | 21 | 2 listed |
| PC to Quest and back to SPI | the PC original | 1,470 | 1,442 | 28 | |

- **Unstable** variants differ, but so does the original from itself when its settings change by
  about as much as GPUs may round. In the first and third row that is at most 5 of some 9,000
  pixels.
- **As Unity's:** map 512ae has a PC bundle for SP and one for SPI, both made by Unity. In some
  variants of its Poiyomi shaders those two differ in 1 to 3 pixels, by up to 0.01. There ours looks
  exactly like the one Unity made for the same mode.
- **There and back** is the strictest test of the Quest translations, because one renderer draws
  both versions. In 1,410 variants no pixel differs by more than 0.001, and in 32 fewer than 2% do.
  The other 28 are the `StarNest` fractals (3976, 5656), by up to 0.05, and `NoteSimple` (7910),
  which hides pixels by noise.
- **Listed** in the code are two fractals and one variant of `FresnelAdvanced` (7949), whose Quest
  original picks the wrong eye for some pixels. The fractals are drawn differently by the two
  renderers. There and back, no pixel of `Custom/Fractal` (3976) differs by more than 0.001, and
  none of this pass of `StarNest` (5656) by more than 0.01.
- **Left out:** 23 of Unity's own SPI variants (in 7919, 7928, 7976, 8122 and two map bundles) never
  say which eye they draw, so they draw both into the left one's image. For Quest, 1,406 variants
  with screen-space shadows are not drawn (counting duplicates), because Quest has none and we drop
  them on purpose.
- **Unity's Quest shaders** exist for 126 of the 1,621 variants that match the PC original. Unity's
  match it in 107 and differ in 19. In no variant does Unity's match and ours not.
- **Double-wide originals:** above, each eye of an SP original has its own screen and grab textures.
  In the game they are halves of one. Drawn like that, 245 variants of 49 shaders look different,
  because their patterns or distortion depend on screen positions. The conversion report warns about
  each of the 49.
- **URP** output has not been drawn.

## PC/Quest pairs

The two halves of all 14 pairs have the same objects, path ids and type trees. They differ only in
shaders, textures, the bundle's name and the build target.

- Unity turned 183 of the 184 DXT1 textures into ETC (34) and one into RGB24 (7885). All 23 DXT5
  ones became ETC2 RGBA8 (47), and the 3 in RGBA32 stayed as they are.
- Every Quest shader has three copies of each variant, one for each hardware tier.
- PC variants compiled for `SHADOWS_SCREEN` read a screen texture. The Quest ones read the light's
  shadow map.

**To Quest.** The PC half was converted and compared with Unity's Quest half:

- **Objects:** the 2,641 that are not shaders or textures are equal, apart from the bundle's name
  and texture stream positions. Render state is equal in all 80 shaders.
- **Variants:** 8,610 are in both. We lack 96, all fragment programs in one pass of
  `BeatSaber/Uber` (7885 and 8121) for which Unity's version has no vertex programs.
- **Textures:** 201 are at least as close to the PC original as Unity's. Nine are further off, two
  of them by more than 1 dB: 49.1 against 52.1 dB, and 42.1 against 43.5 dB.

**To PC.** `cargo xtask corpus pc` takes the PC half away and makes it again from Unity's Quest
half:

- **Objects:** every one that is not a shader or texture equals the one in Unity's PC half, apart
  from the bundle's name.
- **Textures:** 209 of 210 get the format Unity used. The other stays RGB24, where Unity has DXT1.
  Compressing twice costs quality: 76 are within 1 dB of the Quest texture's distance to Unity's PC
  one, 125 are 1 to 3 dB further and 9 more than that. One texture, in 7949 and 7977, falls below
  30 dB: 28.3, where the Quest one has 29.5.
- **Unity's own PC shaders:** 103 of 126 variants draw the same. The other 23 are in shaders whose
  Quest version by Unity differs too, so an asset's own PC bundle is always kept.

Of the 183 assets without a Quest half, 173 converted to Quest on 2026-12-26. Of those, 167
converted back to both PC stereo modes. The other six are sabers from Unity 2021 or later.

## Sabers to whackers

- **Trails:** 162 of the 171 in the 105 `.saber` files map to whacker trails. Of the others, six are
  disabled by their author, two move with an animation and one is outside both sabers.
- **Shared objects:** a trail's guide can hold a renderer of its own (7041), with another material
  than the trail's. Such a guide stays as it is, and the trail gets a new one.
- One published whacker (7908) names a cover image it does not contain.

## Reading and writing shader code

- **GLSL ES:** 3,130 of the 3,154 distinct GLES programs are read, of which 1,537 are multiview. The
  other 24 are refused, all from map bundles: 10 for the name of a fragment output, 8 with a
  geometry stage, 4 that insert bits and 2 with an array of an unusual type. After being written
  again, 3,127 of the 3,130 match in the GLES renderer. Three never draw anything.
- **DXBC:** `render emit` reads all 6,861 distinct pairs of a vertex and a pixel program, writes
  them again and draws both. 4,880 can be written. Most others use `bfi` (1,716) or already pick the
  output slice (244). The single-eye ones are written for both stereo modes too, 2,474 for each:

  | | Match | Unstable | Draw nothing | Differ |
  | --- | --- | --- | --- | --- |
  | One eye | 4,659 | 122 | 3 | 96 |
  | SPI | 2,356 | 68 | 2 | 48 |
  | SP | 2,346 | 67 | 2 | 59 |

- **What differs there:** Poiyomi shaders of map 512ae, in at most 4 pixels and by at most 0.01, and
  for SP 11 more variants. These read a screen texture past the edge of their eye's half, where the
  other eye's image begins. With textures that repeat and are the same for both eyes, all 11 match.

## More sabers

On 2026-12-23, 254 PC sabers that were not in the corpus then were converted, without drawing them:

| Target | Converted | Refused |
| --- | --- | --- |
| `pc-birp-spi` | 252 | 5033 (several graphics APIs), 5940 (geometry shader) |
| `pc-birp-sp` | 253 | 8155 (unrecognised use of the instance id) |
| `quest-birp-multiview` | 251 | 4829 (crunched texture), 5033 (old shader format), 5940 (geometry shader) |

On 2026-12-26, a local collection of 3,628 files of all kinds was used to find what still fails. These
counts are of files that are refused, before and after the fixes that followed. Files that converted
before were not all converted again, only a random 215 of them, which still do.

| Target | Before | After |
| --- | --- | --- |
| `pc-birp-spi` | 19 | 13 |
| `pc-birp-sp` | 7 | 1 |
| `quest-birp-multiview` | 82 | 26 |
| `pc-urp-spi` | 37 | 21 |
| `quest-urp-multiview` | 106 | 35 |

- **Whackers:** with their PC half taken away, 412 of 416 get a new one for SPI. Before, 58 did,
  because many Quest halves also hold `STEREO_INSTANCING_ON` or GLES2 programs. The other four have
  crunched ETC textures (formats 64 and 65), or a shader with only GLES2 programs.
- **Still refused for Quest:** geometry shaders (9), more than 1 GiB once unpacked (7), too many
  shader variants (3), texture arrays (2), program format 201609010 (2), and one each for a 3D
  texture, hull patch data and a missing fragment variant.
- **Drawn:** 143 distinct variants from six of the files that failed for some target, converted
  from PC to Quest. All match D3D11 in both eyes. The other files were converted without drawing
  them. One shader (`DawnXofXFear/Crazy_Fresnel`) only has stereo variants, and is compared with
  its single-pass one.

## Gaps

- **Quest files of other kinds:** no `.cyoob` notes or `.box` walls, and no avatars or platforms
  made for a Quest mod. BeatMods has none.
- **URP:** no asset made by Unity for URP.
- **Newer Unity:** only 7 of the 197 PC bundles are from Unity 2021 or later: six sabers and one
  map bundle.
- **References for older Unity versions on Quest:** Unity's own Quest shaders are from 2019.3 and
  2021.3 only.
