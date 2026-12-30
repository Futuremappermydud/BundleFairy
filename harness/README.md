# Unity harness

Answers one question: does this bundle load in a real Unity editor? Use it before
and after a rewrite.

```sh
cargo xtask unity corpus/files                    # files or directories
cargo xtask unity compare original.saber new.saber
cargo xtask unity compare originals/ rewritten/   # pairs files by name
```

It needs the editor version in `unity/ProjectSettings/ProjectVersion.txt`, with an
active license. It looks in Unity Hub's default folder, or set `UNITY_EDITOR` to the
editor binary. It never installs or activates anything.

Containers are told apart by content, and every bundle in a `.whacker` is loaded.
The corpus takes about two minutes. The project can only be open in one editor at a time.

## Output

Results go to `target/unity/report.json` or `compare.json`, and the editor log is
next to them. A run fails if any bundle fails to load, throws, has no assets, or has a
prefab that cannot be instantiated. A bundle without prefabs is fine, because a map can have
one that only holds materials. If a bundle crashes the editor, or stalls it for ten minutes,
that is recorded and a new editor carries on with the next bundle.

`compare` fails on any difference but the path. It also fails if either bundle did
not load, since two equal failures prove nothing. Besides the fields you can read, it
compares hashes of serialized properties, mesh buffers and every texture mip.

## What it cannot tell you

- **Whether anything renders correctly.** Nothing is drawn with a bundle's shaders.
- **Whether a shader is usable.** Windows shaders are D3D11 and Android ones GLES3,
  and a Mac editor uses Metal. `isSupported` is also true when only a `Fallback`
  works, which is every "supported" corpus shader that comes from a bundle.
- **Whether compiled shader code survived.** Unity does not expose it. A bundle with
  a corrupted shader blob still matches its original.
- **Whether script data survived.** Descriptors, trails and other scripts of mods show
  up only as missing scripts, because the project has no game code. A corrupted
  descriptor also still matches.
- **Whether the game will load it.** The editor accepted every platform and
  version in the corpus, and the game's own player may be stricter.

BundleFairy's own round-trip checks have to cover shader code and script data.

Hashes depend on the GPU and driver, so compare results from one machine.

## Image test for shader conversion

```sh
cargo xtask corpus convert   # writes target/convert
cargo xtask render           # about two minutes
cargo xtask render only NAME # just the variants whose printed name contains this
cargo xtask render packed
```

`render` draws every distinct translated variant with D3D11, outside Unity. It draws the
original once for each eye, then the translation once as an instanced draw into two
slices, and compares pixels. `d3d11/` holds the renderer, a Windows program.

It needs the .NET 9 SDK or later, and Game Porting Toolkit in `/Applications` (or set
`WINE64`). It keeps its own Wine prefix in `target/render`.

Matrices, camera positions, textures and settings are made up, and the same on both
sides. With GPU instancing, each instance has settings and a place of its own, so a shader that mixes
them up differs. Any single-eye camera value left in a translation gets a third eye's value, so
reading it by mistake shows up as a difference. If neither version draws anything into an
eye, both are drawn again with other settings.

The bundles come from `target/convert`. A full run fails if one is missing there, or if its
conversion is and the manifest does not say that it cannot be converted.

A renderer that shows no result for a minute is stopped and started again, up to three times, and
that is printed. Game Porting Toolkit sometimes never finishes compiling a geometry shader. If a
renderer fails, the error has the last lines it printed. All of them are in the `.log` file beside its
jobs in `target/render`, until the next run.

Game Porting Toolkit leaves out a draw if Metal cannot compile its shaders, and only its log says so.
Such a variant counts as failed, not as blank, unless `UNCOMPILED` in `xtask/src/render.rs` lists it.
The 18 there are of lilToon's two-pass fur: Unity's SPI version of them crashes Apple's compiler, so
they have not been compared with ours.

It has also lost a single draw now and then, for no reason that we found. So an eye that comes out
empty is drawn once more, and the report says how often that helped. A shader that really draws
nothing does so again.

No pixel may differ by more than 0.001, with four exceptions. They are counted apart, and print each
variant with its numbers. The first two allow at most 0.1% of pixels:

- **Rounding.** The original is also drawn with its settings and positions moved by 0.0002%, and the
  results of its arithmetic by about as much as GPUs may round them. If that changes at least half
  as many pixels, the difference is fine.
- **Unity's own version.** Some maps have a bundle for SP and one for SPI. If ours differs from the
  original, it is also compared with the version that Unity made for the same stereo mode, and must
  match that in every pixel.
- **The other half.** SP keeps both eyes' screen textures side by side, so reading past an eye's edge
  gets the other eye's image. With separate textures every pixel must match. At most 5% may differ
  before that.
- **Listed.** Three shaders are listed in the code, with the most pixels that may differ. Ours must
  match Unity's own version in every pixel.

Two deliberate mistakes were tried on one variant in eight. Making one result in the pixel shader 1%
larger failed 167 of 499 variants, and reading one constant for the wrong eye failed 338 of 523. In
the others the mistake was not visible, except for one where a single pixel changed and passed as
rounding. So a match does not cover what the made-up inputs do not show.

Two more were tried on the geometry shaders of 3360852256 and 3940. Without any write of the output
slice, all seven variants with one failed. Leaving out only the write before the last vertex went
unnoticed: Direct3D leaves outputs undefined after a vertex, but Game Porting Toolkit keeps them. Unit
tests check that there is a write before every vertex.

By default each eye of the original has its own screen and grab textures. With `packed`
they sit side by side as in SP. Some shaders that work with screen positions
are then expected to differ; see [shaders](../docs/shaders.md).

It does not show that Unity picks the new variants, binds screen textures as arrays, or
sets blending and depth as before.

### Quest shaders

```sh
cargo xtask corpus quest   # writes target/quest
cargo xtask render quest   # about three minutes, or add `only NAME`
```

`corpus quest` converts every asset that has a PC bundle, after taking its Quest half away, checks
the archive, and compares the result with Unity's half where there is one. `render quest` then draws
every distinct multiview variant three ways: the PC original with D3D11 once for each eye, set up as
Unity does with reversed depth and an upside-down image, then our GLSL and Unity's, both with real
multiview. Variants with screen-space shadows are left out, because we drop those on purpose.
So are those for the stereo modes of Unity's post-processing package, which multiview does not use.
[`gles/`](gles/README.md) holds the GLES renderer. It runs in ANGLE on SwiftShader, which comes
with the Android emulator; set `ANGLE_DIR` if it is somewhere else.

A variant matches if at most 2% of pixels differ by more than 0.02, and at most 2% are drawn by only
one of the two. Otherwise the D3D11 version is also drawn with its settings and arithmetic nudged as
above, and its image and textures moved by a 256th of a pixel. If that alone changes at least half
as many pixels, the shader magnifies rounding and the test cannot judge it. It is then drawn again
with other settings, and counted as unstable if none of them help. The few variants that differ
anyway are listed in the code with the reason and the most pixels that may differ.

**Geometry shaders** need another renderer, since SwiftShader has none: Apple's OpenGL 4.1, which every
Mac has. It does not read OpenGL ES, so `glslangValidator` checks these texts first
(`brew install glslang`). They are compared in two ways:

- With D3D11, like the others, but without splitting any triangles. Where the pieces' vertices
  start is up to the driver, and a geometry shader can tell.
- With our version for one eye, in the same renderer and with split triangles. Both eyes have to look
  like it, and no instability excuses a difference.

Grass scatters its blades with `frac(sin(x) * 43758.5)`, which turns the last bit of `x` into another
blade. No two renderers agree on that, and Apple's OpenGL does not always agree with itself. So programs
with a geometry stage are drawn with the factor 43.75 instead, in every version alike.

Two deliberate mistakes were tried on `Snail/Marker` and `Roystan/Grass`: leaving out `gl_Layer`, and
swapping the eyes' matrices. Each failed all nine variants.

This does not show that Unity's Quest player accepts the metadata, or how a headset's GPU
and its lower precision behave.

### PC shaders made from Quest ones

```sh
cargo xtask corpus pc              # writes target/pc
cargo xtask render pc              # about five minutes
cargo xtask render pc only NAME    # just the variants whose printed name contains this
cargo xtask render pc original     # against the PC version, in about a minute
```

`render pc` compares each D3D11 variant with the GLES program it was made from, by the same rules as
`render quest`. Instanced variants are drawn once for both eyes and the others once for each. What
gets nudged is the asset's PC version, never our translation, which could be wrong and unstable. SP
variants get separate screen textures for each eye here, and not a double-wide one as in the game.
`render emit` draws programs written by the same code with that.

`render pc original` compares the SPI variants with that PC version instead. Both are drawn by the
same renderer, so a pixel counts as different from 0.001 on. For most assets we made the Quest
version ourselves. Then this shows what is lost on the way there and back, and at most 2% of pixels
may differ, except in a few shaders that magnify rounding. Where Unity made the Quest version, it
only informs: Unity's Quest shaders often differ from its PC ones, and that can hide a mistake of
ours.

`cargo xtask render single-pass` checks `pc-birp-sp` by the strict rule of `render`, in about
two minutes and a half. It draws SP originals against themselves after SPI and back, and Unity's own
SPI shaders against their SP conversion. A few of Unity's never say which eye they draw, or always say
the left one, so they draw both into the left one's image. Those are listed and left out.

### The shader code alone

These check the parts that the translations are made of:

```sh
cargo xtask dxbc DIR       # reads and writes every .dxbc file in a folder, to the same bytes
cargo xtask render emit    # draws PC programs before and after we write them again
cargo xtask glsl           # parses every GLES program in the Quest bundles
cargo xtask render glsl    # draws those before and after we write them again
```

`render emit` has the tolerance of `render`, but only reports differences. The others fail on any
difference, and if a program cannot be read for a reason that is not in the code. Programs that
never draw anything are printed. Both `render` commands also take `only NAME`.

## Can this Mac run the real shaders?

Unity here cannot, but the graphics APIs can. Tested on 2026-12-23 on an M4 Pro with
small throwaway programs, outside Unity, using made-up inputs:

| | D3D11 | GLES3 multiview |
| --- | --- | --- |
| Runs on | D3DMetal, in Game Porting Toolkit 1.1 | ANGLE on SwiftShader (CPU), from the Android emulator |
| Corpus shaders accepted | all 1,151 distinct blobs | all 154 distinct programs |
| Drew into both eyes | 26 of 35 SPI vertex shaders | 138 of 154 |

Made-up inputs could explain the rest; that was not looked into. ANGLE's Metal and OpenGL backends did not offer multiview. Images were
not checked for correctness.

The image tests above grew out of this. Running them through a Unity player instead has not
been tried, but one has drawn whole assets for URP. Its project is not in this repository. See
[corpus findings](../docs/corpus.md#urp-in-a-unity-player).

## Shader reconstruction

Run from the repository root with a licensed editor. The first command builds
the fixtures and can be skipped if the demo bundles are already in
`target/urp-demo`. Set `UNITY_EDITOR` to the editor executable.

```sh
"$UNITY_EDITOR" -batchmode -quit -projectPath "$PWD/harness/urp" \
    -executeMethod BuildDemoBundles.Run -urpOut "$PWD/target/urp-demo"
sh harness/reconstruction/check.sh
```

The check creates an isolated built-in pipeline project under `target/`.
It renders the original Distortion, LitFresnel and UnlitGlow sources and
their reconstructions from both D3D11 and GLES3. The second view moves and
rotates a non-uniformly scaled sphere and changes material values. The
editor writes PNGs and logs the maximum absolute channel difference in
8-bit RGBA. A comparison fails if fewer than 1,000 pixels change from the
empty scene or more than 100 pixels differ from the reference by over
two levels. The comparison covers these fixtures on the editor's graphics
API. It does not test stereo, URP or the game.
