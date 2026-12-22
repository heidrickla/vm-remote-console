# Contributing

Issues and pull requests are welcome. Issues labelled `good first issue` or `help wanted` are open for anyone to take.

## Build and run

```sh
git clone https://github.com/heidrickla/vm-remote-console
cd vm-remote-console
cargo run --locked -p vm-remote-console --example demo
```

The demo runs the application against a loopback vCenter fixture, so no vSphere account is needed. A window titled "VM Remote Console - Local Fixture" opens signed in, with two VMs, Demo Linux in a Development group and Demo Windows, and both consoles open as tabs. Clicking the Demo Linux console and typing shows each key's scan code on the simulated guest. Closing the window stops the fixture. Add `-- --compact` for a small window or `-- --software` for the CPU renderer.

Building needs Rust 1.98 or newer, with the MSVC build tools on Windows, and `libasound2-dev` and `pkg-config` on Linux. `cargo run --release --locked -p vm-remote-console` runs the application itself.

Local ISO and USB devices also need the 32-bit helper, on Windows. The application finds it under the matching target profile:

```powershell
rustup target add i686-pc-windows-msvc
cargo build --release --locked -p native-device --target i686-pc-windows-msvc
```

## Packages

`packaging/` holds the package definitions, and [the release workflow](../.github/workflows/release.yml) builds them for a tag `v<version>` that matches `Cargo.toml`. Before publishing, it runs `check.sh` or `check.ps1` on clean machines: install, start, upgrade, remove.

## Releases

1. Set the version in `Cargo.toml`, run `cargo check` to update `Cargo.lock`, and put the new file names in the README's Install section.
2. Give [CHANGELOG.md](../CHANGELOG.md) a dated section for the version. The workflow uses it as the release's notes.
3. Start the release workflow by hand on GitHub. It builds and checks everything and publishes nothing.
4. Push the tag `v<version>`. The same workflow then publishes the release with the MSI, the `.deb`, the `.pkg.tar.zst` and `SHA256SUMS`.

## Before a pull request

| Check | Command |
|---|---|
| Format | `cargo fmt --all -- --check` |
| Lints | `cargo clippy --workspace --all-targets --locked -- -D warnings` |
| Tests | `cargo nextest run --workspace --locked` (or `cargo test --workspace --locked`) |
| Dependency policy | `cargo deny check` |
| Patched dependencies | `cargo run --locked -p deny-patched -- --config deny.toml` |

`gates.toml` holds the same list. For interface changes, run the [screenshot example](usage.md#screenshots) and commit the changed images.

## Conventions

| Topic | Rule |
|---|---|
| Commit messages | Conventional Commits: `type(scope): description`, imperative and lowercase, for example `fix(mks): release held keys on focus loss` |
| Tests | Use the local fixtures under `crates/app/examples/support` and loopback servers; no test reaches a real vCenter, ESXi host or guest |
| Secrets | Passwords and tokens live in the operating system credential store, never in configuration files, logs or tests |
| Dependencies | Fix an advisory by upgrading or patching the dependency; `patches/README.md` records each patch |
| Comments | One to three lines on why the code is as it is |
