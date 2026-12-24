# Shader translation

Bundles hold compiled shaders, so BundleFairy translates bytecode. This is the
hardest part of the project and most of its value.

## Routes

| From | To | Work |
| --- | --- | --- |
| D3D11 SP | D3D11 SPI | Rewrite stereo, write DXBC |
| D3D11 | GLES3 multiview | Rewrite stereo, write GLSL ES |
| GLES3 | D3D11 | Parse GLSL ES, write DXBC |
| BiRP | URP | Change passes, tags and constant buffers |

GLES3 to D3D11 comes last. Every `.whacker` measured so far also has a PC bundle,
which is a better source.

## Design

```
DXBC --> decode --\                         /--> DXBC
                   IR --> stereo, pipeline -
GLSL ES > parse --/         passes          \--> GLSL ES
                                             \-> SPIR-V (if Vulkan is needed)
```

One typed IR sits between readers and writers. Stereo and pipeline changes are IR
passes, so each is written once. The IR covers only what the corpus uses, and an
unknown instruction is an error, never a guess.

Unity also stores reflection data (constant buffers, bindings, channels, keywords)
beside each program. It must be rewritten to match, or the shader loads and
renders incorrectly.

### D3D11 bytecode

`crates/shader` has two layers, and both write back exactly what they read:

- `dxbc`: the container and its checksum, signatures, and `RDEF` (read only)
- `sm5`: `SHDR` and `SHEX` programs for Shader Models 4.0, 4.1 and 5.0

Printing a `Program` gives text close to Direct3D assembly. `cargo xtask dxbc DIR`
round-trips every `.dxbc` file in a directory and lists the features used.

These are `Unsupported`: Shader Model 5.1, dynamic linkage (interfaces),
tiled-resource feedback opcodes, 64-bit immediates and indices, and any reserved
bit. The corpus has none of them.

Token values and layouts come from Microsoft's
[DirectX-Headers](https://github.com/microsoft/DirectX-Headers) (MIT). The
checksum follows
[INF-0004](https://github.com/microsoft/hlsl-specs/blob/main/proposals/infra/INF-0004-validator-hashing.md)
in Microsoft's hlsl-specs (MIT).

### Where Unity keeps it

This is what the corpus shows for Unity 2017.3 to 6000.0. All values are
little-endian. Strings and byte arrays have a 32-bit length first and are padded to
4 bytes.

A `Shader` object has parallel arrays `platforms`, `offsets`, `compressedLengths`
and `decompressedLengths`. D3D11 is platform 4. Each range of `compressedBlob` is
one raw LZ4 block. From 2019.3 the last three arrays are nested, with one item per
segment. Every corpus shader has one segment.

The first segment starts with an entry count, then a table:

| Unity | Table entry |
| --- | --- |
| Before 2019.3 | offset, length |
| 2019.3 and later | offset, length, segment |

Each program entry holds:

1. Blob version: 201708220 (2017.3, 2018.1), 201802150 (2018.4), 201806140
   (2019.3) or 202012090 (2021.3, 6000.0)
2. Program type: 15 and 16 are vertex, 17 and 18 pixel, 19 and 20 geometry (each
   Shader Model 4 then 5), 21 hull, 22 domain. No geometry programs were found.
3. Four 32-bit values we have not decoded (instruction statistics)
4. Keywords: a count, then strings
5. Local keywords in the same form, in version 201806140 only
6. The code, as a byte array
7. Metadata: channels, constant buffers and bindings, not decoded yet

In version 202012090 some entries are not programs. They hold only constant buffers
and bindings, and `m_ParameterBlobIndices` in the parsed form refers to them. Use
`m_BlobIndex` to find programs, because an entry does not say which kind it is.

The code is a short prefix and then the DXBC container, with nothing after it:

| Byte | Meaning |
| --- | --- |
| 0 | Prefix version: 1 before 2021, 2 in 2021.3 and later |
| 1 | Number of `t#` registers declared |
| 2 | Number of constant buffers declared |
| 3 | Number of samplers declared |
| 4 | Probably the number of UAVs. Always 0 in the corpus. |
| 5 | Unknown. Always 0. |
| 6 to 37 | Version 2 only. Unknown. Always 0. |

Bytes 1 to 3 match the declarations in all 8,693 corpus programs, so a pass that
adds or removes a binding must update them. Containers hold `ISGN`, `OSGN`, `PCSG`
for tessellation, `SHDR` or `SHEX`, and sometimes `SFI0`. Unity strips `RDEF`, so
names come only from its own metadata.

### SP to SPI

SP shaders pick the eye from a per-draw constant and squeeze both eyes into one
wide target. SPI needs the eye taken from the instance id, per-eye matrices indexed
by it, and the output array slice written. Three cases need care:

- shaders that already use instancing, which share the instance id
- screen-space and grab-pass sampling, where the texture becomes an array
- shaders with no stereo variant, where one must be made

## Order of preference

1. **Reuse** a program in the asset that already suits the target.
2. **Replace** a known shader with a hand-made equivalent.
3. **Translate** the bytecode.
4. **Fall back** to a generic shader that keeps main texture, colour and blending.

Replacement matches on a hash of the program, not the shader's name, because
authors edit shaders without renaming them.

## Checking translations

1. Unit tests on small programs for each instruction.
2. Every corpus shader decodes, translates and compiles in the target's compiler.
3. Pixels: render source and translation in the same scene and compare both eyes.
4. The game, then a headset.

Unity's own compiled variants in the PC/Quest pairs show the expected structure.
Existing translators such as HLSLcc can be test comparisons, not dependencies.
