# BundleFairy

Use any Beat Saber asset on any version of Beat Saber: PC or Quest, whichever
stereo mode or render pipeline it was built for.

BundleFairy is a Rust library that converts Unity asset bundles, with thin heads
for a command line, a server, C# PC mods and C++ Quest mods.

**Status: early.** It can read, edit and rewrite asset bundles and D3D11 shaders.
It cannot convert assets yet; see the [roadmap](docs/roadmap.md).

```sh
cargo run -p bundle-fairy-cli -- inspect my.saber
cargo run -p bundle-fairy-cli -- profiles
```

| Path | Contents |
| --- | --- |
| `crates/core` | Target profiles, reports, limits, errors |
| `crates/unity` | Bundle and serialized file formats |
| `crates/shader` | Shader parsing and translation |
| `crates/engine` | The public Rust API (`bundle-fairy`) |
| `heads/cli`, `heads/server`, `heads/ffi` | Command line, HTTP worker, C ABI |
| `bindings/csharp` | C# wrapper over the C ABI |
| `harness` | Loads bundles in a real Unity editor |
| `corpus` | Pinned list of real assets used for testing |

Start with the [architecture](docs/architecture.md), then
[shader translation](docs/shaders.md) and [CONTRIBUTING](CONTRIBUTING.md).

Licensed under the [MPL-2.0](LICENSE). Assets you convert keep their own licenses.
