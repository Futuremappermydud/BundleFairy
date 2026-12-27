# BundleFairy

Use any Beat Saber asset on any version of Beat Saber: PC or Quest, whichever
stereo mode or render pipeline it was built for.

BundleFairy is a Rust library that converts Unity asset bundles, with thin heads
for a command line, a server, C# PC mods and C++ Quest mods.

**Status: early.** It converts sabers between PC single-pass (`pc-birp-sp`), PC single-pass
instanced (`pc-birp-spi`) and Quest (`quest-birp-multiview`, as `.whacker` files), in any
direction. It also converts the bundles of notes, platforms, avatars and
[Vivify](https://github.com/Aeroluna/Vivify) maps, but not yet into files that a Quest mod reads.
Of the 212 real assets it is tested with, 192 convert to every target, and the rest are refused with
a reason. Image tests draw their shaders before and after, but nothing has been checked in the game
or on a headset yet. Experimental BiRP-to-URP conversion (`pc-urp-spi` and `quest-urp-multiview`)
has only been loaded in Unity, not drawn, and shaders for URP do not convert back. See [corpus findings](docs/corpus.md) for the details and
the [roadmap](docs/roadmap.md) for what comes next.

```sh
cargo run -p bundle-fairy-cli -- inspect my.saber
cargo run -p bundle-fairy-cli -- profiles
cargo run -p bundle-fairy-cli -- convert my.saber --target pc-birp-spi --output new.saber
```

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
