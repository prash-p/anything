#!/bin/bash
# Starts an AppImage of Anything the way its user does, and looks at what
# is in it, what it does, and what it takes itself for.
#
#   scripts/linux/appimage-test.sh <AppImage> <folder for what the programs said>
#
# <AppImage> is what packaging/linux/appimage.sh writes. Everything happens
# with a home, files, an index and a folder for temporary files of its own.
# The image is started both ways that an AppImage starts: mounted, which
# takes FUSE and is left out, and said to be, where this computer has none;
# and unpacking itself, as it does for its user in such a place. For that
# the program is started the way it is when its user signs in, in the
# background, which takes no screen.
#
# Then, where there are Xvfb and xdotool, the image is started on a screen
# of its own, and has to show its window there: as this computer is, and
# once more as a computer that is without the X11 half of the keyboard
# library, which is what the libraries in the image are for. The second
# time takes the rights to put something in the place of a file of the
# system for one program (root, or sudo without a password), and is left
# out, and said to be, without them.
set -u

image=$(readlink -f "${1:?the AppImage}")
out=${2:?where to put what the programs said}
mkdir -p "$out"
out=$(cd "$out" && pwd)
root=$(cd "$(dirname "$0")/../.." && pwd)
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
work=$(mktemp -d)
failures=0

say() { printf '\n== %s\n' "$*"; }
ok() { echo "ok: $*"; }
bad() {
    echo "::error::$*"
    failures=$((failures + 1))
}
warn() { echo "::warning::$*"; }
check() {
    local what=$1
    shift
    if "$@"; then ok "$what"; else bad "not so: $what"; fi
}
# within <seconds> <command>...: try until it succeeds.
have() {
    local tool
    for tool in "$@"; do
        command -v "$tool" > /dev/null || {
            echo "   (there is no $tool here)"
            return 1
        }
    done
}
within() {
    local seconds=$1 n=0
    shift
    until "$@"; do
        n=$((n + 1))
        [ "$n" -ge "$((seconds * 5))" ] && return 1
        sleep 0.2
    done
}
# ours <command>...: run with a home of its own, so that nothing of whoever
# runs this is read or written, and without a screen.
ours() {
    env -u DISPLAY -u WAYLAND_DISPLAY HOME="$work/home" XDG_DATA_HOME="$work/xdg-data" \
        XDG_CONFIG_HOME="$work/xdg-config" TMPDIR="$work/tmp" "$@"
}
# The processes that run the program from the image, whichever way the
# image was started.
processes() { pgrep -f "^$work/tmp/[^ ]*/usr/bin/anything --data-dir $data" | tr '\n' ' '; }
stopped() { [ -z "$(processes)" ]; }
finish() {
    pkill -f "^$work/tmp/[^ ]*/usr/bin/anything " 2>/dev/null
    rm -rf "$work"
    echo
    if [ "$failures" -gt 0 ]; then
        echo "$failures things were not as they should be"
        exit 1
    fi
    echo "all is as it should be"
    exit 0
}

mkdir -p "$work/home/Applications" "$work/home/bin" "$work/tmp" "$work/files"
copy="$work/home/Applications/Anything.AppImage"
cp "$image" "$copy"
chmod 755 "$copy"
ln -s "$copy" "$work/home/bin/anything-cli"
echo "The walrus exhibition opens in March." > "$work/files/notes.txt"

say "What is in the image"
(cd "$work" && ours "$copy" --appimage-extract > /dev/null 2>&1) || bad "the image could not be unpacked"
inside="$work/squashfs-root"
for file in AppRun usr/bin/anything usr/bin/anything-cli; do
    check "$file is there, to be run" test -x "$inside/$file"
done
for file in anything.desktop anything.png usr/share/applications/anything.desktop \
    usr/share/icons/hicolor/256x256/apps/anything.png usr/share/doc/anything/LICENSE; do
    check "$file is there" test -f "$inside/$file"
done
check "the icon for file managers is the icon" test "$(readlink "$inside/.DirIcon")" = anything.png
check "the menu entry names the version" grep -qx "X-AppImage-Version=$version" "$inside/anything.desktop"
if command -v desktop-file-validate > /dev/null; then
    check "the menu entry is one" desktop-file-validate "$inside/anything.desktop"
fi
# What describes the application to the catalogues.
metainfo="$inside/usr/share/metainfo/io.github.prash_p.anything.appdata.xml"
check "the description for catalogues is there" test -f "$metainfo"
check "and names the version" grep -q "<release version=\"$version\" date=\"[0-9-]*\">" "$metainfo"
if command -v appstreamcli > /dev/null; then
    check "and is one" appstreamcli validate-tree --no-net "$inside"
fi

say "The libraries that came along"
libraries="$inside/usr/lib/anything"
check "there is a list of them" test -f "$libraries/families"
listed=$(sed 's/#.*//' "$libraries/families" 2> /dev/null | tr -s ' \t\n' '\n\n\n' | sed '/^$/d')
check "which names the X11 half of the keyboard library last in its family" \
    grep -q "libxkbcommon\.so\.0 libxkbcommon-x11\.so\.0\$" "$libraries/families"
check "every library on the list is in the image, and no other" test \
    "$(echo "$listed" | sort)" = "$(find "$inside" -name '*.so*' -printf '%P\n' | sed -n 's|^usr/lib/anything/||p' | sort)"
check "none is a library that every desktop has, and that is tied to it" test -z \
    "$(find "$inside" -name '*.so*' -printf '%f\n' | grep -E '^(libc|libm|libstdc\+\+|libgcc_s|libX11|libX11-xcb|libxcb|libGL|libEGL|libGLX|libwayland-client|libdrm|libfontconfig|libfreetype)\.so')"
if command -v dpkg-query > /dev/null; then
    check "their licences came along" test -n "$(ls "$inside/usr/share/doc/anything/licences" 2> /dev/null)"
fi
# The way the program loads them where the system has none: by their
# files, in their order. Each has to find what it needs.
if command -v python3 > /dev/null; then
    check "they can be loaded, in the order of the list" python3 -I -c '
import ctypes, sys
for name in sys.argv[2:]:
    ctypes.CDLL(sys.argv[1] + "/" + name, mode=ctypes.RTLD_GLOBAL)
' "$libraries" $listed
fi
rm -rf "$inside"

# way <mounted|unpacked>: start the image that way and look.
way() {
    local how=$1 unpacked=false
    data="$work/data-$how"
    if [ "$how" = unpacked ]; then
        export APPIMAGE_EXTRACT_AND_RUN=1
        unpacked=true
    else
        unset APPIMAGE_EXTRACT_AND_RUN
    fi

    say "$how: both programs say which version they are"
    check "the application" test "$(ours "$copy" --version)" = "anything $version"
    check "the command line tool, through a link by its name" \
        test "$(ours "$work/home/bin/anything-cli" --version)" = "anything-cli $version"

    say "$how: the command line tool indexes and finds"
    ours "$work/home/bin/anything-cli" --data-dir "$data" index "$work/files" \
        > "$out/$how-index.txt" 2>&1 || bad "indexing failed"
    check "a word in a file is found" grep -q "notes.txt" \
        <<< "$(ours "$work/home/bin/anything-cli" --data-dir "$data" search walrus 2>&1)"

    say "$how: the application, started in the background"
    (cd "$work" && ours "$copy" --data-dir "$data" --background --verbose \
        > "$out/$how-program.txt" 2>&1) &
    took_note() { grep -q "updates: installed as" "$out/$how-program.txt"; }
    if ! within 60 took_note; then
        cat "$out/$how-program.txt"
        bad "the application did not start"
        return
    fi
    grep "updates: installed as" "$out/$how-program.txt" | sed 's/^/   /'
    check "it takes itself for this image, to be replaced where it is" \
        grep -qF "installed as AppImage(Image { path: \"$copy\", unpacked: $unpacked })" \
        "$out/$how-program.txt"
    local program
    program=$(processes | cut -d' ' -f1)
    check "it runs" test -n "$program"

    # A document arrives: the program reads it in a process of its own,
    # which stands for every program that it starts.
    cp "$root/crates/anything-core/tests/fixtures/sample.docx" "$work/files/arrived-$how.docx"
    local child="" n
    for n in $(seq 400); do
        child=$(pgrep -P "${program:-0}" | head -n 1)
        [ -n "$child" ] && break
        sleep 0.05
    done
    if [ -n "$child" ] && [ -r "/proc/$child/environ" ]; then
        check "what it starts is not told about the image" test -z \
            "$(tr '\0' '\n' < "/proc/$child/environ" | grep -E '^(APPIMAGE|APPDIR|ARGV0|OWD)=')"
        check "nor given a hold on where the image is mounted" test -z \
            "$(find "/proc/$child/fd" -lname "$work/tmp/*" 2> /dev/null)"
    else
        warn "$how: no process that the application started was seen"
    fi
    found() { ours "$work/home/bin/anything-cli" --data-dir "$data" search "arrived-$how" 2>&1 | grep -q "arrived-$how.docx"; }
    check "and the document is found" within 30 found

    say "$how: a second start reaches the first, and stops it"
    check "asked to quit" ours "$copy" --data-dir "$data" --quit
    check "the application ends" within 30 stopped
    if [ "$how" = mounted ]; then
        unmounted() { let_go && [ -z "$(find "$work/tmp" -maxdepth 1 -name '.mount_*')" ]; }
        check "and nothing stays mounted" within 20 unmounted
        unmounted || {
            grep -F " $work/tmp/" /proc/mounts
            ls -la "$work/tmp"
        } | sed 's/^/   /'
    fi
}

# Is this a computer on which an image can be mounted? One that cannot
# says so instead of starting the program. Asked by starting it as anybody
# would: an image that is told to mount itself and no more (--appimage-mount)
# has to be stopped, and one that is stopped while it is mounted may leave
# the mount behind.
let_go() { ! grep -qF " $work/tmp/" /proc/mounts; }
unset APPIMAGE_EXTRACT_AND_RUN
if [ "$(ours "$copy" --version 2> "$out/mount.txt")" = "anything $version" ]; then
    way mounted
else
    say "mounted: left out"
    sed 's/^/   /' "$out/mount.txt"
    echo "   (an image cannot be mounted on this computer)"
fi
way unpacked

# on_screen <name of the run> <command>...: the image started on the screen,
# as its user starts it, until its window is there; then asked to quit.
on_screen() {
    local how=$1
    shift
    data="$work/data-$how"
    (cd "$work" && "$@" env -u WAYLAND_DISPLAY DISPLAY="$DISPLAY" HOME="$work/home" \
        XDG_DATA_HOME="$work/xdg-data" XDG_CONFIG_HOME="$work/xdg-config" TMPDIR="$work/tmp" \
        LC_ALL=C LIBGL_ALWAYS_SOFTWARE=1 APPIMAGE_EXTRACT_AND_RUN=1 \
        "$copy" --data-dir "$data" --verbose > "$out/$how-program.txt" 2>&1) &
    window() { xdotool search --onlyvisible --name '^Anything' > /dev/null 2>&1; }
    if within 60 window; then
        ok "the window is there"
    else
        sed 's/^/   /' "$out/$how-program.txt"
        bad "no window came up"
    fi
    grep "libxkbcommon-x11" "$out/$how-program.txt" | sed 's/^/   /'
    check "asked to quit" ours env APPIMAGE_EXTRACT_AND_RUN=1 "$copy" --data-dir "$data" --quit
    check "the application ends" within 30 stopped
}
# without_the_x11_half <command>...: run where the file of the library is
# an empty one, as for a system that has none.
without_the_x11_half() {
    if [ "$(id -u)" = 0 ]; then
        unshare -m sh -c 'mount --bind /dev/null "$0" && exec "$@"' "$system_half" "$@"
    else
        sudo -n unshare -m bash -c \
            'mount --bind /dev/null "$0" && exec setpriv --reuid "$1" --regid "$2" --init-groups "${@:3}"' \
            "$system_half" "$(id -u)" "$(id -g)" "$@"
    fi
}

say "On a screen"
if have Xvfb xdotool; then
    export DISPLAY=:85
    Xvfb "$DISPLAY" -screen 0 1024x768x24 -nolisten tcp > /dev/null 2>&1 &
    screen=$!
    within 10 xdotool getdisplaygeometry > /dev/null 2>&1 || bad "Xvfb did not start"
    # The file of the library that the system has, if it has one.
    system_half=$(ldconfig -p 2> /dev/null | sed -n 's|^[[:space:]]*libxkbcommon-x11\.so\.0 .*=> ||p' | head -n 1)
    [ -z "$system_half" ] || system_half=$(readlink -f "$system_half")
    if [ -n "$system_half" ]; then
        say "on a screen: with the keyboard library of the system"
        on_screen screen
        check "the library of the system was used" \
            grep -q "libxkbcommon-x11.so.0: the one of the system" "$out/screen-program.txt"
        say "on a screen: on a system without the X11 half of the keyboard library"
        if without_the_x11_half true 2> /dev/null; then
            on_screen screen-without without_the_x11_half
        else
            echo "   left out (it takes root, or sudo without a password, to be without it here)"
        fi
    else
        say "on a screen: on a system without the X11 half of the keyboard library, as this one is"
        on_screen screen-without
    fi
    if [ -f "$out/screen-without-program.txt" ]; then
        check "the library that came along was used" grep -q \
            "libxkbcommon-x11.so.0: the system has none; using the one that came along" \
            "$out/screen-without-program.txt"
    fi
    kill "$screen" 2> /dev/null
else
    echo "   left out"
fi
finish
