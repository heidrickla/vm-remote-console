# Contributing

Issues and pull requests are welcome. Issues labelled `good first issue` or `help wanted` are open for anyone to take.

## Build and run

```sh
git clone https://github.com/heidrickla/vm-remote-console
cd vm-remote-console
cargo run --locked -p vm-remote-console --example demo
```

The demo runs the application against a loopback vCenter fixture, so no vSphere account is needed. Linux builds need `libasound2-dev` and `pkg-config`.

## Before a pull request

| Check | Command |
|---|---|
| Format | `cargo fmt --all -- --check` |
| Lints | `cargo clippy --workspace --all-targets --locked -- -D warnings` |
| Tests | `cargo nextest run --workspace --locked` (or `cargo test --workspace --locked`) |
| Dependency policy | `cargo deny check` |
| Patched dependencies | `cargo run --locked -p deny-patched -- --config deny.toml` |

`gates.toml` holds the same list. A change to the interface refreshes the README screenshots with the `screenshots` example (see the README's Screenshots section) and commits the changed images.

## Conventions

| Topic | Rule |
|---|---|
| Commit messages | Conventional Commits: `type(scope): description`, imperative and lowercase, for example `fix(mks): release held keys on focus loss` |
| Tests | Use the local fixtures under `crates/app/examples/support` and loopback servers; no test reaches a real vCenter, ESXi host or guest |
| Secrets | Passwords and tokens live in the operating system credential store, never in configuration files, logs or tests |
| Dependencies | Fix an advisory by upgrading or patching the dependency; `patches/README.md` records each patch |
| Comments | One to three lines on why the code is as it is |
