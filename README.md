# BundleFairy

Use any Beat Saber asset on any version of Beat Saber: PC or Quest, whichever
stereo mode or render pipeline it was built for.

BundleFairy is a Rust library that converts Unity asset bundles, with thin heads
for a command line, a server, C# PC mods and C++ Quest mods.

**Status: early.** It converts sabers between PC single-pass (`pc-birp-sp`), PC single-pass
instanced (`pc-birp-spi`) and Quest (`quest-birp-multiview`, as `.whacker` files), in any
direction. It also converts the bundles of notes, platforms, avatars and
[Vivify](https://github.com/Aeroluna/Vivify) maps, but not yet into files that a Quest mod reads.
Of the 212 real assets it is tested with, 205 convert to every target, and the rest are refused with
a reason. Image tests draw their shaders before and after, but nothing has been checked in the game
or on a headset yet. BiRP-to-URP conversion is experimental. A Unity player drew 501 assets converted
for `pc-urp-spi`, and 426 of them look the same. Those for `quest-urp-multiview` have only been loaded in
Unity, not drawn. Shaders for URP convert back to BiRP. See [corpus findings](docs/corpus.md) for the
details and the [roadmap](docs/roadmap.md) for what comes next.

```sh
cargo run -p bundle-fairy-cli -- inspect my.saber
cargo run -p bundle-fairy-cli -- shaderlab my.saber -o debug.shader
cargo run -p bundle-fairy-cli -- shaderlab my.whacker --programs -o stages.shader
cargo run -p bundle-fairy-cli -- shaderlab my.saber --unity --shader-index 0 -o Preview.shader
cargo run -p bundle-fairy-cli -- profiles
cargo run -p bundle-fairy-cli -- convert my.saber --target pc-birp-spi --output new.saber
cargo run -p bundle-fairy-cli -- describe my.avatar
```

For debugging, `shaderlab` lists each shader in a bundle or archive, including its
properties, tags, passes, common render states, and program blob indices with
variant keywords. Omit `-o` to print to stdout. Output files must be new.

Add `--programs` to see vertex and fragment code under the first reference
to each program. GLES entries often contain both stages in one string.
For D3D11, BundleFairy reconstructs each stage separately as GLSL ES and
falls back to DXBC disassembly when it cannot translate a stage. The listing
marks unavailable programs and prefixes code lines with `// |`.

These are debug views. The generated stages have independent locations,
some render state is omitted, and the original HLSL is unavailable.
The listing cannot be recompiled. Rust callers can use
`bundle_fairy::export_shaderlab` or `bundle_fairy::export_shaderlab_with_programs`.

### Unity preview

Use `shaderlab --unity` to write one `.shader` file and put it in a Unity
project's `Assets` folder. Its name in the material menu starts with
`BundleFairy/`. The optional `--shader-index` counts from zero in the order
of the `Shader` lines in the debug listing, across all archive members.

This mode emits HLSL from D3D11 bytecode or GLES source. Each pass starts
with a compatible pair of stages with the fewest keywords. The exporter
restores additional material variants when they add up to four distinct
underscore-prefixed keywords to that pair. Combinations absent from the
bundle use the base variant. The generated comments identify the selected
keywords and skipped variants.

The preview includes property flags, stencil operations, depth bias and
blend state. Other lighting and stereo variants, custom editors, fallbacks
and some render state are omitted. Geometry and tessellation programs can
prevent export. See the [Unity image comparison](harness/README.md#shader-reconstruction)
for how to compare the preview against the original demo shader sources.
Rust callers can use `bundle_fairy::export_unity_shader`.

### Desktop conversion

The program is a single file. Drop assets on it, or start it and drag them into its window, to convert
them for URP on the platforms they are already for. Results go next to them, as `my-urp.saber`. To
build it for Windows on another system, use
[`cargo zigbuild`](https://github.com/rust-cross/cargo-zigbuild):

```sh
cargo zigbuild --release -p bundle-fairy-cli --target x86_64-pc-windows-gnu
```

| Path | Contents |
| --- | --- |
| `crates/core` | Target profiles, reports, limits, errors |
| `crates/unity` | Bundle and serialized file formats |
| `crates/shader` | Shader parsing and translation |
| `crates/texture` | Texture decoding, and ETC2 and DXT encoding |
| `crates/engine` | The public Rust API (`bundle-fairy`) |
| `heads/cli`, `heads/server`, `heads/ffi` | Command line, HTTP worker, C ABI |
| `bindings/csharp` | C# wrapper over the C ABI |
| `harness` | Loads bundles in a real Unity editor |
| `corpus` | Pinned list of real assets used for testing |

Start with the [architecture](docs/architecture.md), then
[shader translation](docs/shaders.md) and [CONTRIBUTING](CONTRIBUTING.md).

Licensed under the [MPL-2.0](LICENSE). Assets you convert keep their own licenses.
