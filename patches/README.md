# Patched dependencies

The workspace patches Picky, SSPI, and WinsCard with source snapshots from the maintainer's forks of the upstream releases. This lets CI resolve the root workspace with crates.io access and keeps the stable RSA fix shared by RDP and SSH.

| Package | Fork commit | Git tree | SHA-256 of `git archive --format=tar <commit>` |
| --- | --- | --- | --- |
| Picky 7.0.0-rc.26 | `e2b40a2ca639347a4b77530c7c9b73c2b73cf7dc` | `36a6119983ae85eedd5b8e8e4dcff4a799a1e556` | `17863f89c34fa65758dcdaa41c3293e220672b7b1bea00ead6d1299a9708fa53` |
| SSPI 0.23.0 | `25ce74dd22ace0b2a423123dbb9b509817e74e85` | `446fccaea103a3176e33a6cc0144a78f31d105c9` | `16e55e32e777a24cf24de8c1df8c24dfc28e6ff29f94ff3700ed77f39e2af549` |
| WinsCard 0.4.0 | `647760369b5ae31ae941352493204c1e5ac7b283` | `ea70c81fbdea02412c055763c0879e8adbaab8e7` | `0c422dc947fa3e4bc79d5bea780f166d79c5938e3cda32d0ee49ae895429fd86` |

The native client now resolves IronRDP connector 0.14 with upstream Picky 7.0.0-rc.31, SSPI 0.24.0 and WinsCard 0.5.0, which share the same stable RSA 0.10 family. The separately pinned RDP fixture still uses these snapshots; they remain in the tree and in its independent manifest.

Each snapshot is from its namesake fork. The vendored SSPI `Cargo.toml` keeps the version requirements on Picky and WinsCard and removes their Git URLs and revisions. The vendored SSPI and WinsCard manifests also drop their standalone Picky patch tables. This workspace supplies all three patches in its root manifest. The SSPI snapshot uses synthetic credential fields in the AADJoin tenant parser test. The rest of that independent .NET example, along with the Rust code, features and tests, matches the cited commit. The SSPI and WinsCard snapshots omit their `Cargo.toml.orig` and `Cargo.lock`, which named the forks' private Git URLs, and the SSPI README's root-manifest example names the vendored Picky path. The archived sources also carry line-local secret-scanner annotations at verified upstream test keys, examples and false-positive identifiers. These comments sit outside the fixture literals and preserve the test values and code behavior.

`russh-util` 0.52.0 comes from fork commit `35b26cd` and removes its dependency on Chrono. The root workspace checks the advisory status of all release versions represented here through `tools/deny-patched`.

`sctk-adwaita` 0.10.1 is the crates.io release with its title text drawn by 0.11.1's skrifa renderer in place of ab_glyph, which removes ttf-parser (RUSTSEC-2026-0192) from the graph. winit 0.30 needs the 0.10 API, so only the title renderer and its dependencies change; the patch's `Cargo.toml` header lists the changes.

Five crates between eframe and zbus, and Apple-target pin-utils, are maintained in private Forge
`heidrickla/maintained-rust-crates` at `4aa7ca994901a1681258b72f49798ec976a15101`. The workspace
and standalone RDP fixture use local snapshots so clean builds can resolve them
without private Forge credentials. The maintained source repository holds the
standalone test lockfiles and the original pin-utils workflow. That workflow
is excluded from the consumer snapshot.

`accesskit_unix` 0.24.2, `accesskit_atspi_common` 0.21.2, `atspi` 0.30.0, `atspi-common` 0.14.0
and `atspi-proxies` 0.14.0 are those releases ported to zbus 6. The releases need zbus 5, where a
message with an unknown header field ends the D-Bus connection (RUSTSEC-2026-0724, fixed in zbus
6.9.0). Each crate's `Cargo.toml` header lists its changes. Drop all five when AccessKit releases an
`accesskit_unix` on zbus 6.

For these five D-Bus crates, the consumer source is identical to that Forge
revision with the standalone `Cargo.lock` omitted. The consumer's own lock
controls what the app builds. When an in-house snapshot changes, compare the
source with its new reviewed Forge revision and update the expected digest in
`tools/deny-patched/src/maintained.rs`. The digest hashes each sorted relative
UTF-8 path, a NUL, the file size as a big-endian 64-bit integer, and the exact
file bytes. Only a matching local package keeps its actual source in the
maintenance audit. The release audit still checks its upstream identity for
inherited vulnerabilities and yanks.
