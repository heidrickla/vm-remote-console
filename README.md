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
| Local ISO and USB redirection | Windows, VMware Remote Console 12.0.2 installed, and the 32-bit helper (below) |

## Features

| Feature | Use |
|---|---|
| Multiple connections | Each vCenter keeps its own session, inventory and console tabs |
| Saved logins | Successful accounts appear under Saved users; selecting one fills its password; saved connections sign in on startup |
| Inventory | VM icons show powered-on, powered-off or suspended state and refresh automatically; drag the right edge to resize; the chevron collapses and restores the pane |
| Local groups | Right-click a vCenter to create a named group; drag VMs onto a group or the Ungrouped divider; group names, membership and expansion state persist |
| Keyboard and mouse | Click a console to capture input; Escape releases it; paste sends text to the guest |
| Power | Right-click a VM for start/resume, suspend, guest shutdown/restart and separate hard power actions |
| Display | Preferences offers fit, stretch, or VM/window resizing; guest resolution changes use the console's advertised capability and preserve maximized or fullscreen windows |
| Fullscreen | Show the guest display only; move the pointer to the top center for the exit X; F11, Ctrl+Alt+Enter and Escape leave fullscreen |
| Console tabs | The VM name and close X share one blue or gray tab; the X closes that console immediately |
| Guest accounts | Right-click a VM to open or close its console and configured SSH/RDP sessions directly; Guest connections saves named accounts with passwords in the OS credential store; a blank VM console password uses the connected hypervisor account |
| SSH and RDP | Open native terminal and desktop tabs from a saved guest profile; Connection, Saved guest connections reopens them |
| Standalone servers | Connection, New standalone SSH/RDP connection creates a saved server without vCenter; reopen it from Standalone servers or the saved-connections menu |
| Inventory search | Type below Inventory to filter client names immediately; each space-separated term must occur in the name, ignoring case |
| Appearance | View, Theme or Preferences offers System default, Dark and Light; System default follows operating system changes |
| Connection quality | Hover over the cellular bars at the bottom right for TCP/proxy response time, variation and failed checks |
| Screenshot | Right-click a VM or console tab, or use Save screenshot in the Console menu, to export its framebuffer as PNG |
| Preferences | Preferences in the View menu contains connection proxy, display mode, hardware acceleration, theme, channel swapping and audio |
| Connection proxy | HTTP CONNECT and SOCKS5 apply to new vCenter and display/input connections; proxy passwords use the operating system credential store |
| VM settings | Right-click a VM for Hardware and Options pages; Apply waits for the vCenter configuration task |
| Hard disks | Expand capacity in GB or TB, select a compatible storage policy, and edit disk mode, sharing or device node; occupied slots show their device and stay disabled |
| ESXi media | Select datastore ISO images, ESXi CD/DVD drives and host USB devices through VM settings |
| Local removable devices | Connect a local ISO or USB device to a VM from its Removable Devices menu (Windows) |

## Behavior

TLS uses system certificate roots. If verification fails, the dialog shows the endpoint and its SHA-256 fingerprint for explicit acceptance. Accepted certificates are pinned per endpoint. Passwords use the operating system credential store; preferences and certificate pins use the user's configuration directory.

Saved vCenter logins use the most recently successful account for each host. Expired sessions renew once automatically; a refused login opens the connection dialog with its host and username selected. Choose Forget this saved login to remove an account. Disabling Remember vCenter logins stops automatic sign-in and removes its saved passwords. Guest profiles have their own Remember in credential store control.

Guest profiles belong to one VM or standalone server. SSH verifies the server key before login; RDP verifies its TLS certificate before CredSSP. Password and private-key authentication are available for SSH. Console accounts have separate Type username and Type password actions for the active VM console. Standalone SSH/RDP profiles have their own credential identities and stay connected alongside VM consoles. See [guest connections](docs/guest-connections.md).

Searching `WEB`, `LABWEB` or `01` matches both `LABWEBADM01` and `LABWEBSVR01`. Searching `SVR` or `WEB SVR` matches only the second. Filtering reveals matching descendants and preserves saved group expansion when cleared.

Quality bars measure TCP connect time, including a configured proxy handshake, for the selected connected tab. Checks run every ten seconds with a three-second timeout and twenty-result history. Mean time, variation between successful checks and failure rate determine the lowest applicable rating. A failed latest check immediately rates poor; disconnected, stale and measuring states show gray bars. Idle frame rate does not lower the rating. These checks describe service-path responsiveness, not display throughput or application-level round-trip time.

| Quality | Bars | Mean check time | Variation | Failed checks |
|---|---|---|---|---|
| Excellent | 4 green | Up to 80 ms | Up to 30 ms | None |
| Good | 3 green | Up to 150 ms | Up to 60 ms | Up to 5% |
| Fair | 2 orange | Up to 300 ms | Up to 100 ms | Up to 10% |
| Poor | 1 red | Above a fair threshold, or latest check failed | | |

Hardware acceleration changes take effect on the next launch. Software mode selects a CPU graphics adapter. The current adapter appears in Preferences.

Guest resizing needs VMware Tools and sufficient VM video memory. Configure at least 32 MB for ESXi guests. Hardware settings exposes video memory while the VM is powered off.

Disk expansion retains the backing file and provisioning type. Consolidate snapshots before expansion. Power off the VM before changing disk mode, sharing or device node. Extend the partition inside the guest after increasing virtual capacity.

## Local removable devices

The Removable Devices context menu opens local ISO and USB controls and discovers local USB devices automatically. Choose the VM's CD/DVD drive and select an ISO; clicking Open in the file picker connects it immediately. For USB, select a listed device and click Connect local USB. Active redirections have their own status and Disconnect action. Failed connections keep their diagnostic visible for retry. Closing the device dialog keeps active redirections open; closing their console or exiting the application releases them.

For an ESXi USB device, open Virtual Machine Settings, add a USB controller if needed, then choose the host device by its description and physical path. Apply adds the attachment; the device page displays its runtime connection state. Remove device releases that VM's attachment.

If a VM task needs an answer, the application displays the VM's question and choices. Device preparation and restoration stay visible until the server task finishes. A failed restoration keeps its diagnostic and offers Retry cleanup.

The native device backend uses the installed VMware Remote Console 12.0.2 device libraries through a separate 32-bit helper. The application keeps the console and device controls in its own interface. VMware's USB arbitration service supplies local USB discovery and ownership. The desktop must resolve and reach the ESXi hostname supplied by vCenter's device ticket.

Install the helper beside the application:

```powershell
rustup target add i686-pc-windows-msvc
cargo install --locked --git https://github.com/heidrickla/vm-remote-console native-device --target i686-pc-windows-msvc
```

In a clone, `cargo build -p native-device --target i686-pc-windows-msvc` builds it; development builds find the 32-bit helper under the matching target profile. Device tickets travel through private process pipes and stay out of command arguments, configuration files and logs.

## Components

| Crate | Responsibility |
|---|---|
| `mks` | Buffered WebSocket transport, RFB/MKS framing, framebuffer decoding, input commands and TLS policy |
| `vcenter` | REST and VI sessions, inventory, console/device tickets, VM configuration and task completion |
| `native-device` | Private device IPC and the 32-bit native ISO/USB helper |
| `vm-remote-console` | Host-scoped network actors, console tabs, retained textures, input and PCM playback |

Each console owns its framebuffer, input state and connection lifetime. Raw pixels are normalized to RGBA. CopyRect moves overlapping rows in place. Decoder revisions control texture uploads independently of audio and status events. Bounded event queues limit background traffic, and the UI drains a fixed event budget per frame. Audio is converted to the output rate and channel count with a bounded playback queue.

The MKS client negotiates VMware update capabilities, acknowledges each update with its received ID and decode time, and retains pull mode for servers without acknowledgement support. Mouse events keep their original order and positions, including quick clicks and drags outside the canvas. Guest cursor shapes, visibility and position have separate state and a local texture, so cursor movement does not depend on desktop updates. Losing focus or closing a connection releases held input; a reopened console starts with fresh input state. Remote WebSocket closure diagnostics include the close code.

## Screenshots

Every capture comes from the local fixtures: a loopback vCenter with simulated guest displays, a loopback SSH server and the RDP fixture in `tools/rdp-fixture`.

| | |
|---|---|
| ![Windows console selected while the Linux console stays open](docs/screenshots/console-windows.jpg) | ![VM context menu with console, guest connection, settings, device and power actions](docs/screenshots/vm-actions-current.png) |
| ![Hardware settings loaded from the fixture's VM configuration](docs/screenshots/vm-settings-hardware.jpg) | ![Disk capacity, storage policy, mode and device node](docs/screenshots/disk-settings.jpg) |
| ![VM name and guest operating system on the Options page](docs/screenshots/vm-settings-options.jpg) | ![Inventory filtered by name](docs/screenshots/inventory-search.jpg) |
| ![Inventory collapsed to a narrow rail with its expand chevron](docs/screenshots/inventory-collapsed.jpg) | ![System default, Dark and Light theme choices](docs/screenshots/system-theme.jpg) |
| ![Connection quality measurements and rating](docs/screenshots/connection-quality.jpg) | ![Preferences with connection proxy, display behavior and graphics adapter controls](docs/screenshots/preferences.jpg) |
| ![Guest fixture displaying a received keyboard scan code](docs/screenshots/console-input.jpg) | ![Guest-only fullscreen with the exit control revealed at the top center](docs/screenshots/fullscreen.jpg) |
| ![Native SSH terminal on a standalone server beside the VM consoles](docs/screenshots/native-ssh.jpg) | ![Native RDP desktop with the SSH session retained in another tab](docs/screenshots/standalone-connections.jpg) |

[Open the exported guest PNG](docs/screenshots/guest-export.png).

The images are rendered headless, with no window or display, by one command:

```sh
cargo build --manifest-path tools/rdp-fixture/Cargo.toml
cargo run --locked -p vm-remote-console --example screenshots -- docs/screenshots tools/rdp-fixture/target/debug/vmrc-rdp-fixture
```

## Troubleshooting

| Symptom | Fix |
|---|---|
| Linux build stops at `alsa-sys` with "The system library `alsa` required by crate `alsa-sys` was not found" | Install `libasound2-dev` and `pkg-config`, then rerun the build |
| Connecting shows "Certificate not verified" with a SHA-256 fingerprint | Compare the fingerprint with the vCenter certificate, then accept it; the pin is saved for that endpoint |
| The guest display does not follow window resizing | Install VMware Tools in the guest and give the VM at least 32 MB of video memory while it is powered off |
| Removable Devices reports that the 32-bit helper is not installed | Install the `native-device` helper for `i686-pc-windows-msvc` as shown above |

## Checks

`gates.toml` lists the checks a change passes; GitHub Actions runs them on Linux and Windows.

```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo nextest run --workspace --locked
cargo deny check
cargo run --locked -p deny-patched -- --config deny.toml
cargo run -p vm-remote-console --example graphics
cargo test --workspace --test copy_rect_perf -- --ignored --nocapture
```

`cargo deny` matches advisories and yanks against crates.io releases. `tools/deny-patched` checks those release identities for inherited vulnerabilities and yanks, including path and Git patches. It also checks maintenance with full dependency coverage, using the actual local source for the three D-Bus snapshots only after verifying their contents against the reviewed in-house revision.

The tests use synthetic framebuffer and audio samples and local HTTP/WebSocket servers. The ignored CopyRect workload reports elapsed time without a timing assertion.

## Documentation

| Document | Contents |
|---|---|
| [spec.md](spec.md) | Requirements and acceptance criteria |
| [docs/guest-connections.md](docs/guest-connections.md) | Guest console, SSH and RDP profiles |
| [docs/protocol-mks.md](docs/protocol-mks.md) | MKS wire format |
| [docs/provider-architecture.md](docs/provider-architecture.md) | Planned concurrent vCenter and Proxmox connections |
| [patches/README.md](patches/README.md) | Patched dependencies |
| [docs/development.md](docs/development.md) | Building, checks and pull requests |

## License

[MIT](LICENSE)
