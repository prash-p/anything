#!/bin/bash
# Pastes into the search box on a Mac with the menu that a click with the
# right button of the mouse brings, and reads back what the box holds.
#
#   scripts/textmenu/mac-test.sh <Anything.app> <folder for screenshots and logs>
#
# Two letters are typed into the search box; another text is put on the
# clipboard; the box is clicked with the right button and "Paste" in the
# menu with the left. The box is then read by marking all of it and
# copying it: it has to hold the letters and the text after them.
#
# Needs what ../clipboard/mac-test.sh needs: a Mac with somebody signed in,
# the Swift compiler, and the permission to move the pointer and press
# keys. It moves the real pointer, presses real keys and uses the real
# clipboard: not for a Mac that somebody is working at.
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
look="$work/look"
hand="$work/hand"
clip="$work/clip"
right="$work/rightclick"
. "$here/../mac/common.sh"

typed=zq
pasted=pastedbymenu
running() { pgrep -f "$bin --data-dir $data" > /dev/null; }
# What the search box holds: all of it marked and copied. The clipboard
# holds something else before, so that a copy that did not happen shows.
box_holds() {
    "$clip" set "nothing was copied"
    keys 'keystroke "a" using command down'
    sleep 0.5
    keys 'keystroke "c" using command down'
    sleep 1
    "$clip" text
}

say "The tools"
swiftc -O -o "$look" "$here/../mac/look.swift" || exit 1
swiftc -O -o "$hand" "$here/../drag/hand.swift" || exit 1
swiftc -O -o "$clip" "$here/../clipboard/clip.swift" || exit 1
swiftc -O -o "$right" "$here/rightclick.swift" || exit 1
sw_vers
if ! "$hand" allowed; then
    bad "the pointer cannot be moved on this machine: nothing was tried"
    verdict
fi
if ! keys 'key code 124' > /dev/null 2>&1; then
    bad "keys cannot be pressed on this machine: nothing was tried"
    verdict
fi
read -r wide high <<< "$("$hand" screen)"
echo "the screen: ${wide}x${high}"
unasked

say "The window"
mkdir -p "$files"
echo "something to find" > "$files/findme.txt"
"$cli" --data-dir "$data" index "$files" > /dev/null || bad "indexing failed"
open -n "$app" --args --data-dir "$data"
if ! "$look" wait-shown anything 40; then
    bad "the window did not come up"
    verdict
fi
sleep 3
events "set position of window 1 to {0, 40}" > /dev/null 2>&1
events "set size of window 1 to {$((wide > 940 ? 900 : wide - 40)), $((high > 760 ? 600 : high - 160))}" > /dev/null 2>&1
sleep 1
bounds=$("$look" list anything | grep 'layer=0 onscreen=true' | head -n 1 | sed -n 's/.* \([0-9]*\)x\([0-9]*\)+\([0-9-]*\)+\([0-9-]*\) .*/\1 \2 \3 \4/p')
read -r window_wide window_high window_x window_y <<< "$bounds"
echo "the window: ${window_wide}x${window_high} at ${window_x},${window_y}"
# In the search box, to the right of what is typed into it. (28: the bar
# with the name of the window.)
box_x=$((window_x + 150))
box_y=$((window_y + 28 + 25))
# "Paste" in the menu, which comes up at the pointer.
paste_x=$((box_x + 27))
paste_y=$((box_y + 21))

say "Typing into the search box"
"$hand" click "$box_x" "$box_y"
sleep 1
[ "$(front)" = "$id" ] || echo "   (in front: $(front))"
keys "keystroke \"$typed\""
sleep 1.5
before=$(box_holds)
echo "   the box holds: $before"
check "the search box holds what was typed" test "$before" = "$typed"
# The writing mark behind what was typed, and nothing marked.
"$hand" click "$box_x" "$box_y"
sleep 1.5

say "Paste, in the menu of the right button"
"$clip" set "$pasted"
check "the clipboard holds the text to paste" test "$("$clip" text)" = "$pasted"
"$right" "$box_x" "$box_y"
sleep 1.5
shot textmenu-1-menu
"$hand" click "$paste_x" "$paste_y"
sleep 2
shot textmenu-2-pasted
after=$(box_holds)
echo "   the box holds: $after"
check "the search box holds what was typed and, after it, what was pasted" test "$after" = "$typed$pasted"

say "The end"
find "$data" -name '*.log' -exec grep -iE "panick" {} + | tail -n 20
"$bin" --data-dir "$data" --quit
sleep 1
pkill -f "$bin --data-dir $data" 2>/dev/null
rm -rf "$work"
verdict
