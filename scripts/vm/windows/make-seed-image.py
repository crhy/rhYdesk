#!/usr/bin/env python3
"""make-seed-image.py (task rd47): build the floppy the Windows installer
reads its autounattend.xml from - and that carries the gate's first-logon
script.

Windows Setup looks for autounattend.xml on removable media, and a QEMU
floppy is the simplest removable disk. bigboy has no mtools and no mkdosfs
(no root, no packages), so the image is written here: a plain FAT12 1.44 MiB
floppy holding the answer file - stored with its long name (LFN 41h entries
plus the 8.3 entry the checksum belongs to) so the installer matches the
exact documented file name - and, since the SMI rejects over-long answer-file
values (see make-autounattend.sh), the first-logon PowerShell script the
answer file calls. The script rides under a plain 8.3 name (RD47SET.PS1, no
LFN needed) and the two files share one contiguous FAT chain: the answer file
starts at cluster 2, the script follows it.

Usage: make-seed-image.py UNATTEND_XML OUT.img FIRSTLOGON_PS1
"""
import sys

SECTOR = 512
FLOPPY_SECTORS = 2880            # 1.44 MiB
RESERVED_SECTORS = 1
FAT_SECTORS = 9                  # 2 FATs x 9 x 512 B = 6144 FAT12 entries
ROOT_SECTORS = 14                # 224 directory entries x 32 B
DATA_START = RESERVED_SECTORS + 2 * FAT_SECTORS + ROOT_SECTORS   # sector 33
DATA_CLUSTERS = FLOPPY_SECTORS - DATA_START                      # 2847


def lfn_checksum(short11: bytes) -> int:
    """The unsigned-byte rotation checksum the LFN entries carry."""
    total = 0
    for byte in short11:
        total = ((total & 1) << 7) + (total >> 1) + byte
        total &= 0xFF
    return total


def short_name(name: str) -> str:
    base, _, ext = name.partition(".")
    base = base.upper()
    ext = ext.upper()
    if len(base) > 6:
        base = base[:6] + "~1"
    return (base + "AAAAAAA")[:8] + (ext + "   ")[:3]


def plain83(name: str) -> str:
    """The literal 8.3 entry a no-LFN file is stored under. The name must fit
    8.3 as-is: no truncation, no ~1 alias, or the guest would see a different
    name than the one the answer file calls. Directory entries are stored
    upper-case, so the input is upper-cased here."""
    base, dot, ext = name.partition(".")
    base, ext = base.upper(), ext.upper()
    if not dot or len(base) > 8 or len(ext) > 3:
        raise ValueError(f"{name!r} does not fit a plain 8.3 name")
    return base.ljust(8) + ext.ljust(3)


def lfn_entries(long_name: str, checksum: int) -> list[bytes]:
    """The 41h entries, last chunk first (the first stored one gets the 0x40).

    Each segment carries 13 UTF-16 characters: 1-5 at bytes 1-10, 6-11 at
    bytes 14-25, 12-13 at bytes 28-31. Bytes 26-27 are reserved and must stay
    zero; putting characters there makes fastfat reject the whole entry
    ("The parameter is incorrect.") and fall back to the 8.3 name. fastfat only
    accepts a name when every segment but the last is full, so the chunk size
    must be 13.

    The last segment's unused character slots are NOT left zero: fastfat reads
    the final entry's characters and a zero-filled tail makes it reject the
    entry outright (again "The parameter is incorrect.", the file then shows up
    under its 8.3 name only and Setup never matches autounattend.xml). The
    layout mformat/mcopy -- and a Windows guest -- agree on is: the name, one
    0x0000 terminator in the next slot, then 0xFFFF in every slot after that.
    """
    chars = [long_name[i:i + 13] for i in range(0, len(long_name), 13)]
    entries = []
    for index in range(len(chars) - 1, -1, -1):
        chunk = chars[index]
        entry = bytearray(32)
        seq = index + 1
        last = index == len(chars) - 1
        if last:
            seq |= 0x40
        entry[0] = seq
        for position, char in enumerate(chunk[:5]):
            entry[1 + position * 2:3 + position * 2] = char.encode("utf-16-le")
        entry[11] = 0x0F                       # read-only, long name
        entry[13] = checksum
        for position, char in enumerate(chunk[5:11]):
            entry[14 + position * 2:16 + position * 2] = char.encode("utf-16-le")
        for position, char in enumerate(chunk[11:13]):
            entry[28 + position * 2:30 + position * 2] = char.encode("utf-16-le")
        if last:
            # Byte offset of each of the 13 character slots (UTF-16LE pairs).
            slot_offsets = [1, 3, 5, 7, 9, 14, 16, 18, 20, 22, 24, 28, 30]
            filled = len(chunk)
            for slot in range(filled, 13):
                at = slot_offsets[slot]
                entry[at:at + 2] = b"\x00\x00" if slot == filled else b"\xff\xff"
        entries.append(bytes(entry))
    return entries


def short_entry(name83: str, cluster: int, size: int) -> bytes:
    entry = bytearray(32)
    entry[0:8] = name83[:8].encode("ascii")
    entry[8:11] = name83[8:11].encode("ascii")
    entry[11] = 0x20                           # archive
    entry[20:22] = (cluster >> 16).to_bytes(2, "little")   # cluster high word
    entry[26:28] = (cluster & 0xFFFF).to_bytes(2, "little")  # cluster low word
    entry[28:32] = size.to_bytes(4, "little")  # file size: Setup reads the
    return bytes(entry)                        # answer file by this length


def set_fat12(fat: bytearray, index: int, value: int) -> None:
    offset = (index * 3) // 2
    if index % 2 == 0:
        fat[offset] = value & 0xFF
        fat[offset + 1] = (fat[offset + 1] & 0xF0) | ((value >> 8) & 0x0F)
    else:
        # An odd FAT12 entry straddles two bytes: its low four bits are the
        # high nibble of fat[offset] (sharing that byte with the preceding
        # even entry) and its high eight bits are fat[offset + 1].
        fat[offset] = (fat[offset] & 0x0F) | ((value & 0x0F) << 4)
        fat[offset + 1] = (value >> 4) & 0xFF


def verify(out_path: str, files: list) -> None:
    """Read the written image back and check what fastfat depends on.

    files: list of (long_name_or_None, short11, payload, start_cluster).
    """
    with open(out_path, "rb") as handle:
        image = handle.read()
    assert len(image) == FLOPPY_SECTORS * SECTOR, "image is not exactly 1.44 MiB"
    boot = image[:SECTOR]
    assert boot[19:21] == FLOPPY_SECTORS.to_bytes(2, "little"), "BPB total sectors"
    assert boot[24:28] == (18).to_bytes(2, "little") + (2).to_bytes(2, "little"), "BPB geometry"
    assert boot[28:36] == b"\x00" * 8, "BPB hidden/total32 must stay zero"
    assert boot[510:512] == b"\x55\xAA", "boot sector signature"
    root_start = (RESERVED_SECTORS + 2 * FAT_SECTORS) * SECTOR
    root = image[root_start:root_start + ROOT_SECTORS * SECTOR]
    entries = [root[o:o + 32] for o in range(0, len(root), 32)]
    entries = [e for e in entries if e[0] not in (0x00, 0xE5)]
    lfn = [e for e in entries if e[11] == 0x0F]
    sfn = [e for e in entries if e[11] != 0x0F]
    assert len(sfn) == len(files), f"root directory holds {len(sfn)} files, expected {len(files)}"
    # The LFN segments belong to the one file that carries a long name; the
    # rest are plain 8.3 and need no LFN at all.
    long_names = [f[0] for f in files if f[0] is not None]
    assert len(long_names) == 1, "this builder carries exactly one long name"
    long_name = long_names[0]
    for entry in lfn:
        assert entry[26:28] == b"\x00\x00", \
            "LFN reserved bytes 26-27 are not zero; fastfat rejects the entry"
    segments = []
    for entry in lfn:
        spans = (list(range(1, 11, 2)) + list(range(14, 26, 2))
                 + list(range(28, 32, 2)))
        chars = b"".join(entry[a:a + 2] for a in spans)
        assert len(chars) == 26, "LFN segment does not carry 13 characters"
        segments.append((entry[0] & 0x1F, bool(entry[0] & 0x40), entry[13], chars))
    # Rebuild the name the way fastfat does: segments in ordinal order, the
    # last one stopped at its first NUL. An embedded NUL in a non-final
    # segment is what broke the previous 11-character chunking.
    name = ""
    for ordinal, last, _, chars in sorted(segments):
        name += chars.decode("utf-16-le")
        if last:
            break
    assert name.split("\x00")[0] == long_name, f"LFN name mismatch: {name!r}"
    fat = image[RESERVED_SECTORS * SECTOR:RESERVED_SECTORS * SECTOR + 2 * FAT_SECTORS * SECTOR]
    # The reserved first FAT entry's low byte is the media descriptor. A FAT
    # reader validates this before it trusts the volume -- and before it will
    # look at any long name -- so a wrong value here is rejected wholesale.
    assert fat[0] == boot[21], \
        "FAT[0] low byte is not the media descriptor; the volume reads as non-MSDOS"
    # Walk the one shared FAT chain and check each file's start cluster, size
    # and payload land where the directory entry says they do.
    cluster, hops = 2, 0
    by_start = {f[3]: f for f in files}
    while cluster < 0xFF8 and hops < DATA_CLUSTERS:
        window = int.from_bytes(fat[cluster * 3 // 2:cluster * 3 // 2 + 2], "little")
        nxt = (window >> (4 if cluster % 2 else 0)) & 0xFFF
        if cluster in by_start:
            _, _, payload, _ = by_start[cluster]
            offset = DATA_START * SECTOR + (cluster - 2) * SECTOR
            assert image[offset:offset + len(payload)] == payload, \
                f"payload of the file starting at cluster {cluster} is misplaced"
        assert nxt != 0, f"broken FAT chain at cluster {cluster}"
        cluster, hops = nxt, hops + 1
    assert cluster >= 0xFF8, "FAT chain does not terminate"
    assert hops == sum((len(f[2]) + SECTOR - 1) // SECTOR for f in files), \
        "FAT chain does not span exactly the files on the floppy"
    for long, name83, payload, start in files:
        entry = next((e for e in sfn if e[0:11] == name83.encode("ascii").ljust(11)), None)
        assert entry is not None, f"no 8.3 entry for {name83}"
        assert int.from_bytes(entry[28:32], "little") == len(payload), \
            f"8.3 entry size of {name83} does not match the payload"
        assert int.from_bytes(entry[26:28], "little") == start, \
            f"8.3 entry of {name83} does not point at its cluster"
        if long is not None:
            assert lfn_checksum(name83.encode("ascii")) == \
                next(s[2] for s in segments), "LFN checksum does not match the 8.3 entry"


def main() -> int:
    if len(sys.argv) != 4:
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    unattend_path, out_path, script_path = sys.argv[1], sys.argv[2], sys.argv[3]
    payloads = []
    for path in (unattend_path, script_path):
        with open(path, "rb") as handle:
            payload = handle.read()
        if not payload:
            print(f"{path} is empty", file=sys.stderr)
            return 1
        payloads.append(payload)
    unattend_payload, script_payload = payloads

    name83 = short_name("autounattend.xml")
    # The guest calls A:\RD47SET.PS1, so the script's file name must be the
    # one that fits 8.3 - derived from the real file, never hardcoded, or a
    # rename would silently store the wrong name.
    script_stem = script_path.rsplit("/", 1)[-1]
    script83 = plain83(script_stem if "." in script_stem else script_stem + ".ps1")
    checksum = lfn_checksum(name83.encode("ascii"))
    clusters_needed = ((len(unattend_payload) + SECTOR - 1) // SECTOR
                       + (len(script_payload) + SECTOR - 1) // SECTOR)
    if clusters_needed > DATA_CLUSTERS:
        print("the floppy's files do not fit", file=sys.stderr)
        return 1

    image = bytearray(FLOPPY_SECTORS * SECTOR)

    # Boot sector: the BPB fastfat recognises; no boot code is ever run.
    boot = bytearray(SECTOR)
    boot[0:3] = b"\xeb\x3c\x90"
    boot[3:11] = b"MKFAT12 "
    boot[11:13] = SECTOR.to_bytes(2, "little")          # bytes per sector
    boot[13] = 1                                        # sectors per cluster
    boot[14:16] = RESERVED_SECTORS.to_bytes(2, "little")
    boot[16] = 2                                        # number of FATs
    boot[17:19] = (224).to_bytes(2, "little")            # root directory entries
    boot[19:21] = FLOPPY_SECTORS.to_bytes(2, "little")   # total sectors, 16-bit field
    boot[21] = 0xF0                                     # media: 1.44 MiB
    boot[22:24] = FAT_SECTORS.to_bytes(2, "little")     # sectors per FAT
    boot[24:26] = (18).to_bytes(2, "little")            # sectors per track
    boot[26:28] = (2).to_bytes(2, "little")             # heads
    boot[28:32] = b"\x00\x00\x00\x00"                   # hidden sectors: none
    boot[32:36] = b"\x00\x00\x00\x00"                   # total sectors, 32-bit: unused
    boot[36:38] = b"\x00\x00"                           # reserved
    boot[38] = 0x29                                     # extended boot signature
    boot[39:43] = b"\x52\x44\x34\x37"                   # volume id
    boot[43:54] = b"RHYDESKSEED"                        # volume label, exactly 11 bytes
    boot[54:62] = b"FAT12   "
    boot[510:512] = b"\x55\xAA"
    image[0:SECTOR] = boot

    # FATs: clusters 0 and 1 are reserved. The two files share one contiguous
    # chain - the answer file starts at cluster 2, the script follows it - and
    # the chain ends with the 0xFF8 marker. The reserved first entry's low
    # byte carries the media descriptor (0xF0 for this 1.44 MiB floppy),
    # exactly what DOS/mformat write and what a FAT reader validates: with
    # 0xF8 there the volume is rejected as "non-MSDOS" before its long names
    # are ever looked at.
    fat = bytearray(2 * FAT_SECTORS * SECTOR)
    set_fat12(fat, 0, 0xFF0)
    set_fat12(fat, 1, 0xFFF)
    unattend_clusters = (len(unattend_payload) + SECTOR - 1) // SECTOR
    script_cluster = 2 + unattend_clusters
    # One chain over both files' clusters: 2, 3, ... up to the last one.
    for cluster in range(2, 1 + clusters_needed):
        set_fat12(fat, cluster, cluster + 1)
    set_fat12(fat, 1 + clusters_needed, 0xFF8)
    fat_start = RESERVED_SECTORS * SECTOR
    image[fat_start:fat_start + len(fat)] = fat

    # Root directory: the answer file's LFN entries first (last chunk first),
    # then its 8.3 entry, then the script's plain 8.3 entry; the remaining
    # entries stay zero (unused, not 0xE5).
    root = bytearray(ROOT_SECTORS * SECTOR)
    directory = lfn_entries("autounattend.xml", checksum)
    directory.append(short_entry(name83, 2, len(unattend_payload)))
    directory.append(short_entry(script83, script_cluster, len(script_payload)))
    for index, entry in enumerate(directory):
        root[index * 32:(index + 1) * 32] = entry
    root_start = (RESERVED_SECTORS + 2 * FAT_SECTORS) * SECTOR
    image[root_start:root_start + len(root)] = root

    # The files themselves, one sector per cluster, in chain order.
    data_start = DATA_START * SECTOR
    image[data_start:data_start + len(unattend_payload)] = unattend_payload
    script_offset = data_start + (len(unattend_payload) + SECTOR - 1) // SECTOR * SECTOR
    image[script_offset:script_offset + len(script_payload)] = script_payload

    files = [
        ("autounattend.xml", name83, unattend_payload, 2),
        (None, script83, script_payload, script_cluster),
    ]
    with open(out_path, "wb") as handle:
        handle.write(image)
    verify(out_path, files)
    print(f"wrote {out_path}: {len(unattend_payload)}-byte answer file at cluster 2 "
          f"and {len(script_payload)}-byte script at cluster "
          f"{script_cluster}, checksum {checksum:#04x}")
    return 0


if __name__ == "__main__":
    sys.exit(main())