#!/bin/sh
# Builds the portable AnyLinux AppImage for Linux from an existing release build:
#
#   cargo build --release -p anything -p anything-cli
#   packaging/linux/appimage-anylinux.sh [output-directory]
#
# Writes anything-<version>-anylinux-<arch>.AppImage and prints its path on
# stdout (all build output goes to stderr). This is built alongside the
# traditional Type-2 AppImage (packaging/linux/appimage.sh) for Linux systems
# with older glibc, musl (such as Alpine), or minimal container environments
# without host GPU drivers.
#
# Packaging follows pkgforge-dev/Anylinux-AppImages conventions:
#
# - Runs inside a digest-pinned Arch Linux container (via docker or podman) so
#   staging under /usr and installing pkgforge's debloated Mesa packages
#   (mesa-nano + Vulkan drivers, including softpipe for driverless hosts) is
#   isolated and matches CI.
# - `quick-sharun` deploys /usr/bin/anything, /usr/bin/anything-cli, their
#   libraries (glibc, ld-linux, X11, Wayland, xkbcommon, D-Bus with
#   LIBSYSTEMD_STUB=1, fontconfig, OpenGL/Vulkan + debloated Mesa), and
#   /usr/share metadata without manually modifying AppDir/shared/ or AppRun.sh.
# - A small `.hook` in AppDir/bin/ preserves positional search queries such as
#   `anything anything-cli` while keeping `anything-cli` symlink dispatch.
# - `pkgforge-dev/appimagetool` packs the AppDir behind `uruntime` with a
#   128 KiB SquashFS metadata sidecar + DwarFS payload.
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
out=${1:-$root/target/dist}
bin=${ANYTHING_BIN_DIR:-$root/target/release}
cache=${ANYTHING_CACHE_DIR:-$root/target/appimage}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
arch=$(uname -m)
name="anything-$version-anylinux-$arch"

# Pinned Arch Linux container image used to stage /usr and install debloated
# Mesa packages in isolation.
arch_image=${ANYTHING_ARCH_IMAGE:-ghcr.io/pkgforge-dev/archlinux@sha256:ec0063ce8f9f4500e11c72267db95780cbae3ddfb75cb2645bfa742c67549f81}

# Pinned commit of pkgforge-dev/Anylinux-AppImages and exact SHA-256 digests
# for quick-sharun.sh and get-debloated-pkgs.sh.
anylinux_rev=1ba082176a85c25c0f82eb282e5e9f218ae4c58c
quick_sharun_sha256=cfa8b0462551c385b5d3602a8b7ecb08a50b428f71d9562636500a76923bfecd
debloated_pkgs_sha256=ed6040110f3c5793be0cb577dc60f2922c90a32ba7e108e37cc1aa0e49fed43b

for program in anything anything-cli; do
    [ -f "$bin/$program" ] || {
        echo "appimage-anylinux.sh: there is no $bin/$program; build the programs first" >&2
        exit 1
    }
done

# Run inside the pinned Arch container unless already invoked inside one
# (ANYTHING_IN_ARCH_CONTAINER=1). Installing binaries under /usr and replacing
# mesa with mesa-nano should always happen in an ephemeral container.
if [ "${ANYTHING_IN_ARCH_CONTAINER:-0}" != 1 ]; then
    runtime_cmd=""
    if command -v docker >/dev/null 2>&1; then
        runtime_cmd=docker
    elif command -v podman >/dev/null 2>&1; then
        runtime_cmd=podman
    else
        echo "appimage-anylinux.sh: building the AnyLinux AppImage requires docker or podman to run the pinned Arch container" >&2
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
        -e "ANYTHING_IN_ARCH_CONTAINER=1" \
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
    if [ -n "${ANYTHING_DEBLOATED_PKGS:-}" ]; then
        dp_abs=$(readlink -f "$ANYTHING_DEBLOATED_PKGS")
        set -- "$@" -v "$dp_abs:/work/get-debloated-pkgs.sh:ro" -e "ANYTHING_DEBLOATED_PKGS=/work/get-debloated-pkgs.sh"
    fi
    "$@" "$arch_image" /bin/sh /work/src/packaging/linux/appimage-anylinux.sh /work/out >&2
    [ -f "$out/$name.AppImage" ] || {
        echo "appimage-anylinux.sh: container build did not produce $out/$name.AppImage" >&2
        exit 1
    }
    echo "$out/$name.AppImage"
    exit 0
fi

# Everything below runs inside the ephemeral Arch Linux container. Keep stdout
# reserved strictly for the final AppImage path.
build_in_arch() {
    # Runtime libraries Anything dlopens (not listed in DT_NEEDED because the
    # Rust windowing/GPU/portal crates load them dynamically) plus packaging
    # helpers. Mesa and Vulkan drivers are installed via get-debloated-pkgs.sh
    # below so the image ships minimal LLVM-free drivers including softpipe.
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
        pacman -Sy --needed --noconfirm $missing
    fi

    stage=$(mktemp -d)
    trap 'rm -rf "$stage"' EXIT

    mkdir -p "$out" "$cache/tmp"

    fetch_pinned() {
        rel_path=$1
        expected_sha=$2
        cache_file=$3
        if echo "$expected_sha  $cache_file" | sha256sum -c - >/dev/null 2>&1; then
            chmod 755 "$cache_file"
            return 0
        fi
        url="https://raw.githubusercontent.com/pkgforge-dev/Anylinux-AppImages/$anylinux_rev/$rel_path"
        tmp_file="$stage/$(basename "$cache_file")"
        curl -fsSL --retry 3 -o "$tmp_file" "$url" || {
            echo "appimage-anylinux.sh: $url could not be fetched" >&2
            exit 1
        }
        echo "$expected_sha  $tmp_file" | sha256sum -c - >/dev/null 2>&1 || {
            echo "appimage-anylinux.sh: $url did not match expected SHA-256:" >&2
            echo "  expected $expected_sha" >&2
            echo "  received $(sha256sum "$tmp_file" | cut -d' ' -f1)" >&2
            exit 1
        }
        mv "$tmp_file" "$cache_file"
        chmod 755 "$cache_file"
    }

    if [ -n "${ANYTHING_QUICK_SHARUN:-}" ]; then
        quick_sharun=$ANYTHING_QUICK_SHARUN
        [ -f "$quick_sharun" ] || {
            echo "appimage-anylinux.sh: there is no $quick_sharun" >&2
            exit 1
        }
    else
        quick_sharun="$cache/quick-sharun-$anylinux_rev.sh"
        fetch_pinned "useful-tools/quick-sharun.sh" "$quick_sharun_sha256" "$quick_sharun"
    fi

    if [ -n "${ANYTHING_DEBLOATED_PKGS:-}" ]; then
        debloated_pkgs=$ANYTHING_DEBLOATED_PKGS
        [ -f "$debloated_pkgs" ] || {
            echo "appimage-anylinux.sh: there is no $debloated_pkgs" >&2
            exit 1
        }
    else
        debloated_pkgs="$cache/get-debloated-pkgs-$anylinux_rev.sh"
        fetch_pinned "useful-tools/get-debloated-pkgs.sh" "$debloated_pkgs_sha256" "$debloated_pkgs"
    fi

    # Install pkgforge's minimal LLVM-free Mesa (OpenGL + softpipe fallback)
    # and Vulkan drivers so Anything renders even in minimal containers without
    # host GPU drivers.
    "$debloated_pkgs" --add-mesa --prefer-nano

    # Install Anything's binaries and metadata into standard /usr locations so
    # quick-sharun deploys everything through its normal pipeline.
    install -Dm755 "$bin/anything" /usr/bin/anything
    install -Dm755 "$bin/anything-cli" /usr/bin/anything-cli

    mkdir -p /usr/share/applications /usr/share/metainfo /usr/share/anything /usr/share/doc/anything /usr/share/licenses/anything
    {
        cat "$root/packaging/linux/anything.desktop"
        echo "X-AppImage-Version=$version"
    } > /usr/share/applications/anything.desktop
    chmod 644 /usr/share/applications/anything.desktop

    for size in 16 32 48 64 128 256 512; do
        install -Dm644 "$root/assets/icons/anything-$size.png" \
            "/usr/share/icons/hicolor/${size}x${size}/apps/anything.png"
    done

    sed -e "s/@VERSION@/$version/g" \
        -e "s/@DATE@/$(date -u ${SOURCE_DATE_EPOCH:+-d "@$SOURCE_DATE_EPOCH"} +%Y-%m-%d)/" \
        "$root/packaging/linux/anything.appdata.xml" \
        > /usr/share/metainfo/io.github.prash_p.anything.appdata.xml
    chmod 644 /usr/share/metainfo/io.github.prash_p.anything.appdata.xml

    install -Dm644 "$root/README.md" /usr/share/anything/README.md
    install -Dm644 "$root/LICENSE" /usr/share/anything/LICENSE
    install -Dm644 "$root/README.md" /usr/share/doc/anything/README.md
    install -Dm644 "$root/LICENSE" /usr/share/licenses/anything/LICENSE

    app="$stage/AppDir"
    mkdir -p "$app"

    export ARCH="$arch"
    export APPIMAGE_ARCH="$arch"
    export VERSION="$version"
    export APPDIR="$app"
    export OUTPATH="$stage/out"
    export OUTNAME="$name.AppImage"
    export MAIN_BIN="anything"
    export DESKTOP="/usr/share/applications/anything.desktop"
    export ICON="/usr/share/icons/hicolor/256x256/apps/anything.png"
    export DEPLOY_OPENGL=1
    export DEPLOY_VULKAN=1
    export DEPLOY_COMMON_LIBS=1
    export ANYLINUX_LIB=1
    export CROSS_LIBC_DLOPEN=1
    export LIBSYSTEMD_STUB=1
    export DEPLOY_DATADIR=0
    export DEPLOY_LOCALE=0
    # All dlopened libraries are covered explicitly below and via
    # DEPLOY_OPENGL/DEPLOY_VULKAN/DEPLOY_COMMON_LIBS so packaging does not
    # depend on launching the GUI under Xvfb and never misses Wayland-only libs.
    export STRACE_MODE=0
    export SQUASHFS_METADATA_SIDECAR=1
    export TMPDIR="$cache/tmp"
    mkdir -p "$OUTPATH"

    "$quick_sharun" \
        /usr/bin/anything \
        /usr/bin/anything-cli \
        /usr/lib/libX11.so.6 \
        /usr/lib/libXrender.so.1 \
        /usr/lib/libdbus-1.so.3 \
        /usr/lib/libfontconfig.so.1 \
        /usr/share/anything \
        /usr/share/icons/hicolor \
        /usr/share/metainfo \
        /usr/share/doc/anything \
        /usr/share/licenses/anything

    # Preserve positional search queries (`anything [QUERY]`): AppRun.sh checks
    # `elif [ -f "$APPDIR"/bin/"$1" ]`, which would hijack `anything anything-cli`
    # and launch `anything-cli` instead of searching for it. A hook intercepts
    # only that case while leaving symlink dispatch (`ARG0=anything-cli`) and
    # unmodified AppRun.sh intact.
    cat <<'HOOK' > "$app/bin/99-anything-dispatch.hook"
#!/bin/sh
if [ ! -f "$APPDIR/bin/${ARG0##*/}" ] && [ -n "${1:-}" ] && [ -f "$APPDIR/bin/$1" ]; then
    set -- "$APPDIR/bin/$MAIN_BIN" "$@"
    if [ "${APPIMAGE_DEBUG:-}" = 1 ]; then
        cat /etc/os-release >"$PWD"/"${APPIMAGE##*/}"-debug.log || :
        export LD_DEBUG=libs VK_LOADER_DEBUG=all LIBGL_DEBUG=verbose
        export MESA_LOG_LEVEL=debug EGL_LOG_LEVEL=debug LC_ALL=C
        export CROSS_LIBC_DLOPEN_DEBUG=1 SHARUN_PRINTENV=1
        "$@" 2>>"$PWD"/"${APPIMAGE##*/}"-debug.log || :
        >&2 echo "Debug log at: '$PWD/${APPIMAGE##*/}-debug.log'"
        exit 0
    fi
    exec "$@"
fi
HOOK
    chmod 644 "$app/bin/99-anything-dispatch.hook"

    # Anything uses its own minisign-verified updater; do not embed an
    # AppImageUpdate UPINFO string into the ELF header.
    env -u GITHUB_REPOSITORY -u UPINFO "$quick_sharun" --make-appimage

    produced="$OUTPATH/$OUTNAME"
    [ -f "$produced" ] || {
        echo "appimage-anylinux.sh: quick-sharun did not produce $produced" >&2
        exit 1
    }

    mv -f "$produced" "$out/$name.AppImage"
    chmod 755 "$out/$name.AppImage"
    if [ -n "${HOST_UID:-}" ] && [ -n "${HOST_GID:-}" ]; then
        chown "$HOST_UID:$HOST_GID" "$out/$name.AppImage" 2>/dev/null || :
    fi
}

build_in_arch >&2
echo "$out/$name.AppImage"
