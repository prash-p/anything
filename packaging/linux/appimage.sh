#!/bin/sh
# Builds the AppImage for Linux from an existing release build:
#
#   cargo build --release -p anything -p anything-cli
#   packaging/linux/appimage.sh [output-directory]
#
# Writes anything-<version>-<arch>.AppImage and prints its path. (Without
# "linux" in the name: there are AppImages for nothing else.)
#
# An AppImage is one file: a small program, the runtime, and behind it a
# file system image with the application in it. Started, the runtime mounts
# the image and runs the AppRun it finds there. The image is made with
# mksquashfs (squashfs-tools). The runtime is the one that the AppImage
# project releases (https://github.com/AppImage/type2-runtime); it is
# fetched with curl, kept under target/, and used only if it is the very
# file that is named here by its SHA-256. To use another, name the file in
# ANYTHING_APPIMAGE_RUNTIME.
#
# A few libraries come along, taken from this computer (see "families"
# below, and "packages" for what has to be installed for it).
set -eu

root=$(CDPATH= cd -- "$(dirname -- "$0")/../.." && pwd)
out=${1:-$root/target/dist}
bin=${ANYTHING_BIN_DIR:-$root/target/release}
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$root/Cargo.toml" | head -n 1)
arch=$(uname -m)
name="anything-$version-$arch"

# The libraries that come along. A desktop has what a window is made of
# (X11 or Wayland, OpenGL), and the image brings none of that: it is the
# system's, and tied to it. What is listed here is what the window toolkit
# asks for by name besides, and what a system can be without: the X11 half
# of the keyboard library is only there where something else has brought
# it, for one, and without it there is no window under X11.
#
# One family to a line. The last name is the library that is asked for; the
# ones before it are of the same build and have to be loaded before it. The
# program asks the system for the last one, and only where the system has
# none does it load the family from the image
# (crates/anything-gui/src/appimage.rs). A library that others here need
# comes before them, so that it is there, the system's or ours, when they
# are loaded. The two halves of the keyboard library are one family: one
# version of the one does not work with another of the other.
families='libXrender.so.1
libXfixes.so.3
libXcursor.so.1
libXext.so.6
libXi.so.6
libxcb-xkb.so.1
libxkbcommon.so.0 libxkbcommon-x11.so.0'
# The packages of Debian and Ubuntu that they are in.
packages='libxrender1 libxfixes3 libxcursor1 libxext6 libxi6 libxcb-xkb1 libxkbcommon0 libxkbcommon-x11-0'

# The release of the runtime, and what its files are. Both were compared
# with the signatures that the release carries, by the key in
# signing-pubkey.asc of that project (570C 77AC EA40 C0F1 B758 902C BF96
# CCA5 6490 F695). For a later release, change all three.
runtime_release=20251108
case "$arch" in
    x86_64) runtime_sha256=2fca8b443c92510f1483a883f60061ad09b46b978b2631c807cd873a47ec260d ;;
    aarch64) runtime_sha256=00cbdfcf917cc6c0ff6d3347d59e0ca1f7f45a6df1a428a0d6d8a78664d87444 ;;
    *) runtime_sha256= ;;
esac

command -v mksquashfs >/dev/null 2>&1 || {
    echo "appimage.sh: mksquashfs is not installed (it is in the package squashfs-tools)" >&2
    exit 1
}

# What kind of processor a program or a library is for, as its file says.
made_for() {
    od -An -tx1 -j18 -N2 "$1" | tr -d ' \n'
}

# library <name>: the file of the library of that name on this computer,
# for the processor that the programs are for.
library() {
    for dir in $(ldconfig -p 2>/dev/null | sed -n 's|^[[:space:]]*'"$1"' .*=> \(/.*\)/[^/]*$|\1|p') \
        /usr/lib/"$arch"-linux-gnu /usr/lib64 /usr/lib; do
        if [ -f "$dir/$1" ] && [ "$(made_for "$dir/$1")" = "$(made_for "$bin/anything")" ]; then
            echo "$dir/$1"
            return
        fi
    done
    return 1
}

# licence <file of a library>: the file with the licence of the package
# that the library is of, and the name of that package.
licence() {
    command -v dpkg-query >/dev/null 2>&1 || return 1
    package=$(dpkg-query -S "$(readlink -f "$1")" 2>/dev/null | head -n 1 | sed 's/:.*//')
    [ -n "$package" ] && [ -f "/usr/share/doc/$package/copyright" ] || return 1
    echo "$package"
}
for program in anything anything-cli; do
    [ -f "$bin/$program" ] || {
        echo "appimage.sh: there is no $bin/$program; build the programs first" >&2
        exit 1
    }
done

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

is_the_runtime() {
    echo "$runtime_sha256  $1" | sha256sum -c - >/dev/null 2>&1
}

if [ -n "${ANYTHING_APPIMAGE_RUNTIME:-}" ]; then
    runtime=$ANYTHING_APPIMAGE_RUNTIME
    [ -f "$runtime" ] || {
        echo "appimage.sh: there is no $runtime" >&2
        exit 1
    }
else
    [ -n "$runtime_sha256" ] || {
        echo "appimage.sh: no runtime is known for $arch; name one in ANYTHING_APPIMAGE_RUNTIME" >&2
        exit 1
    }
    runtime="$root/target/appimage/runtime-$arch-$runtime_release"
    if ! is_the_runtime "$runtime"; then
        url="https://github.com/AppImage/type2-runtime/releases/download/$runtime_release/runtime-$arch"
        curl -fsSL --retry 3 -o "$stage/runtime" "$url" || {
            echo "appimage.sh: $url could not be fetched" >&2
            exit 1
        }
        is_the_runtime "$stage/runtime" || {
            echo "appimage.sh: what $url gave is not the runtime that is expected:" >&2
            echo "  expected $runtime_sha256" >&2
            echo "  received $(sha256sum "$stage/runtime" | cut -d' ' -f1)" >&2
            exit 1
        }
        mkdir -p "$(dirname "$runtime")"
        mv "$stage/runtime" "$runtime"
    fi
fi

# What the image holds: the programs where a system has them, and at the top
# what the runtime and the desktops look for.
app="$stage/Anything.AppDir"
mkdir -p "$app/usr/bin" "$app/usr/share/applications" "$app/usr/share/doc/anything" "$out"
cp "$bin/anything" "$bin/anything-cli" "$app/usr/bin/"
cp "$root/packaging/linux/AppRun" "$app/AppRun"
chmod 755 "$app/AppRun" "$app/usr/bin/anything" "$app/usr/bin/anything-cli"
# The menu entry, with the version for the programs that manage AppImages.
{
    cat "$root/packaging/linux/anything.desktop"
    echo "X-AppImage-Version=$version"
} > "$app/anything.desktop"
cp "$app/anything.desktop" "$app/usr/share/applications/anything.desktop"
for size in 16 32 48 64 128 256 512; do
    mkdir -p "$app/usr/share/icons/hicolor/${size}x${size}/apps"
    cp "$root/assets/icons/anything-$size.png" "$app/usr/share/icons/hicolor/${size}x${size}/apps/anything.png"
done
cp "$root/assets/icons/anything-256.png" "$app/anything.png"
ln -s anything.png "$app/.DirIcon"
cp "$root/README.md" "$root/LICENSE" "$app/usr/share/doc/anything/"

# What describes the application to the catalogues of applications.
mkdir -p "$app/usr/share/metainfo"
sed -e "s/@VERSION@/$version/g" -e "s/@DATE@/$(date -u ${SOURCE_DATE_EPOCH:+-d "@$SOURCE_DATE_EPOCH"} +%Y-%m-%d)/" \
    "$root/packaging/linux/anything.appdata.xml" \
    > "$app/usr/share/metainfo/io.github.prash_p.anything.appdata.xml"

# The libraries, the list of them for the program, and their licences.
mkdir -p "$app/usr/lib/anything" "$app/usr/share/doc/anything/licences"
{
    echo "# The libraries in this folder, for a system that is without them: one"
    echo "# family to a line, the library that is asked for last. Anything loads a"
    echo "# family only where the system has none (packaging/linux/appimage.sh)."
    printf '%s\n' "$families"
} > "$app/usr/lib/anything/families"
for library in $families; do
    file=$(library "$library") || {
        echo "appimage.sh: there is no $library on this computer, to go into the image." >&2
        echo "  On Debian and Ubuntu: sudo apt-get install $packages" >&2
        exit 1
    }
    cp -L "$file" "$app/usr/lib/anything/$library"
    chmod 644 "$app/usr/lib/anything/$library"
    if package=$(licence "$file"); then
        cp "/usr/share/doc/$package/copyright" "$app/usr/share/doc/anything/licences/$package.txt"
    else
        echo "appimage.sh: no licence was found for $library; the image is without it" >&2
    fi
done
chmod -R u+rwX,go+rX,go-w "$app"

mksquashfs "$app" "$stage/image.squashfs" \
    -root-owned -noappend -no-xattrs -comp zstd -no-progress >/dev/null

cat "$runtime" "$stage/image.squashfs" > "$out/$name.AppImage"
chmod 755 "$out/$name.AppImage"
echo "$out/$name.AppImage"
