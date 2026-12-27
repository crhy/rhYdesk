![rhYdesk: Your computers. Your connection.](branding/rhydesk-banner.png)

Website: [https://rhydesk.com](https://rhydesk.com)

# rhYdesk

Use your Android phone to introduce two computers. Once the invitation arrives, you can put the phone away. The host approves access and the controller connects directly.

[Download test2 for Spaced Linux, Windows and Android](https://github.com/crhy/rhYdesk/releases/tag/test2). Use the same test build on all three devices. The Android test app installs alongside the earlier wallet and starts with a new identity.

[Install and troubleshoot test2](docs/TEST2.md) · [Verified builds, checksums and open tests](docs/TEST2-VALIDATION.md)

[Performance plan and TailRemote benchmark protocol](docs/PERFORMANCE.md)

**Nothing to set up on one network.** Install rhYdesk on both computers, scan the code, and the controller drives the host: no account, no middleman, no password, no extra permission. Across networks the two computers need a route and today you supply it - a reachable address, or your own Headscale mesh as an optional extra for people who already run one ([docs/REMOTE.md](docs/REMOTE.md)). rhYdesk does not open a router port by itself yet ([#41](https://github.com/crhy/rhYdesk/issues/41)). The refreshed installers use the original filenames. Download fresh copies. The default Headscale policy can block first pairing even when enrollment succeeds ([#29](https://github.com/crhy/rhYdesk/issues/29)).

## Connect two computers

1. On the **controller**, open **Wallet → Link this computer**. Scan its QR with Android, compare the verification phrase on both screens and approve the link.
2. On the **host**, turn on **Incoming**, choose **Show QR code** and keep the Quick Share window open.
3. On the phone, tap **Send a desktop to** the controller and scan the host's QR. The phone sends a single-use invitation. It cannot grant control.
4. Choose **Review invitation** on the controller. Compare the phrase on both computers. If it matches, approve pairing on the host.
5. On the controller, select the host in **Computers** and click **Connect**. The host can deny, allow viewing or allow control.

Start on the same LAN: that needs nothing else. Across networks both computers need a route to each other - a reachable address, or an owner-operated Headscale mesh, an optional extra for people who already run one ([docs/REMOTE.md](docs/REMOTE.md)). The phone needs to reach the controller during delivery. Enroll the phone separately using the mesh owner's **Let a phone join my mesh** option. Leave that option off when forwarding a host invitation. Mesh traffic may use the owner's DERP relay if direct connectivity fails.

This is a test release. See [the design](docs/DESIGN.md), [architecture](docs/ARCHITECTURE.md) and [Windows testing notes](docs/WINDOWS.md).

![Computer list (design mockup)](docs/design/computers-list.png)

Licence: the rhY License 1.0 ([LICENSE](LICENSE)), a modified GPL 3. rhYdesk reuses code from
[RustDesk](https://github.com/rustdesk/rustdesk) (AGPL-3.0), which keeps its own terms and headers; point 7 of the
rhY License also offers our code under the GNU GPL version 3 or later, which may be combined with AGPL files; the
AGPL goes on applying to those files. rhYdesk also runs [Headscale](https://github.com/juanfont/headscale) (BSD-3-Clause)
as a separate pinned program. The borrowed files are listed in [docs/LICENSING.md](docs/LICENSING.md).
