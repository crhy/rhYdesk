# F-Droid submission package — rhYdesk Wallet (dev.rhydesk.wallet)

Status: prepared, NOT submitted (task rd43 step 9: no fork, no MR, no tags, no
main). This file is the ready-to-paste merge request for
gitlab.com/fdroid/fdroiddata plus the honest checklist answers and the
blockers left for rhY. The metadata itself is
`packaging/fdroid/dev.rhydesk.wallet.yml` (validated: `fdroid readmeta`,
`fdroid lint`, `fdroid rewritemeta` fixed point, and a full local
`fdroid build -v -l --test` against the branch tip).

## Merge request

Title:

    New app: rhYdesk Wallet

Body (fdroiddata MR template, filled honestly):

---

### Please introduce the functions and usage of your app in summary, and also attach some screenshots.

rhYdesk Wallet is the Android half of rhYdesk, a peer-to-peer remote desktop:
you scan the QR code shown by a Linux (Spaced) computer running the rhYdesk
host, the host approves the pairing with a consent dialog, and from then on
the phone shows and controls that computer — pointer, keyboard, and video —
over an end-to-end encrypted session: Noise XX via the snow library, with
ed25519/x25519/chacha20poly1305. There are no
accounts, no relays, no rendezvous servers and no telemetry: discovery is
LAN-only when the user enables it, and every session is a direct connection
between two devices the user paired. Screenshots and the store listing live
in the upstream repo under `fastlane/metadata/android/en-US/` (title,
descriptions, changelog, icon, and four phone screenshots captured on the
emulator).

### Please elaborate why you wrote this app. Please highlight the unique functions it provides over other similar apps in F-Droid.

The existing F-Droid remote-desktop clients either need an account + vendor
relay (RustDesk's public infrastructure), or pair through a server the user
must run. rhYdesk Wallet pairs by scanning the host's QR code directly — no
server involved at all — and the host approves every new client explicitly
and can revoke a client instantly. The crypto (Noise XX pattern with
ed25519/x25519/chacha20poly1305) is built on established libraries (snow, dalek); it has not had an independent
security audit yet, and docs/RELEASE.md plans one before the invitation and
transport formats are frozen. The
QR stack is fully FOSS (camera plugin + pure-Dart zxing2 decoder), and the
app builds from source with no proprietary blobs: verified with `fdroid
scanner` and by class-listing the release APK (no com.google.*, no
com.huawei.*).

## Checklist

### Policy

* [x] The app complies with the [inclusion
  protocol](https://f-droid.org/docs/Inclusion_Policy). **We require the app
  the be actively maintained for at least 6 month in public.** If the
  exceptions apply here, please declare that.
  * Declared exception: the project's first public commit is 2026-12-11 and
    v0.1.0 is its first release, so the 6-month public-maintenance guideline
    is not met yet. rhY (the author) is actively developing it daily and
    intends to maintain it; this is an initial submission of a new project.
* [x] The original app author has been notified (and does not oppose the
  inclusion). If you are not the author, please paste the link of the reply
  from the author.
  * rhY (github.com/crhy) is the author and is preparing this submission
    personally; the MR opening itself is left to rhY (see blockers).
* [x] The upstream app source code repo contains the app metadata in a
  [Fastlane](https://gitlab.com/snippets/1895688) or [Triple-T](https://gitlab.com/snippets/1901490)
  folder structure. The summary and description must be included and images,
  icon, and changelog should also be provided for better user experience. The
  `en-US` locale must be included.
  * `fastlane/metadata/android/en-US/` in the upstream repo: title.txt,
    short_description.txt, full_description.txt, changelogs/1.txt,
    images/icon.png and the four images/phoneScreenshots/1-4.png are
    committed (captured on the emulator, no personal data).

### Docs

* [x] Read [CONTRIBUTING](https://gitlab.com/fdroid/fdroiddata/-/blob/master/CONTRIBUTING.md).
* [x] Metadata follows the [templates](https://gitlab.com/fdroid/fdroiddata/tree/master/templates)
  (the flutter srclib template's prebuild/scandelete pattern is used verbatim
  where applicable).
* [x] [Build Metadata Reference](https://f-droid.org/docs/Build_Metadata_Reference/)
  read; `fdroid lint` passes with zero errors and `fdroid rewritemeta` leaves
  the file unchanged.
* [x] [Quick Start Guide](https://f-droid.org/en/docs/Submitting_to_F-Droid_Quick_Start_Guide/)
  read.

### Merge Request Setup

* [x] Title follows "New app: app name" (above).
* [ ] The fdroiddata fork is public and the branch is not protected — left
  for rhY (the task forbade forking/opening the MR from this machine).
* [x] One app in one MR; no unrelated files: the MR adds exactly
  `metadata/dev.rhydesk.wallet.yml`.
* [ ] All related fdroiddata/RFP issues referenced — there is no RFP issue;
  the `Closes rfp#...` line should be removed from the template.

### Metadata

* [x] Metadata is at `metadata/dev.rhydesk.wallet.yml`, valid YAML, LF line
  endings, ASCII.
* [x] Nothing that belongs in upstream is duplicated here (no
  summary/description/images in the MR; they live in the repo's fastlane).
* [x] Releases are tagged and auto update is enabled: `AutoUpdateMode:
  Version`, `UpdateCheckMode: Tags`. The tag itself is a blocker below.
* [x] Issue tracker and author contact: `IssueTracker:
  https://github.com/crhy/rhYdesk/issues`; the author is reachable through
  the GitHub account named in `AuthorName`/`SourceCode`.
* [x] `AuthorName: rhY` and `WebSite: https://rhydesk.com` added.
* [x] External repos: none needed. Flutter and rustup come in as pinned
  srclibs (`flutter@3.50.1`, `rustup@1.27.1`) following the official flutter
  template ("choose one method between flutter submodule and srclib") and the
  immich precedent for rustup; no app-specific external repo is required.
* [ ] Reproducible Builds not enabled yet — declared reason: first submission
  of a new project; the build is not yet path-fixed (no `/upstream/path`
  relocation, no SOURCE_DATE_EPOCH wiring in the gradle/flutter steps).
  Follow-up MR once the app is listed and stable.
* [ ] ABI split not set up — the release APK is a 61.6 MB fat APK (three
  ABIs). Splitting per ABI is a possible size follow-up; kept simple for the
  first submission.
* [x] Only the latest version is in the metadata (single Builds entry,
  versionName 0.1.0 / versionCode 1); no disabled versions.
* [ ] The `commit` field should be the full hash — currently `v0.1.0` (the
  tag the metadata names, as the task specified). **Before opening the MR it
  must be replaced with the full hash of the published v0.1.0 tag** (see
  blockers); fdroid's auto-update will keep it a hash afterwards.
* [x] Categories chosen from the list: Connectivity, Internet, System (all
  valid in `config/categories.yml`; they are on the wide side — the task
  specified these three — flagged here for the reviewer).

### Pipeline

* [ ] All pipelines should pass — not run yet (no fork/MR). Local
  equivalents were run: `fdroid readmeta`, `fdroid lint` (0 errors),
  `fdroid rewritemeta` (no change), and a full `fdroid build -v -l --test`
  from a fresh clone of the branch tip on this machine (result recorded in
  the task notes).
* [ ] All warnings and errors in the Reports tab fixed or explained — same as
  above; the local build's scanner output is clean (the pub cache's flagged
  test fixtures/example gradle files are handled by `scandelete:
  app/.pub-cache`).

/label ~"New App"

---

## Recipe decisions a reviewer will ask about

* **`ndk: r28c`** (not `r28`): the build was verified against NDK
  28.2.13676358, whose `source.properties` declares `Pkg.ReleaseName = r28c`;
  `r28c` is the fdroiddata key that resolves to exactly that NDK on the build
  server.
* **rustup is installed in `build`, not in `sudo`**: fdroid runs `sudo`
  before srclibs are checked out, so `$$rustup$$` does not exist yet there.
  The `sudo` field installs only the JDK (trixie `openjdk-21-jdk-headless`,
  because AGP 9.3's lint crashes on JDK 17 with
  `NoSuchMethodError: java.util.List.removeLast()`); the pinned rustup
  srclib installs toolchain 1.99.1 with the three Android targets inside the
  build step, exactly like immich does.
* **`scandelete: app/.pub-cache`**: the flutter tool bootstrap fills the
  in-tree pub cache with its own dependencies; the scanner flags the camera
  plugins' example gradle files (`uri(artifactRepoUrl)` reads as an unknown
  maven repo) and the archive package's zip/gz test fixtures. scandelete
  removes those flagged files and keeps the dart sources.
* **No AntiFeatures**: the app has no ads, tracking, non-free dependencies or
  prompt-to-include issues. Verified: `build/rd43/deps.txt` (release
  runtime classpath) and the APK class list contain no
  `com.google.*`/`com.huawei.*`; the QR stack is camera (Apache-2.0) + zxing2
  (BSD); `dependenciesInfo` is disabled because AGP otherwise hides a
  Play-encrypted blob the scanner can't inspect.
* **License `GPL-3.0-or-later`**: the root LICENSE is the rhY License 1.0, a
  modified GPL 3 whose point 7 offers the work under GPL-3.0-or-later, which is
  the SPDX id fdroiddata accepts; the workspace `Cargo.toml` names
  `LicenseRef-rhY-1.0 OR GPL-3.0-or-later`. RustDesk-derived files carry
  "(AGPL-3.0)" headers and keep their terms, and the AGPL text ships in
  `LICENSES/AGPL-3.0.txt`.

## Pre-submission blockers left for rhY

1. **Publish the v0.1.0 tag on main.** F-Droid builds from a public tag; the
   metadata names `commit: v0.1.0` and the tag does not exist yet (the
   release is a draft). Once the tag is on main, replace the `commit` field
   with the tag's full hash (MR checklist) before opening the MR.
2. **Real-phone camera test.** The QR scan path (camera plugin frame supply +
   zxing2 decode) was verified on the emulator and with unit tests, but a
   real device camera must confirm focus/exposure/low-light behaviour before
   the listing goes out.
3. **Fork fdroiddata publicly and open the MR** with the title/body above
   (this task forbade doing it from the build machine). The four emulator
   screenshots are already committed under
   `fastlane/metadata/android/en-US/images/phoneScreenshots/`.