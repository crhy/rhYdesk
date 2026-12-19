![rhYdesk: Your computers. Your connection.](branding/rhydesk-banner.png)

Website: [https://rhydesk.com](https://rhydesk.com)

# rhYdesk

Remote desktop between your own computers, with no servers. Open rhYdesk, pick the computer you want, click Connect.
A phone carries an invitation from one computer to another; after that the two computers work without it.

- **Direct by default:** works on your LAN and across networks when there is a usable route. No sign-up, no relay, no cloud.
- **Pair with a QR code or 12 words:** each invitation is single-use, expires in five minutes, and the host always approves.
- **Optional managed mesh:** run Headscale on a PC you own when you want one.

Status: implemented and gated — the libraries and CLI are tested in this tree, the
packaged apps are proven on Spaced Linux and the Android emulator, and nothing is
tagged for download yet. The Windows host is unsupported in 0.1.0. Read [the design](docs/DESIGN.md),
[the architecture plan](docs/ARCHITECTURE.md) and [what 0.1.0 ships](docs/RELEASE.md).

![Computer list (design mockup)](docs/design/computers-list.png)

Licence: AGPL-3.0. rhYdesk reuses code from [RustDesk](https://github.com/rustdesk/rustdesk) (AGPL-3.0) and runs
[Headscale](https://github.com/juanfont/headscale) (BSD-3-Clause).
