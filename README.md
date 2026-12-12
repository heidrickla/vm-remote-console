# VM Remote Console

Native Rust desktop console for vSphere: vCenter inventory and VM settings, MKS display and input over WebSocket, and native SSH and RDP tabs, in one egui window.

![Two VM consoles open beside the vCenter inventory with a local Development group](docs/screenshots/console-linux.jpg)

## Quick start

Install the application:

```sh
cargo install --locked --git https://github.com/heidrickla/vm-remote-console vm-remote-console
```

Then run `vm-remote-console`, open Connection, New connection, enter the vCenter hostname and account, and double-click a powered-on VM.

To try it without a vSphere account, run the local fixture from a clone:

```sh
git clone https://github.com/heidrickla/vm-remote-console
cd vm-remote-console
cargo run --locked -p vm-remote-console --example demo
```

A window titled "VM Remote Console - Local Fixture" opens signed in to a loopback vCenter with two VMs, Demo Linux in a Development group and Demo Windows, and both consoles open as tabs. Clicking the Demo Linux console and typing shows each key's scan code on the simulated guest. Closing the window stops the fixture. Add `-- --compact` for a small window or `-- --software` for the CPU renderer.

## Requirements

| Item | Requirement |
|---|---|
| Operating system | Windows 10 or 11 x64; Linux x86_64 (Wayland or X11) |
| Rust | 1.98 or newer, with the MSVC build tools on Windows |
| Linux packages | `libasound2-dev` and `pkg-config` to build |
| vSphere | vCenter with the REST API and an account that can open VM consoles |
| Guest resizing | VMware Tools in the guest and at least 32 MB of video memory |
| Local ISO and USB redirection | Windows, VMware Remote Console 12.0.2 installed, and the [32-bit helper](docs/usage.md#local-removable-devices) |

## Features

| Area | What you can do |
|---|---|
| Inventory | Connect to multiple vCenter servers, search VM names and arrange VMs into local groups. Each server has its own inventory and session. |
| Consoles | Open MKS tabs for VMs, capture keyboard and mouse input, paste text, resize the guest display, switch to fullscreen and save a PNG of the guest framebuffer. |
| Guest connections | Open SSH or RDP inside the same window from a VM profile or a saved standalone server. SSH supports passwords and private keys. |
| VM administration | Change power state and edit VM hardware and options. The hardware editor covers virtual disk capacity and placement, datastore ISO images, and host USB devices. |
| Local media | On supported Windows setups, connect an ISO or USB device from your desktop with the [32-bit helper](docs/usage.md#local-removable-devices). |
| Preferences | Choose dark, light or system theme, configure connection proxies and display scaling, and control hardware acceleration and audio. Connection quality bars show TCP and proxy timing. |

Passwords use the operating system's credential store. Certificate pins are stored for the endpoint after you review its fingerprint. The [usage guide](docs/usage.md) covers saved accounts, display shortcuts, connection quality, media and troubleshooting.

![Hardware settings in the local fixture](docs/screenshots/vm-settings-hardware.jpg)

![Native RDP desktop next to retained SSH and VM consoles](docs/screenshots/standalone-connections.jpg)

See the [full fixture gallery](docs/usage.md#screenshots) for inventory, settings, quality and guest input.

## Documentation

| Document | Contents |
|---|---|
| [docs/usage.md](docs/usage.md) | Usage, screenshots and troubleshooting |
| [spec.md](spec.md) | Requirements and acceptance criteria |
| [docs/guest-connections.md](docs/guest-connections.md) | Guest console, SSH and RDP profiles |
| [docs/protocol-mks.md](docs/protocol-mks.md) | MKS wire format |
| [docs/provider-architecture.md](docs/provider-architecture.md) | Planned concurrent vCenter and Proxmox connections |
| [patches/README.md](patches/README.md) | Patched dependencies |
| [docs/development.md](docs/development.md) | Building, checks and pull requests |

## License

[MIT](LICENSE)
