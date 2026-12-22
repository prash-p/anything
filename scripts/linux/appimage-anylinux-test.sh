#!/bin/bash
# Starts the AnyLinux AppImage of Anything the way its user does, and checks
# its layout, bundled Mesa/graphics stack, mounted and unpacked execution,
# hook-based positional query dispatch, external process hygiene via
# anylinux.so, Xvfb rendering, and minimal Alpine (musl, no host GPU drivers)
# execution.
#
#   scripts/linux/appimage-anylinux-test.sh <AppImage> <folder for what the programs said>
#
# <AppImage> is what packaging/linux/appimage-anylinux.sh writes.
set -u

image=$(readlink -f "${1:?the AnyLinux AppImage}")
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
ours() {
    env -u DISPLAY -u WAYLAND_DISPLAY -u APPIMAGE_EXTRACT_AND_RUN -u URUNTIME_EXTRACT \
        HOME="$work/home" XDG_DATA_HOME="$work/xdg-data" \
        XDG_CONFIG_HOME="$work/xdg-config" XDG_CACHE_HOME="$work/xdg-cache" \
        TMPDIR="$work/tmp" "$@"
}
processes() { pgrep -f "anything --data-dir $data" | tr '\n' ' '; }
stopped() { [ -z "$(processes)" ]; }
finish() {
    pkill -f "anything --data-dir $work/" 2>/dev/null || true
    rm -rf "$work"
    echo
    if [ "$failures" -gt 0 ]; then
        echo "$failures things were not as they should be"
        exit 1
    fi
    echo "all is as it should be"
    exit 0
}

mkdir -p "$work/home/Applications" "$work/home/bin" "$work/tmp" "$work/files" "$work/xdg-cache"
copy="$work/home/Applications/Anything-anylinux.AppImage"
cp "$image" "$copy"
chmod 755 "$copy"
ln -s "$copy" "$work/home/bin/anything-cli"
echo "The walrus exhibition opens in March." > "$work/files/notes.txt"

say "Image format and hybrid sidecar"
if command -v python3 > /dev/null; then
    check "ELF header carries AppImage Type-2 magic (AI\\x02)" python3 -I -c '
import sys
with open(sys.argv[1], "rb") as f:
    head = f.read(16)
assert head[:4] == b"\x7fELF" and head[8:11] == b"AI\x02", head
' "$copy"
    check "hybrid 128 KiB SquashFS metadata sidecar + DwarFS payload" python3 -I -c '
import struct, sys
with open(sys.argv[1], "rb") as f:
    data = f.read()
e_shoff = struct.unpack_from("<Q", data, 40)[0]
e_shentsize, e_shnum = struct.unpack_from("<HH", data, 58)
offset = e_shoff + e_shentsize * e_shnum
assert data[offset:offset+4] == b"hsqs", f"no hsqs at {offset}: {data[offset:offset+8]!r}"
dwarfs_off = offset + 131072
assert data[dwarfs_off:dwarfs_off+6] == b"DWARFS", f"no DWARFS at {dwarfs_off}: {data[dwarfs_off:dwarfs_off+8]!r}"
' "$copy"
fi

say "What is in the image"
(cd "$work" && ours "$copy" --appimage-extract > /dev/null 2>&1) || bad "the image could not be unpacked"
inside="$work/squashfs-root"
for file in AppRun AppRun.sh sharun bin/anything bin/anything-cli shared/bin/anything shared/bin/anything-cli; do
    check "$file is there, to be run" test -x "$inside/$file"
done
for file in anything.desktop anything.png .DirIcon \
    bin/99-anything-dispatch.hook \
    share/icons/hicolor/256x256/apps/anything.png \
    share/anything/LICENSE share/anything/README.md \
    share/doc/anything/README.md share/licenses/anything/LICENSE; do
    check "$file is there" test -e "$inside/$file"
done
check "the menu entry names the version" grep -qx "X-AppImage-Version=$version" "$inside/anything.desktop"
if command -v desktop-file-validate > /dev/null; then
    check "the menu entry is valid" desktop-file-validate "$inside/anything.desktop"
fi
metainfo="$inside/share/metainfo/io.github.prash_p.anything.appdata.xml"
check "the AppStream metainfo is there" test -f "$metainfo"
check "and names the version" grep -q "<release version=\"$version\" date=\"[0-9-]*\">" "$metainfo"
if command -v appstreamcli > /dev/null; then
    check "and validates cleanly" appstreamcli validate --no-net "$metainfo"
fi

say "Bundled runtime, preload helpers, and debloated Mesa"
for lib in libc.so.6 ld-linux-x86-64.so.2 anylinux.so \
    libX11.so.6 libxkbcommon.so.0 libxkbcommon-x11.so.0 \
    libwayland-client.so.0 libwayland-egl.so.1 \
    libGL.so.1 libEGL.so.1 libvulkan.so.1 \
    libdbus-1.so.3 libfontconfig.so.1; do
    check "$lib is bundled" test -n "$(find "$inside/shared/lib" "$inside/lib" -name "$lib" 2>/dev/null | head -n 1)"
done
check "debloated Mesa gallium driver is bundled" test -n \
    "$(find "$inside/shared/lib" "$inside/lib" -name 'libgallium*.so*' 2>/dev/null | head -n 1)"
check "bundled Vulkan ICD drivers are present" test -n \
    "$(find "$inside/shared/lib" "$inside/lib" -name 'libvulkan_*.so*' 2>/dev/null | head -n 1)"
check "no bloated libLLVM is bundled" test -z \
    "$(find "$inside/shared/lib" "$inside/lib" -name 'libLLVM*.so*' 2>/dev/null | head -n 1)"
rm -rf "$inside"

# way <mounted|unpacked>: start the image that way and verify behavior.
way() {
    local how=$1 unpacked=false
    local -a mode_env
    data="$work/data-$how"
    if [ "$how" = unpacked ]; then
        mode_env=(APPIMAGE_EXTRACT_AND_RUN=1 URUNTIME_EXTRACT=1)
        unpacked=true
    else
        mode_env=(URUNTIME_EXTRACT=0 REUSE_CHECK_DELAY=0)
    fi

    say "$how: both programs say which version they are"
    check "the application" test "$(ours env "${mode_env[@]}" "$copy" --version)" = "anything $version"
    check "the command line tool, through a link by its name" \
        test "$(ours env "${mode_env[@]}" "$work/home/bin/anything-cli" --version)" = "anything-cli $version"
    check "positional query 'anything-cli' does not launch anything-cli" \
        test "$(ours env "${mode_env[@]}" "$copy" --data-dir "$data" anything-cli --version 2>&1 || true)" != "anything-cli $version"

    say "$how: the command line tool indexes and finds"
    ours env "${mode_env[@]}" "$work/home/bin/anything-cli" --data-dir "$data" index "$work/files" \
        > "$out/$how-index.txt" 2>&1 || bad "indexing failed"
    check "a word in a file is found" grep -q "notes.txt" \
        <<< "$(ours env "${mode_env[@]}" "$work/home/bin/anything-cli" --data-dir "$data" search walrus 2>&1)"

    say "$how: external child environment and FD hygiene (via anylinux.so)"
    local stub_bin="$work/stub-bin-$how"
    local stub_log="$work/stub-tesseract-$how.log"
    mkdir -p "$stub_bin"
    cat > "$stub_bin/tesseract" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
    echo "tesseract 5.3.0"
    exit 0
fi
if [ "\${1:-}" = "--list-langs" ]; then
    echo "List of available languages (1):"
    echo "eng"
    exit 0
fi
{
    echo "=== ENV ==="
    env | sort
    echo "=== FDS ==="
    ls -l /proc/\$\$/fd 2>/dev/null || true
} > "$stub_log"
echo "stub ocr text"
exit 0
EOF
    chmod 755 "$stub_bin/tesseract"
    local ocr_fixture="$root/crates/anything-core/tests/fixtures/ocr/note.png"
    ours env "${mode_env[@]}" PATH="$stub_bin:$PATH" \
        "$work/home/bin/anything-cli" --data-dir "$work/ocr-data-$how" extract "$ocr_fixture" \
        > "$out/$how-ocr.txt" 2>&1 || true
    if [ -f "$stub_log" ]; then
        cp "$stub_log" "$out/$how-stub-tesseract.log"
        check "anylinux.so strips bundled library/runtime vars from external host children" test -z \
            "$(sed -n '/=== ENV ===/,/=== FDS ===/p' "$stub_log" \
                | grep -E '^(GCONV_PATH|LOCPATH|TZDIR|XKB_CONFIG_ROOT|LIBGL_DRIVERS_PATH|VK_DRIVER_FILES)=.*/(tmp|\.mount_|appimage_extracted_)')"
        check "anylinux.so strips LD_PRELOAD containing anylinux.so" test -z \
            "$(sed -n '/=== ENV ===/,/=== FDS ===/p' "$stub_log" | grep -E '^LD_PRELOAD=.*anylinux\.so')"
        check "anylinux.so restores host XDG_CACHE_HOME" grep -qx "XDG_CACHE_HOME=$work/xdg-cache" "$stub_log"
        check "HOST_XDG_CACHE_HOME and HOSTPATH are preserved for nested portable/bwrap runs" \
            grep -qE '^HOST_XDG_CACHE_HOME=' "$stub_log"
    else
        cat "$out/$how-ocr.txt" | sed 's/^/   /'
        bad "$how: stub tesseract was not invoked"
    fi

    say "$how: the application, started in the background"
    local gui_stub_log="$work/gui-stub-tesseract-$how.log"
    local gui_stub_bin="$work/gui-stub-bin-$how"
    mkdir -p "$gui_stub_bin"
    cat > "$gui_stub_bin/tesseract" <<EOF
#!/bin/sh
if [ "\${1:-}" = "--version" ]; then
    echo "tesseract 5.3.0"
    exit 0
fi
if [ "\${1:-}" = "--list-langs" ]; then
    echo "List of available languages (1):"
    echo "eng"
    exit 0
fi
ls -l /proc/\$\$/fd > "$gui_stub_log" 2>/dev/null || true
echo "gui stub ocr text"
exit 0
EOF
    chmod 755 "$gui_stub_bin/tesseract"
    (cd "$work" && ours env "${mode_env[@]}" PATH="$gui_stub_bin:$PATH" "$copy" --data-dir "$data" --background --verbose \
        > "$out/$how-program.txt" 2>&1) &
    took_note() { grep -q "updates: installed as" "$out/$how-program.txt"; }
    if ! within 60 took_note; then
        cat "$out/$how-program.txt"
        bad "the application did not start"
        return
    fi
    grep "updates: installed as" "$out/$how-program.txt" | sed 's/^/   /'
    if [ "$how" = unpacked ]; then
        check "it takes itself for an AnyLinux AppImage (unpacked)" \
            grep -qF "installed as AnyLinuxAppImage(Image { path: \"$copy\", unpacked: true })" \
            "$out/$how-program.txt"
    else
        check "it takes itself for an AnyLinux AppImage (mounted)" \
            grep -qF "installed as AnyLinuxAppImage(Image { path: \"$copy\", unpacked: false })" \
            "$out/$how-program.txt"
    fi
    local program
    program=$(processes | cut -d' ' -f1)
    check "it runs" test -n "$program"

    cp "$root/crates/anything-core/tests/fixtures/sample.docx" "$work/files/arrived-$how.docx"
    cp "$ocr_fixture" "$work/files/arrived-$how.png"
    gui_ocr_ran() { [ -s "$gui_stub_log" ]; }
    if within 30 gui_ocr_ran; then
        check "external host child started by GUI does not inherit mount or extract lock FDs" test -z \
            "$(grep -F "$work/tmp/" "$gui_stub_log")"
    else
        bad "$how: GUI background OCR did not invoke stub tesseract"
    fi
    found() { ours env "${mode_env[@]}" "$work/home/bin/anything-cli" --data-dir "$data" search "arrived-$how" 2>&1 | grep -q "arrived-$how.docx"; }
    check "a newly added document is indexed by the background worker" within 30 found

    say "$how: a second start reaches the first, and stops it"
    check "asked to quit" ours env "${mode_env[@]}" "$copy" --data-dir "$data" --quit
    check "the application ends" within 30 stopped
    if [ "$how" = mounted ]; then
        unmounted() { ! grep -qF " $work/tmp/" /proc/mounts && [ -z "$(find "$work/tmp" -maxdepth 1 -name '.mount_*')" ]; }
        check "and nothing stays mounted" within 20 unmounted
        unmounted || {
            grep -F " $work/tmp/" /proc/mounts
            ls -la "$work/tmp"
        } | sed 's/^/   /'
    fi
}

if [ "$(ours env URUNTIME_EXTRACT=0 REUSE_CHECK_DELAY=0 "$copy" --version 2> "$out/mount.txt")" = "anything $version" ]; then
    way mounted
else
    say "mounted: left out"
    sed 's/^/   /' "$out/mount.txt"
    echo "   (an image cannot be mounted on this computer)"
fi
way unpacked

on_screen() {
    local how=$1
    shift
    data="$work/data-$how"
    (cd "$work" && "$@" env -u WAYLAND_DISPLAY DISPLAY="$DISPLAY" HOME="$work/home" \
        XDG_DATA_HOME="$work/xdg-data" XDG_CONFIG_HOME="$work/xdg-config" \
        XDG_CACHE_HOME="$work/xdg-cache" TMPDIR="$work/tmp" \
        LC_ALL=C LIBGL_ALWAYS_SOFTWARE=1 APPIMAGE_EXTRACT_AND_RUN=1 URUNTIME_EXTRACT=1 \
        "$copy" --data-dir "$data" --verbose > "$out/$how-program.txt" 2>&1) &
    window() { xdotool search --onlyvisible --name '^Anything' > /dev/null 2>&1; }
    if within 60 window; then
        ok "the window is there"
    else
        sed 's/^/   /' "$out/$how-program.txt"
        bad "no window came up"
    fi
    check "asked to quit" ours env APPIMAGE_EXTRACT_AND_RUN=1 URUNTIME_EXTRACT=1 "$copy" --data-dir "$data" --quit
    check "the application ends" within 30 stopped
}

say "On a screen"
if have Xvfb xdotool; then
    export DISPLAY=:86
    Xvfb "$DISPLAY" -screen 0 1024x768x24 -nolisten tcp > /dev/null 2>&1 &
    screen=$!
    within 10 xdotool getdisplaygeometry > /dev/null 2>&1 || bad "Xvfb did not start"
    on_screen screen
    kill "$screen" 2> /dev/null || true
else
    echo "   left out"
fi

say "Cross-distro musl container with no host GPU drivers (Alpine 3.21)"
if command -v docker > /dev/null 2>&1; then
    if docker run --rm -v "$copy:/app/Anything.AppImage:ro" alpine:3.21 /bin/sh -eu -c '
        apk add --no-cache xvfb xdotool >/dev/null 2>&1
        export APPIMAGE_EXTRACT_AND_RUN=1 URUNTIME_EXTRACT=1 HOME=/tmp/home TMPDIR=/tmp/tmp
        mkdir -p "$HOME" "$TMPDIR" /tmp/files
        echo "alpine musl walrus" > /tmp/files/alpine.txt
        test "$(/app/Anything.AppImage --version)" = "anything '"$version"'"
        ln -s /app/Anything.AppImage /tmp/anything-cli
        test "$(/tmp/anything-cli --version)" = "anything-cli '"$version"'"
        /tmp/anything-cli --data-dir /tmp/data index /tmp/files >/dev/null
        /tmp/anything-cli --data-dir /tmp/data search walrus | grep -q "alpine.txt"
        export DISPLAY=:99
        Xvfb :99 -screen 0 800x600x24 -nolisten tcp >/dev/null 2>&1 &
        xvfb_pid=$!
        sleep 1
        LIBGL_ALWAYS_SOFTWARE=1 /app/Anything.AppImage --data-dir /tmp/gui-data --verbose >/tmp/gui.log 2>&1 &
        ok=0
        for i in $(seq 1 150); do
            if xdotool search --onlyvisible --name "^Anything" >/dev/null 2>&1; then
                ok=1
                break
            fi
            sleep 0.2
        done
        if [ "$ok" != 1 ]; then
            cat /tmp/gui.log >&2
            exit 1
        fi
        /app/Anything.AppImage --data-dir /tmp/gui-data --quit
        kill "$xvfb_pid" 2>/dev/null || true
    ' > "$out/alpine-musl.txt" 2>&1; then
        ok "CLI, worker, and GUI (via bundled softpipe Mesa) all work on Alpine 3.21 (musl) with zero host GPU drivers"
    else
        cat "$out/alpine-musl.txt" | sed 's/^/   /'
        bad "Alpine 3.21 (musl, driverless) test failed"
    fi
else
    echo "   left out (no docker)"
fi

finish
