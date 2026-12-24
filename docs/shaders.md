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
