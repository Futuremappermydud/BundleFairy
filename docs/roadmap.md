# Roadmap

Each milestone ends with something people can use. Sabers come first.

- [x] **0. Foundation.** Workspace, heads, corpus, bundle inspection.
- [x] **1. Round trip.** Read type trees and objects, write bundles. *Done when* every
      corpus bundle is rewritten, reads back equal, and loads in Unity.
- [ ] **2. SP to SPI on PC, and back.** DXBC decoder, stereo pass, DXBC writer. First because
      almost the whole catalogue is SP. *Done when* corpus sabers render correctly in
      both eyes on an SPI build. *So far:* the corpus converts both ways, geometry and
      tessellation shaders included, except two sabers from Unity 2017.2. D3D11 image tests find
      no difference that rounding or Unity's own SPI version does not explain, but patterns that
      depend on screen positions can become twice as wide. Left: check both in the game.
- [ ] **3. PC to Quest, and back.** Shader IR, GLSL ES reader and writer, DXBC from IR, ETC2 and
      DXT textures, `.whacker` output. *Done when* the PC half of each pair, once converted,
      matches its Quest half. *So far:* 197 of the 205 PC assets in the corpus convert to Quest.
      In all 14 pairs, the render state is equal, and so is every object but shaders and
      textures. No shader variant that Unity gets right in image tests differs in ours, though
      main light shadows are left out. All 14 Quest halves convert to PC, and so do three of the
      seven Quest map bundles, which are from Unity 2021. Left: check it on a headset, and settle
      the three ways in which our Quest shaders for Unity 2021 or later are stored differently from
      Unity's. See [corpus findings](corpus.md).
- [ ] **4. BeatMods.** Generated translations stored, refreshed and toggleable.
- [ ] **5. URP.** `harness/urp/` builds paired BiRP/URP reference bundles in Unity
      6000.4.7f1 (URP 17.4.0) for Windows D3D11 and Android GLES3. *So far:* `pc-urp-spi`
      converts 207 corpus assets and `quest-urp-multiview` 208, and both convert the demo
      bundles. URP shaders also convert back to BiRP (`pc-birp-sp`, `pc-birp-spi`, and
      `quest-birp-multiview`), including SPI URP (`UnityStereoViewBuffer`) to SP BiRP.
      Converted demo bundles load in Unity 6000.4.7f1, and `cargo xtask render urp` matches
      both eyes in D3D11 on the mono and SPI URP demo shaders. A Unity player drew 501 real
      assets converted for `pc-urp-spi`, and 426 look the same as in BiRP. For most others the
      reason is known (see [corpus findings](corpus.md#urp-in-a-unity-player)). Left: draw the
      Quest version, and check against real Beat Saber URP assets, in the game, and on a headset.
- [ ] **6. More assets.** Notes, walls, platforms, avatars, then map bundles. *So far:* the
      corpus has all of these but walls, and 205 of its 212 assets convert to every target.
      Left: Quest packages for notes (`.cyoob`) and walls (`.box`), which need examples in the
      corpus first; shaders with more than 16 textures, which one map needs on Quest; and geometry
      shaders from Quest to PC, which three others need.
      Out of scope: the CRCs in a Vivify map's `Info.dat`.

**Test harness, alongside 1 to 3.** Start with a small Unity scene that renders a
bundle to images on a Mac. Then try the PC game under CrossOver and the Quest build
under emulation. Outside Unity, a Mac can already run the corpus's D3D11 and GLES3
multiview shaders (see `harness/README.md`), so image tests need not wait for either.
Final checks still need a headset.

## Open questions

- Does one output Unity version load in every game version?
- Which Quest mods will integrate first, and do they need `.whacker` files or a
  bare bundle?
- What memory and time limits suit a headset?
