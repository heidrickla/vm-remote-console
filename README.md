# VM Remote Console

Native Rust desktop console for vSphere: vCenter inventory and VM settings, MKS display and input over WebSocket, and native SSH and RDP tabs, in one egui window.

![Two VM consoles open beside the vCenter inventory with a local Development group](docs/screenshots/console-linux.jpg)

## Quick start

1. Download the package for your system from the [latest release](https://github.com/heidrickla/vm-remote-console/releases/latest) and install it. It asks no questions.

   | System | File | Install |
   |---|---|---|
   | Windows 10 or 11, x64 | `.msi` | Double-click it. If Windows shows "Windows protected your PC", the file is unsigned: choose More info, Run anyway |
   | Ubuntu 24.04, Debian 13 or newer | `.deb` | `sudo apt install ./vm-remote-console_*.deb` |
   | Arch Linux | `.pkg.tar.zst` | `sudo pacman -U vm-remote-console-*.pkg.tar.zst` |

2. Start VM Remote Console from the application menu.
3. Open Connection, New connection, enter the vCenter hostname and account, and double-click a powered-on VM.

The release's `SHA256SUMS` lists each file's checksum. Installing a newer package upgrades the application. Removing it, in Windows Settings or with the package manager, leaves your settings and saved logins in place; [the usage guide](docs/usage.md#settings-and-removal) says where they are.

To try it without a vSphere account, [run the local fixture](docs/development.md#build-and-run) from a clone.

## Requirements

| Item | Requirement |
|---|---|
| Operating system | Windows 10 or 11 x64; Linux x86_64 (Wayland or X11) with glibc 2.39 or newer |
| vSphere | vCenter with the REST API and an account that can open VM consoles |
| Guest resizing | VMware Tools in the guest and at least 32 MB of video memory |
| Local ISO and USB redirection | Windows with [VMware Remote Console 12.0.2](docs/usage.md#local-removable-devices) installed |

## Features

| Area | What you can do |
|---|---|
| Inventory | Connect to multiple vCenter servers, search VM names and arrange VMs into local groups. Each server has its own inventory and session. |
| Consoles | Open MKS tabs for VMs, capture keyboard and mouse input, paste text, resize the guest display, switch to fullscreen and save a PNG of the guest framebuffer. |
| Guest connections | Open SSH or RDP inside the same window from a VM profile or a saved standalone server. SSH supports passwords and private keys. |
| VM administration | Change power state and edit VM hardware and options. The hardware editor covers virtual disk capacity and placement, datastore ISO images, and host USB devices. |
| Local media | On supported Windows setups, [connect an ISO or USB device](docs/usage.md#local-removable-devices) from your desktop. |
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
| [docs/development.md](docs/development.md) | Building from source, checks, packages and pull requests |

## License

[MIT](LICENSE)
