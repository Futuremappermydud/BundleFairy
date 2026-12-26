# Geometry and tessellation shaders

Approved in conversation on 2026-12-26. "My call" marks what was filled in while writing.

## Why

Six corpus assets are refused for having geometry shaders: 3940, 6781 and the PC bundles of maps
43999 and 43a4b. Of the 172 Vivify maps found on BeatSaver, at least 12 have them. Another 14 keep
no bundles in their zip and were not checked. Tessellation alone already converts on PC and is
flattened on Quest.

## Goals

- PC: SP to SPI and SPI to SP for passes with geometry shaders, with or without tessellation.
- Quest: finished stereo geometry shaders that need no mod to patch them, with real tessellation
  when a geometry shader follows it.
- Every claim backed by an image test, or stated as unchecked.

## Not goals

- Unflattening the two tessellated sabers on Quest. 7061 never subdivides at its settings, and 6951
  aims for edges of 2 pixels, which is probably too slow.
- Map 43999 on Quest. Its 3D textures block it as well.
- Forms no scanned map uses. These stay `Unsupported`: several output streams, geometry shader
  instances written by the author, hull control point phases, quad and isoline domains.

## What Unity does

Measured on maps 43999 and 43a4b, which have a bundle for each PC stereo mode, and on 538b8 and
512ea, which have Quest ones too.

- **SPI.** The instance id goes from stage to stage as an ordinary value named `SV_InstanceID`. The
  geometry shader takes the eye from it as `and r, l(1), v[0][n].x` or
  `bfi r, l(1), l(2), v[0][n].x, l(0)`, and writes `SV_RenderTargetArrayIndex` before every emit,
  sometimes in the same register as another output. Its container has no `SFI0`.
- **Quest.** One text holds `VERTEX`, `FRAGMENT`, `HULL`, `DOMAIN` and `GEOMETRY` sections. The
  geometry shader never sets `gl_Layer` and always reads the left eye's matrices, so Unity's own
  output is wrong in the right eye without a patch.

## Approaches

**Quest stereo.** Picked: a geometry shader with `invocations = 2` that sets `gl_Layer` from
`gl_InvocationID`, which is how vivify-quest patches Unity's output. It says this works on Quest 2 and
3. That mod skips shaders that already set `gl_Layer`. The other way was to write what Unity writes
and leave the rest to the mod. That only helps in one mod, and is wrong without it.

**Vertex shaders that depend on the eye** (3940, 6781). Picked: the vertex shader works out both
eyes' values and the geometry shader picks. The other way is to run the vertex code in the geometry
shader, as the mod does. That repeats it for every triangle, but is known to work on a headset, so it
is the fallback if the headset check fails.

**PC.** One sensible way: rewrite the bytecode, as the other stages do.

## PC

The eye passes through every stage as an ordinary value. The last stage before the rasteriser
writes the slice: geometry if there is one, else domain, else vertex. A geometry shader writes it
before every emit, because outputs are undefined after one. SPI to SP undoes this, and also follows
the instance id through hull, domain and geometry shaders.

## Quest

- The vertex shader declares `num_views = 2`. The geometry shader is `#version 320 es`, reads the
  eye once at the start of `main` into a variable, and sets `gl_Layer` before every `EmitVertex`.
  Inlining the eye is known to trip Adreno's linker.
- Hull and domain shaders are translated when a geometry shader follows them. If a hull or domain
  shader depends on the eye, the pass is `Unsupported` (my call: no example has this).
- The code is ours, written from how the technique works. vivify-quest has no licence, so nothing is
  copied from it, and it is credited in the docs.

## Evidence

- Corpus: the bundles of maps 538b8 and 512ea, from their BeatSaver zips. My call: also 50158, which
  takes in points, and 44384, which emits up to 32 vertices. Nothing else covers those.
- PC: the D3D11 image test learns to draw geometry shaders. It compares ours with the original, and
  with Unity's version for the other mode where there is one.
- Quest: SwiftShader has neither stage. Mesa's software renderer in Docker is worth trying, without
  multiview. It cannot show what Quest's driver does. Only a headset can, and until one has, the docs
  say so.

## Order

Two plans, because the two halves share no code: PC first, then Quest. Another session is editing
the Quest files (`multiview.rs`, `ir/lower.rs`, `ir/multiview.rs`), so the Quest plan starts once
that work is committed.
