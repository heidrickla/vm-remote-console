# VM Remote Console

Work on your vSphere virtual machines from Windows or Linux without a browser: the vCenter inventory, VM consoles, VM settings and SSH and RDP sessions in one window, written in Rust.

![Two VM consoles open beside the vCenter inventory with a local Development group](docs/screenshots/console-linux.jpg)

## Install

It asks no questions on any system.

- Windows 10 or 11, x64: download [vm-remote-console-0.1.0-x64.msi](https://github.com/heidrickla/vm-remote-console/releases/download/v0.1.0/vm-remote-console-0.1.0-x64.msi) and double-click it. The file is unsigned. If Windows shows "Windows protected your PC", choose More info, then Run anyway.
- Ubuntu 24.04 or Debian 13, or newer:

  ```sh
  curl -fLO https://github.com/heidrickla/vm-remote-console/releases/download/v0.1.0/vm-remote-console_0.1.0-1_amd64.deb
  sudo apt install ./vm-remote-console_0.1.0-1_amd64.deb
  ```

- Arch Linux:

  ```sh
  curl -fLO https://github.com/heidrickla/vm-remote-console/releases/download/v0.1.0/vm-remote-console-0.1.0-1-x86_64.pkg.tar.zst
  sudo pacman -U vm-remote-console-0.1.0-1-x86_64.pkg.tar.zst
  ```

The [release](https://github.com/heidrickla/vm-remote-console/releases/latest) also has `SHA256SUMS` with each file's checksum. Installing a newer package upgrades the application. Removing it, in Windows Settings or with the package manager, leaves your settings and saved logins in place; [the usage guide](docs/usage.md#settings-and-removal) says where they are.

## Open your first console

1. Start VM Remote Console from the Start menu or the application menu.
2. Choose Connection, New connection. Enter the vCenter's name, such as `vcenter.example.com`, and your account, then Connect.
3. If the vCenter has a certificate of its own, the dialog shows its SHA-256 fingerprint. Compare it, then accept it; it is remembered for that server.
4. Double-click a powered-on VM. Its console opens in a tab. Click the picture to type into it, and press Escape to release the keyboard and mouse.
5. Right-click the VM for power actions, Virtual Machine Settings, Save screenshot, and Guest connections, which opens SSH or RDP to the guest in a tab beside the console.

No vCenter at hand? [Run the demo](docs/development.md#build-and-run) from a clone. It has two simulated VMs.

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
| Security | Passwords go to the operating system's credential store. A certificate or SSH key you accepted is remembered for that server, and a change is shown. Connections use post-quantum key exchange where the server offers it. |
| Preferences | Choose dark, light or system theme, configure connection proxies and display scaling, and control hardware acceleration and audio. Connection quality bars show TCP and proxy timing. |

The [usage guide](docs/usage.md) covers saved accounts, display shortcuts, connection quality, media and troubleshooting.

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
| [docs/development.md](docs/development.md) | Contribution guide: building from source, checks, packages, releases |
| [CHANGELOG.md](CHANGELOG.md) | Changes by version |

## License

[MIT](LICENSE)
