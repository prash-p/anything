#!/bin/bash
# Starts an AnyLinux AppImage of Anything the way its user does, and looks at
# what is in it, what it does, and what it takes itself for.
#
#   scripts/linux/appimage-test.sh <AppImage> <folder for what the programs said>
#
# <AppImage> is what packaging/linux/appimage.sh writes. Everything happens
# with a home, files, an index and a folder for temporary files of its own.
# The image is started both ways that uruntime starts an AppImage: mounted
# (FUSE or user-namespace mount, skipped only where mounting is unavailable)
# and unpacking itself (`APPIMAGE_EXTRACT_AND_RUN=1`).
#
# Then, where Xvfb and xdotool are available, the image is started on a screen
# of its own (both normally and with the host's libxkbcommon-x11 hidden).
# Finally, where Docker is available, it runs in an Alpine Linux (musl)
# container to verify host-libc independence.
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
    env -u DISPLAY -u WAYLAND_DISPLAY HOME="$work/home" \
        XDG_DATA_HOME="$work/xdg-data" XDG_CONFIG_HOME="$work/xdg-config" \
        XDG_CACHE_HOME="$work/xdg-cache" TMPDIR="$work/tmp" \
        REUSE_CHECK_DELAY=0 "$@"
}
# The processes that run the program from the image, whichever way the
# image was started.
processes() { pgrep -f "^$work/tmp/[^ ]*/bin/anything --data-dir $data" | tr '\n' ' '; }
stopped() { [ -z "$(processes)" ]; }
finish() {
    pkill -f "^$work/tmp/[^ ]*/bin/anything " 2>/dev/null
    rm -rf "$work"
    echo
    if [ "$failures" -gt 0 ]; then
        echo "$failures things were not as they should be"
        exit 1
    fi
    echo "all is as it should be"
    exit 0
}

mkdir -p "$work/home/Applications" "$work/home/bin" "$work/tmp" "$work/files" "$work/fakebin"
copy="$work/home/Applications/Anything.AppImage"
cp "$image" "$copy"
chmod 755 "$copy"
ln -s "$copy" "$work/home/bin/anything-cli"
echo "The walrus exhibition opens in March." > "$work/files/notes.txt"

# A fake external `tesseract` on PATH so we can inspect the exact environment
# and open file descriptors that external host programs receive when Anything
# spawns them.
cat > "$work/fakebin/tesseract" <<'EOF'
#!/bin/sh
if [ "$1" = "--version" ]; then
    if [ -n "${ANYTHING_TEST_CHILD_ENV:-}" ]; then
        env | sort > "$ANYTHING_TEST_CHILD_ENV"
    fi
    if [ -n "${ANYTHING_TEST_CHILD_FD:-}" ]; then
        find /proc/self/fd -mindepth 1 -printf '%l\n' 2>/dev/null > "$ANYTHING_TEST_CHILD_FD" || true
    fi
    echo "tesseract 5.3.0"
    exit 0
fi
if [ "$1" = "--list-langs" ]; then
    echo "List of available languages:"
    echo "eng"
    exit 0
fi
exit 0
EOF
chmod 755 "$work/fakebin/tesseract"

say "Image header and hybrid SquashFS/DwarFS layout"
check "it begins with ELF and AppImage type 2 magic" bash -c '
    hdr=$(od -An -tx1 -N11 "$1" | tr -d " \n")
    [ "${hdr#7f454c46}" != "$hdr" ] && [ "${hdr%414902}" != "$hdr" ]
' _ "$copy"
offset=$(ours "$copy" --appimage-offset 2>/dev/null || true)
check "it reports a numeric payload offset" test -n "$offset" -a "${offset##*[!0-9]*}" = "$offset"
if [ -n "$offset" ] && [ "${offset##*[!0-9]*}" = "$offset" ]; then
    check "a SquashFS metadata sidecar sits at --appimage-offset" bash -c '
        magic=$(dd if="$1" bs=1 skip="$2" count=4 2>/dev/null)
        [ "$magic" = "hsqs" ]
    ' _ "$copy" "$offset"
    check "the DwarFS payload follows at offset + 128 KiB" bash -c '
        magic=$(dd if="$1" bs=1 skip="$(( $2 + 131072 ))" count=6 2>/dev/null)
        [ "$magic" = "DWARFS" ]
    ' _ "$copy" "$offset"
fi

say "What is in the image"
(cd "$work" && ours "$copy" --appimage-extract > /dev/null 2>&1) || bad "the image could not be unpacked"
inside="$work/AppDir"
check "AppDir exists and squashfs-root links to it" test -d "$inside" -a -L "$work/squashfs-root"
for file in AppRun AppRun.sh bin/anything bin/anything-cli shared/bin/anything shared/bin/anything-cli; do
    check "$file is there, to be run" test -x "$inside/$file"
done
for file in anything.desktop anything.png .DirIcon share/applications/anything.desktop \
    share/icons/hicolor/256x256/apps/anything.png share/doc/anything/LICENSE; do
    check "$file is there" test -f "$inside/$file"
done
check "the menu entry names the version" grep -qx "X-AppImage-Version=$version" "$inside/anything.desktop"
if command -v desktop-file-validate > /dev/null; then
    check "the menu entry is valid" desktop-file-validate "$inside/anything.desktop"
fi
metainfo="$inside/share/metainfo/io.github.prash_p.anything.appdata.xml"
check "the description for catalogues is there" test -f "$metainfo"
check "and names the version" grep -q "<release version=\"$version\" date=\"[0-9-]*\">" "$metainfo"
if command -v appstreamcli > /dev/null; then
    check "and is valid AppStream metadata" appstreamcli validate --no-net "$metainfo"
fi
check "host /usr/share paths were not binary-patched into a /tmp symlink hook" \
    test ! -e "$inside/bin/01-path-mapping-hardcoded.hook"

say "Bundled AnyLinux runtime and libraries"
for pattern in 'libc.so.6' 'ld-linux-*.so.*' 'libxkbcommon.so.0' 'libxkbcommon-x11.so.0' \
    'libwayland-client.so.0' 'libwayland-egl.so.1' 'libGL.so.1' 'libEGL.so.1' \
    'libvulkan.so.1' 'libdbus-1.so.3' 'libfontconfig.so.1'; do
    check "bundles $pattern" test -n "$(find "$inside/lib" -maxdepth 1 -name "$pattern" | head -n 1)"
done
for helper in anylinux.so cross-libc-dlopen.so gl-fwd.so egl-fwd.so gles-fwd.so; do
    check "preloads $helper" test -f "$inside/lib/sharun-preload/$helper"
done
check "ships zero Mesa/LLVM GPU drivers (USE_HOST_DRIVERS=1)" test -z \
    "$(find "$inside/lib" -name 'libLLVM*.so*' -o -name 'libgallium*.so*' -o -name '*_dri.so*' -o -name 'libvulkan_radeon*' -o -name 'libvulkan_intel*' -o -name 'libvulkan_lvp*')"
check "bundled licences came along" test -n "$(ls "$inside/share/licenses" 2> /dev/null)"
rm -rf "$inside" "$work/squashfs-root"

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
    check "a positional query named 'anything-cli' still goes to anything, not anything-cli" \
        bash -c '
            err=$(ours_err=$("$1" --background anything-cli 2>&1); printf "%s" "$ours_err")
            echo "$err" | grep -q "a search cannot be combined"
        ' _ "$copy"

    say "$how: the command line tool indexes and finds"
    ours "$work/home/bin/anything-cli" --data-dir "$data" index "$work/files" \
        > "$out/$how-index.txt" 2>&1 || bad "indexing failed"
    check "a word in a file is found" grep -q "notes.txt" \
        <<< "$(ours "$work/home/bin/anything-cli" --data-dir "$data" search walrus 2>&1)"

    say "$how: the application, started in the background"
    local child_env="$out/$how-child.env"
    local child_fd="$out/$how-child.fd"
    rm -f "$child_env" "$child_fd"
    (cd "$work" && ours env PATH="$work/fakebin:/usr/bin:/bin" \
        ANYTHING_TEST_CHILD_ENV="$child_env" ANYTHING_TEST_CHILD_FD="$child_fd" \
        "$copy" --data-dir "$data" --background --verbose \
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

    # Wait for OCR detection to invoke our fake external `tesseract`.
    got_child() { [ -s "$child_env" ]; }
    if within 20 got_child; then
        check "external host programs do not see AppImage/sharun/bundled variables" test -z \
            "$(grep -E '^(APPIMAGE|APPDIR|APPOFFSET|ARGV0|ARG0|OWD|SHARUN_DIR|SHARUN_BIN_NAME|URUNTIME|URUNTIME_DIR|CROSS_LIBC_DLOPEN_ROOT|GCONV_PATH|LD_PRELOAD)=' "$child_env")"
        check "external host programs get the host XDG_CACHE_HOME back" \
            grep -qx "XDG_CACHE_HOME=$work/xdg-cache" "$child_env"
        check "external host programs do not get the AppDir in PATH" test -z \
            "$(grep '^PATH=' "$child_env" | grep -F "$work/tmp")"
        check "external host programs do not get the AppDir in XDG_DATA_DIRS" test -z \
            "$(grep '^XDG_DATA_DIRS=' "$child_env" | grep -F "$work/tmp")"
        check "external host programs hold no FDs into the AppDir" test -z \
            "$(grep -F "$work/tmp/" "$child_fd" 2>/dev/null)"
    else
        bad "$how: external host child (fake tesseract) was never invoked"
    fi

    # A document arrives: the program extracts it in its worker process.
    cp "$root/crates/anything-core/tests/fixtures/sample.docx" "$work/files/arrived-$how.docx"
    found() { ours "$work/home/bin/anything-cli" --data-dir "$data" search "arrived-$how" 2>&1 | grep -q "arrived-$how.docx"; }
    check "and an arriving document is extracted by the worker and found" within 30 found

    say "$how: a second start reaches the first, and stops it"
    check "asked to quit" ours "$copy" --data-dir "$data" --quit
    check "the application ends" within 30 stopped
    if [ "$how" = mounted ]; then
        unmounted() {
            ! grep -qF " $work/tmp/" /proc/mounts && \
                [ -z "$(find "$work/tmp" -maxdepth 1 -type d -name '.mount_*')" ]
        }
        check "and nothing stays mounted" within 20 unmounted
        unmounted || {
            grep -F " $work/tmp/" /proc/mounts || true
            ls -la "$work/tmp"
        } | sed 's/^/   /'
    fi
}

# Test mounted mode when FUSE or unshare mounting succeeds without extraction.
unset APPIMAGE_EXTRACT_AND_RUN
if [ "$(ours env URUNTIME_EXTRACT=0 "$copy" --version 2> "$out/mount.txt")" = "anything $version" ]; then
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
        XDG_DATA_HOME="$work/xdg-data" XDG_CONFIG_HOME="$work/xdg-config" \
        XDG_CACHE_HOME="$work/xdg-cache" TMPDIR="$work/tmp" REUSE_CHECK_DELAY=0 \
        LC_ALL=C LIBGL_ALWAYS_SOFTWARE=1 APPIMAGE_EXTRACT_AND_RUN=1 \
        "$copy" --data-dir "$data" --verbose > "$out/$how-program.txt" 2>&1) &
    window() { xdotool search --onlyvisible --name '^Anything' > /dev/null 2>&1; }
    if within 60 window; then
        ok "the window is there"
    else
        sed 's/^/   /' "$out/$how-program.txt"
        bad "no window came up"
    fi
    check "asked to quit" ours env APPIMAGE_EXTRACT_AND_RUN=1 "$copy" --data-dir "$data" --quit
    check "the application ends" within 30 stopped
}
# without_the_x11_half <command>...: run where the host's libxkbcommon-x11 is
# an empty file, proving the bundled copy is used instead.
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
    system_half=$(ldconfig -p 2> /dev/null | sed -n 's|^[[:space:]]*libxkbcommon-x11\.so\.0 .*=> ||p' | head -n 1)
    [ -z "$system_half" ] || system_half=$(readlink -f "$system_half")
    say "on a screen: on this system"
    on_screen screen
    if [ -n "$system_half" ]; then
        say "on a screen: with host libxkbcommon-x11 hidden"
        if without_the_x11_half true 2> /dev/null; then
            on_screen screen-without without_the_x11_half
        else
            echo "   left out (it takes root, or sudo without a password, to hide the host library)"
        fi
    fi
    kill "$screen" 2> /dev/null
else
    echo "   left out"
fi

say "In an Alpine Linux (musl) container"
if command -v docker > /dev/null 2>&1 && docker info > /dev/null 2>&1; then
    check "runs CLI, indexing, and worker extraction on musl libc" \
        docker run --rm \
            -v "$copy:/app/Anything.AppImage:ro" \
            -v "$root/crates/anything-core/tests/fixtures:/fixtures:ro" \
            alpine:3.21 sh -ec '
                export APPIMAGE_EXTRACT_AND_RUN=1 REUSE_CHECK_DELAY=0
                test "$(/app/Anything.AppImage --version)" = "anything '"$version"'"
                ln -s /app/Anything.AppImage /tmp/anything-cli
                test "$(/tmp/anything-cli --version)" = "anything-cli '"$version"'"
                mkdir -p /tmp/data /tmp/docs
                echo "The walrus exhibition opens in March." > /tmp/docs/notes.txt
                cp /fixtures/sample.docx /tmp/docs/sample.docx
                /tmp/anything-cli --data-dir /tmp/data index /tmp/docs >/dev/null
                /tmp/anything-cli --data-dir /tmp/data search walrus | grep -q "notes.txt"
                /tmp/anything-cli --data-dir /tmp/data search sample | grep -q "sample.docx"
            '
else
    echo "   left out (docker is not available here)"
fi

finish
