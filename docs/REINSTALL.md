# Moving rhYdesk to a new installation

A reinstall wipes the machine but not your connection, as long as the one
folder that carries your identity comes back. This is the short list for a
person who formats a computer and installs Spaced Linux again.

## What to save

One folder, on the machine that pairs:

    ~/.local/share/rhydesk

It holds this install's identity (its device key and the static key the
pairing pins), the list of paired computers and their grants, and the routes
you added by hand. Without it the new installation is a stranger: the host
refuses it and you pair again.

## Where it goes, and with what permissions

Back to the same path under the same account on the new machine:

    tar -C ~/.local/share -czf rhydesk-save.tar.gz rhydesk        # old machine
    tar -C ~/.local/share -xzf rhydesk-save.tar.gz                # new machine
    chown -R "$USER" ~/.local/share/rhydesk
    chmod 0700 ~/.local/share/rhydesk
    find ~/.local/share/rhydesk -type f -exec chmod 0600 {} +

The directory is 0700 and every file inside is 0600, owned by the account that
runs rhYdesk. A folder with the wrong owner or mode is not read, and the
install looks unpaired.

## After the reinstall

1. Install the package: `sudo apt install ./rhydesk_<version>_amd64.deb`. No
   library is missing on a fresh Spaced 12.26.4; the package bundles its own
   libvpx and mesh client.
2. Put the folder back as above.
3. Connect as usual. The host sees the same device, so with unattended access
   already granted to it there is no new pairing and no prompt on the host.

If the folder is lost, the host refuses the connection and says what to do: on
the host show a QR code (or run `rhydesk share`), then on the new machine run
`rhydesk add` with that QR. Three steps: share, add, approve.

## What a reinstall does change

- The machine id and the SSH host keys are new. rhYdesk does not care: it pins
  the identity in the folder, not the machine.
- The address may change. A remembered route to an old address is stale; add
  the new one with `rhydesk route add`, or connect with `--host`.

## A private network (Tailscale, Headscale) is separate

The saved folder carries rhYdesk's identity, not the mesh's. A reinstalled
machine is not on the owner's mesh yet:

1. On the owner's machine, generate a new single-use invite.
2. On the reinstalled machine, `rhydesk mesh join <server> <key>`.
3. The owner's policy must allow the new machine; an invite alone does not
   grant control.

Without the mesh, the two machines still connect on a LAN you can reach, or
with a route you add by hand. The mesh enrolment is per machine and does not
survive the reinstall on its own.