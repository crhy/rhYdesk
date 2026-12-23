# rhYdesk test2 · installation and testing guide

Updated 22 December 2026 · [GitHub downloads](https://github.com/crhy/rhYdesk/releases/tag/test2) · [Builds and test evidence](TEST2-VALIDATION.md)

**Start on the same trusted local network.** This prerelease lets an Android phone carry an invitation between two computers. After delivery the phone can go offline. The computers need a route to each other throughout the session. Each host decides who can connect and what they can do.

The Linux package and a simulated phone handoff were tested in isolation. Physical Android scanning, interactive Windows control and remote first pairing remain open tests. In particular, the default Headscale policy can block pairing even after enrollment.

## Choose the three roles

| Device | What to do | What it needs to reach |
| --- | --- | --- |
| Controller | Sit here to use the other computer. Open Wallet. | The host during pairing and the desktop session |
| Host | This screen will be shared. Enable Incoming here. | A signed-in desktop where someone can approve the request |
| Android phone | Scan the controller first and the host second. | The controller during linking and delivery |
| Mesh owner (optional) | One PC runs the pinned Headscale so machines off the LAN reach each other. | The pinned headscale binary and its TLS material; `rhydesk-meshd check` lists what is missing |

Use the refreshed test2 downloads on all three devices. The filenames were reused. A copy saved before the refresh may contain the previous build. Compare the file with [SHA256SUMS](https://github.com/crhy/rhYdesk/releases/download/test2/SHA256SUMS) or the [recorded hashes](TEST2-VALIDATION.md#published-files).

## Install on Spaced Linux

Download the [amd64 Debian package](https://github.com/crhy/rhYdesk/releases/download/test2/rhydesk_0.1.0-test2_amd64.deb). Open a terminal in the folder containing the new download. Check the file before installing.

```sh
echo '68e93c5e87f4bb6fa5f80e659ac09de61ab4684273940d810cacc26719fbfb6c  rhydesk_0.1.0-test2_amd64.deb' | sha256sum -c -
```

Continue only if the result is OK.

```sh
sudo apt install ./rhydesk_0.1.0-test2_amd64.deb
dpkg-query -W rhydesk
```

Expect **0.1.0-2**. The original test2 identified itself as 0.1.0, the same version as the previous test. GDebi users who click Install and see the window disappear can use the terminal commands above to see the actual result. If APT reports an existing 0.1.0 installation, check the downloaded file with `dpkg-deb -f ./rhydesk_0.1.0-test2_amd64.deb Version`. Check for an older copy if the browser added a number to the new filename.

Open **rhYdesk** from the desktop applications menu. To see launch errors, run `/usr/lib/rhydesk/rhydesk` as the signed-in user. The command `rhydesk` runs the CLI. If an older daemon survived an upgrade, sign out and back in.

The [Linux archive](https://github.com/crhy/rhYdesk/releases/download/test2/rhydesk-test2-linux-x86_64.tar.gz) includes installation instructions. Both Linux downloads target x86-64 and bundle their own libvpx, so the system's libvpx SONAME is no longer a constraint. GTK3 and the X11 libraries still come from the system: on Spaced/Devuan `apt install libgtk-3-0t64 libx11-6 libxext6 libxtst6`, on Mint/Ubuntu the GTK3 package is `libgtk-3-0`. Do not substitute a different library by renaming it. See [#30](https://github.com/crhy/rhYdesk/issues/30).

## Install on Windows

1. Download the [x64 setup program](https://github.com/crhy/rhYdesk/releases/download/test2/rhydesk-test2-windows-x86_64-setup.exe). The installer is unsigned. In PowerShell run `Get-FileHash .\rhydesk-test2-windows-x86_64-setup.exe -Algorithm SHA256` and compare it with the published hash. Follow your organization's software policy.
2. Run setup and launch rhYdesk. The [ZIP](https://github.com/crhy/rhYdesk/releases/download/test2/rhydesk-test2-windows-x86_64.zip) is an alternative. Extract the whole folder and run `app\rhydesk.exe`. Keep the sibling `bin` folder in place.
3. Use a trusted private network. Setup creates a Private/Domain firewall rule for the host daemon. The app and pairing CLI also listen during pairing. Check the relevant application prompt if a QR appears but the peer cannot connect. Keep public-network protections enabled.

## Install on Android

Download the [test2 APK](https://github.com/crhy/rhYdesk/releases/download/test2/rhydesk-wallet-test2.apk). Follow Android's installation prompts. If you enabled installation from this source temporarily, turn it off afterward. Open **rhYdesk test2** and allow camera access to scan.

The earlier Wallet and test2 can coexist. Test2 has its own identity. To retain existing test2 links, install the refresh over the original test2 APK. If Android refuses the update, check the package and signer in the [build record](TEST2-VALIDATION.md) before removing anything. Clearing app data can lose the local identity.

## Connect two computers

1. On both desktops choose distinct display names and create local identities. **Start at sign-in** controls startup. **Incoming** controls whether this computer accepts incoming requests.
2. On the controller choose **Wallet → Link this computer**. Scan this QR with the phone. Compare the phrase on the controller and phone before approving. This link lets the phone deliver invitations.
3. On the host enable **Incoming**. In **Access**, check that the host is running. A host started at sign-in may show **Started outside the app**. Choose **Show QR code**. Keep Quick Share open and leave **Let a phone join my mesh** off for this handoff.
4. On the phone choose **Send a desktop to** and verify the controller's name. Scan the host's fresh Quick Share QR. Wait for the invitation to appear on the controller. The phone can now disconnect.
5. On the controller select **Review invitation**. Compare the phrase on the two desktops. Reject a mismatch. Approve the device on the host only if the intended controller is present.
6. On the controller select the host in **Computers** and choose **Connect**. On the host choose **Deny**, **View only** or **Allow control**. Verify that View only prevents input before testing control.
7. Disconnect when finished. To withdraw a device's permission, use **Access → Revoke** on the host. Removing a saved computer on the controller only changes its local list.

## Diagnose a failed connection

| Symptom | What to check next |
| --- | --- |
| No scan or expired invitation | Grant camera access, display the full QR, and generate a fresh one. Keep the source window open. A code is temporary and single-use. |
| Phone offers no delivery target | Link the controller through Wallet first. A host Share QR serves a different purpose. |
| Phone links but delivery fails | Check that the controller is still reachable from the phone. Guest Wi-Fi can isolate clients. Retry on a shared trusted LAN. |
| Review succeeds but Connect fails | Check Incoming and Access on the host. Linux users can run `ss -lnt` and look for TCP 21001. Windows users can run `Get-NetTCPConnection -LocalPort 21001 -State Listen`. |
| Connected but cannot move the pointer | Check whether the host chose View only. Ask the host to approve a new control session. |
| Mesh says joined but pairing times out | Membership and listener reachability are separate. See [#29](https://github.com/crhy/rhYdesk/issues/29). Try a LAN handoff to isolate the problem. |
| Mesh owner unreachable, or a member cannot enroll | `rhydesk-meshd check` names the missing piece and its fix; is the owner service running (`/etc/init.d/headscale status`)? Does the data directory hold the TLS material ([MESH.md](MESH.md))? |

## Across networks

Use an existing reachable route or an [owner-operated Headscale mesh](REMOTE.md). The desktop packages do not set up a public mesh owner automatically, but the Linux package ships the owner tool: `rhydesk-meshd check` lists the missing prerequisites (pinned binary, TLS material, directories) with their fixes before the owner setup ([MESH.md](MESH.md)). Creating a new mesh is the owner setup on your own PC; joining an existing mesh needs only the owner's URL and a single-use preauth key on the joining machine. For phone enrollment, use **Show QR code** on the configured owner and explicitly enable **Let a phone join my mesh**. Scan that fresh code on Android. The embedded client can join without an Android system VPN interface. A saved membership does not guarantee a live route. Return to the separate controller-link and host-handoff steps above.

The app has no hosted pairing broker. An owner's mesh may carry traffic through DERP when a direct route fails. A successful connection alone does not establish a direct path. Never expose the local control channel or disable the firewall to work around pairing.

## Report a failure

Use the [issue index](TEST2-VALIDATION.md#remaining-work). Include the device roles, OS versions, download filename and hash, installation method, LAN or mesh, last successful step, exact sanitized error, and whether a fresh code changes the result. For Android include the displayed mesh phase. For GDebi mention whether an authentication prompt appeared and include the package version before and after.

Keep QR images, invitation text, recovery words, keys and unredacted logs private. Crop screenshots to remove addresses, device identifiers and unrelated windows.
