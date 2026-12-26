# GLES image test runner

Build and run from the repo root on macOS.

```sh
clang++ -std=c++17 -O2 -Wall -Wextra -Werror harness/gles/Runner.cpp -o /tmp/bf-gles
gles_lib="$HOME/Library/Android/sdk/emulator/lib64/gles_angle"
/tmp/bf-gles "$gles_lib" --probe
/tmp/bf-gles "$gles_lib" path/to/job.txt
/tmp/bf-gles "$gles_lib" --compile-only path/to/job.txt
/tmp/bf-gles "$gles_lib" --compile-dir path/to/glsl-directory
python3 harness/gles/self-test.py /tmp/bf-gles "$gles_lib"
```

The runner loads `libEGL.dylib` and `libGLESv2.dylib` from the directory
argument. It tries ANGLE on Vulkan with SwiftShader, then ANGLE on Metal,
then the library's default. Use `--backend vulkan|metal|direct|default|opengl`
before the job or mode to select a backend explicitly. The `direct` option
loads the `libswiftshader_libEGL.dylib` and `libswiftshader_libGLESv2.dylib`
pair in the same directory. A custom installation may require running from
that directory or setting `DYLD_LIBRARY_PATH` and `VK_ICD_FILENAMES` to
the library directory and its `vk_swiftshader_icd.json`, respectively.
The platform and device values come from the [ANGLE EGL extension definitions](https://chromium.googlesource.com/angle/angle/+/HEAD/include/EGL/eglext_angle.h).

## Geometry and tessellation stages

None of those backends has them, and a program with one is refused there. Use
`--backend opengl` for it, which loads Apple's own OpenGL 4.1 and ignores the
directory argument. It has no OpenGL ES, so the runner writes `#version 410 core`
in place of the ES versions and removes extensions, and uniform locations as for
version 300 es. So this backend does not show that a text is valid OpenGL ES; use
`glslangValidator` for that, as `cargo xtask render quest` does. Storage buffers
and multiview are missing.

A geometry stage picks the layer to draw into by itself, so with `multiview 1` the
whole array is attached and drawn once (`layered_geometry`). After tessellation
Apple's driver has two faults that the runner works around:

- It ignores `gl_Layer`. The runner passes the layer on to the fragment stage
  instead, and draws once for each layer, dropping what is for the other
  (`filtered_layers`).
- It runs everything up to the geometry stage on the CPU, where `sin` and `cos`
  are off by up to 0.001, against 0.0000001 on the GPU. The runner replaces them.
  `tan` and `atan` are off by about as much and stay as they are.

## Job format

Each draw starts with `draw` and ends with `end`. Repeat the section for
multiple draws. Paths may be double quoted and resolve from the process's
working directory. Blank lines and full-line comments starting with `#`
are accepted. Each command and its data occupy one line.

```text
draw
program "combined.glsl"
output "draw0.rgba32f"
size 2 2
multiview 1
instances 1
indices 3 0 1 2
attr position 3 -1 -1 0 1  3 -1 0 1  -1 3 0 1
clear -1 -1 -1 -1
depth lequal 1
uniform intensity float 1 1 3f800000
block BlockName 0000803f000000000000000000000000
ssbo 3 file "inputs.bin" 16 4
texture tint 2d RGBA8 1 1 1 point clamp plain ffffffff
texture shadow 2d DEPTH32F 1 1 1 point clamp compare 0000003f
end
```

- Programs use Unity's combined `#ifdef VERTEX` and `#ifdef FRAGMENT` form,
  and `HULL`, `DOMAIN` and `GEOMETRY` alike. Patches have three vertices.
  Each stage begins with its own version. The runner flips Unity's uniform
  location define to 0 for version 300 es and preserves it for version 310 es.
- Indices are unsigned 32-bit triangle list indices. Each named attribute
  contains the specified number of float vec4s. Names missing from the
  linked program are ignored.
- Uniform arguments are name, type (`float`, `int`, `uint`), component
  count (1–4), array count, and tightly packed hexadecimal 32-bit words.
  A vec3 array uses 12 bytes per entry. Blocks are bound by name. Storage
  buffers use the specified binding and require ES 3.1. Supply all active
  uniforms, blocks, samplers and storage buffer bindings.
- Textures take a sampler name, kind (`2d`, `2darray`, `3d`, `cube`),
  format (`RGBA32F`, `RGBA8`, `R32F`, `DEPTH32F`), width, height,
  depth or layer count, filter (`point` or `linear`), wrap (`repeat` or
  `clamp`), comparison mode (`plain` or `compare`), then bytes.
  Use depth 1 for 2D and 6 for cubes. Cube faces are +X, −X, +Y, −Y, +Z,
  −Z. Texels start at the bottom row. `compare` uses DEPTH32F and LEQUAL.
  If float linear filtering is unavailable, the runner logs the conversion
  to 16-bit float storage for affected input textures.
- Blocks, storage buffers and textures take a continuous hex string of
  bytes. For these and loose uniforms, `file PATH OFFSET LENGTH` can
  replace the inline data. Offsets and lengths are decimal bytes. Binary
  float and integer values use little endian byte order.
- Depth mode is `off`, `lequal`, or `gequal`. The depth attachment
  always exists. Blending and culling are disabled.

Each output is tightly packed little endian RGBA32F. **Row 0 is the
bottom row**. Mono draws write one image. Multiview draws write eye 0
followed by eye 1. Read the per-draw mode on stdout. If multiview is
unavailable, or if `--emulate` is set, the runner logs `emulated` and
uses two draws with a uint eye uniform in place of `gl_ViewID_OVR`.
Emulation checks shader arithmetic and the separate layer readbacks.
Compile, link, framebuffer, resource and GL errors are reported to
stderr. The runner empties the failed draw's output where possible,
continues with later draws, and exits 1 if any draw failed.
`--compile-dir` reports ES 3.1 programs as skipped on ES 3.0.

## Machine check

| Backend | GL_VERSION | GL_RENDERER | OVR_multiview / OVR_multiview2 |
| --- | --- | --- | --- |
| ANGLE Vulkan SwiftShader | OpenGL ES 3.1.0 (ANGLE 2.1.1 git hash fbf66f49c7cc) | ANGLE (Google, Vulkan 1.2.0 (SwiftShader Device (LLVM 10.0.0) (0x0000C0DE)), SwiftShader driver-5.0.0) | Yes / yes, max views 4 |
| ANGLE Metal | OpenGL ES 3.0.0 (same ANGLE build) | ANGLE (Apple, ANGLE Metal Renderer: Apple M4 Pro, Version 27.2 (Build 26B5101f)) | No / no |
| SwiftShader direct | OpenGL ES 3.0 SwiftShader 4.6.6.6 | Google SwiftShader | No / no |
| ANGLE default | OpenGL ES 3.0.0 (same ANGLE build) | ANGLE (Apple, Apple M4 Pro, OpenGL 4.1 Metal - 91.7) | No / no |
| Apple OpenGL | 4.1 Metal - 91.7 | Apple M4 Pro | No / no |

The ANGLE requestable extension strings were empty in these probes.
Direct SwiftShader did not expose the request extension API.

| Corpus backend | Real multiview passes | Emulated passes | Mono passes | ES 3.1 skipped | Failed |
| --- | ---: | ---: | ---: | ---: | ---: |
| ANGLE Vulkan SwiftShader | 154 | 0 | 152 | 0 | 0 |
| ANGLE Metal | 0 | 94 | 92 | 120 | 0 |
| SwiftShader direct | 0 | 94 | 92 | 120 | 0 |

The Vulkan run compiled and linked all 306 Unity programs in under one
second. No failure logs were produced. The corpus programs were compiled
and linked only. The synthetic shader drew on Vulkan in real multiview
and forced emulation. In each run the two bottom rows (one per eye)
contained `(0.25, 0.5, 0.75, 1)` and `(1.25, 0.5, 0.75, 1)`, and the
two top rows retained the clear color. The test checks both 2×2 images,
including the values read from the uniform block, storage buffer,
2D texture and two shadow comparisons.
