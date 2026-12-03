# VM Remote Console requirements

Each requirement has an ID (RC-nn) and acceptance criteria below. [docs/provider-architecture.md](docs/provider-architecture.md) holds the planned Proxmox provider.

| ID | Requirement |
|---|---|
| RC-02 | Save successful credentials and prompt again after login failure |
| RC-03 | Select previously successful users and autofill their credentials |
| RC-04 | vCenter-style VM icon and name rows with power state |
| RC-05 | Move VM actions to right-click context menus |
| RC-06 | Fix console ticket and WebSocket connection errors |
| RC-07 | Collapse and expand the resizable inventory pane |
| RC-08 | Keep partial framebuffer updates opaque and isolate reconnect buffers |
| RC-09 | Configure remote-VM connection proxies |
| RC-10 | Choose resize VM/window, stretch, or aspect-preserving fit |
| RC-11 | Enable or disable graphics hardware acceleration |
| RC-12 | Show only the guest display in fullscreen |
| RC-13 | Reveal a top-center exit X on hover |
| RC-14 | Leave fullscreen with F11, Ctrl+Alt+Enter, or Escape |
| RC-15 | Edit native VM hardware and options |
| RC-16 | Connect datastore ISOs and ESXi removable devices |
| RC-17 | Redirect local ISO images entirely within this application |
| RC-18 | Redirect local USB devices entirely within this application |
| RC-19 | Create named groups and drag VMs into them |
| RC-20 | Remember group membership and expanded/collapsed state |
| RC-24 | Plan accommodation of future Proxmox VMs |
| RC-25 | Plan simultaneous vCenter and Proxmox connections |
| RC-26 | Plan fluid switching between vCenter and Proxmox consoles |
| RC-27 | Put each close X inside its tab's blue or gray bubble and remove the close popup |
| RC-28 | Reopen a closed console without an API 403 failure |
| RC-29 | Align group names left, with member names indented beneath them |
| RC-30 | Keep idle consoles connected and report useful disconnect diagnostics |
| RC-31 | Restore reliable mouse input and cursor motion after reconnect |
| RC-32 | Launch the Windows application without a visible command window |
| RC-33 | Use the full console area when resizing the guest |
| RC-34 | Expand hard disks and expose applicable vCenter disk settings |
| RC-35 | Label occupied controller slots with their device names |
| RC-36 | Give Hardware and Options details more space than the device list |
| RC-37 | Resize the settings window vertically and horizontally |
| RC-38 | Save per-VM console credentials and SSH/RDP connection profiles |
| RC-39 | Search inventory names on every keystroke |
| RC-40 | Follow the operating system theme |
| RC-41 | Show cellular-style connection quality bars |
| RC-42 | Connect to standalone servers with native SSH and RDP |
| RC-43 | Keep the app maximized after clicking Maximize |
| RC-44 | Use the connected hypervisor account when VM console password is blank |
| RC-45 | Refresh VM power state after guest shutdown and allow powering on again |
| RC-46 | Show one Open/Close console action and direct Open/Close actions for configured RDP/SSH profiles; put Guest connections before Virtual Machine Settings |
| RC-47 | Discover local USB devices automatically when the removable devices window opens |
| RC-48 | Connect a selected local ISO immediately after clicking Open in the file picker |

## Acceptance criteria

### Inventory search, theme and standalone servers

- Put a search field immediately below Inventory and above the first management connection, with a magnifying glass on its right.
- Filter visible VM/client names and standalone server profile names on every keystroke, ignoring case and requiring every whitespace-separated search term to occur anywhere in the name.
- Match both LABWEBADM01 and LABWEBSVR01 for WEB, LABWEB, or 01; match only LABWEBSVR01 for SVR or WEB SVR.
- Hide nonmatching entries and empty parent connections/groups; reveal matching descendants while filtering without changing saved expansion or membership.
- Clear the filter to restore the ordinary inventory and its expansion state; keep existing sessions connected while filtering.
- Offer System default, Dark and Light appearance choices; persist the selection and preserve older dark/light settings.
- Follow operating system theme changes while System default is selected, without restarting the app.
- Show four ascending cellular-style bars in the bottom status bar for the active connection, including native SSH and RDP.
- Use bounded TCP path probes through the configured proxy to measure response time, variation and failures; identify these measurements in the tooltip, without treating idle frame rate as quality or requesting another guest login.
- Use four green bars for excellent, three green for good, two orange for fair and one red for poor quality; paint unused bars gray and show a gray measuring/disconnected state before data is available.
- Rate excellent at mean probe time up to 80 ms, variation up to 30 ms and no failed probes; good up to 150/60 ms and 5% failures; fair up to 300/100 ms and 10% failures; otherwise poor. A failed latest probe immediately rates poor.
- Probe only the active connected tab, at most once per 10 seconds with a 3-second timeout and a bounded 20-sample window; release pending work on reconnect, close and app exit.
- Create, edit, save, reopen and delete standalone SSH/RDP server profiles without a vCenter connection or VM inventory entry.
- Show saved standalone servers in their own inventory section and open them in the existing tab strip beside VM consoles and other guest sessions.
- Keep standalone profile identity, OS secrets and server trust distinct from VM-bound profiles; preserve existing saved VM credentials.
- Apply the existing proxy, server identity, cancellation, fullscreen and input rules to standalone tabs; expose only actions appropriate to their transport.

### Connections and saved accounts

- Store successful passwords in the operating system credential store; omit them from configuration files and logs.
- Remember multiple successful accounts per vCenter and offer them in the connection dialog.
- Automatically reconnect with the last successful account and prompt after authentication refusal.
- Keep asynchronous responses scoped to the original host and login generation.
- Negotiate the binary WebSocket subprotocol required by ESXi WebMKS.

### Guest connection profiles

- Save named guest-console, SSH and RDP profiles scoped to the provider connection and VM.
- Use the owning hypervisor's connected account for blank VM console passwords; keep explicit console credentials and SSH/RDP credentials independent.
- Keep passwords in the OS credential store, with separate identities for each profile and protocol.
- Provide create, edit, select and delete actions, including credential cleanup and rollback on persistence failure.
- Enter a saved console username or password only through an explicit action targeting that console.
- Open native SSH terminal and RDP desktop sessions in the application's existing tab strip.
- Retain sessions while switching tabs and distinguish equal VM names and different protocols.
- Verify SSH host keys and RDP TLS identities before sending credentials.
- Release held input when switching, opening a dialog, losing focus or closing a tab.
- Keep VM management and local-device actions scoped to the appropriate transport.

### Inventory and local groups

- Show a VM icon with powered-on, powered-off, or suspended state beside its name.
- Preserve row and tab context actions while keeping the main console uncluttered.
- Resize, collapse, and restore the left pane.
- Create, rename, and delete local named groups beneath each vCenter.
- Drag a VM into a group or return it to the ungrouped section without opening its console.
- Scope membership by vCenter and VM ID; reject cross-vCenter drops.
- Persist group names, membership, and expanded/collapsed state.

### Display and fullscreen

- Initialize and resize the guest canvas to opaque black; force decoded guest pixels opaque.
- Give each console connection its own framebuffer lifetime.
- Offer aspect-preserving fit, stretch, and guest/window resize preferences.
- Debounce guest resolution requests and honor the server's advertised capability.
- Preserve maximized and fullscreen geometry through delayed or constrained guest resolution replies; keep floating window and guest resizing available.
- Offer hardware acceleration and a software adapter selection on restart.
- Hide menus, inventory, tabs, status, and dialogs while fullscreen displays the guest.
- Reveal a circular exit X near the top center when the pointer reaches the top edge; hide it after leaving.
- Prevent exit-control clicks and fullscreen shortcuts from reaching the guest.

### Console tabs

- Put the VM name and its close X inside one tab background: blue for the selected tab and gray for other tabs.
- Close the corresponding console immediately when its X is clicked, with no close confirmation or hover popup.
- Keep tab selection, right-click actions, and selection preservation when an earlier tab closes.
- Give every console ticket request its own ID; ignore responses from a closed tab after the same VM is reopened.
- Distinguish typed permission refusal from authentication/session expiry and renew at most once across REST and VI APIs.

### Preferences and VM settings

- Route new vCenter and console connections through HTTP CONNECT or SOCKS5 proxies while retaining endpoint TLS checks.
- Keep proxy passwords in the credential store, tied to the selected proxy identity.
- Treat preferences as a draft until Save; include credential deletion in the save transaction and restore prior credentials on persistence failure.
- Keep guest keyboard and pointer input released while host dialogs or menus own input.
- Provide Hardware and Options pages for memory, processors, guest identity, VMware Tools, optical drives, network adapters, USB controllers/devices, and video options.
- Preserve untouched device fields; permit supported disk expansion while rejecting shrinking, backing replacement and disk deletion.
- Show disk capacity, maximum size, compatible storage policies, provisioning type, backing path, sharing, disk mode and available device nodes.
- Label occupied slots with their devices and prevent selecting them.
- Use a narrow resizable navigation pane in Hardware and Options, with details that use the window's available size.
- Validate configuration versions and wait for vCenter task completion before reporting success.
- Keep rendering side-effect free and ignore responses from a previously closed settings dialog.

### Removable devices

- Discover ESXi configuration targets and browse datastore ISO images through vSphere tasks.
- Build CD/DVD and host USB configuration from the selected device and controller topology.
- Expose local and ESXi removable-device actions in a dedicated right-click submenu.
- Connect and disconnect local ISO images through the native in-app helper.
- Enumerate, connect, and release local USB devices through the native in-app helper.
- Preserve native-device cleanup on disconnect and application exit.

Local-device redirection stays within this application and its helper; it does not launch the external VMware Remote Console UI. The installed VMware device libraries supply the native device backend.

## Proxmox provider (planned)

- Define provider, connection, console, and capability boundaries in [provider architecture](docs/provider-architecture.md).
- Operate vCenter and Proxmox sessions concurrently in one application.
- Share console tabs with fluid switching between providers, preserving each session and framebuffer.
- Provider-scoped connection identity, with existing saved vCenter accounts, groups, and recent connections migrated.
- A Proxmox API adapter for QEMU VM inventory, authentication, console session acquisition, and supported VM actions.
- A Proxmox console transport with its own negotiation and authentication.
- Context actions gated on each provider's advertised capabilities.
- Local removable-device routing specific to each console protocol.
