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

So image tests on a Mac look possible for both. Running them through Unity would need
the Windows and Android build modules, which are not installed.
