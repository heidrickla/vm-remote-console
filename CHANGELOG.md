# Changelog

## 0.1.0 - 2026-12-22

The first release: a desktop application for vSphere virtual machines, with packages for Windows, Debian, Ubuntu and Arch Linux.

### What it does

- Shows the inventory of one or more vCenter servers, with a name search and local groups.
- Opens VM consoles in tabs, with keyboard, mouse, pasted text, sound, guest resizing, fullscreen and screenshots.
- Opens SSH and RDP sessions in the same window, for a VM or a standalone server.
- Changes a VM's power state, hardware and options.
- Connects a local ISO image or USB device to a VM on Windows, with VMware Remote Console 12.0.2 installed.
- Keeps passwords in the operating system's credential store, and asks before it trusts a certificate or SSH key it cannot verify.
- Prefers post-quantum key exchange for vCenter, consoles, SSH and RDP.

### Packages

- Windows 10 and 11 x64: an MSI that installs for every user of the computer, with the helper for local ISO and USB devices. It is unsigned, so Windows may show "Windows protected your PC": choose More info, then Run anyway.
- Ubuntu 24.04, Debian 13 and newer: a `.deb`. Arch Linux: a `.pkg.tar.zst`. Both bring the libraries they need and an application menu entry.
- `SHA256SUMS` lists each file's checksum.

If you ran a build from source before, the packages use the same settings and saved logins.
