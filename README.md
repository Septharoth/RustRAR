# RustRAR

A free, open source archive manager for Windows and Linux, written in Rust. It works the way WinRAR does: the same kind of
window, the same commands and switches, the same place in Explorer's menu. There is no trial period, and nothing to buy.

![The main window, showing the contents of an archive](docs/window-light.png)

|  | Formats |
|---|---|
| **Open, test, extract** | RAR (RAR4 and RAR5 with solid, encrypted and split archives; other versions are untested), ZIP, 7Z, TAR, GZ, BZ2, XZ, ZST, LZ4, LZ, Z, CAB, ARJ, LZH, ISO, DEB/AR, CPIO, UUE, and self-extracting programs |
| **Create, change** | 7Z, ZIP, TAR (plain, GZ, BZ2, XZ, ZST, LZ4), single GZ, BZ2, XZ, ZST, LZ4 and LZ files |

RustRAR opens `.rar` files but does not create them. [Here is why.](#why-rustrar-does-not-create-rar-files)

## What it does

- Browse archives like folders, also archives inside archives. Drag files in and out, copy and paste them, rename,
  delete, view, or edit a file in place and have the archive updated.
- AES-256 encryption, of file names too in 7Z. Saved passwords are encrypted by Windows for your account (on Linux they aren't saved).
- Split archives, solid archives, comments, profiles, favorites, wizard, benchmark, conversion between formats.
- Search for text or bytes inside archives, in several encodings.
- Self-extracting programs with title, text, license, destination, and a program to run afterwards.
- Repair of damaged archives. Recovery data is saved as standard PAR2 next to an archive of any format, so it protects
  ZIP and 7Z files as well, and other programs can use it.
- A dark theme, sharp text on every screen, and long paths.
- Safe extraction: files can't escape the destination folder, links can't point out of it, and files from a downloaded
  archive keep Windows' "from the internet" mark.

### Speed

Measured on one computer (24 threads, Windows 10) with 248 MB of source code and programs in 1,254 files, against
WinRAR 5.91, which is not its newest version. Your numbers will differ.

| | Time | Size |
|---|---:|---:|
| Extract a RAR5 archive: **RustRAR** | **1.2 s** | |
| Extract a RAR5 archive: WinRAR | 1.7 s | |
| Create, fast: **RustRAR** 7Z `-m1` | **1.5 s** | 35.4 MB |
| Create, normal: WinRAR RAR5 `-m3` | 3.8 s | 36.7 MB |
| Create, best: WinRAR RAR5 solid `-m5` | 4.8 s | 33.5 MB |
| Create, normal: RustRAR 7Z `-m3` | 9.9 s | **29.8 MB** |

At the normal level RustRAR takes longer than WinRAR and makes smaller archives. Choose "Fastest", or Zstandard as the
method, when time matters more.

## Install

Download the setup program or the portable ZIP from the [releases](https://github.com/Septharoth/RustRAR/releases), for
64-bit Windows, or [build them](#build) with one command. The programs are not signed, so Windows may warn that it doesn't
know the publisher.

Setup installs for your account and needs no administrator. Afterwards choose which kinds of files RustRAR should open,
and whether it should be in Explorer's menu. In the portable version, put an empty file named `RustRAR.json` next to the
programs to keep the settings there too.

## Linux

Download `rustrar-<version>-linux-x86_64.tar.gz` from the [releases](https://github.com/Septharoth/RustRAR/releases),
unpack it and run `./install.sh`. It installs for your account only, without root: the programs go to `~/.local/bin`,
with a menu entry, the icon, and "Extract here", "Extract to a folder" and "Add to archive" in the right-click menu of
Nemo and Nautilus (there under Scripts). `./uninstall.sh` removes what it installed. An `arm64` package is built the
same way, but nobody has run it on an ARM computer yet.

It runs on systems with glibc 2.35 or newer (Ubuntu 22.04, Linux Mint 21, and later). The window needs OpenGL or
Vulkan, the XDG desktop portal for its file dialogs, and on X11 the library `libxkbcommon-x11` (package
`libxkbcommon-x11-0` on Debian, Ubuntu and Mint); without it, the window says so through `zenity` or `kdialog`, where
one is installed.

What is different from Windows:

- RustRAR doesn't make itself the default program for any kind of file. Choose it under "Open with" in your file manager.
- Passwords aren't saved. New self-extracting archives can be made on Windows only for now; one that exists can still
  be changed, and keeps the Windows program inside it.
- Dropping files onto the window works under X11, not yet under Wayland. Copying and pasting files uses the X11
  clipboard; under Wayland it depends on XWayland, which hasn't been tried.
- Files copied out of an archive can be pasted only while RustRAR is still open.
- File permissions are restored, but never beyond your umask and never setuid or setgid. Owners are left as they are.
- Files can't be dragged out of the window. Use "Extract to" instead.
- A backslash in a file name is stored as it is when adding, but read as a folder sign when unpacking, as Windows
  tools write it: `a\b` comes out as `b` in a folder `a`. On the command line, a path that doesn't exist as typed is
  read the Windows way too, so `docs\` means the folder `docs`.
- Names that aren't valid UTF-8 are unpacked byte for byte, but the window leaves such files out of its lists and
  refuses them when chosen, and they can't be added.
- On GNOME with Wayland the window's title bar is plain and shows no name.

To build the package yourself: Rust 1.95 or newer and a C compiler (`build-essential` on Debian and Ubuntu), then
`sh tools/package.sh`. It stops if the programs would need a glibc newer than 2.35, which happens when you build on a
newer system; build on Ubuntu 22.04 or set `MAX_GLIBC` to accept your own.

## Command line

`rustrar` takes the commands and switches of `rar`:

```
rustrar a -r -m5 -hpsecret backup.7z Documents\      add a folder, encrypted with its names
rustrar x photos.rar D:\Photos\                      extract with full paths
rustrar t *.rar                                      test
rustrar a -v100m -rr10 big.zip video.mkv             100 MB volumes, 10% recovery data
rustrar convert old.rar new.7z                       convert
rustrar ?                                            everything else
```

A switch that RustRAR can't honour is refused with a message, not ignored. The exit codes are those of `rar`.

## Why RustRAR does not create .rar files

WinRAR's license says that its code may not be used or reverse engineered to re-create the RAR compression algorithm,
"which is proprietary, without written permission". RustRAR contains no code from RARLAB. It reads RAR through [rars](https://crates.io/crates/rars), an
independent library. Yet parts of what is publicly known about the format came from taking WinRAR apart, which its
license doesn't allow either. Reading other people's archives is one thing; offering a RAR compressor on that basis is
one we would rather not do. So the parts of `rars` that write are left out of the build, and `.rar` files are never
changed.

What to use instead: 7Z compresses as well or better and encrypts names, and ZIP opens everywhere.

## What is missing

Compared with WinRAR:

- Creating, changing or locking `.rar` files.
- Repair with RAR's own recovery records and `.rev` volumes. A damaged `.rar` can be restored with PAR2 data made by
  RustRAR beforehand; otherwise the files that are still readable are saved to a new archive.
- NTFS streams, file owners and permissions, hard links as links, several versions of a file in one archive.
- Comments in 7Z archives (ZIP has them), and self-extracting archives in volumes.
- Quantum compression in CAB files, UDF disk images, spanned ZIP archives over 4 GB.
- Sending archives by email, turning the computer off afterwards, translations of the program.
- Explorer hides the menu entries when more than 100 files are selected. Select them in RustRAR's own window then.

The code is written to build on macOS as well, but **nobody has tried that yet**.

## Build

You need [Rust](https://rustup.rs) 1.95 or newer and, on Windows, the Visual Studio C++ build tools.

```
powershell -ExecutionPolicy Bypass -File tools\package.ps1
```

This puts the setup program and the portable ZIP in `dist`. For development, `cargo run -p rustrar-gui` and
`cargo test --workspace` are enough.

| | |
|---|---|
| `crates/core` | reading, writing, extracting, repairing; no user interface |
| `crates/cli` | `rustrar` |
| `crates/gui` | `rustrar-gui`, the window |
| `crates/sfx` | the modules that self-extracting archives start with |

## License

[MIT](LICENSE). RustRAR is not affiliated with win.rar GmbH or RARLAB. WinRAR and RAR are their trademarks.
