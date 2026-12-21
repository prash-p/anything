#!/bin/sh
# Builds the AnyLinux AppImage for Linux from an existing release build:
#
#   cargo build --release -p anything -p anything-cli
#   packaging/linux/appimage.sh [output-directory]
#
# Writes anything-<version>-<arch>.AppImage and prints its path on stdout
# (all build output goes to stderr). Without "linux" in the name: there are
# AppImages for nothing else.
#
# The image is a portable AnyLinux AppImage (pkgforge-dev/Anylinux-AppImages):
#
# - `Anylinux-sharun` bundles the C library, dynamic linker and the windowing,
#   keyboard, D-Bus and font libraries that Anything loads at run time, and
#   launches the binaries through `userland_execve` without touching
#   `LD_LIBRARY_PATH`.
# - `USE_HOST_DRIVERS=1` (`cross-libc-dlopen`) leaves GPU drivers on the host
#   and bridges them across glibc/musl boundaries, keeping the image small.
# - `pkgforge-dev/appimagetool` packs the AppDir into a DwarFS payload behind
#   `uruntime` (which falls back from FUSE to extraction automatically), with
#   a fixed 128 KiB SquashFS metadata sidecar so SquashFS-only thumbnailers
#   and the AppImage catalogue can read the desktop entry and icon.
#
# Packaging runs on Arch Linux (as required by `quick-sharun`). When run on
# another Linux distribution, this script automatically runs itself inside
# the pinned Arch Linux container via `docker` or `podman`.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
out=${1:-$root/target/dist}
bin=${ANYTHING_BIN_DIR:-$root/target/release}
cache=${ANYTHING_CACHE_DIR:-$root/target/appimage}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
arch=$(uname -m)
name="anything-$version-$arch"

# Pinned Arch Linux container image used when building outside Arch Linux
# (and by CI / Release workflows).
arch_image=${ANYTHING_ARCH_IMAGE:-ghcr.io/pkgforge-dev/archlinux@sha256:ec0063ce8f9f4500e11c72267db95780cbae3ddfb75cb2645bfa742c67549f81}

# Pinned commit of quick-sharun.sh and its exact SHA-256. quick-sharun itself
# pins SHA-256 checksums for sharun, appimagetool and cross-libc-dlopen.
quick_sharun_rev=1ba082176a85c25c0f82eb282e5e9f218ae4c58c
quick_sharun_sha256=cfa8b0462551c385b5d3602a8b7ecb08a50b428f71d9562636500a76923bfecd

for program in anything anything-cli; do
    [ -f "$bin/$program" ] || {
        echo "appimage.sh: there is no $bin/$program; build the programs first" >&2
        exit 1
    }
done

# Outside Arch Linux, delegate to the pinned Arch container so local builds
# match CI byte-for-byte in toolchain and library versions.
if [ ! -f /etc/arch-release ] || ! command -v pacman >/dev/null 2>&1; then
    runtime_cmd=""
    if command -v docker >/dev/null 2>&1; then
        runtime_cmd=docker
    elif command -v podman >/dev/null 2>&1; then
        runtime_cmd=podman
    else
        echo "appimage.sh: building an AnyLinux AppImage requires Arch Linux, or docker/podman to run the pinned Arch container" >&2
        exit 1
    fi
    mkdir -p "$out" "$cache"
    out_abs=$(CDPATH= cd -- "$out" && pwd)
    bin_abs=$(CDPATH= cd -- "$bin" && pwd)
    cache_abs=$(CDPATH= cd -- "$cache" && pwd)
    set -- "$runtime_cmd" run --rm \
        -v "$root:/work/src:ro" \
        -v "$bin_abs:/work/bin:ro" \
        -v "$out_abs:/work/out" \
        -v "$cache_abs:/work/cache" \
        -e "ANYTHING_BIN_DIR=/work/bin" \
        -e "ANYTHING_CACHE_DIR=/work/cache" \
        -e "HOST_UID=$(id -u)" \
        -e "HOST_GID=$(id -g)"
    if [ -n "${SOURCE_DATE_EPOCH:-}" ]; then
        set -- "$@" -e "SOURCE_DATE_EPOCH=$SOURCE_DATE_EPOCH"
    fi
    for proxy_var in HTTP_PROXY HTTPS_PROXY NO_PROXY http_proxy https_proxy no_proxy; do
        eval "proxy_val=\${$proxy_var:-}"
        if [ -n "$proxy_val" ]; then
            set -- "$@" -e "$proxy_var=$proxy_val"
        fi
    done
    ca_file=${CURL_CA_BUNDLE:-${SSL_CERT_FILE:-}}
    if [ -n "$ca_file" ] && [ -f "$ca_file" ]; then
        ca_abs=$(readlink -f "$ca_file")
        set -- "$@" \
            -v "$ca_abs:/work/ca-certificates.crt:ro" \
            -e "SSL_CERT_FILE=/work/ca-certificates.crt" \
            -e "CURL_CA_BUNDLE=/work/ca-certificates.crt"
    fi
    if [ -n "${ANYTHING_QUICK_SHARUN:-}" ]; then
        qs_abs=$(readlink -f "$ANYTHING_QUICK_SHARUN")
        set -- "$@" -v "$qs_abs:/work/quick-sharun.sh:ro" -e "ANYTHING_QUICK_SHARUN=/work/quick-sharun.sh"
    fi
    "$@" "$arch_image" /bin/sh /work/src/packaging/linux/appimage.sh /work/out >&2
    [ -f "$out/$name.AppImage" ] || {
        echo "appimage.sh: container build did not produce $out/$name.AppImage" >&2
        exit 1
    }
    echo "$out/$name.AppImage"
    exit 0
fi

# Everything from here runs inside Arch Linux. Keep stdout reserved strictly for
# the final AppImage path.
build_in_arch() {
    # Runtime libraries Anything dlopens (not listed in DT_NEEDED because the
    # Rust windowing/GPU/portal crates load them dynamically) plus packaging
    # helpers. With USE_HOST_DRIVERS=1 we ship the glvnd/Vulkan dispatchers and
    # leave Mesa/Vulkan drivers on the host.
    arch_packages="
        binutils
        curl
        dbus
        file
        fontconfig
        freetype2
        libglvnd
        libx11
        libxcb
        libxcursor
        libxext
        libxfixes
        libxi
        libxkbcommon
        libxkbcommon-x11
        libxrandr
        libxrender
        patchelf
        vulkan-icd-loader
        wayland
        xkeyboard-config
    "

    missing=""
    for pkg in $arch_packages; do
        pacman -Q "$pkg" >/dev/null 2>&1 || missing="$missing $pkg"
    done
    if [ -n "$missing" ]; then
        if [ "$(id -u)" = 0 ]; then
            pacman -Sy --needed --noconfirm $missing
        else
            echo "appimage.sh: missing Arch packages:$missing" >&2
            echo "  Install them with: sudo pacman -Sy --needed$missing" >&2
            exit 1
        fi
    fi

    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT

    mkdir -p "$out" "$cache/tmp"

    is_quick_sharun() {
        echo "$quick_sharun_sha256  $1" | sha256sum -c - >/dev/null 2>&1
    }

    if [ -n "${ANYTHING_QUICK_SHARUN:-}" ]; then
        quick_sharun=$ANYTHING_QUICK_SHARUN
        [ -f "$quick_sharun" ] || {
            echo "appimage.sh: there is no $quick_sharun" >&2
            exit 1
        }
    else
        quick_sharun="$cache/quick-sharun-$quick_sharun_rev.sh"
        if ! is_quick_sharun "$quick_sharun"; then
            url="https://raw.githubusercontent.com/pkgforge-dev/Anylinux-AppImages/$quick_sharun_rev/useful-tools/quick-sharun.sh"
            curl -fsSL --retry 3 -o "$stage/quick-sharun.sh" "$url" || {
                echo "appimage.sh: $url could not be fetched" >&2
                exit 1
            }
            is_quick_sharun "$stage/quick-sharun.sh" || {
                echo "appimage.sh: what $url gave is not the quick-sharun.sh that is expected:" >&2
                echo "  expected $quick_sharun_sha256" >&2
                echo "  received $(sha256sum "$stage/quick-sharun.sh" | cut -d' ' -f1)" >&2
                exit 1
            }
            mv "$stage/quick-sharun.sh" "$quick_sharun"
        fi
        chmod 755 "$quick_sharun"
    fi

    # Stage binaries, desktop entry and icon with names matching anything.desktop.
    mkdir -p "$stage/install/bin" "$stage/out"
    cp "$bin/anything" "$bin/anything-cli" "$stage/install/bin/"
    chmod 755 "$stage/install/bin/anything" "$stage/install/bin/anything-cli"

    {
        cat "$root/packaging/linux/anything.desktop"
        echo "X-AppImage-Version=$version"
    } > "$stage/anything.desktop"
    cp "$root/assets/icons/anything-256.png" "$stage/anything.png"

    app="$stage/AppDir"
    mkdir -p "$app"

    export ARCH="$arch"
    export APPIMAGE_ARCH="$arch"
    export VERSION="$version"
    export APPDIR="$app"
    export OUTPATH="$stage/out"
    export OUTNAME="$name.AppImage"
    export MAIN_BIN="anything"
    export DESKTOP="$stage/anything.desktop"
    export ICON="$stage/anything.png"
    export USE_HOST_DRIVERS=1
    export ANYLINUX_LIB=1
    export CROSS_LIBC_DLOPEN=1
    export LIBSYSTEMD_STUB=1
    export DEPLOY_DATADIR=0
    export DEPLOY_LOCALE=0
    # All dlopened libraries are listed explicitly below so packaging does not
    # depend on launching the GUI under Xvfb and never misses Wayland-only libs.
    export STRACE_MODE=0
    export SQUASHFS_METADATA_SIDECAR=1
    export TMPDIR="$cache/tmp"

    "$quick_sharun" \
        "$stage/install/bin/anything" \
        "$stage/install/bin/anything-cli" \
        /usr/lib/libX11.so.6 \
        /usr/lib/libX11-xcb.so.1 \
        /usr/lib/libxcb.so.1 \
        /usr/lib/libxcb-xkb.so.1 \
        /usr/lib/libXcursor.so.1 \
        /usr/lib/libXi.so.6 \
        /usr/lib/libXrender.so.1 \
        /usr/lib/libXfixes.so.3 \
        /usr/lib/libXext.so.6 \
        /usr/lib/libXrandr.so.2 \
        /usr/lib/libxkbcommon.so.0 \
        /usr/lib/libxkbcommon-x11.so.0 \
        /usr/lib/libwayland-client.so.0 \
        /usr/lib/libwayland-egl.so.1 \
        /usr/lib/libwayland-cursor.so.0 \
        /usr/lib/libGL.so.1 \
        /usr/lib/libEGL.so.1 \
        /usr/lib/libGLX.so.0 \
        /usr/lib/libOpenGL.so.0 \
        /usr/lib/libvulkan.so.1 \
        /usr/lib/libdbus-1.so.3 \
        /usr/lib/libfontconfig.so.1

    # Anything has no bundled data under /usr/share or /usr/lib; its /usr/share
    # strings point at host resources (system fonts, zoneinfo, XDG fallback).
    # quick-sharun unconditionally binary-patches those to /tmp/<rand>, which
    # breaks host font/timezone lookups and adds a global /tmp symlink hook.
    # Restore the unpatched binaries (keeping them stripped) and drop the hook
    # when no bundled shared library references the patched /tmp path.
    for program in anything anything-cli; do
        cp -f "$stage/install/bin/$program" "$app/shared/bin/$program"
        strip -s -R .comment --strip-unneeded "$app/shared/bin/$program" 2>/dev/null || :
        chmod 755 "$app/shared/bin/$program"
    done
    if [ -f "$app/bin/01-path-mapping-hardcoded.hook" ]; then
        tmp_share=$(sed -n 's/^_tmp_share=//p' "$app/bin/01-path-mapping-hardcoded.hook")
        tmp_lib=$(sed -n 's/^_tmp_lib=//p' "$app/bin/01-path-mapping-hardcoded.hook")
        needed_by_lib=0
        if [ -n "$tmp_share" ] && grep -rqaoF "/tmp/$tmp_share" "$app/lib" 2>/dev/null; then
            needed_by_lib=1
        fi
        if [ -n "$tmp_lib" ] && grep -rqaoF "/tmp/$tmp_lib" "$app/lib" 2>/dev/null; then
            needed_by_lib=1
        fi
        if [ "$needed_by_lib" = 0 ]; then
            rm -f "$app/bin/01-path-mapping-hardcoded.hook"
        fi
    fi

    # Anything accepts positional search queries (`anything [QUERY]`), so do not
    # treat `$1` as a subcommand selector in AppRun.sh (`anything anything-cli`
    # should search for "anything-cli", not launch anything-cli). Symlink
    # dispatch via ARG0 (`ln -s Anything.AppImage anything-cli`) stays intact.
    if [ -f "$app/AppRun.sh" ]; then
        awk '
            /elif \[ -f "\$APPDIR"\/bin\/"\$1" \]; then/ { skipping = 1; next }
            skipping && /^[[:space:]]*else[[:space:]]*$/ { skipping = 0 }
            skipping { next }
            { print }
        ' "$app/AppRun.sh" > "$stage/AppRun.sh.new"
        sh -n "$stage/AppRun.sh.new"
        mv "$stage/AppRun.sh.new" "$app/AppRun.sh"
        chmod 755 "$app/AppRun.sh"
    fi

    # Standard desktop entry copy, icons, documentation, and AppStream metainfo.
    mkdir -p "$app/share/applications" "$app/share/doc/anything" "$app/share/metainfo"
    cp "$app/anything.desktop" "$app/share/applications/anything.desktop"
    for size in 16 32 48 64 128 256 512; do
        mkdir -p "$app/share/icons/hicolor/${size}x${size}/apps"
        cp "$root/assets/icons/anything-$size.png" \
            "$app/share/icons/hicolor/${size}x${size}/apps/anything.png"
    done
    cp "$root/README.md" "$root/LICENSE" "$app/share/doc/anything/"

    sed -e "s/@VERSION@/$version/g" \
        -e "s/@DATE@/$(date -u ${SOURCE_DATE_EPOCH:+-d "@$SOURCE_DATE_EPOCH"} +%Y-%m-%d)/" \
        "$root/packaging/linux/anything.appdata.xml" \
        > "$app/share/metainfo/io.github.prash_p.anything.appdata.xml"

    # Keep licences of bundled Arch packages alongside the image.
    mkdir -p "$app/share/licenses"
    for pkg in $arch_packages glibc gcc-libs; do
        if [ -d "/usr/share/licenses/$pkg" ]; then
            cp -r "/usr/share/licenses/$pkg" "$app/share/licenses/$pkg"
        fi
    done

    # Unset GITHUB_REPOSITORY / UPINFO so appimagetool does not inject zsync
    # update info: Anything uses its own signed latest.json updater.
    env -u GITHUB_REPOSITORY -u UPINFO "$quick_sharun" --make-appimage

    mv "$stage/out/$name.AppImage" "$out/$name.AppImage"
    chmod 755 "$out/$name.AppImage"
    if [ -n "${HOST_UID:-}" ] && [ -n "${HOST_GID:-}" ]; then
        chown "$HOST_UID:$HOST_GID" "$out/$name.AppImage"
    fi
}

build_in_arch >&2
echo "$out/$name.AppImage"
