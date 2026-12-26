#!/bin/bash
# Cuts files in the window and pastes them: in the window itself, and in the
# file managers of Linux desktops, which move them then. Once under X11
# (where the program owns the clipboard itself) and once under Wayland
# (where the compositor is asked to offer it).
#
#   scripts/clipboard/linux-test.sh <folder of the built programs> <folder for screenshots and logs>
#
# Everything happens on screens of its own that nobody sees, with files and
# an index in a folder of its own. Needs:
#   X11:      Xvfb, openbox, xdotool, xclip, import (ImageMagick), a session
#             bus (dbus-run-session), and file managers: each of pcmanfm,
#             thunar, nemo, nautilus and dolphin that is installed is tried
#   Wayland:  sway, grim, jq, wtype, wl-paste and wl-copy (wl-clipboard);
#             thunar or nemo for the file manager
# A half that lacks its tools is left out, and said to be.
set -u

bin=$(cd "${1:?the folder of the built programs}" && pwd)
out=${2:?where to put screenshots and logs}
mkdir -p "$out"
out=$(cd "$out" && pwd)
# The file managers ask a session bus for their settings: one of our own.
if [ -z "${ANYTHING_OWN_BUS:-}" ] && command -v dbus-run-session > /dev/null; then
    ANYTHING_OWN_BUS=1 exec dbus-run-session -- "$0" "$bin" "$out"
fi
work=$(mktemp -d)
files="$work/home/files"
from="$files/from"
elsewhere="$files/elsewhere"
shelf="$files/shelfhere"
failures=0
# How often files are cut, pasted in the window and taken back under
# Wayland, where what the window was given to paste used to be a matter
# of chance.
rounds=${ROUNDS:-5}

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
# within <seconds> <command>...: try until it succeeds.
within() {
    local seconds=$1 n=0
    shift
    while ! "$@"; do
        n=$((n + 1))
        [ "$n" -ge $((seconds * 4)) ] && return 1
        sleep 0.25
    done
}

# ours <command>...: run with a home of its own, so that nothing of whoever
# runs this is read or written, and drawn without a graphics card.
ours() {
    HOME="$work/home" XDG_DATA_HOME="$work/xdg-data" XDG_CONFIG_HOME="$work/xdg-config" \
        XDG_CACHE_HOME="$work/xdg-cache" LIBGL_ALWAYS_SOFTWARE=1 "$@"
}
running() { pgrep -f "$bin/anything --data-dir $work/data" > /dev/null; }
# What is in a folder, in order, in a line.
in_folder() { ls "$1" 2> /dev/null | sort | tr '\n' ' '; }
all="cutme-one.txt cutme-three.txt cutme-two.txt "
moved_to() { [ "$(in_folder "$1")" = "$all" ] && [ -z "$(in_folder "$from")" ]; }
copied_to() { [ "$(in_folder "$1")" = "$all" ] && [ "$(in_folder "$from")" = "$all" ]; }
untouched() { [ "$(in_folder "$from")" = "$all" ] && [ -z "$(in_folder "$elsewhere")$(in_folder "$shelf")" ]; }
where() {
    echo "   from: $(in_folder "$from")"
    echo "   elsewhere: $(in_folder "$elsewhere")"
    echo "   shelfhere: $(in_folder "$shelf")"
}
# What the program said, and must not have.
said_nothing_bad() {
    if grep -i "panicked" "$out"/"$1"-program*.txt; then
        return 1
    fi
}

# The two halves say how keys are pressed, how the window is found and how
# the clipboard is read:
#   press <cut|copy|paste|undo|escape|down|all|find>
#   write <text>          typed into whatever has the keyboard
#   to_window             the window of the program gets the keyboard
#   shown                 whether that window is there
#   picture <name>
#   clip <form>           what the clipboard holds in that form
#   clip_forms            the forms it is offered in, one to a line
#   copy_elsewhere <text> another program copies this
half=

# again: three files where they are cut, two empty folders, an index of
# them, and the window with the three files listed. (The program is started
# anew each time: a file manager moves files behind its back, and what it
# knows of them afterwards is not what is tested here.)
again() {
    if running; then
        ours "$bin/anything" --data-dir "$work/data" --quit 2> /dev/null
        not_running() { ! running; }
        within 10 not_running || pkill -9 -f "$bin/anything --data-dir $work/data"
    fi
    rm -rf "$files" "$work/data"
    mkdir -p "$from" "$elsewhere" "$shelf"
    for name in one two three; do echo "cut and pasted, $name" > "$from/cutme-$name.txt"; done
    ours "$bin/anything-cli" --data-dir "$work/data" index "$files" > /dev/null 2>&1 || bad "indexing failed"
    echo '{"keep_running":true,"asked_about_closing":true,"hotkey":""}' > "$work/data/background.json"
    (cd "$work" && ours "$bin/anything" --data-dir "$work/data" --verbose cutme \
        >> "$out/$half-program.txt" 2>&1 &)
    if ! within 40 shown; then
        bad "the window did not come up"
        return 1
    fi
    sleep 2.5
    to_window
}
# All three files, chosen in the list.
choose() {
    press down
    press all
}
# (Not called "cut": that is a program, which other parts of the tests use.)
cut_them() {
    choose
    press cut
    sleep 1
}
# Into the folder "shelfhere", in the window: it is looked for, chosen, and
# pasted into.
paste_on_shelf() {
    press find
    write shelfhere
    sleep 1.5
    press down
    press paste
}
# The words that say what is to become of files on the clipboard.
said_cut() { [ "$(clip x-special/gnome-copied-files | head -n 1)" = cut ]; }
no_files() { ! clip_forms | grep -q "x-special/gnome-copied-files\|text/uri-list"; }
paths() { printf '%s\n' "$from/cutme-one.txt" "$from/cutme-three.txt" "$from/cutme-two.txt"; }
is_paths() { [ "$(clip "$1" | sort)" = "$(paths)" ]; }
addresses() {
    [ "$(clip text/uri-list | tr -d '\r' | sort)" = "$(paths | sed 's|^|file://|')" ]
}

# ------------------------------------------------------------ what is tried

# What the clipboard holds when files are cut.
on_the_clipboard() {
    say "$half: what is on the clipboard when files are cut"
    again || return
    cut_them
    picture 1-cut
    clip_forms | sed 's/^/   /'
    check "the files, as files that were cut (for GNOME's file managers and their relatives)" said_cut
    check "and for KDE's" test "$(clip application/x-kde-cutselection)" = 1
    check "their addresses" addresses
    for form in "text/plain;charset=utf-8" text/plain UTF8_STRING; do
        check "their paths as text ($form)" is_paths "$form"
    done
}

# with_manager <program>: cut in the window, pasted in a file manager.
with_manager() {
    say "$half: cut here, pasted in $1"
    again || return
    cut_them
    check "the clipboard says that they were cut" said_cut
    paste_in_manager "$1" "$elsewhere" "2-$1" || return
    where
    check "$1 has moved the files" within 15 moved_to "$elsewhere"
    close_manager "$1"
    # Back in the window: the files are gone from where they were cut, and
    # with that they are no longer cut.
    to_window
    check "after that nothing is on the clipboard to be moved again" within 8 no_files
    picture "3-after-$1"
}

# What is no longer cut is not for a file manager to move.
called_off() {
    say "$half: cut and called off with Escape, then pasted in $1"
    again || return
    cut_them
    check "the clipboard says that they were cut" said_cut
    press escape
    sleep 1
    picture 4-called-off
    check "after Escape the clipboard holds no files" no_files
    paste_in_manager "$1" "$elsewhere" "4-$1" || return
    sleep 3
    where
    check "$1 has moved nothing" untouched
    close_manager "$1"
}

pasted_here() {
    say "$half: cut and pasted in the window, taken back, then pasted in $1"
    again || return
    cut_them
    paste_on_shelf
    check "the files are in the folder they were pasted into" within 10 moved_to "$shelf"
    picture 5-pasted-here
    check "after that the clipboard holds no files" within 5 no_files
    press undo
    check "taken back, they are where they were" within 10 untouched
    paste_in_manager "$1" "$elsewhere" "5-$1" || return
    sleep 3
    where
    check "$1 has moved nothing" untouched
    close_manager "$1"
}

copied() {
    say "$half: copied here, pasted in $1"
    again || return
    choose
    press copy
    sleep 1.5
    check "the clipboard says that they were copied" test "$(clip x-special/gnome-copied-files | head -n 1)" = copy
    paste_in_manager "$1" "$elsewhere" "6-$1" || return
    where
    check "$1 has copied the files" within 15 copied_to "$elsewhere"
    close_manager "$1"
}

something_else() {
    say "$half: cut, then something else is copied in another program"
    again || return
    cut_them
    copy_elsewhere "something else"
    sleep 1.5
    to_window
    sleep 1.5
    picture 7-something-else
    paste_on_shelf
    sleep 2.5
    where
    check "pasting in the window moves nothing" untouched
    check "what was copied is still on the clipboard" test "$(clip UTF8_STRING)" = "something else"
}

put_away() {
    say "$half: cut, then the window is put away"
    again || return
    cut_them
    check "the clipboard says that they were cut" said_cut
    close_window
    sleep 1.5
    check "the program keeps running" running
    check "the clipboard holds no files" no_files
}

# --------------------------------------------------------------------- X11

x11() {
    half=x11
    say "X11: a screen, a window manager"
    export DISPLAY=:86
    unset WAYLAND_DISPLAY
    Xvfb "$DISPLAY" -screen 0 1700x900x24 -nolisten tcp > /dev/null 2>&1 &
    local screen=$!
    sleep 1
    openbox > /dev/null 2>&1 &
    local manager=$!
    sleep 0.5

    window() { xdotool search --onlyvisible --name '^Anything$' 2> /dev/null | head -n 1; }
    shown() { [ -n "$(window)" ]; }
    to_window() {
        xdotool windowactivate --sync "$(window)" 2> /dev/null
        xdotool windowsize "$(window)" 900 700 2> /dev/null
        xdotool windowmove "$(window)" 10 10 2> /dev/null
        sleep 0.6
    }
    close_window() {
        to_window
        xdotool key alt+F4
        hidden() { ! shown; }
        within 6 hidden
    }
    picture() { import -window root "$out/x11-$1.png" 2> /dev/null || true; }
    press() {
        local keys
        case $1 in
            cut) keys=ctrl+x ;; copy) keys=ctrl+c ;; paste) keys=ctrl+v ;; undo) keys=ctrl+z ;;
            escape) keys=Escape ;; down) keys=Down ;; all) keys=ctrl+a ;; find) keys=ctrl+f ;;
        esac
        xdotool key --clearmodifiers "$keys"
        sleep 0.5
    }
    write() { xdotool type --delay 30 "$1"; }
    clip() { timeout 5 xclip -selection clipboard -o -t "$1" 2> /dev/null; }
    clip_forms() { clip TARGETS; }
    copy_elsewhere() { printf '%s' "$1" | xclip -selection clipboard -i; }
    # paste_in_manager <program> <folder> <picture>: its window on that
    # folder, a click into it, and the key for pasting.
    paste_in_manager() {
        local class there
        case $1 in
            pcmanfm) class=pcmanfm ;; thunar) class=Thunar ;; nemo) class=Nemo ;;
            nautilus) class=org.gnome.Nautilus ;; dolphin) class=dolphin ;;
        esac
        (cd "$work" && ours "$1" "$2" > "$out/x11-$1.txt" 2>&1 &)
        there() { xdotool search --onlyvisible --class "$class" 2> /dev/null | grep -q .; }
        if ! within 30 there; then
            bad "the window of $1 did not come up"
            tail -n 5 "$out/x11-$1.txt"
            return 1
        fi
        sleep 3
        local its
        its=$(xdotool search --onlyvisible --class "$class" | tail -n 1)
        xdotool windowactivate --sync "$its" 2> /dev/null
        xdotool windowsize "$its" 760 600 2> /dev/null
        xdotool windowmove "$its" 920 150 2> /dev/null
        sleep 1
        # Into the folder, which is empty there.
        xdotool mousemove 1560 620 click 1
        sleep 0.6
        xdotool key --clearmodifiers ctrl+v
        sleep 2
        picture "$3"
    }
    close_manager() {
        pkill -x "$1" 2> /dev/null
        sleep 0.8
    }

    local managers=() one
    for one in pcmanfm thunar nemo nautilus dolphin; do
        command -v "$one" > /dev/null && managers+=("$one")
    done
    echo "file managers here: ${managers[*]:-none}"
    on_the_clipboard
    if [ ${#managers[@]} = 0 ]; then
        warn "there is no file manager here, so pasting in one was not tried under X11"
        failures=$((failures + 1))
    else
        for one in "${managers[@]}"; do with_manager "$one"; done
        called_off "${managers[0]}"
        pasted_here "${managers[0]}"
        copied "${managers[0]}"
    fi
    something_else
    put_away
    check "the program had nothing to complain of" said_nothing_bad x11
    ours "$bin/anything" --data-dir "$work/data" --quit 2> /dev/null
    sleep 1
    pkill -9 -f "$bin/anything --data-dir $work/data" 2> /dev/null
    kill "$manager" "$screen" 2> /dev/null
    wait 2> /dev/null
}

# ----------------------------------------------------------------- Wayland

wayland() {
    half=wayland
    say "Wayland: a compositor, a keyboard"
    unset DISPLAY
    export XDG_RUNTIME_DIR="$work/run" WAYLAND_DISPLAY=wayland-1
    mkdir -p "$XDG_RUNTIME_DIR"
    chmod 700 "$XDG_RUNTIME_DIR"
    cat > "$work/sway.conf" <<EOF
output HEADLESS-1 resolution 1700x900 position 0,0
xwayland disable
default_border none
focus_follows_mouse no
EOF
    WLR_BACKENDS=headless WLR_RENDERER=pixman WLR_LIBINPUT_NO_DEVICES=1 \
        sway -c "$work/sway.conf" > "$out/wayland-sway.txt" 2>&1 &
    local compositor=$!
    socket() { [ -S "$XDG_RUNTIME_DIR/wayland-1" ]; }
    if ! within 10 socket; then
        warn "the compositor (sway) did not start here, so nothing was tried under Wayland"
        tail -n 20 "$out/wayland-sway.txt"
        failures=$((failures + 1))
        return
    fi
    SWAYSOCK=$(ls "$XDG_RUNTIME_DIR"/sway-ipc.* | head -n 1)
    export SWAYSOCK
    # A screen that nobody sees has no keyboard either, and a compositor
    # gives the keyboard to no window then. This one is there for as long
    # as its program waits before it types (an hour, which it is not given).
    wtype -s 3600000 -k a > /dev/null 2>&1 &
    local keyboard=$!
    sleep 0.5

    windows() { swaymsg -t get_tree | jq -r "[.. | objects | select(.app_id? == \"$1\")] | length"; }
    shown() { [ "$(windows anything)" = 1 ]; }
    to_window() {
        swaymsg '[app_id="anything"] focus' > /dev/null
        sleep 0.6
    }
    close_window() {
        swaymsg '[app_id="anything"] kill' > /dev/null
        gone() { [ "$(windows anything)" = 0 ]; }
        within 10 gone
    }
    picture() { grim "$out/wayland-$1.png" 2> /dev/null || true; }
    # (A keyboard of its own for each key: it waits a moment before it
    # types, until the window has heard of it.)
    press() {
        case $1 in
            cut) wtype -s 400 -M ctrl x -m ctrl ;; copy) wtype -s 400 -M ctrl c -m ctrl ;;
            paste) wtype -s 400 -M ctrl v -m ctrl ;; undo) wtype -s 400 -M ctrl z -m ctrl ;;
            escape) wtype -s 400 -k Escape ;; down) wtype -s 400 -k Down ;;
            all) wtype -s 400 -M ctrl a -m ctrl ;; find) wtype -s 400 -M ctrl f -m ctrl ;;
        esac
        sleep 0.5
    }
    write() { wtype -s 400 -d 50 "$1"; }
    clip() { timeout 5 wl-paste -n -t "$1" 2> /dev/null; }
    clip_forms() { timeout 5 wl-paste -l 2> /dev/null; }
    copy_elsewhere() { printf '%s' "$1" | wl-copy; }
    paste_in_manager() {
        local id
        case $1 in
            thunar) id=thunar ;; nemo) id=nemo ;;
        esac
        (cd "$work" && GDK_BACKEND=wayland ours "$1" "$2" > "$out/wayland-$1.txt" 2>&1 &)
        there() { [ "$(windows "$id")" -ge 1 ]; }
        if ! within 30 there; then
            bad "the window of $1 did not come up"
            tail -n 5 "$out/wayland-$1.txt"
            return 1
        fi
        sleep 3
        swaymsg "[app_id=\"$id\"] focus" > /dev/null
        sleep 1
        # (A second key that means nothing comes after the one for pasting:
        # this keyboard has just the keys that it is told to press, and
        # GTK does not find the last key of a keyboard among its shortcuts.)
        wtype -s 400 -M ctrl v -m ctrl -k VoidSymbol
        sleep 2
        picture "$3"
    }
    close_manager() {
        pkill -x "$1" 2> /dev/null
        sleep 0.8
    }

    on_the_clipboard

    say "Wayland: cut, pasted in the window and taken back, $rounds times over"
    # What the window is given when the key for pasting is pressed is the
    # text on the clipboard. It has to be the paths each time, whichever
    # of the names for text the window toolkit happens to ask for.
    local round
    if again; then
        for round in $(seq "$rounds"); do
            press find
            write cutme
            sleep 1.5
            cut_them
            paste_on_shelf
            check "round $round: the files are in the folder they were pasted into" within 10 moved_to "$shelf"
            press undo
            check "round $round: taken back, they are where they were" within 10 untouched
            sleep 1
        done
        picture 2-rounds
    fi

    local one=
    for candidate in thunar nemo; do
        command -v "$candidate" > /dev/null && one=$candidate && break
    done
    if [ -n "$one" ]; then
        with_manager "$one"
        called_off "$one"
        copied "$one"
    else
        warn "there is no file manager for Wayland here (thunar, nemo), so pasting in one was not tried there"
        failures=$((failures + 1))
    fi
    something_else
    put_away
    check "the program had nothing to complain of" said_nothing_bad wayland
    ours "$bin/anything" --data-dir "$work/data" --quit 2> /dev/null
    sleep 1
    pkill -9 -f "$bin/anything --data-dir $work/data" 2> /dev/null
    kill "$keyboard" "$compositor" 2> /dev/null
    wait 2> /dev/null
}

# ONLY=x11 or ONLY=wayland tries one of the two.
only=${ONLY:-}
if [ "$only" = wayland ]; then
    :
elif have Xvfb openbox xdotool xclip; then
    x11
else
    warn "nothing was tried under X11"
    failures=$((failures + 1))
fi
if [ "$only" = x11 ]; then
    :
elif have sway jq wtype wl-paste wl-copy; then
    wayland
else
    warn "nothing was tried under Wayland"
    failures=$((failures + 1))
fi
rm -rf "$work"

echo
if [ "$failures" -gt 0 ]; then
    echo "$failures things were not as they should be"
    exit 1
fi
echo "everything was as it should be"
