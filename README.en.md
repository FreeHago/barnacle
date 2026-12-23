# Barnacle

[Українська](README.md) · **English**

[![Tests](https://github.com/FreeHago/barnacle/actions/workflows/tests.yml/badge.svg)](https://github.com/FreeHago/barnacle/actions/workflows/tests.yml)
[![Release](https://img.shields.io/github/v/release/FreeHago/barnacle)](https://github.com/FreeHago/barnacle/releases/latest)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue)](LICENSE)

Writes USB sticks in bulk: plug one in, wait for green, take it out, plug in the next.

![Barnacle window while writing](docs/screenshot-en.png)

*Screenshot with simulated sticks, real ones are slower.*

## Installation

Ready files are in [Releases](https://github.com/FreeHago/barnacle/releases/latest). The program comes
in English and Ukrainian. Both share the same settings, and installing one replaces the other.

- **Mac** (Apple Silicon, M1 and newer): open `Barnacle-English.dmg` and drag Barnacle to Applications.
  If macOS refuses to open it because the developer is unknown: System Settings → Privacy & Security →
  “Open Anyway”.
- **Windows:** open `Barnacle-English-Setup.exe`. A shortcut appears on the desktop and in the Start menu.
  If Windows shows a blue window: “More info” → “Run anyway”.

To update, close the program and install the new version over the old one. Settings are kept.

## How to use

1. Add the correct files, a folder or a sample stick.
2. Choose what to do with the sticks:
   - **Erase and write:** formats as FAT32 and writes the files.
   - **Just write:** adds files without formatting. Files that are already there and identical are skipped,
     changed ones are overwritten, everything else stays. The stick must be FAT32.
   - **Compare and fix:** checks the content of every file and replaces only those that differ. No formatting.
3. Press “Start” and plug in sticks. Each one is handled by itself, independently of the others.

| Tile | Meaning |
|---|---|
| Yellow, filling up | Working, do not remove |
| Green | Done, all is well (2 seconds) |
| Blue, “Remove disk” | Already ejected from the system, take it out |
| Red | Error, put the stick aside |
| Grey | The program leaves this stick alone or is looking for its disk |

Click a tile to see the log of that port only. Port numbers are set in “Settings”: “Assign ports one by one”,
then plug in card readers or sticks in the order 1, 2, 3… Readers do not need a card for this. It is done once:
the numbers are saved and stay correct even if the whole hub moves to another socket.

The console on the right shows what is happening: connected disks, every step of writing, errors.
The same goes to `barnacle.log`, its path is in the first lines of the console.

“Quick compare” checks names, sizes and the start, middle and end of every file. It takes seconds instead
of minutes, but misses damage elsewhere in a file.

After writing, the tile shows how fast the stick is: “Slow” (below 20 MB/s), “Medium” or “Fast” (from 35 MB/s).
The limits can be changed in “Settings”. There is no grade if less than 40 MB was written. Sticks in one hub
share its speed, so check a doubtful one separately.

SD cards work the same way: an empty card reader is left alone until a card is inserted. The reader can stay
plugged in, just change the cards.

If a port has a stick but its disk is not visible, the program reconnects it up to three times. A stick the
computer does not notice at all (contact, power, fault) cannot be fixed by the program.

On a Mac the administrator password can be entered just once: “Settings” → “Do not ask for the password”.
The program puts a copy of itself into `/Library/PrivilegedHelperTools` and a rule `/etc/sudoers.d/barnacle`
that lets only this copy run without a password. After that any program of this user can write to USB sticks
directly, so better not to enable it on a shared computer. It is turned off in the same place. Turn it off
before deleting Barnacle.

**Warning.** In “Erase and write” mode the program erases, without asking, every USB stick plugged in after the
start, unless it is larger than the size in the settings. It does not touch what was plugged in before the start,
internal disks or the system disk.

## Building

- macOS: `scripts/build-macos.sh`
- Windows: `scripts/build-windows.sh` (needs Docker)

Both build the Ukrainian and the English version into `dist/`. The language is chosen at build time with
`--features english`.

## Tests

`tests/run.sh` runs them in a Docker container without network or access to the computer's disks. Image files
stand in for sticks, and the result is checked by third-party `fsck.vfat` and `mtools`. Access to real sticks
(`src/platform/macos.rs`, `src/platform/windows.rs`) is not covered.

## License

[MIT](LICENSE). The `vendor/fatfs` library has its [own MIT license](vendor/fatfs/LICENSE.txt).
