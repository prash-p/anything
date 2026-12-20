#!/bin/sh
# Installs Anything from an unpacked release archive.
#
#   ./install.sh              install for the current user, under ~/.local
#   sudo ./install.sh --system   install for all users, under /usr/local
#   ./install.sh --uninstall  remove it again (add --system for /usr/local)
set -eu

here=$(CDPATH= cd -- "$(dirname -- "$0")" && pwd)
prefix="${HOME}/.local"
action=install
for arg in "$@"; do
    case "$arg" in
        --system) prefix=/usr/local ;;
        --prefix=*) prefix=${arg#--prefix=} ;;
        --uninstall) action=uninstall ;;
        -h|--help) sed -n '2,6p' "$0" | sed 's/^# \{0,1\}//'; exit 0 ;;
        *) echo "install.sh: unknown option $arg" >&2; exit 2 ;;
    esac
done

bin="$prefix/bin"
apps="$prefix/share/applications"
icons="$prefix/share/icons/hicolor"
sizes="16 32 48 64 128 256 512"

refresh() {
    if command -v update-desktop-database >/dev/null 2>&1; then
        update-desktop-database "$apps" >/dev/null 2>&1 || true
    fi
    if command -v gtk-update-icon-cache >/dev/null 2>&1; then
        gtk-update-icon-cache -q -t "$icons" >/dev/null 2>&1 || true
    fi
}

if [ "$action" = uninstall ]; then
    # Anything may be running in the background, and may start at login.
    if [ -x "$bin/anything" ]; then
        "$bin/anything" --quit >/dev/null 2>&1 || true
    fi
    rm -f "${XDG_CONFIG_HOME:-$HOME/.config}/autostart/anything.desktop"
    rm -f "$bin/anything" "$bin/anything-cli" "$apps/anything.desktop"
    for size in $sizes; do
        rm -f "$icons/${size}x${size}/apps/anything.png"
    done
    refresh
    echo "Anything was removed from $prefix."
    echo "Your settings and index are kept; delete them with:"
    echo "  rm -rf ~/.config/anything ~/.local/share/anything"
    exit 0
fi

install -d "$bin" "$apps"
# A running Anything is asked to stop, so that the new one takes over.
if [ -x "$bin/anything" ]; then
    "$bin/anything" --quit >/dev/null 2>&1 || true
fi
install -m 755 "$here/anything" "$here/anything-cli" "$bin/"
# The menu entry starts the program by its full path, so it also works when
# $bin is not on the PATH of the desktop session.
sed "s|^Exec=anything\$|Exec=\"$bin/anything\"|" "$here/anything.desktop" > "$apps/anything.desktop"
chmod 644 "$apps/anything.desktop"
for size in $sizes; do
    install -d "$icons/${size}x${size}/apps"
    install -m 644 "$here/icons/anything-$size.png" "$icons/${size}x${size}/apps/anything.png"
done
refresh

echo "Anything is installed in $prefix."
# A window on an X11 display needs this library for the keyboard, and not
# every system has it. (Under Wayland the window does without.)
has_x11_keyboard() {
    if command -v ldconfig >/dev/null 2>&1 &&
        ldconfig -p 2>/dev/null | grep -q 'libxkbcommon-x11\.so'; then
        return 0
    fi
    for dir in /usr/lib /usr/lib64 /usr/local/lib /lib /lib64 /usr/lib/*-linux-gnu*; do
        for lib in "$dir"/libxkbcommon-x11.so*; do
            [ -e "$lib" ] && return 0
        done
    done
    return 1
}
if ! has_x11_keyboard; then
    echo
    echo "Note: the library libxkbcommon-x11 was not found. Anything needs it for"
    echo "its window on an X11 display (not under Wayland). Install it with one of:"
    echo "  sudo apt install libxkbcommon-x11-0     (Debian, Ubuntu, Mint)"
    echo "  sudo dnf install libxkbcommon-x11       (Fedora)"
    echo "  sudo pacman -S libxkbcommon-x11         (Arch)"
    echo "  sudo zypper install libxkbcommon-x11-0  (openSUSE)"
    echo
fi
case ":$PATH:" in
    *":$bin:"*) echo "Start it from your application menu or run: anything" ;;
    *) echo "Start it from your application menu or run: $bin/anything"
       echo "(add $bin to your PATH to run it by name)" ;;
esac
