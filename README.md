# rhYdesk

Remote desktop between your own computers, with no servers. Open rhYdesk, pick the computer you want, click Connect.
A phone carries an invitation from one computer to another; after that the two computers work without it.

- **Direct by default:** works on your LAN and across networks when there is a usable route. No sign-up, no relay, no cloud.
- **Pair with a QR code or 12 words:** each invitation is single-use, expires in five minutes, and the host always approves.
- **Optional managed mesh:** run Headscale on a PC you own when you want one.

Status: early design and core libraries. Read [the design](docs/DESIGN.md) and [the architecture plan](docs/ARCHITECTURE.md).

![Computer list](docs/design/computers-list.png)

Licence: AGPL-3.0. rhYdesk reuses code from [RustDesk](https://github.com/rustdesk/rustdesk) (AGPL-3.0) and runs
[Headscale](https://github.com/juanfont/headscale) (BSD-3-Clause).
