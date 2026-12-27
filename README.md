# Cartouche

A small, fast, flicker-free image viewer for Linux (X11), in Rust with no GUI toolkit.

In priority order, it aims for:

1. the shortest time from launch to the image on screen;
2. no flicker or jank: only complete, correctly sized, oriented and colour-managed frames are
   ever shown;
3. a minimal interface: the window is the image, and state goes in the title.

On the development machine an image is on screen in about 140 ms from launch, most of it the
window manager mapping the window ([docs/perf-baseline.md](docs/perf-baseline.md)).

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/odclcslkrpb5k/cartouche/main/install.sh | bash
```

This installs the latest release into `~/.local` and needs no root. It copies three files: the
program (`~/.local/bin/cartouche`), its desktop file, and its icon. Release binaries are built
on Ubuntu 26.04 (x86_64), and the installer refuses other systems rather than leave you a
program that won't start; it checks every download against the release's checksums.

The installer takes these options as environment variables before `bash`, for example
`curl ... | CARTOUCHE_PREFIX=/opt/cartouche bash`:

| Variable | Effect |
|---|---|
| `CARTOUCHE_VERSION=<hash>` | Install a specific release (they are named by commit) instead of the latest. |
| `CARTOUCHE_PREFIX=<dir>` | Install under `<dir>` instead of `~/.local`. |
| `CARTOUCHE_ANY_OS=1` | Skip the Ubuntu 26.04 check. |

It never changes your default applications. To make Cartouche the default image viewer, run the
`xdg-mime default ...` line it prints. To uninstall, remove the three files it lists.

## Use

```sh
cartouche photo.jpg            # Left and Right then step through its folder
cartouche a.png b.png c.gif    # or through the files given
cartouche                      # the window opens on the logo: nothing to show
cartouche --from-clipboard     # the image on the clipboard
```

| Keys and mouse | Action |
|---|---|
| Right, Left, Page Down, Page Up | next or previous image (Right and Left pan when zoomed) |
| Home, End | first or last image |
| `0`, Shift+F | fit the window (never enlarged) |
| `1` | actual size, about the pointer |
| wheel, `+`, `-` | zoom about the pointer |
| drag, arrows | pan when zoomed |
| `f`, F11, double-click | fullscreen on or off; Escape leaves it |
| `m`, `v` | flip horizontally, vertically |
| `r`, `R` | rotate clockwise, counter-clockwise |
| `t` | tile a small image (textures, patterns) |
| Ctrl+C | copy the image as shown (an animation's frame showing), at full size, to the clipboard |
| Ctrl+V | show the image on the clipboard |
| Space | pause or play an animation |
| `.`, `,` | step an animation forwards or backwards |
| `q`, `w`, Ctrl+Q, Ctrl+W | close |

Drop a file on the window to open it (Left and Right then step through its folder). The title
shows the name, the size, the zoom, `3/12` within the folder, and `paused 3/17` for a
paused animation. Nothing is ever drawn over the image.

Formats: JPEG, PNG and APNG, GIF, WebP (still and animated), AVIF, JPEG XL (still and animated), TIFF, BMP, ICO and CUR, TGA, QOI,
PNM, SVG and SVGZ, PSD and PSB, XCF, and camera raw files (the picture the camera put in them). HEIC (still and animated), if it is built in ([Building](#building)). Files are recognised by their content, not their extension.

### Configuration

`~/.config/cartouche/config` (or under `$XDG_CONFIG_HOME`), one `key = value` a line:

| Key | Default | Meaning |
|---|---|---|
| `min_width`, `min_height` | `128` | the smallest window, in pixels; blank for no floor on that axis |
| `background` | `#000000` | the colour around the image |
| `transparency` | `checker` | what shows through transparent pixels: `checker`, `#rrggbb`, or an image file tiled from the image's corner (an absolute path or `~/...`) |
| `tile_max` | `1024x1024` | the largest image `t` tiles |

A line that can't be read leaves every setting at its default, and the title says which line.

## Building

Everything builds and is checked in a pinned container, so a workstation needs only Docker:

```sh
./check            # the gate: every check, then the release build stamped as passing
./dev tools/quick  # format, lint and test while working
tools/install      # install this checkout's build into ~/.local (--uninstall to remove)
```

HEIC is a build option, off by default: its pictures are HEVC, which is covered by patents in many
countries, and this project's licence gives no right to any of them. `cargo build --release -p cartouche` leaves it out, and
`--features heic` adds it. The commands above build with it.

[docs/plan.md](docs/plan.md) is the design and its decisions; [CLAUDE.md](CLAUDE.md) lists the
tools.

Licence: MIT ([LICENSE](LICENSE)). Third-party crates and their licences:
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
