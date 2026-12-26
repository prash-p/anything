#!/bin/bash
# Cuts files in the window on a Mac and pastes them: in the window itself,
# and in the Finder.
#
#   scripts/clipboard/mac-test.sh <Anything.app> <folder for screenshots and logs>
#
# The clipboard of a Mac holds files without saying whether they were cut
# or copied: it is the Finder that is told which, by the keys. Command+V
# copies what is on the clipboard, Option+Command+V moves it. Both are
# tried here, in a window of the Finder.
#
# Needs a Mac with somebody signed in (a screen and a Finder), the Swift
# compiler, and the permission to move the pointer and press keys
# (Accessibility, for the program that runs this script), which the CI
# machines have. Without it the script says so and tries nothing. It moves
# the real pointer, presses real keys and uses the real clipboard: not for
# a Mac that somebody is working at. Everything it indexes and writes is in
# a folder of its own that it makes.
set -u

app=$(cd "${1:?the application}" && pwd)
out=${2:?where to put screenshots}
mkdir -p "$out"
out=$(cd "$out" && pwd)
here=$(cd "$(dirname "$0")" && pwd)
bin="$app/Contents/MacOS/anything"
cli="$app/Contents/MacOS/anything-cli"
work=$(cd "$(mktemp -d)" && pwd -P)
data="$work/data"
files="$work/files"
from="$files/from"
elsewhere="$files/elsewhere"
shelf="$files/shelfhere"
look="$work/look"
hand="$work/hand"
clip="$work/clip"
finder=com.apple.finder
. "$here/../mac/common.sh"

# What is in a folder, in order, in a line.
in_folder() { ls "$1" 2>/dev/null | sort | tr '\n' ' '; }
all="cutme-one.txt cutme-three.txt cutme-two.txt "
moved_to() { [ "$(in_folder "$1")" = "$all" ] && [ -z "$(in_folder "$from")" ]; }
copied_to() { [ "$(in_folder "$1")" = "$all" ] && [ "$(in_folder "$from")" = "$all" ]; }
untouched() { [ "$(in_folder "$from")" = "$all" ] && [ -z "$(in_folder "$elsewhere")$(in_folder "$shelf")" ]; }
where() {
    echo "   from: $(in_folder "$from")"
    echo "   elsewhere: $(in_folder "$elsewhere")"
    echo "   shelfhere: $(in_folder "$shelf")"
}
paths() { printf '%s\n' "$from/cutme-one.txt" "$from/cutme-three.txt" "$from/cutme-two.txt"; }
# The clipboard holds the three files; their paths as text; no files.
has_files() { [ "$("$clip" files | sort)" = "$(paths)" ]; }
has_paths() { [ "$("$clip" text | sort)" = "$(paths)" ]; }
no_files() { [ -z "$("$clip" files)" ]; }
in_front() { [ "$(front)" = "$1" ]; }
running() { pgrep -f "$bin --data-dir $data" > /dev/null; }

# again: three files where they are cut, two empty folders, an index of
# them, and the window with the three files listed. (The program is started
# anew each time: the Finder moves files behind its back, and what it knows
# of them afterwards is not what is tested here.)
again() {
    if running; then
        "$bin" --data-dir "$data" --quit
        not_running() { ! running; }
        within 10 not_running || pkill -9 -f "$bin --data-dir $data"
    fi
    rm -rf "$files" "$data"
    mkdir -p "$from" "$elsewhere" "$shelf"
    for name in one two three; do echo "cut and pasted, $name" > "$from/cutme-$name.txt"; done
    "$cli" --data-dir "$data" index "$files" > /dev/null || bad "indexing failed"
    open -n "$app" --args --data-dir "$data" cutme
    if ! "$look" wait-shown anything 40; then
        bad "the window did not come up"
        return 1
    fi
    sleep 3
    # To the top left, and no larger than leaves room next to it.
    events "set position of window 1 to {0, 40}" > /dev/null 2>&1
    events "set size of window 1 to {$((wide > 1300 ? 800 : wide - 420)), $((high > 800 ? 600 : high - 160))}" > /dev/null 2>&1
    sleep 1
    local bounds window_wide window_high window_x window_y
    bounds=$("$look" list anything | grep 'layer=0 onscreen=true' | head -n 1 | sed -n 's/.* \([0-9]*\)x\([0-9]*\)+\([0-9-]*\)+\([0-9-]*\) .*/\1 \2 \3 \4/p')
    read -r window_wide window_high window_x window_y <<< "$bounds"
    # The first line of the list, where it is as a rule.
    row_x=$((window_x + 120))
    row_y=$((window_y + 28 + 113))
    to_window
}
# The window of the program gets the keyboard: by a click on its first line.
to_window() {
    "$hand" click "$row_x" "$row_y"
    sleep 0.6
    in_front "$id" || echo "   (in front: $(front))"
}
# All three files, chosen in the list.
choose() {
    to_window
    keys 'keystroke "a" using command down'
    sleep 0.5
}
# (Not called "cut": that is a program, which other parts of the tests use.)
cut_them() {
    choose
    keys 'keystroke "x" using command down'
    sleep 1
}
# Into the folder "shelfhere", in the window: it is looked for, chosen, and
# pasted into.
paste_on_shelf() {
    keys 'keystroke "f" using command down'
    sleep 0.5
    keys 'keystroke "shelfhere"'
    sleep 1.5
    keys 'key code 125'
    sleep 0.5
    keys 'keystroke "v" using command down'
}
# in_finder <folder> <keys> <picture>: a window of the Finder on the
# folder, and the keys pressed in it.
in_finder() {
    open "$1"
    if ! within 15 in_front "$finder"; then
        bad "the Finder did not come to the front (in front: $(front))"
        return 1
    fi
    sleep 2
    keys "$2"
    sleep 2
    shot "$3"
}
moving='keystroke "v" using {command down, option down}'
copying='keystroke "v" using command down'
close_finder() {
    in_front "$finder" && keys 'keystroke "w" using command down'
    sleep 0.5
}

say "The tools"
swiftc -O -o "$look" "$here/../mac/look.swift" || exit 1
swiftc -O -o "$hand" "$here/../drag/hand.swift" || exit 1
swiftc -O -o "$clip" "$here/clip.swift" || exit 1
sw_vers
if ! "$hand" allowed; then
    warn "the pointer cannot be moved on this machine, so cutting and pasting were not tried"
    exit 0
fi
# (Asked with a key that does nothing where nothing is chosen: the arrow
# to the right.)
if ! keys 'key code 124' > /dev/null 2>&1; then
    warn "keys cannot be pressed on this machine, so cutting and pasting were not tried"
    exit 0
fi
read -r wide high <<< "$("$hand" screen)"
echo "the screen: ${wide}x${high}"
unasked

say "What is on the clipboard when files are cut"
if again; then
    cut_them
    shot clipboard-1-cut
    "$clip" kinds | sed 's/^/   /'
    check "the files, as the Finder reads them" has_files
    check "their paths as text" has_paths
fi

say "Cut here, moved by the Finder (Option+Command+V)"
if again; then
    cut_them
    check "the files are on the clipboard" has_files
    if in_finder "$elsewhere" "$moving" clipboard-2-finder-moved; then
        within 15 moved_to "$elsewhere"
        where
        check "the Finder has moved the files" moved_to "$elsewhere"
        close_finder
        # Back in the window: the files are gone from where they were cut,
        # and with that they are no longer cut.
        to_window
        check "after that nothing is on the clipboard to be moved again" within 10 no_files
        shot clipboard-3-after-finder
    fi
fi

say "Cut here, pasted by the Finder with Command+V alone"
if again; then
    cut_them
    if in_finder "$elsewhere" "$copying" clipboard-4-finder-copied; then
        within 15 copied_to "$elsewhere"
        where
        # A Mac's clipboard has no cut: with these keys the Finder copies.
        check "the Finder has copied the files, and left them where they were" copied_to "$elsewhere"
        close_finder
    fi
fi

say "Cut and called off with Escape, then pasted in the Finder"
if again; then
    cut_them
    check "the files are on the clipboard" has_files
    keys 'key code 53'
    sleep 1
    shot clipboard-5-called-off
    check "after Escape the clipboard holds no files" no_files
    if in_finder "$elsewhere" "$moving" clipboard-5-finder; then
        sleep 2
        keys "$copying"
        sleep 3
        where
        check "the Finder has moved nothing and copied nothing" untouched
        close_finder
    fi
fi

say "Cut and pasted in the window, taken back, then pasted in the Finder"
if again; then
    cut_them
    paste_on_shelf
    within 10 moved_to "$shelf"
    where
    check "the files are in the folder they were pasted into" moved_to "$shelf"
    shot clipboard-6-pasted-here
    check "after that the clipboard holds no files" within 5 no_files
    keys 'keystroke "z" using command down'
    check "taken back, they are where they were" within 10 untouched
    if in_finder "$elsewhere" "$moving" clipboard-6-finder; then
        sleep 3
        where
        check "the Finder has moved nothing" untouched
        close_finder
    fi
fi

say "Copied here, pasted in the Finder"
if again; then
    choose
    keys 'keystroke "c" using command down'
    sleep 1.5
    check "the files are on the clipboard" has_files
    if in_finder "$elsewhere" "$copying" clipboard-7-finder-copy; then
        within 15 copied_to "$elsewhere"
        where
        check "the Finder has copied the files" copied_to "$elsewhere"
        close_finder
    fi
fi

say "Cut, then something else is copied in another program"
if again; then
    cut_them
    check "another program copies a text" "$clip" set "something else"
    sleep 2
    to_window
    sleep 1.5
    shot clipboard-8-something-else
    paste_on_shelf
    sleep 2.5
    where
    check "pasting in the window moves nothing" untouched
    check "what was copied is still on the clipboard" test "$("$clip" text)" = "something else"
fi

say "Cut, then the window is put away"
if again; then
    cut_them
    check "the files are on the clipboard" has_files
    "$bin" --data-dir "$data" --toggle
    check "the window goes away" "$look" wait-hidden anything 10
    check "the program keeps running" running
    check "the clipboard holds no files" within 5 no_files
fi

say "Cut, then the program ends"
if again; then
    cut_them
    check "the files are on the clipboard" has_files
    "$bin" --data-dir "$data" --quit
    ended() { ! running; }
    check "the program has ended" within 10 ended
    # On a Mac what is on the clipboard outlives the program that put it
    # there.
    check "the clipboard holds no files" no_files
fi

say "The end"
find "$data" -name '*.log' -exec grep -iE "panick" {} + | tail -n 20
pkill -f "$bin --data-dir $data" 2>/dev/null
rm -rf "$work"
verdict
