# Test2 refresh · build and validation record

22 December 2026 · [Installation guide](TEST2.md) · [Release](https://github.com/crhy/rhYdesk/releases/tag/test2)

**Status** — Prerelease for LAN testing. The verified path used Linux virtual desktops and a simulated phone. This record does not certify cross-network control, physical Android camera operation or interactive Windows input.

## Source and builds

The release assets were replaced under the existing test2 release. GitHub's automatic source archives still follow [the original tag](https://github.com/crhy/rhYdesk/tree/bd65b984d57fbab213f04c69a7f364d1006e3648). Use these revisions to inspect the refreshed downloads.

| Output | Source | CI evidence |
| --- | --- | --- |
| Desktop and phone fixes, Windows setup and ZIP | [65ee006](https://github.com/crhy/rhYdesk/commit/65ee00665ca5b3dc4f48c01b7982ed5913d3ed0c) | [Main checks](https://github.com/crhy/rhYdesk/actions/runs/51022179046) and [Windows](https://github.com/crhy/rhYdesk/actions/runs/51022179097) passed |
| Linux package and archive, Android APK | [2f3d135](https://github.com/crhy/rhYdesk/commit/2f3d13583dae6d74a5c6792758028edc10ba1aa2) | [Release workflow](https://github.com/crhy/rhYdesk/actions/runs/51022181921) passed. Manual dispatch built artifacts and skipped tag publication. |

The second commit retains the test2 Android ID and label and increments the Android version code to 3. The APK was signed separately after CI. Preserve the test signer for future updates. Never commit the keystore or passwords.

## Published files

SHA-256 digests recorded after upload. Compare a fresh download with the row for its exact filename. The release also carries [SHA256SUMS](https://github.com/crhy/rhYdesk/releases/download/test2/SHA256SUMS).

```text
68e93c5e87f4bb6fa5f80e659ac09de61ab4684273940d810cacc26719fbfb6c  rhydesk_0.1.0-test2_amd64.deb
f685cd15e80d6b2f0e2fd2a9114a69a950f140539e409e6787f122ce466fbe05  rhydesk-test2-linux-x86_64.tar.gz
32df5a7c7ceebfef17369ece3af32664bcac4884fe69265c8d6ae7e44e3ecb11  rhydesk-test2-windows-x86_64-setup.exe
e1af4efd7aa35bbddf7d78aad0814776e8efea961338b59ee7d3a7b230751baa  rhydesk-test2-windows-x86_64.zip
e832e308d881c35e6bd3fc2084db06e0df0d93cf703528685429714b4bbabf8f  rhydesk-wallet-test2.apk
```

The APK ID is `dev.rhydesk.wallet.test2`. Its signing certificate SHA-256 digest matches the original test2 APK.

```text
48ec2133726905a4b5c524fd003e9c1c2fa4773fe2a2ef1cbfee4d14a34eed03
```

The certificate identifies the signer. Each APK build has its own file digest. Windows setup is unsigned.

## Changes and verification

| Area | Previous behavior | Refresh and evidence |
| --- | --- | --- |
| Debian upgrade | Both earlier builds reported 0.1.0. APT considered the old package current. | [Packaging script](../scripts/package-linux.sh) adds a Debian revision. APT upgraded 0.1.0 to 0.1.0-2. The public file was downloaded again and matched the tested package byte for byte. |
| Host startup | A fresh user could turn on Incoming with no listener. | [Controller](../app/lib/src/controller.dart) starts the daemon on enable when neither an app-managed process nor a connected external host exists. The [Access tab](../app/lib/src/access_tab.dart) recognizes an externally started host. |
| Android enrollment | Looking only at system interfaces could tell a phone with embedded membership to enroll again. | [Wallet screen](../app/lib/src/mobile_root.dart) checks embedded status, explains the owner QR, and distinguishes a failed connection from missing enrollment. The controller checks for phase changes while waiting. |
| Automated checks | Startup and embedded enrollment needed regression coverage. | Local Flutter run passed 162 tests with 22 skipped. Static analysis reported no issues. See [Access](../app/test/access_test.dart), [Incoming](../app/test/computers_test.dart) and [mobile](../app/test/mobile_test.dart) tests. |
| Distribution | A successful compile alone leaves packaging untested. | ZIP integrity and build checksums passed. The Windows archive contains the GUI, bridge, CLI and daemon. APK signing verification passed. [ABI checks](../scripts/check-apk-abis.sh) found Flutter, Dart app, Rust bridge and libtailscale on arm64-v8a, armeabi-v7a and x86_64. All five release file digests and the checksum file matched GitHub. |

### Linux test environment

The test used the extracted Spaced Linux 12.26.3 amd64 live filesystem, isolated namespaces and Xvfb. APT used the namespace's root user in the disposable guest because its user mapping could not represent the normal APT account. Do not change the installed machine's APT configuration.

1. Install the earlier package, simulate the original test2 upgrade and observe APT skipping it. Install the revised package and verify the version and package files.
2. Remove the package and exercise fresh installation. The repackaging trial covered command-line GDebi. The refreshed CI package passed privileged GDebi GTK installation and reported `install ok installed`. This bypassed interactive authentication from a normal desktop user.
3. Launch the GUI with an empty test home, create an identity and enable Incoming. The original build showed Incoming enabled with no TCP listener. The refresh listened on TCP 21001 and had a loopback control listener on 21002.
4. In a separate isolated test, use a phone probe and two virtual desktops. Match the phone and controller phrases, deliver an invitation, exit the phone and confirm no grant exists yet. Review on the controller, compare desktop phrases and approve on the host. The packaged CLI and daemon established a session, delivered a desktop frame and moved the host pointer to the requested coordinates. This used a local test harness and did not exercise an Android camera or Windows desktop.

### Network boundaries

| Operation | Default listener | Diagnostic significance |
| --- | --- | --- |
| Wallet link and delivery | Controller, dynamically assigned TCP port | The [Wallet listener](../crates/rhydesk-ffi/src/wallet.rs) requests port 0 from the OS. The QR supplies the chosen port. |
| Quick Share claim | Host TCP 21000 | [Share](../crates/rhydesk-cli/src/host.rs) must remain open during pairing. |
| Desktop session | Host TCP 21001 | A reachable session port alone cannot complete the first pairing. |
| Desktop UI control | Loopback TCP 21002 | Local consent and status channel. Keep it private. |

The [embedded mesh integration test](../crates/rhydesk-tsnet/tests/embedded_mesh.rs) passed a byte exchange between two embedded nodes using loopback Headscale and a test-specific access policy. The [shipping policy](../crates/rhydesk-mesh/src/policy.rs) derives permissions from live grants on TCP 21001. A new installation has no grants, and pairing uses other listeners. This explains a possible failure after enrollment. The cause on the reported phone remains unconfirmed.

## Remaining work

| GitHub issue | Evidence needed before closing |
| --- | --- |
| [#28 GDebi](https://github.com/crhy/rhYdesk/issues/28) | On a signed-in Spaced MATE desktop, double-click as a normal user. Verify the Install prompt, authentication, cancel and retry, successful launch and clear error reporting. |
| [#27 Android enrollment](https://github.com/crhy/rhYdesk/issues/27) and [#26 routes](https://github.com/crhy/rhYdesk/issues/26) | Use an actual phone. Enroll with an owner QR, restart the app, disable the LAN route, and verify delivery over the mesh. Record which phase fails without sharing keys. |
| [#29 production policy](https://github.com/crhy/rhYdesk/issues/29) | Exercise first pairing with the generated policy and no existing grants. Require scoped, expiring access and verify unrelated traffic stays denied. Confirm revocation and the actual network path. |
| [#30 Linux portability](https://github.com/crhy/rhYdesk/issues/30) | Test library compatibility on clean target distributions and provide a usable owner setup path. Both current Linux assets depend on libvpx12. |
| [#5 hardware acceptance](https://github.com/crhy/rhYdesk/issues/5) | Test Windows as host and controller against Linux on clean installs and upgrades. Use a physical phone and verify denial, view only, full control, disconnect and revoke. Check private firewall prompts without relaxing public protections. |

## Repeat the checks

From the relevant source revision with the project dependencies installed, run the Flutter suite and static analysis. The mesh integration gate requires the native backend and test prerequisites documented in its source.

```sh
(cd app && flutter pub get && flutter analyze && flutter test)
cargo test -p rhydesk-tsnet --features integration --test embedded_mesh
```

For future builds of the same workspace version, increase `RHYDESK_DEB_REVISION` and compare the embedded package version against the previous public download. Preserve Android application ID and signer, increase the version code, verify all ABIs and repeat the hardware checks. Publish checksums from the final signed files. Record the exact source revisions whenever refreshed assets differ from the tag.
