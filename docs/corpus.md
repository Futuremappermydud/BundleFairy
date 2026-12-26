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

185 of the 212 assets convert to every target.

| Kind | SPI | Quest | PC URP | Quest URP |
| --- | --- | --- | --- | --- |
| `.saber` | 105 of 107 | 105 | 104 | 104 |
| `.whacker` | 14 of 14 | 14 | 14 | 14 |
| Notes | 21 of 21 | 19 | 21 | 19 |
| Platforms | 25 of 25 | 23 | 22 | 21 |
| Avatars | 18 of 18 | 17 | 18 | 17 |
| Vivify, PC | 20 of 20 | 12 | 12 | 10 |
| Vivify, Quest | 0 of 7 | 7, unchanged | 0 | 0 |

What converts to SPI also converts from there to SP. An asset that is already made for a target comes
back unchanged.

The other 27 are refused for at least one target. The manifest lists each refusal with the first
reason found, and `cargo xtask corpus` fails if one changes. The texture array below comes after
another reason, and was found by looking for it. Seven more assets convert to Quest but not from there
back to PC: 3940 and the PC bundles of maps 43a4b, 538b8 and 50158, for their geometry shaders.

| Reason | Assets | Targets |
| --- | --- | --- |
| 3D textures | the PC bundles of map 43999 | Quest |
| Quest shaders from Unity 2021 or later | the seven Quest map bundles | PC |
| Several graphics APIs, and program format 201609010 | 5016, 5033 | all but SP, which they are |
| Several graphics APIs | the seven Quest map bundles | Quest URP |
| Crunched DXT5 textures (format 29) | 5443, 6316 | Quest |
| Crunched DXT1 textures (format 28) | 6781 | Quest |
| BC4 textures (format 26) | 5610 | Quest |
| BC5 textures (format 27) | the PC bundles of map 512ea | Quest |
| The `bfi` instruction, and a texture array | both PC bundles of map 51304 | Quest |
| A shader that counts mip levels | both PC bundles of map 44384 | Quest |
| More than the default 1 GiB once unpacked | 5985 | Quest |
| More than two forward passes, `UsePass`, or an unknown `LightMode` | 5610, 6319, 7151, 5577 and eight PC map bundles | URP |

**Notes, platforms and avatars become a bare Android bundle.** Their shaders, textures and meshes
are converted, but their scripts stay those of the PC mods, so no Quest mod is known to load them.
Only sabers get a package that one reads, `.whacker`. For notes, Qosmetics has a similar one,
[`.cyoob`](https://github.com/Qosmetics/UnityProject/wiki/Layout), but the corpus has no example.

**A Vivify map cannot be converted as an archive.** Its `Info.dat` lists the CRC of each bundle, and
Vivify refuses one that does not match. Convert a bundle by itself and update `Info.dat`. That gives
the map another hash, because [SongCore](https://github.com/Kylemc1413/SongCore) computes it from
`Info.dat` and the difficulty files.

## Loading in Unity

Measured with the [Unity harness](../harness/README.md) in the 6000.4.7f1 editor on macOS (Metal).

- **Originals:** all 226 bundles load, and every prefab in them can be instantiated.
- **Rewritten copies:** the 216 of 2026-12-25, before the maps from BeatSaver were added, match their
  originals, both with LZ4 and without compression.
- **Converted bundles:** all 1,530 made from those 216 load, and every prefab in them can be
  instantiated: 191 for SPI, 189 for SP, 302 for Quest, 354 from Quest back to PC, 198 for PC URP and
  296 for Quest URP.
- **With geometry shaders:** the 14 assets load too, converted to SPI and SP, and the 8 of them that
  convert to PC URP. So do the seven that convert to Quest, for Quest and for Quest URP.
- **Logged errors:** seven originals log errors: a platform (6781) and six map bundles. No converted
  bundle logs one that its original does not.

This does not show that they render. No shader runs its own code there, and scripts are missing,
as expected without game code.

## Images

Every distinct variant is drawn with made-up inputs before and after the conversion. See the
[harness](../harness/README.md) for the rules and for what this leaves out.

| Conversion | Compared with | Variants | Match | Unstable | Other |
| --- | --- | --- | --- | --- | --- |
| SP or one eye to SPI | the original | 5,515 | 5,388 | 28 | 28 as Unity's, 8 listed, 63 empty |
| SP to SPI and back | the original | 5,117 | 5,054 | | 63 empty |
| Unity's own SPI to SP | the original | 2,972 | 2,844 | 26 | 28 as Unity's, 10 listed, 2 at the edge, 62 empty |
| PC to Quest | the PC original | 1,743 | 1,718 | 22 | 3 listed |
| Quest to SPI | the Quest version | 1,476 | 1,451 | 21 | 4 listed |
| Quest to SP | the Quest version | 1,476 | 1,451 | 21 | 4 listed |
| Quest to PC, one eye | the Quest version | 1,474 | 1,450 | 21 | 3 listed |
| PC to Quest and back to SPI | the PC original | 1,426 | 1,398 | 28 | |

- **Unstable** variants differ, but so does the original from itself when its settings change by
  about as much as GPUs may round. In the first and third row that is at most 0.1% of pixels. One or
  two variants change between this column and "as Unity's" from run to run.
- **Geometry shaders** are in 50 of the variants from SP to SPI, and in 38 of those from Unity's SPI to
  SP. In both, 18 of them are empty, all of `lilToonFurTwoPass` (map 44384). The other 32 and 20 match.
- **Geometry shaders on Quest** are in 10 of the variants: `Snail/Marker` (3940), and the grass of maps
  43a4b, 538b8 and 50158. All match the PC original in both eyes, drawn with Apple's OpenGL without
  splitting triangles and with calmer random numbers (see the [harness](../harness/README.md)). With
  split triangles, both eyes look like our version for one eye.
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
  both versions. In 1,367 variants no pixel differs by more than 0.001, and in 31 fewer than 2% do.
  The other 28 are the `StarNest` fractals (3976, 5656), by up to 0.05, and `NoteSimple` (7910),
  which hides pixels by noise.
- **Listed** in the code are two fractals and one variant of `FresnelAdvanced` (7949), whose Quest
  original picks the wrong eye for some pixels. The fractals are drawn differently by the two
  renderers. There and back, no pixel of `Custom/Fractal` (3976) differs by more than 0.001, and
  none of this pass of `StarNest` (5656) by more than 0.01. So is `You/SaberGuide` (map 43a1f), a thin
  ribbon seen from its edge. There and back, 1 of its 1,655 pixels differs, by 0.03.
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
  are the grass of map 50158, whose geometry shader takes in points. For Quest, 1,578 variants
  with screen-space shadows are not drawn (counting duplicates), because Quest has none and we drop
  them on purpose.
- **Unity's Quest shaders** exist for 126 of the 1,718 variants that match the PC original. Unity's
  match it in 107 and differ in 19. In no variant does Unity's match and ours not.
- **Double-wide originals:** above, each eye of an SP original has its own screen and grab textures.
  In the game they are halves of one. Drawn like that, 306 variants of 78 shaders look different,
  because their patterns or distortion depend on screen positions. The conversion report warns about
  each of the 78.
- **URP** output has not been drawn.
- **No headset** has run any of it. For geometry shaders, start with a PC bundle of map 43a4b (3360852256
  or 2608972127): its grass uses every stage there is.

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

Of the 183 assets without a Quest half, the 169 that convert to Quest go there and back. 163 make
it. The other six are sabers from Unity 2021 or later.

## Sabers to whackers

- **Trails:** 162 of the 171 in the 105 `.saber` files map to whacker trails. Of the others, six are
  disabled by their author, two move with an animation and one is outside both sabers.
- **Shared objects:** a trail's guide can hold a renderer of its own (7041), with another material
  than the trail's. Such a guide stays as it is, and the trail gets a new one.
- One published whacker (7908) names a cover image it does not contain.

## Reading and writing shader code

- **GLSL ES:** 3,755 of the 3,831 distinct GLES programs are read, of which 1,854 are multiview. The
  other 76 are refused, all from map bundles: 30 with a geometry stage, 30 with an array of an unusual
  type, 12 for the name of a fragment output and 4 that insert bits. After being written
  again, 3,748 of the 3,755 match in the GLES renderer. The other seven never draw anything.
- **DXBC:** `render emit` reads all 8,284 distinct pairs of a vertex and a pixel program, writes
  them again and draws both. 5,713 can be written. Most others use `bfi` (2,074) or already pick the
  output slice (356). It does not write geometry or tessellation programs (73), nor count mip levels
  (62). The single-eye ones are written for both stereo modes too, 2,887 for each:

  | | Match | Unstable | Draw nothing | Differ |
  | --- | --- | --- | --- | --- |
  | One eye | 5,481 | 128 | 8 | 96 |
  | SPI | 2,747 | 85 | 5 | 50 |
  | SP | 2,753 | 70 | 5 | 59 |

- **What differs there:** Poiyomi shaders of maps 512ae and 512ea, in at most 10 pixels and by at
  most 0.1, and for SP 11 more variants. These read a screen texture past the edge of their eye's
  half, where the other eye's image begins. With textures that repeat and are the same for both eyes,
  all 11 match.

## More sabers

On 2026-12-23, 254 PC sabers that were not in the corpus then were converted, without drawing them:

| Target | Converted | Refused |
| --- | --- | --- |
| `pc-birp-spi` | 252 | 5033 (several graphics APIs), 5940 (geometry shader) |
| `pc-birp-sp` | 253 | 8155 (unrecognised use of the instance id) |
| `quest-birp-multiview` | 251 | 4829 (crunched texture), 5033 (old shader format), 5940 (geometry shader) |

## Gaps

- **Quest files of other kinds:** no `.cyoob` notes or `.box` walls, and no avatars or platforms
  made for a Quest mod. BeatMods has none.
- **URP:** no asset made by Unity for URP.
- **Newer Unity:** only 7 of the 205 PC bundles are from Unity 2021 or later: six sabers and one
  map bundle.
- **References for older Unity versions on Quest:** Unity's own Quest shaders are from 2019.3 and
  2021.3 only.
