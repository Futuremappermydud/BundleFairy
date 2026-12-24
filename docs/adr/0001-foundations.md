# 1. Foundations

Accepted, 2026-12-23.

- **MPL-2.0.** Changes to our files stay open, and mods under other licenses can link
  statically without LGPL's relinking terms.
- **Our own shader translator, in Rust.** We need D3D11 output for SP to SPI as well
  as GLES output, and pure Rust keeps Quest builds simple. It costs more upfront
  than wrapping an existing translator.
- **One C ABI for C# and C++.** One surface to keep stable. Results are opaque
  handles, so their layout can change freely.
- **BeatMods hosts translations.** It refreshes them as the translator improves, and
  users can choose whether to see them.
- **Scripts are out of scope for now.** They are hard to support on Quest.
