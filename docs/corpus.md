# Corpus and findings

`corpus/manifest.toml` pins 212 assets by id and checksum. `cargo xtask corpus fetch` downloads
them (830 MB). They are never committed.

| Kind | Assets | Uploaded | Unity |
| --- | --- | --- | --- |
| Sabers, `.saber` | 107 | 2018 to 2024, 2026 | 2017.2 to 2019.4, 2021.3, 6000.0 |
| Sabers, `.whacker` | 14 | 2026 | 2019.3, for PC and Quest |
| Notes, `.bloq` | 21 | 2020 to 2024, 2026 | 2018.1, 2018.4, 2019.3 |
| Platforms, `.plat` | 25 | 2018 to 2024 | 2017.3 to 2019.3 |
| Avatars, `.avatar` | 18 | 2018 to 2021, 2023, 2024 | 2017.3 to 2019.3 |
| Vivify map bundles | 27, from 10 maps | 2025, 2026 | 2019.4 and 2021.3 for PC, 2021.3 for Quest |

Everything here was measured on 2026-12-26 unless it says otherwise. Nothing has been tested in the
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
belong to 6 of its 15 maps (counted on 2026-12-25), chosen by hand. It states no licences, and its
terms forbid data mining, so do not mirror it. A bundle's id is the CRC of its unpacked contents,
which is what a map's `Info.dat` lists.

**BeatSaver** has 10 more map bundles, inside the zips of 4 maps. They were chosen on 2026-12-26 for
their geometry shaders:

- Of the 172 Vivify maps there, at least 12 have some. Another 14 keep no bundles in their zip and
  were not checked.
- 538b8 has the same grass shader as 43a4b, with tessellation, and 512ea has three wireframe
  shaders. Both have a bundle by Unity for each PC stereo mode and for Quest.
- 50158 takes in points, and 44384 emits up to 32 vertices.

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

**Serialized files.** The 212 assets hold 226, one per bundle, with 127,461 objects. All read back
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

The 205 PC bundles hold 54,382 D3D11 programs in 1,400 shaders, of which 7,431 are unique by
container. All 7,431 decode and re-encode exactly, including their checksums. Another 6 shaders,
in 5016 and 5033, have a program format older than any we read (201609010), and 3 have no programs.

| Stage | SM 4.0 | SM 5.0 |
| --- | --- | --- |
| Vertex | 1,744 | 390 |
| Pixel | 2,161 | 3,011 |
| Hull | | 14 |
| Domain | | 50 |
| Geometry | 37 | 24 |

The counts below are unique programs. `cargo xtask dxbc` prints them.

- **Opcodes:** 85 distinct, not counting declarations. `mul`, `mad`, `add`, `mov` and `dp3` are
  the most used. 3,892 programs branch and 769 loop.
- **Textures:** 4,835 programs declare a 2D texture, 3,487 a 3D texture, 2,122 a cube map and 204 a
  texture array. None declares a multisampled texture. 18 read a structured buffer.
- **Stereo and instancing:** 595 programs read the instance id. 422 write the render target array
  index, as SPI needs.
- **Constant buffers:** 3,667 programs compute an index into one.
- **Geometry shaders** are in 14 assets: an avatar (3940), a platform (6781) and 12 PC map bundles.

## What converts

205 of the 212 assets convert to every target.

| Kind | SPI | Quest | PC URP | Quest URP |
| --- | --- | --- | --- | --- |
| `.saber` | 105 of 107 | 105 | 105 | 105 |
| `.whacker` | 14 of 14 | 14 | 14 | 14 |
| Notes | 21 of 21 | 21 | 21 | 21 |
| Platforms | 25 of 25 | 25 | 25 | 25 |
| Avatars | 18 of 18 | 18 | 18 | 18 |
| Vivify, PC | 20 of 20 | 18 | 20 | 18 |
| Vivify, Quest | 4 of 7 | 7, unchanged | 4 | 7 |

What converts to SPI also converts from there to SP. An asset that is already made for a target comes
back unchanged.

The other 7 are refused for at least one target. The manifest lists each refusal with the first
reason found, and `cargo xtask corpus` fails if one changes. Twelve more conversions to Quest do not
go back to PC, for their geometry shaders: 3940, 6781 and the PC bundles of maps 43999, 43a4b, 538b8,
50158 and 512ea.

| Reason | Assets | Targets |
| --- | --- | --- |
| Geometry shaders | the Quest bundles of maps 43999, 512ea and 538b8 | PC |
| Several graphics APIs, and program format 201609010 | 5016, 5033 | all but SP, which they are |
| More than 16 textures in one stage (up to 52, in lilToon) | both PC bundles of map 44384 | Quest |

**Notes, platforms and avatars become a bare Android bundle.** Their shaders, textures and meshes
are converted, but their scripts stay those of the PC mods, so no Quest mod is known to load them.
Only sabers get a package that one reads, `.whacker`. For notes, Qosmetics has a similar one,
[`.cyoob`](https://github.com/Qosmetics/UnityProject/wiki/Layout), but the corpus has no example.

**Textures with layers** are in two maps. The bundles of 43999 have a 3D texture of four floats, and
those of 51304 an array of 256 images in RGB. Unity left the first alone for Quest too. It made the
second linear there and sRGB on PC, and each converted bundle keeps what it had.

**Small textures:** five DXT textures of at most 1 KiB become RGBA32 for Quest, in 4791, 6319 and both PC
bundles of map 43a4b.

**A Vivify map cannot be converted as an archive.** Its `Info.dat` lists the CRC of each bundle, and
Vivify refuses one that does not match. Convert a bundle by itself and update `Info.dat`. That gives
the map another hash, because [SongCore](https://github.com/Kylemc1413/SongCore) computes it from
`Info.dat` and the difficulty files.

**The Quest bundles of maps** were built by Unity 2021.3.16 for GLES3 and Vulkan. Four of them
convert to PC: those of maps 512ae, 43a2e, 43a1f and 51304. Their PC versions by Unity show what to expect,
though they are from Unity 2019.4. For the first three:

- **Variants:** in each stereo mode 3,228 have the same pass, stage and keywords as Unity's. Ours
  have 48 more, all pixel programs for `VERTEXLIGHT_ON`, which only vertex programs use. We lack 4,
  of a shader (`World_AudioLink_2.0`) that has no programs in the Quest bundle either.
- **Textures:** 60 of 72 are within 1 dB of the Quest texture's distance to Unity's PC one, 10 are 1
  to 3 dB further and 2 more than that. 13 are below 30 dB, but Unity's Quest ones are within 0.1 dB
  of the same. Nine of them are normal maps, which Unity stores in other channels on PC, and two
  have a high dynamic range there. The shaders that read them come from Quest too, so they expect
  Quest's channels.
- **In Unity 6000.4.7f1** all of them load, and so do the four Quest URP and two PC URP ones. That
  says nothing about their shaders. The Quest URP one of map 51304 logs an error when it is
  unloaded, as do Unity's own bundles of that map.

In the image tests below, no variant of these three differs from its Quest original without a known
reason. Unity's own PC shaders often look different from both: of 625 variants, with those of the
whackers, 331 draw the same as ours, 34 differ in fewer than 2% of pixels, and 260 in more.

**ASTC** is in the Quest bundles of maps 43a1f, 43a2e and 43999: 82 textures with blocks of 6 by 6
pixels (format 50) and one with 4 by 4 (48). On 2026-12-26 we compared our decoder with an Apple M4
GPU on 1,058,304 random blocks of six sizes, 960,000 of them mostly valid. No channel was a whole
step of 255 off, except in blocks with a high dynamic range, which we refuse.

## Translation cost

On 2026-12-26 we ran revisions 6 and 7 of the release CLI, before geometry shaders were supported,
on the 202 assets that the corpus had then, for the two profiles below, alternating which ran first.
Each conversion ran in a fresh process on an Apple M4 Pro with macOS and Rust 1.95.0. Time includes
startup and file I/O. Peak RSS is the largest per-process resident set reported by
`/usr/bin/time -l`. Other checks ran on the same machine, so timings and memory are approximate.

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

Later that day we compared commit 45dd050 with the change after it, which reuses buffers, borrows
unchanged data and encodes ETC2 faster. All 1,060 pairs of the 212 assets and five profiles gave
the same result: 994 equal outputs and reports, and 66 equal refusals. So the revision stays 7.

| Profile | Highest peak RSS | Median peak RSS | Time |
| --- | ---: | ---: | ---: |
| `pc-birp-spi` | 482 → 319 MiB | 21.2 → 18.2 MiB | 9.5 → 9.0 s |
| `quest-birp-multiview` | 659 → 437 MiB | 33.6 → 26.1 MiB | 23.2 → 20.2 s |

Memory is of every asset that converts, 203 for PC and 204 for Quest. It rose for 37 of those 407
conversions, by at most 3.2 MiB. Time is the total of one run for every fourth asset by size, 48 for
PC and 49 for Quest, so small differences mean little. The old and new texture encoders also gave
equal results for 33 million blocks of random textures, in all 13 formats, to both ETC2 and DXT.

After that we compared commit 5d8ce20 with the change that added our own LZMA decoder, vectors in the
ETC2 encoder and the reuse of translated shader programs. Again all 1,060 pairs gave the same result,
994 equal outputs and reports and 66 equal refusals, so the revision is still 7. The highest and
median peak RSS of each profile changed by at most about 1 MiB.

| Profile | Instructions, all assets | Time, every fourth asset |
| --- | ---: | ---: |
| `pc-birp-spi` | 357 → 353 billion | 10.2 → 8.3 s |
| `quest-birp-multiview` | 1,546 → 1,086 billion | 23.7 → 17.4 s |

Time is of 51 conversions per profile, one at a time, alternating which version ran first. On 198
LZMA streams from the corpus (2,545 MB unpacked) the new decoder gave the same bytes as `lzma-rust2`
in 16.4 instead of 22.6 s. Asset 2703028256 needs 1,248 shader translations instead of 4,296. An
x86-64 build, run with Rosetta, gave the same result as the ARM one for the 134 pairs we tried.

Revision 8 converts Quest bundles from Unity 2021 or later to PC and to Quest URP, and refuses shaders
for URP when the target is the built-in pipeline. Of the same 1,060 pairs, 1,032 gave the same result
as before. The other 28 are the seven Quest map bundles with their four targets.

About half of the remaining Quest time is the ZIP's deflate, in a sample of 41 mid-sized and large
conversions. On the 48 bundles of 24 packages, level 5 instead of 6 took 20% less time for 0.28% more
bytes, and level 4 took 29% less for 0.55% more. That would change the output, so it is not done.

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

- **Originals:** all 226 bundles load, and every prefab in them can be instantiated.
- **Rewritten copies:** all 226 match their originals, both with LZ4 and without compression. One
  original (4297) logged a warning about the Mac's audio device in one run, and matched when repeated.
- **Converted bundles:** all 1,548 made from those 216 load, and all 2,198 prefabs in them can be
  instantiated: 191 for SPI, 189 for SP, 306 for Quest, 362 from Quest back to PC, 199 for PC URP and
  301 for Quest URP. This counts both halves of each archive.
- **With geometry shaders:** the 14 assets load too, converted to SPI and SP, and the 8 of them that
  convert to PC URP. So do the ten that convert to Quest, and the eight of them that convert to Quest
  URP.
- **With 3D textures and texture arrays:** on 2026-12-27 the PC bundles of maps 43999 and 51304,
  converted for Quest, and the Quest one of 51304, converted for both PC stereo modes, loaded too.
- **Logged errors:** seven originals log errors: a platform (6781) and six map bundles. No converted
  bundle logs one that its original does not.

This does not show that they render. No shader runs its own code there, and scripts are missing,
as expected without game code.

## Images

On 2026-12-27 the [standalone harness](../harness/README.md) drew distinct variants with
made-up inputs before and after conversion. Its README explains the rules and omissions.

| Conversion | Compared with | Variants | Match | Unstable | Other |
| --- | --- | --- | --- | --- | --- |
| SP or one eye to SPI | the original | 5,515 | 5,388 | 28 | 28 as Unity's, 8 listed, 63 empty |
| SP to SPI and back | the original | 5,117 | 5,054 | | 63 empty |
| Unity's own SPI to SP | the original | 2,972 | 2,844 | 26 | 28 as Unity's, 10 listed, 2 at the edge, 62 empty |
| PC to Quest | the PC original | 2,887 | 2,830 | 48 | 5 listed, 4 empty |
| Quest to SPI | the Quest version | 3,205 | 3,169 | 31 | 5 listed |
| Quest to SP | the Quest version | 3,205 | 3,169 | 31 | 5 listed |
| Quest to PC, one eye | the Quest version | 3,222 | 3,188 | 30 | 4 listed |
| PC to Quest and back to SPI | the PC original | 2,124 | 2,096 | 28 | |

- **Unstable** variants differ, but so does the original from itself when its settings change by
  about as much as GPUs may round. In the first and third row that is at most 0.1% of pixels. One or
  two variants change between this column and "as Unity's" from run to run.
- **Geometry shaders** are in 50 of the variants from SP to SPI, and in 38 of those from Unity's SPI to
  SP. In both, 18 of them are empty, all of `lilToonFurTwoPass` (map 44384). The other 32 and 20 match.
- **Geometry shaders on Quest** are in 27 of the variants: `Snail/Marker` (3940), those of 6781 and maps
  43999 and 512ea, and the grass of maps 43a4b, 538b8 and 50158. All match the PC original in both eyes, drawn
  with Apple's OpenGL without splitting triangles and with calmer random numbers (see the
  [harness](../harness/README.md)). With split triangles, both eyes look like our version for one eye.
- **Blades of grass** stand at other points once triangles are split, because the two renderers start
  the pieces at different vertices. That explains all of it: with tiny blades and edges split into two to
  five, no blade in Direct3D's image was more than a pixel from where ours can plant one.
- **Unity's own geometry shaders for Quest** are in maps 43999, 512ea and 538b8, 16 variants of six
  shaders. Drawn for one eye, ours look exactly the same in 14 of them. The other two are the grass of
  538b8, whose author's build turns the ambient light to gamma space and the PC bundle does not.
  Without those lines they are the same too. For this, the first two maps were converted without the
  textures that we refuse.
- **Empty** variants draw nothing with any of the made-up inputs, so the test says nothing about them.
  Nearly all are of two lilToon shaders (map 44384). The rest are of a Poiyomi shader (512ea),
  `Sun/Eclipse` (43999) and lilToon itself.
- **As Unity's:** some maps have a PC bundle for SP and one for SPI, both made by Unity. In some
  variants of their Poiyomi shaders those two differ in a few pixels. There ours looks exactly like the
  one Unity made for the same mode.
- **At the edge:** two shaders of map 43999 read a screen texture past the edge of their eye's half,
  where the other eye's image begins. With a texture for each eye, every pixel matches.
- **There and back** is the strictest test of the Quest translations, because one renderer draws
  both versions. In 2,061 variants no pixel differs by more than 0.001, and in 35 fewer than 2% do.
  The other 28 are the `StarNest` fractals (3976, 5656), by up to 0.05, and `NoteSimple` (7910),
  which hides pixels by noise.
- **Listed** in the code are two fractals and one variant of `FresnelAdvanced` (7949), whose Quest
  original picks the wrong eye for some pixels. The fractals are drawn differently by the two
  renderers. There and back, no pixel of `Custom/Fractal` (3976) differs by more than 0.001, and
  none of this pass of `StarNest` (5656) by more than 0.01. So is `You/SaberGuide` (both bundles of
  map 43a1f), a thin ribbon seen from its edge. There and back, 1 of its 1,655 pixels differs, by
  0.03.
- **Listed for their noise** are `BlackHole/Screen` and `TVDistort` (the 2021 PC bundle of map 43999).
  Both take the fraction of a sine times 43758, and no two GPUs agree on that. Read and written again
  as DXBC, so that one renderer draws both, the first looks like the original. The second then differs
  no more than the original does from itself with nudged settings.
- **Listed between the PC modes** are two Poiyomi shaders and `fogSphere`, all of map 512ea. Ours equals
  Unity's version for the same mode in every pixel, but Unity's two versions differ from each other.
  Its SPI version of `fogSphere` reads the left eye's depth for both eyes. Why the Poiyomi ones differ,
  in at most 19 pixels, is not known.
- **On an AMD driver** under Windows, instead of Game Porting Toolkit's Direct3D, fewer differ. From
  SP to SPI 5,452 variants match and 63 are empty, so none differ. From Unity's SPI to SP 2,906
  match, 62 are empty, 2 are at the edge and 2 are `fogSphere`. One of those has 533 other pixels,
  where the list allows 532, so the test reports it. The nine Quest variants with tessellation or of
  `Snail/Marker` match there too. The other conversions were not drawn there.
- **Left out:** 36 of Unity's own SPI variants (in 7919, 7928, 7976, 8122 and five map bundles) never
  say which eye they draw, or always say the left one, so they draw both into the left one's image. Eight
  are the grass of map 50158, whose geometry shader takes in points. For Quest, 3,400 variants
  with screen-space shadows are not drawn (counting duplicates), because Quest has none and we drop
  them on purpose.
- **Unity's Quest shaders** exist for 126 of the 2,830 variants that match the PC original. Unity's
  match it in 107 and differ in 19. In no variant does Unity's match and ours not.
- **Double-wide originals:** above, each eye of an SP original has its own screen and grab textures.
  In the game they are halves of one. Drawn like that, 306 variants of 78 shaders look different,
  because their patterns or distortion depend on screen positions. The conversion report warns about
  each of the 78.
- **URP** output was drawn in a Unity player instead. See below.
- **No headset** has run any of it. For geometry shaders, start with a PC bundle of map 43a4b (3360852256
  or 2608972127): its grass uses every stage there is.

## URP in a Unity player

On 2026-12-29 a Unity 6000.4.7f1 player (URP 17.4.0, Direct3D 11, Radeon RX 9070 XT) drew whole assets:
the PC bundles of 203 corpus assets, and 298 files chosen at random from the local collection (see [more
sabers](#more-sabers)). BiRP drew each original one eye at a time. URP drew its `pc-urp-spi` version in
instanced stereo with Unity's mock headset, at 512x512 for each eye. The scene was made up: a directional
light, ambient light, a reflection, and a box behind the asset. The game, a headset and Quest output
were not tested. The player's project is not in this repository.

An asset looks the same if, in every part and eye, at most 3 pixels or 0.1% of those it covers differ by
more than 8 of 255 in a channel. Up to 2% is a slight difference.

| | Look the same | Slight | Different | Show nothing |
| --- | --- | --- | --- | --- |
| Random files | 266 of 298 | 16 | 14 | 2 |
| Corpus | 160 of 203 | 14 | 28 | 1 |

Together, 307 of 354 sabers look the same, 47 of 49 avatars, all 33 notes, 28 of 41 platforms, 7 of 20 map
bundles and 4 of 4 others. As a control, 24 originals that BiRP drew twice were identical, and 24 that URP
drew without conversion all looked different. These are the reasons for the 72 that differ:

- **The screen copy (25):** URP's has no transparent objects in it, and is read without smoothing. With
  smoothing, and without other transparent materials, 23 look the same and one still differs by 0.45%.
  `MC 01 - Black Hole` reads it before URP has made it. Drawn later, 3.0% differs instead of 9.6%.
- **Lights (5):** those in two bundles each of the maps `Fall Away` and `Sweet Memories` do not reach
  their shaders in URP. The ones on particles of the platform `INZO` make URP lose the directional light.
- **Stereo (27):** fine patterns or a few pixels at edges (17), shaders that already have stereo bugs in the
  original (7), and shaders that show each eye something else on purpose (3).
- **Order (13):** things in exactly the same place are drawn in another order.
- **Materials (2):** an empty slot.

The first drawing also found four gaps in the conversion, in 16 of these assets: the height of the screen
copy, `Vertex` passes, `Lighting On` and high render queues (see [shader translation](shaders.md#birp-to-urp)).
With them fixed, five of the 16 look the same, and the others are among the 25 above. None of the 43 assets
that were drawn again got worse.

Of the 3,485 distinct files in the local collection, 199 convert differently since then, and none is newly
refused. 155 have D3D11 programs that read the height, 23 a queue over 5000, 21 a `Vertex` pass and 3 a
pass with `Lighting On`. The first drawing did not have 185 of them. 51 of those were drawn too, converted
without and with the fixes: 23 looked the same before and 35 do now, and none got worse. The other 16 differ
for the reasons above, mostly the screen copy.

**Read too early:** URP copies the screen after queue 2500, so a material in an earlier queue reads an empty
copy. In 407 files of the collection there is one whose shader can read it. In 382 of them the names of all
such shaders begin with `BeatSaber/Uber`. Of the 68 drawn assets with one, it shows in four. The conversion
does not change this, because four others differ more if such materials are drawn later.

Whether the game's URP makes a copy of the screen is not known. 820 of 3,478 files in the collection read
one.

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

Of the 191 PC assets without a Quest half, 187 converted to Quest on 2026-12-27. Of those, 175
converted back to both PC stereo modes. The other twelve have geometry shaders.

## Sabers to whackers

- **Trails:** 162 of the 171 in the 105 `.saber` files map to whacker trails. Of the others, six are
  disabled by their author, two move with an animation and one is outside both sabers.
- **Shared objects:** a trail's guide can hold a renderer of its own (7041), with another material
  than the trail's. Such a guide stays as it is, and the trail gets a new one.
- One published whacker (7908) names a cover image it does not contain.

## Reading and writing shader code

- **GLSL ES:** 3,801 of the 3,831 distinct GLES programs are read, of which 1,877 are multiview. The
  other 30 are refused. They have a geometry stage, and are all from map bundles. After being
  written again, 3,794 of the 3,801 match in the GLES renderer. The other seven never draw anything.
- **DXBC:** `render emit` reads all 8,284 distinct pairs of a vertex and a pixel program, writes
  them again and draws both. 6,259 can be written. Most others already pick the output slice (1,920).
  It does not write geometry or tessellation programs (73), nor ones with more than 16 samplers (32).
  The single-eye ones are written for both stereo modes too, 3,160 for each:

  | | Match | Unstable | Draw nothing | Differ |
  | --- | --- | --- | --- | --- |
  | One eye | 5,997 | 128 | 38 | 96 |
  | SPI | 3,001 | 89 | 20 | 50 |
  | SP | 3,011 | 70 | 20 | 59 |

- **What differs there:** Poiyomi shaders of maps 512ae and 512ea, in at most 10 pixels and by at
  most 0.1, and for SP 11 more variants. These read a screen texture past the edge of their eye's
  half, where the other eye's image begins. With textures that repeat and are the same for both eyes,
  all 11 match.

## Avatar rigs

`cargo xtask corpus describe` reads the rig of every avatar. All 18 are described: 15 have a
skeleton and IK scripts, and 3 (5056, 5452, 5748) are loose meshes that follow the headset and
controllers. Only 3 (3977, 5834, 6297) store their bones in the IK script; the rest leave them to the
humanoid Animator. Measured 2026-12-27.

## More sabers

On 2026-12-23, 254 PC sabers that were not in the corpus then were converted, without drawing them:

| Target | Converted | Refused |
| --- | --- | --- |
| `pc-birp-spi` | 252 | 5033 (several graphics APIs), 5940 (geometry shader) |
| `pc-birp-sp` | 253 | 8155 (unrecognised use of the instance id) |
| `quest-birp-multiview` | 251 | 4829 (crunched texture), 5033 (old shader format), 5940 (geometry shader) |

On 2026-12-26, a local collection of 3,628 files of all kinds was used to find what still fails. These
counts are of files that are refused, before and after the fixes that followed. Files that converted
before were not all converted again, only a random 215 of them, which still do. Geometry shaders were
not supported yet. The last column is from 2026-12-29, with geometry shaders and later fixes. That time
every file was converted for every target.

| Target | Before | After | 2026-12-29 |
| --- | --- | --- | --- |
| `pc-birp-spi` | 19 | 13 | 3 |
| `pc-birp-sp` | 7 | 1 | 1 |
| `quest-birp-multiview` | 82 | 26 | 5 |
| `pc-urp-spi` | 37 | 21 | 4 |
| `quest-urp-multiview` | 106 | 35 | 7 |

- **Whackers:** with their PC half taken away, 412 of 416 get a new one for SPI. Before, 58 did,
  because many Quest halves also hold `STEREO_INSTANCING_ON` or GLES2 programs. The other four have
  crunched ETC textures (formats 64 and 65), or a shader with only GLES2 programs.
- **Refused for Quest on 2026-12-26:** geometry shaders (9), more than 1 GiB once unpacked (7), too many
  shader variants (3), texture arrays (2), program format 201609010 (2), and one each for a 3D
  texture, hull patch data and a missing fragment variant.
- **Drawn:** 143 distinct variants from six of the files that failed for some target, converted
  from PC to Quest. All match D3D11 in both eyes. The other files were converted without drawing
  them. One shader (`DawnXofXFear/Crazy_Fresnel`) only has stereo variants, and is compared with
  its single-pass one.
- **Refused on 2026-12-29** are seven files. 5016 and 5033 are in the corpus. The platforms
  `Cherry Grove` and `Cherry Grove (Perf)` and the saber `LYX-Hilted` have more than 16 textures in one
  stage, so they do not convert to Quest. The platform `MWT-Path` has more than three forward passes in
  a subshader, so it does not convert to URP. The whacker `T7-EngimaV2` has no PC half, and a shader
  with only GLES2 programs, so it does not convert to PC or URP.
- **Drawn on 2026-12-29:** the five files that the last fixes were for, which are the avatar `Ambi`, the
  sabers `iSF-Turbined`, `ATK-Leviathan` and `MC 02B - Copper`, and the platform `Reflects Dojo -
  Soloroom`. They have 1,045 variants for Quest. 1,014 match D3D11 in both eyes. 18 are empty, all in the
  outline pass of `VRM/MToon`. The other 13 are of the platform, and the test causes the difference:
  `Standard` (10) and `GrainBaker` (1) match when Apple's OpenGL draws them, and two debug views of
  Unity's post-processing package do when both renderers get structured buffers of the same size. There
  and back, 1,025 of 1,043 look the same and 18 are empty. For SPI, 1,196 of 1,340 match and 144 are
  empty, all in that outline pass. The platform's `Uber` and `FinalPass` are left as they are for SPI,
  so they were not drawn. Copper's hull shaders are dropped, and the test cannot show what that loses.

## Gaps

- **Quest files of other kinds:** no `.cyoob` notes or `.box` walls, and no avatars or platforms
  made for a Quest mod. BeatMods has none.
- **URP:** no asset made by Unity for URP.
- **Newer Unity:** only 7 of the 205 PC bundles are from Unity 2021 or later: six sabers and one
  map bundle.
- **References for older Unity versions on Quest:** Unity's own Quest shaders are from 2019.3 and
  2021.3 only.
