# Roadmap

Each milestone ends with something people can use. Sabers come first.

- [x] **0. Foundation.** Workspace, heads, corpus, bundle inspection.
- [x] **1. Round trip.** Read type trees and objects, write bundles. *Done when* every
      corpus bundle is rewritten, reads back equal, and loads in Unity.
- [ ] **2. SP to SPI on PC, and back.** DXBC decoder, stereo pass, DXBC writer. First because
      almost the whole catalogue is SP. *Done when* corpus sabers render correctly in
      both eyes on an SPI build. *So far:* the whole corpus converts both ways, and every
      variant made SPI matches its original in D3D11 image tests. Left: check both in the game.
- [ ] **3. PC to Quest, and back.** Shader IR, GLSL ES reader and writer, DXBC from IR, ETC2 and
      DXT textures, `.whacker` output. *Done when* the PC half of each pair, once converted,
      matches its Quest half. *So far:* the whole corpus converts to Quest. In all 14 pairs,
      objects and render state are equal, and no shader variant that Unity gets right in image
      tests differs in ours. All 14 Quest halves convert to PC. Left: check it on a headset,
      check Unity 2021+ output against a real Quest build, and read such shaders from Quest.
      See [corpus findings](corpus.md).
- [ ] **4. BeatMods.** Generated translations stored, refreshed and toggleable.
- [ ] **5. URP.** `harness/urp/` builds paired BiRP/URP reference bundles in Unity 6000.4.7f1
      (URP 17.4.0) for Windows D3D11 and Android GLES3. *So far:* `pc-urp-spi` and
      `quest-urp-multiview` convert all 68 corpus sabers and the demo bundles, and all converted
      bundles load in Unity 6000.4.7f1 with 0 errors. Left: check against a real Beat Saber URP
      build and on a headset.
- [ ] **6. More assets.** Notes, walls, platforms, avatars, then map bundles.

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
