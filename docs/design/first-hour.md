# The first hour (task rn1, issue #41)

What a person who has never heard of an identity, a mesh, a port or an address
experiences in the first hour: install, open, and the other computer is on the
screen. The target from issue #41:

- **Host:** install, open, the code is on the screen. **0 questions.**
- **Phone:** open, scan, done. **At most 1 question** (the camera).
- **Client:** open, at most **2 taps** to the picture of the other computer.

Everything above that is filled in by itself or moved behind *Expert*. The
screens below are real runs: a fresh Linux install on a private display
(`XDG_DATA_HOME` pointing at an empty folder) and the Android emulator with a
fresh package.

## Host: open and the code is already there

A fresh install finishes onboarding by itself and opens the share window
without a tap. The screen says one sentence and shows the code:

![Host first run: the QR code is on the screen, no question asked](../screens/first-hour/01-host-first-run.png)

- "The other computer connects to this one with this code. You approve it
  here." - what the code is for, in one sentence.
- The QR code is the big thing on the screen; the phone reads it. The image
  carries the `RHYD1:` text form, the same string the CLI prints, so the
  phone's own decoder (zxing2) reads it byte-exact.
- When incoming is off because the host turned it off by hand, one friendly
  question is asked once above the code - "Can the other computer connect with
  this code?" with **Yes** and **Not now** - not a red warning. **Yes** turns
  the switch on; the code opens the way by itself in the normal flow.
- "Host: bigboy" - which computer this is, by name, not by address.

Taps from install to code on screen: **0**. Questions: **0**. The code appears
by itself once the first-run identity is made (about a two-second wait on this
machine; the app shows nothing else during it).

The same window again, after a reconnect the next day - the code is still the
first thing, and *Expert* below it holds the device ID and the twelve words:

![Host share window: code first, Expert collapsed](../screens/first-hour/02-host-share-qr.png)

## Phone: open, and the camera is the only question

The phone opens straight to the scanner. There is no setup screen, no identity
to type, no address to enter - the wallet home offers the scan as the main
button:

![Phone home: scan is the main button, plain words](../screens/first-hour/03-phone-home.png)

- "Works on your local network only" - the network state in words a child
  understands, not "mesh" or "offline".
- "Point the camera at the QR code the computer shows." - what to do.
- **Scan a computer's QR code** is the biggest button. **Enter 12 words** is
  the way around the camera, always on screen.

Taps from install to the scanner: **0**. The one question is the camera:

![Phone scanner: the camera rationale and the camera-free way in](../screens/first-hour/04-phone-scanner.png)

- "rhYdesk uses the camera only to scan the computer's QR code. Nothing is
  recorded, stored or sent." - why the camera, in one sentence.
- When the camera is off or refused, the same screen offers **Try again**,
  **Enter 12 words** and **Open settings**, each naming the next action.

Taps from open to the camera question: **1**. Questions: **1** (the camera).

## Client: two taps to the picture

The client opens to the list of computers the host has approved. The picture of
the other computer is two taps away: open the app, tap the computer. The viewed
computer always shows that it is being viewed, and stopping the share is one
tap. (Safety from issue #41 rule 6: simple never means open.)

## Words somebody could ask about

The normal screens use only: *code*, *computer*, *camera*, *network*, *turn
on*, *approve*. The words *address*, *port*, *mesh*, *grant*, *daemon*,
*identity* and *owner* appear only under *Expert* (device ID, twelve words,
mesh route). `app/test/plain_words_test.dart` renders every normal screen and
fails if one of those words appears in its text.

## Before and after, from real runs

| | Before | After |
|---|---|---|
| Host taps to the code | 3 (open, dismiss onboarding, tap *Show QR code*) | 0 |
| Host questions before the code | 2 (onboarding name, incoming switch) | 0 in the normal flow (the code opens the way by itself); the hand-off case asks the one connect question once |
| Phone taps to the scanner | 2 (setup, identity) | 0 |
| Phone questions to scan | identity words, then camera | camera only (1) |
| Client taps to the picture | 3 (open, find computer, connect) | 2 |
| Normal-screen jargon | address, port, mesh, grant, daemon, identity, owner | none (Expert only) |

## Where nothing says what comes next

- The share window asks "Can the other computer connect with this code?" once,
  while the QR is on screen, so the host decides before the code is read
  (issue #39). It is a question, not a red warning, and **Yes** is one tap.
- A host with no mesh route says, while the code is on screen, that a phone
  away from home will not find it - not after a failed join.
- The camera denial recovery names the camera's purpose and offers the
  camera-free way in on the same screen.