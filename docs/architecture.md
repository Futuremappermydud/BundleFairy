# Architecture

## Goal

Any asset should work on any version of the game. The differences that matter,
in priority order, are:

1. PC and Quest
2. Single-pass (SP) and single-pass instanced (SPI) stereo
3. The built-in render pipeline (BiRP) and URP

Game versions are not modelled. A host maps its version to a target profile.

## Shape

```
 CLI   server (BeatMods)   C ABI --- C# (PC mods)
   \         |            /     \-- C++ (Quest mods)
    \        |           /
     engine: inspect, convert, describe_avatar, cache_key
        |            |
   unity  shader  texture
        \   |   /
           core
```

The engine takes bytes and returns bytes plus a report. It does no I/O, so all
heads share one behaviour and differ only in where bytes come from and go.

## Target profiles

A `TargetProfile` holds everything that can change converted bytes: platform,
graphics API, stereo mode and render pipeline. Profile ids are permanent.

| Profile | Graphics | Stereo | Pipeline | BeatMods `renderingMethod` |
| --- | --- | --- | --- | --- |
| `pc-birp-sp` | D3D11 | SP | BiRP | `birp_sp` |
| `pc-birp-spi` | D3D11 | SPI | BiRP | `birp_spi` |
| `pc-urp-spi` | D3D11 | SPI | URP | `urp_u6` |
| `quest-birp-multiview` | GLES3 | Multiview | BiRP | none yet |
| `quest-urp-multiview` | GLES3 | Multiview | URP | `urp_u6` (to confirm) |

Both URP profiles are provisional until we have reference bundles for them.
Vulkan is reserved in `GraphicsApi`, but no profile uses it.

The Unity version written to the output is not settled. If one version does not
load everywhere, it becomes a profile field.

## Conversion pipeline

1. **Identify** the container by content, never by extension.
2. **Choose a source.** A `.whacker` can hold PC and Quest bundles. Start from the
   one closest to the target, since avoiding a translation beats doing it well.
3. **Parse** the bundle, serialized files and type trees.
4. **Convert** shaders, then textures, meshes and materials for the target.
5. **Map the format,** such as saber descriptors and trails to `.whacker` metadata.
6. **Write** the bundle, read it back, and check it before returning.

What step 4 does depends on the platform of the source and on the target. `Plan::new` in
`crates/engine/src/plan.rs` turns these into a list of `Step`s, and is the only place that
decides their order. `bundle.rs` carries out any plan: it applies the steps to each serialized
file, writes the bundle, reads it back and lets each step check the result. For example, a PC
bundle for `quest-urp-multiview` gets `ToGles3`, `ToUniversal` and `Data(Android)`. A new kind of
conversion is a new `Step`, with its `apply` and `check`, and a place for it in the plan.

The steps for shaders are in `crates/engine/src/shader/`, by what they change:

| Module | Purpose |
|---|---|
| `object` | Reads and edits Unity's shader objects: programs, names, keywords and variants |
| `api` | `to_gles3` and `to_d3d11`, and what both need |
| `stereo` | Single-pass and single-pass instanced variants for D3D11 |
| `pipeline` | `to_urp` and `to_built_in`, and the renaming that both do |

They all use `object`, but do not depend on each other.

A bundle stays unpacked from identification through conversion, also inside a ZIP if it is already
for the target's platform. The writer takes unchanged resources and large unchanged objects straight
from the unpacked source as it compresses. Reading the result back reuses the source's buffer.

To check resource references the engine reads just the relevant fields. It still walks the rest of
each object, skipping fixed-size arrays in one checked read when the type tree proves their size
and alignment. Texture conversion checks all faces and mips for alpha before encoding a block at a
time. A cache of at most 32,768 block positions per texture lets it copy the encodings of repeated
blocks. For DXT3 and DXT5 to ETC2, colour and alpha are cached apart, with 16,384 positions each.
The ETC2 encoder uses the portable vectors of the `wide` crate. They only do integer arithmetic, so
every processor gives the same blocks.

ASTC has its own decoder too, `crates/texture/src/astc.rs`, because the one in `texture2ddecoder`
panics on damaged blocks. Its blocks do not line up with those of DXT, so a texture is decoded and
encoded a strip at a time, of at most 20 rows. Blocks with a high dynamic range are refused.

LZMA has its own decoder, `crates/unity/src/lzma.rs`. It knows the size of the result, so it can
use the output as its dictionary instead of keeping a copy. Its tests compare it with `lzma-rust2`,
also on damaged data.

For Quest, a pass often has many variants with equal programs and different keywords. Each distinct
set of programs in a pass is translated once.

The writer tries a second LZ4 encoding for moderately compressible chunks of bare bundles
and keeps the smaller block. Bundles inside a ZIP use the fast encoder alone because
smaller LZ4 blocks can make the final deflated archive larger.

For example, these two profiles handle PC sources as follows.

- `pc-birp-spi` changes only shaders. In a `.whacker` it replaces the Windows bundle and
  copies everything else.
- `quest-birp-multiview` converts shaders and textures. BC1 to BC3, BC6H, BC7 and crunched DXT
  become ETC2, with alpha only where a pixel needs it. BC4 and BC5 become EAC. RGB24, RGBA32 and R8
  stay. DXT textures of at most 1 KiB become RGBA32, because some are lookup tables or masks, where
  a second compression can move a texel past a threshold. A `.saber` becomes a `.whacker` with
  bundles for both platforms, a `.whacker` without a Quest bundle gains one, and any other bundle
  becomes an Android bundle. Both halves keep the Unity version they came with.

From Quest to PC, ETC and ASTC become DXT1, or DXT5 where a pixel needs alpha, and EAC becomes BC4 and
BC5. Sizes that Direct3D does not take in blocks become RGBA32.

Texture arrays are converted in the same way. 3D textures are not, so only formats that both platforms
read are accepted for them: RGB and RGBA in sRGB, one to four linear channels of 8 bits, and four
floats. Both are refused from bundles older than Unity 2019, whose format field has other numbers.

The bundles inside a Vivify map's archive are not changed, because the map's `Info.dat` lists a CRC
of each and Vivify refuses any other. Convert them one by one.

Scripts are out of scope. Descriptors and trails are data, so they are converted;
other components are reported as `dropped`.

## Avatars

A converted `.avatar` is a bare Android bundle with the same prefab. What moves it lives in
scripts that a Quest does not have, so `describe_avatar` reads them from the original file and a
mod does their work: the name, author and cover; the children that follow the headset,
controllers and trackers; the skeleton, IK targets and VRIK numbers; what to hide from the
player; and the scripts that are left behind, such as DynamicBone. Objects are named by the
child indices that lead to them from the prefab root, because names repeat. The JSON carries
`"schema": 1`. The description does not change the bundle and reads no mesh or texture but the
cover.

## Fidelity report

Each object gets one of `exact`, `translated`, `replaced`, `fallback` or
`dropped`, and the asset's rating is its worst one. Hosts use this to label
results, and we use it to choose what to improve.

## Heads

**CLI.** Local testing. It never overwrites its input.

**Mods (C ABI).** Mods convert just before load, off the main thread, and cache
results under `bf_cache_key` (input hash, profile and translator revision). Callers
own the cache. Originals are never modified. Quest memory limits are not set yet;
the current defaults are too generous for a headset.

**Server.** A stateless worker on the BeatMods private network. It has no
authentication, so it must not be exposed publicly.

| Endpoint | Purpose |
| --- | --- |
| `GET /healthz` | Liveness |
| `GET /v1/info` | Translator revision and profiles |
| `POST /v1/inspect` | Asset bytes in, JSON out |
| `POST /v1/convert?target=<id>` | Asset bytes in and out; report in a header |

The report header will outgrow common header limits on large assets. Settle a
multipart or two-request form before BeatMods integrates.

## BeatMods integration

BeatMods hosts generated translations and refreshes them as the translator
improves. Users can choose whether generated translations are shown.

BeatMods owns the queue, storage and visibility:

1. For each asset and missing profile, call the worker.
2. Store the output as a generated asset linked to its original, with the profile,
   translator revision and report.
3. When `/v1/info` reports a newer revision, queue older translations again.
4. Replace a stored translation only after its new conversion succeeds.
5. Prefer an author's own version: never generate over an `altFormat` upload.

This needs from the BeatMods API:

- a "generated" marker, so the user toggle can filter on it
- fields for translator revision, profile and fidelity
- a rule for licenses that restrict derivatives, and a way for authors to opt out

The last point matters because most older sabers have no known license. See
[corpus findings](corpus.md).
