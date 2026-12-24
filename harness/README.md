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
The corpus takes about 35 seconds, or 50 the first time. The project can only be open in one editor at a time.

## Output

Results go to `target/unity/report.json` or `compare.json`, and the editor log is
next to them. A run fails if any bundle fails to load, throws, or has no prefab to
instantiate. If a bundle crashes the editor, or stalls it for ten minutes, that is
recorded and a new editor carries on with the next bundle.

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
- **Whether script data survived.** Saber descriptors and trails show up only as
  missing scripts, because the project has no game code. A corrupted descriptor
  also still matches.
- **Whether the game will load it.** The editor accepted every platform and
  version in the corpus, and the game's own player may be stricter.

BundleFairy's own round-trip checks have to cover shader code and script data.

Hashes depend on the GPU and driver, so compare results from one machine.

## Image test for shader conversion

```sh
cargo xtask corpus convert   # writes target/convert
cargo xtask render           # about 30 seconds
cargo xtask render packed
```

`render` draws every distinct translated variant with D3D11, outside Unity. It draws the
original once for each eye, then the translation once as an instanced draw into two
slices, and compares pixels. `d3d11/` holds the renderer, a Windows program.

It needs the .NET 9 SDK or later, and Game Porting Toolkit in `/Applications` (or set
`WINE64`). It keeps its own Wine prefix in `target/render`.

Matrices, camera positions, textures and settings are made up, and the same on both
sides. Any single-eye camera value left in a translation gets a third eye's value, so
reading it by mistake shows up as a difference. A variant that discards everything is
drawn again with other settings.

By default each eye of the original has its own screen and grab textures. With `packed`
they sit side by side as in SP. Some shaders that work with screen positions
are then expected to differ; see [shaders](../docs/shaders.md).

It does not show that Unity picks the new variants, binds screen textures as arrays, or
sets blending and depth as before.

### Quest shaders

```sh
cargo xtask corpus quest   # writes target/quest
cargo xtask render quest   # about a minute
```

`corpus quest` converts every asset without its Quest half, checks the archive, and compares the
result with Unity's half where there is one. `render quest` then draws every distinct multiview
variant three ways: the PC original with D3D11 once for each eye, set up as Unity does with
reversed depth and an upside-down image, then our GLSL and Unity's, both with real multiview.
[`gles/`](gles/README.md) holds the GLES renderer. It runs in ANGLE on SwiftShader, which comes
with the Android emulator; set `ANGLE_DIR` if it is somewhere else.

A variant matches if at most 2% of pixels differ by more than 0.02. Where one does not, the
D3D11 version is also drawn with its settings and image moved very slightly. If that alone changes
at least half as many pixels, the shader magnifies rounding and the test cannot judge it. A
variant that differs without an explanation is listed by name in `xtask/src/render/quest.rs`.

This does not show that Unity's Quest player accepts the metadata, or how a headset's GPU
and its lower precision behave.

### PC shaders made from Quest ones

```sh
cargo xtask corpus pc              # writes target/pc
cargo xtask render pc              # about a minute and a half
cargo xtask render pc only NAME    # just the variants whose name contains this
cargo xtask render pc unity        # against Unity's PC version, for information
```

`render pc` compares each D3D11 variant with the GLES program it was made from, by the same rule
as `render quest`. Instanced variants are drawn once for both eyes and the others once for each.
Do not judge a translation by `render pc unity` alone: Unity's Quest shaders often differ from
its PC ones, and that can hide a mistake of ours.

`cargo xtask render single-pass` checks `pc-birp-sp`. It draws SP originals against themselves
after SPI and back, and Unity's own SPI shaders against their SP conversion.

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
been tried.
