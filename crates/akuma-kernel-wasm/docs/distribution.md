# Distributing the wasm module

This crate links unkernel's GPL-2.0-or-later `libkwemu.a` into the wasm module. The combined module is subject to
GPL terms; check all linked dependencies to determine which GPL versions apply. Other Akuma crates retain their own
licenses, including those linked into the module.

Serving the module from a website for visitors to run in their browsers distributes it. When publishing a build:

- Provide its complete corresponding source, including the exact Akuma and kwemu revisions, any modifications,
  linked source, and the scripts needed to build and link the module.
- Provide the GPL license text and applicable copyright and license notices. Make the source available to
  recipients under the applicable GPL terms, while preserving the notices and licenses of the individual components.
- Link to the matching source from the site and keep it available while distributing that build. A versioned GitHub
  release can identify the sources; offering a complete source archive alongside the wasm file is a conservative
  way to provide equivalent access under GPLv2.

A link to a changing default branch alone may no longer match the deployed binary. See the
[GNU GPL FAQ on corresponding source](https://www.gnu.org/licenses/gpl-faq.html#DistributeExtendedBinary),
[download access](https://www.gnu.org/licenses/gpl-faq.html#DoesTheGPLAllowDownloadFee), and
[web applications](https://www.gnu.org/licenses/gpl-faq.html#UnreleasedMods).
