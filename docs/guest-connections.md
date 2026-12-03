# Guest connections

Each VM can have named console, SSH and RDP profiles scoped to its management connection and opaque VM ID. Standalone SSH/RDP profiles have their own scope and credential namespace. SSH/RDP endpoints are explicit server addresses, independent of vCenter authentication and future provider adapters.

| Transport | Display | Authentication | Input |
|---|---|---|---|
| VM console | Existing provider console tab | Saved guest account entered on request | Type username or password into the focused guest field |
| SSH | Native terminal tab | Password or private key | Terminal keys, paste, resize and scrollback |
| RDP | Native desktop tab | Username, optional domain and password | Desktop keyboard, pointer and resize |

The Guest connections editor is available from the VM context menu. Save persists the profile; Connect opens or selects its tab. VM, SSH and RDP tabs remain connected while another tab is selected. Closing one tab releases only that session. VM hardware, power and removable-device actions continue to use the VM's management connection; local device redirection belongs to its provider console.

For VM console profiles, leave the password blank to use the username and password of the account currently connected to that VM's hypervisor. Type username and Type password send that account's selected value into the focused guest field. An entered console password uses the profile's own account. The fallback stays in session memory and follows hypervisor account changes and disconnects. SSH and RDP profiles use their own credentials.

Connection → Saved guest connections reopens profiles even when their management connection is offline. HTTP CONNECT and SOCKS5 preferences apply to new native guest sessions, with destination identity checks inside the tunnel. RDP resizing waits for the server's Display Control capabilities. Printable RDP input uses Unicode and shortcuts retain their scan-code release route. SSH uses an xterm-256color terminal with scrollback and bracketed paste.

Connection → New standalone SSH/RDP connection opens the server profile editor. Enter a name, server host, port and account, then Save or Connect in tab. Saved standalone profiles appear under Standalone servers, with Open and Edit actions. They share the tab strip and fullscreen behavior with VM connections; their menus contain native transport actions. Deleting a profile removes its stored secret and closes only its tabs.

The inventory search matches every whitespace-separated term anywhere in a client name, ignoring case. It filters VM names and standalone profile names while retaining open sessions. Clearing the field restores the ordinary groups and expansion state.

The quality icon probes only the selected connected tab's TCP service path, using the same configured proxy. It reports mean connect/proxy-handshake time, variation between successful checks and failure history. Checks run every ten seconds with a three-second timeout and twenty-sample window; switching away or closing cancels pending work. Server logs can record these connections before authentication. The icon measures path responsiveness rather than video activity, application-level RTT or throughput.

Passwords and private-key passphrases use the operating system credential store. Configuration contains profile names, target addresses, usernames and verified server identities. Credential identity includes the management connection, VM, profile, protocol and authentication destination. Changing a destination cannot reuse its old secret or trust decision silently. Saving and deleting profiles includes credential rollback if configuration persistence fails.

SSH verifies the server key before authentication. RDP uses system certificate validation or the exact certificate fingerprint accepted for that profile. Unknown identities are displayed for review; a changed identity is never accepted silently. No login text is sent to a VM console automatically because the application cannot infer which guest field currently owns focus.
