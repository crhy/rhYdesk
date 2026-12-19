#!/usr/bin/env python3
"""make-seed-image.py (task rd47): build the floppy the Windows installer
reads its autounattend.xml from.

Windows Setup looks for autounattend.xml on removable media, and a QEMU
floppy is the simplest removable disk. bigboy has no mtools and no mkdosfs
(no root, no packages), so the image is written here: a plain FAT12 1.44 MiB
floppy holding exactly one file, autounattend.xml, stored with its long name
(LFN 41h entries plus the 8.3 entry the checksum belongs to) so the installer
matches the exact documented file name.

Usage: make-seed-image.py UNATTEND_XML OUT.img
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


def verify(out_path: str, payload: bytes) -> None:
    """Read the written image back and check what fastfat depends on."""
    with open(out_path, "rb") as handle:
        image = handle.read()
    assert len(image) == FLOPPY_SECTORS * SECTOR, "image is not exactly 1.44 MiB"
    boot = image[:SECTOR]
    assert boot[19:21] == FLOPPY_SECTORS.to_bytes(2, "little"), "BPB total sectors"
    assert boot[24:28] == (18).to_bytes(2, "little") + (2).to_bytes(2, "little"), "BPB geometry"
    assert boot[28:36] == b"\x00" * 8, "BPB hidden/total32 must stay zero"
    assert boot[510:512] == b"\x55\xAA", "boot sector signature"
    assert image[DATA_START * SECTOR:DATA_START * SECTOR + len(payload)] == payload, "payload misplaced"
    root_start = (RESERVED_SECTORS + 2 * FAT_SECTORS) * SECTOR
    root = image[root_start:root_start + ROOT_SECTORS * SECTOR]
    segments = []
    sfn = None
    for offset in range(0, len(root), 32):
        entry = root[offset:offset + 32]
        if entry[0] in (0x00, 0xE5):
            continue
        if entry[11] == 0x0F:
            assert entry[26:28] == b"\x00\x00", \
                "LFN reserved bytes 26-27 are not zero; fastfat rejects the entry"
            spans = (list(range(1, 11, 2)) + list(range(14, 26, 2))
                     + list(range(28, 32, 2)))
            chars = b"".join(entry[a:a + 2] for a in spans)
            assert len(chars) == 26, "LFN segment does not carry 13 characters"
            segments.append((entry[0] & 0x1F, bool(entry[0] & 0x40), entry[13], chars))
        elif sfn is None:
            sfn = entry
    assert sfn is not None, "no 8.3 entry"
    expected = lfn_checksum(sfn[0:11])
    assert all(seq_checksum == expected for _, _, seq_checksum, _ in segments), \
        "LFN checksum does not match the 8.3 entry"
    # Rebuild the name the way fastfat does: segments in ordinal order, the
    # last one stopped at its first NUL. An embedded NUL in a non-final
    # segment is what broke the previous 11-character chunking.
    name = ""
    for ordinal, last, _, chars in sorted(segments):
        name += chars.decode("utf-16-le")
        if last:
            break
    assert name.split("\x00")[0] == "autounattend.xml", f"LFN name mismatch: {name!r}"
    assert int.from_bytes(sfn[28:32], "little") == len(payload), \
        "8.3 entry file size does not match the answer file"
    assert int.from_bytes(sfn[26:28], "little") == 2, "entry does not point at cluster 2"
    fat = image[RESERVED_SECTORS * SECTOR:RESERVED_SECTORS * SECTOR + 2 * FAT_SECTORS * SECTOR]
    # The reserved first FAT entry's low byte is the media descriptor. A FAT
    # reader validates this before it trusts the volume -- and before it will
    # look at any long name -- so a wrong value here is rejected wholesale.
    assert fat[0] == boot[21], \
        "FAT[0] low byte is not the media descriptor; the volume reads as non-MSDOS"
    cluster, hops = 2, 0
    while cluster < 0xFF8 and hops < DATA_CLUSTERS:
        window = int.from_bytes(fat[cluster * 3 // 2:cluster * 3 // 2 + 2], "little")
        nxt = (window >> (4 if cluster % 2 else 0)) & 0xFFF
        assert nxt != 0, f"broken FAT chain at cluster {cluster}"
        cluster, hops = nxt, hops + 1
    assert cluster >= 0xFF8, "FAT chain does not terminate"


def main() -> int:
    if len(sys.argv) != 3:
        print(__doc__.strip().splitlines()[-1], file=sys.stderr)
        return 2
    unattend_path, out_path = sys.argv[1], sys.argv[2]
    with open(unattend_path, "rb") as handle:
        payload = handle.read()
    if not payload:
        print("answer file is empty", file=sys.stderr)
        return 1

    name83 = short_name("autounattend.xml")
    checksum = lfn_checksum(name83.encode("ascii"))
    clusters_needed = (len(payload) + SECTOR - 1) // SECTOR
    if clusters_needed > DATA_CLUSTERS:
        print("answer file does not fit the floppy", file=sys.stderr)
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

    # FATs: clusters 0 and 1 are reserved, the file chain starts at cluster 2
    # and ends with the 0xFF8 end-of-chain marker. The reserved first entry's
    # low byte carries the media descriptor (0xF0 for this 1.44 MiB floppy),
    # exactly what DOS/mformat write and what a FAT reader validates: with
    # 0xF8 there the volume is rejected as "non-MSDOS" before its long names
    # are ever looked at.
    fat = bytearray(2 * FAT_SECTORS * SECTOR)
    set_fat12(fat, 0, 0xFF0)
    set_fat12(fat, 1, 0xFFF)
    for cluster in range(2, 2 + clusters_needed - 1):
        set_fat12(fat, cluster, cluster + 1)
    set_fat12(fat, 1 + clusters_needed, 0xFF8)
    fat_start = RESERVED_SECTORS * SECTOR
    image[fat_start:fat_start + len(fat)] = fat

    # Root directory: the LFN entries first (last chunk first), then the 8.3
    # entry; the remaining 221 entries stay zero (unused, not 0xE5).
    root = bytearray(ROOT_SECTORS * SECTOR)
    directory = lfn_entries("autounattend.xml", checksum)
    directory.append(short_entry(name83, 2, len(payload)))
    for index, entry in enumerate(directory):
        root[index * 32:(index + 1) * 32] = entry
    root_start = (RESERVED_SECTORS + 2 * FAT_SECTORS) * SECTOR
    image[root_start:root_start + len(root)] = root

    # The answer file itself, one sector per cluster.
    data_start = DATA_START * SECTOR
    image[data_start:data_start + len(payload)] = payload

    with open(out_path, "wb") as handle:
        handle.write(image)
    verify(out_path, payload)
    print(f"wrote {out_path}: {len(payload)}-byte answer file in "
          f"{clusters_needed} cluster(s), checksum {checksum:#04x}")
    return 0


if __name__ == "__main__":
    sys.exit(main())