# Roadmap

Each milestone ends with something people can use. Sabers come first.

- [x] **0. Foundation.** Workspace, heads, corpus, bundle inspection.
- [ ] **1. Round trip.** Read type trees and objects, write bundles. *Done when* every
      corpus bundle is rewritten, reads back equal, and loads in Unity.
- [ ] **2. SP to SPI on PC.** DXBC decoder, IR, stereo pass, DXBC writer. First because
      almost the whole catalogue is SP. *Done when* corpus sabers render correctly in
      both eyes on an SPI build.
- [ ] **3. PC to Quest.** GLSL ES writer, ETC2/ASTC textures, `.whacker` output.
      *Done when* the PC half of each pair, once converted, matches its Quest half.
- [ ] **4. BeatMods.** Generated translations stored, refreshed and toggleable.
- [ ] **5. URP.** Needs reference bundles first.
- [ ] **6. More assets.** Notes, walls, platforms, avatars, then map bundles.

**Test harness, alongside 1 to 3.** Start with a small Unity scene that renders a
bundle to images on a Mac. Then try the PC game under CrossOver and the Quest build
under emulation. It is not known whether emulation supports multiview, so plan on a
headset for final checks.

## Open questions

- Does one output Unity version load in every game version?
- Which Quest mods will integrate first, and do they need `.whacker` files or a
  bare bundle?
- What memory and time limits suit a headset?
