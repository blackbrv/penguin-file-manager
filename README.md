# Penguin File Manager

A file manager for Linux, written in Rust with GTK 4 and libadwaita. It looks, feels and works like GNOME Files (Nautilus), and can be themed.

## Install

### Arch Linux, CachyOS, Manjaro

```sh
cd packaging && makepkg -si
```

### Any distro

Needs Rust 1.92+, GTK 4.14+, libadwaita 1.5+ and gnome-autoar (Ubuntu 24.04, Debian 13, Fedora 40 or newer).

```sh
# Debian, Ubuntu
sudo apt install build-essential pkg-config libgtk-4-dev libadwaita-1-dev libgnome-autoar-0-dev libglib2.0-dev-bin gvfs-backends
# Fedora
sudo dnf install gcc make gtk4-devel libadwaita-devel gnome-autoar-devel glib2-devel gvfs
# openSUSE
sudo zypper install gcc make gtk4-devel libadwaita-devel gnome-autoar-devel glib2-devel gvfs

make
sudo make install        # to /usr/local; `sudo make uninstall` removes it
```

Most distros ship an older Rust; get a current one from <https://rustup.rs>.

To build a package instead: `cargo install cargo-deb && cargo deb`, or `cargo install cargo-generate-rpm && cargo build --release && cargo generate-rpm`.

### Make it the default

```sh
xdg-mime default org.penguin.FileManager.desktop inode/directory
```

Optional extras: `sushi` (previews with <kbd>Space</kbd>), `bubblewrap` (sandboxed thumbnailers), `ffmpegthumbnailer` (video thumbnails), `gvfs-smb`, `gvfs-mtp`.

## Customize

It follows the system's light or dark mode. In Preferences (<kbd>Ctrl</kbd>+<kbd>,</kbd>) you can choose light or dark, one of 21 themes from a gallery of previews, an accent color, the density, the window buttons (style, side, or your own picture for each), and the sidebar's side and entries.

A GTK theme in `~/.config/gtk-4.0/gtk.css` is ignored, as it would override these choices. To use it anyway, put `@import url("../gtk-4.0/gtk.css");` at the top of the stylesheet below.

For anything else, write GTK CSS in `~/.config/penguin-file-manager/style.css`. It applies as soon as you save:

```css
window { font-family: monospace; }
.navigation-sidebar { background: #2e3440; }
```

Settings are in `settings.ini` in the same folder. Scripts go in `~/.local/share/nautilus/scripts` (shared with Nautilus), and templates in your Templates folder.

## Differences from Nautilus

- No support for Nautilus extensions, and no translations yet.
- Search walks folders instead of using the desktop's search index.
- Starred files are kept separately from the ones in Nautilus.
- Batch rename has no photo or music tags, and Properties has no audio or video page.

## Develop

`cargo run`, `make check`. License: GPL-3.0-or-later. The styles and some icons come from Nautilus.
