# Provider architecture

## Ownership

One application window hosts multiple independent connections. Each connection owns its provider session, inventory, authentication generation, in-flight operations, and reconnect policy. A vCenter connection and a Proxmox connection remain open concurrently. Selecting a tab never changes a global provider mode or signs another connection out.

The existing application keeps network actors and inventories per host and console state per tab. Preserve these ownership boundaries when adding providers. Keep `vcenter` responsible for VMware API details and `mks` responsible for VMware console negotiation. Add the Proxmox API and console adapters separately.

| Boundary | Shared responsibility | Provider-specific responsibility |
|---|---|---|
| Connection | Stable identity, display name, generation, credential-store reference, TLS/proxy policy | Endpoint validation, authentication, renewal, logout |
| Inventory | VM identity, name, normalized power state, connection/node labels | Discovery, pagination, provider object mapping, migration events |
| VM actions | Capability-based menu, pending state, result/error presentation | Power API, configuration schema, task completion |
| Console session | Lifecycle, framebuffer, viewport, tab selection, input ownership, audio routing | Ticket/authentication, protocol negotiation, encoding, input translation |
| Removable devices | Selection, connection state, explicit disconnect, cleanup | VMware remote-device backend or a Proxmox-supported transport |
| Persistence | Accounts, local groups, expansion state, recent VM selection | Provider identity and credential format |

## Identity and persistence

Use a stable connection ID plus provider kind; endpoint text alone is not a universal identity. A VM identity is `(connection ID, provider VM ID)`. Node location is routing metadata so a Proxmox VM can move between nodes without losing its group or tab identity. Provider object IDs remain opaque strings; equal VMware and Proxmox VM IDs do not identify the same guest.

Migrate existing saved hosts into vSphere connections while preserving accounts, certificate pins, group membership, expansion state, and recent connections. Do not expose stored passwords during migration. Credential lookup includes the connection/provider authentication identity so one provider's credentials cannot be sent to another.

## Concurrent sessions and switching

Keep all connection actors and open console sessions alive while switching tabs. A tab selection changes the visible framebuffer and input/audio destination, not the connection lifetime. Inactive consoles continue receiving bounded updates and retain their latest framebuffer. Disconnect and retry affect only the selected connection or console.

Release held keys and mouse buttons from the outgoing guest before focusing another. Route new input to the selected guest only. Play audio from the selected tab according to the existing audio preference. Preserve fullscreen and display preferences when switching between providers; apply guest resizing only when the selected transport advertises it.

The inventory shows each connection as an expandable root with its provider label and local groups. Mixed-provider console tabs use the same navigation and distinguish duplicate VM names through the connection label. No repeated login or console handshake occurs merely because the user switches between a vCenter VM and a Proxmox VM.

## Capabilities and protocols

Represent capabilities per connection and VM rather than assuming VMware feature parity. Shared actions include opening a console, reporting power state, and supported power operations. Hardware settings, guest shutdown, snapshots, media, USB, audio, and resolution control are offered only when the selected adapter supplies them. Provider-specific hardware schemas stay inside their adapter.

Proxmox has API-driven management and separate console paths. Its API authentication and console acquisition must be validated independently; an API credential is not assumed to authorize every console transport. Its VNC/RFB negotiation is not VMware's MKS handshake. SPICE is a separate transport choice for capabilities that require it. Host USB attachment and client USB redirection stay distinct, as described in the [Proxmox QEMU documentation](https://github.com/proxmox/pve-docs/blob/master/qm.adoc) and [API authentication documentation](https://github.com/proxmox/pve-docs/blob/master/pveum.adoc).

## Delivery checks

| Scenario | Required result |
|---|---|
| vCenter and Proxmox connected together | Both inventories and consoles remain live |
| Equal VM IDs or names across providers | Groups, actions, tabs, credentials, and results stay isolated |
| Rapid tab switching | Existing sessions remain open; latest frame appears; input follows selection |
| Held key or mouse button during switch | Outgoing guest receives release; incoming guest receives no stale input |
| One provider's login expires | Only that connection renews or prompts |
| One console disconnects | Other consoles remain connected and usable |
| Proxmox VM moves nodes | Routing refreshes while stable VM identity and grouping remain |
| App restart | Provider connections, accounts, groups, expansion state, and recent selections restore |
| Feature differs between providers | UI uses the selected VM's capability set |

Implement against loopback provider fixtures first, then verify authentication, console switching, lifecycle, and supported actions against the supplied Proxmox environment. Track delivery in [spec.md](../spec.md).
