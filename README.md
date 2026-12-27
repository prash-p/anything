<p align="center">
  <img src="assets/logo.svg" width="128" height="128" alt="The icon of Anything: a magnifier with a bolt in its lens, and lines of text on their way into it">
</p>

<h1 align="center">Anything</h1>

<p align="center">
  <b>Find any file the moment you start typing — by its name or by the text inside it.</b>
</p>

<p align="center">
  <a href="docs/demo.mp4"><img src="docs/demo.webp" width="880" alt="Anything in a minute and three quarters: results on every keystroke over forty thousand files, the page of a PDF with every match marked, words found in a photographed receipt, a misspelt word forgiven, filters, a file that was opened coming first, three results chosen at once with their menu, the three dragged into a folder of a file manager, recent and saved searches, the files of a cloud drive found by name and, once the setting that reads them is switched on, by what is in them, and the application on a Mac"></a>
</p>

<p align="center">
  <sub>A minute and three quarters of the real program, on Linux and on a Mac; the times in it are the ones it shows.
  The same video in full size: <a href="docs/demo.mp4"><code>docs/demo.mp4</code></a>.</sub>
</p>

Anything is a desktop search tool for Linux, Windows and macOS, written in Rust. Like
[Everything](https://www.voidtools.com/), it lists files as fast as you can
type. Unlike Everything, it also looks *inside* your files: PDF, Word, Excel,
PowerPoint, OpenDocument, RTF, e-books, web pages, plain text and source code
— and scanned documents and pictures, which it reads with text recognition.

<details>
<summary>Screenshots</summary>

![Anything searching a Documents folder](docs/screenshot-dark.png)

![Anything in the light theme](docs/screenshot-light.png)

</details>

## Highlights

- **Instant results.** Typical searches over 40,000 files take 1–5 ms, so the
  list updates on every keystroke.
- **Names and contents together.** One box searches file names, folder paths
  and document text; each result shows where the words were found.
- **Reads real documents.** PDF, DOCX, XLSX, PPTX, the older DOC, XLS and PPT,
  OpenDocument, RTF, EPUB, HTML and a few hundred text and code formats.
- **Reads scans, too.** Scanned PDFs, faxes, photographed letters and
  screenshots are read by text recognition (OCR) in the background, with
  what Windows and macOS have built in or with Tesseract on Linux.
- **Cloud folders without the download.** Files that OneDrive, Google
  Drive, iCloud Drive or Dropbox keep online are found by name without
  being fetched — and, if you say so, by what is in them: each is fetched
  once, read, and handed straight back to the cloud, so a cloud folder
  larger than your disk can be searched through all the same.
- **Fast indexing.** About 80 MB of text per second on a 4-core laptop-class
  machine; a re-scan of an unchanged tree of 40,000 files takes 0.1 s.
- **Always current.** The index follows changes on disk while the program
  runs and catches up with a quick scan when it starts.
- **Whole drives in seconds on Windows.** With one setting Anything takes
  the list of an NTFS drive from the drive's own file table instead of
  going through every folder.
- **Travels with its drive.** Put the program on a memory stick or an
  external disk and its index stays there with it. Plugged into another
  computer, under another drive letter, the drive is found as it was
  indexed — and it is looked through again only when you ask, if you
  prefer that.
- **One keystroke away.** Anything can stay in the background, with an icon
  in the notification area (on a Mac, in the menu bar): press
  `Alt+Shift+Space` anywhere and the search box is there. While hidden it
  uses no processor time.
- **Shows the page.** A PDF, a scan or a picture is shown as it looks, with
  every match marked where it is written; step from match to match, and
  `Enter` opens the document at that very page.
- **Forgives typing mistakes.** `recieve` finds `receive`, and says so.
- **Learns what you open.** Among results that match equally well, the
  files you opened before come first.
- **More than finding.** Select several results and open them, open one
  with another program, drag them into a folder or a letter, copy the
  files themselves to paste them there, cut them and paste them into
  another folder of the results (and take that back), or move them to
  the trash.
- **Remembers your searches.** `↑` in the search box brings back what you
  searched for before, and a search you need again and again can be saved.
- **Powerful when you need it.** Phrases, wildcards, regular expressions,
  exclusions, and filters for type, extension, size, date and folder.
- **One click for a kind of file.** A list next to the search box narrows
  any search down to documents, images, audio, video — or to a filter of
  your own, such as "only `mp4` and `mkv`" or "only what is in
  `/mnt/video`".
- **Private.** Everything stays on your computer, what it remembers about
  your searches included. The one thing Anything ever asks the network is
  which version is the newest, and that can be switched off.
- **Keeps itself current.** It says when there is a new version, and one
  click installs it.
- **Small.** Two self-contained programs, no runtime to install, no services.

## Install

Downloads are attached to each
[release](https://github.com/prash-p/anything/releases). Between releases,
the same files are in the `downloads` artifact of the latest *Release* run
under [Actions](https://github.com/prash-p/anything/actions/workflows/release.yml);
[Building the downloads](#building-the-downloads) explains both.

### Windows

Run `anything-<version>-windows-x64-setup.exe`. It installs for your user
account only (no administrator rights needed) and adds Anything to the Start
menu. Tick **Start when I sign in** to have it wait in the background from
the moment you log on.

Prefer not to install? Unpack `anything-<version>-windows-x64.zip` anywhere
and start `anything.exe`. Unpacked onto a memory stick or an external disk,
it can keep its index there as well and take it along; see [On a removable
drive](#on-a-removable-drive).

If the release you downloaded is not code-signed — its page says so —
Windows may show a "Windows protected your PC" notice the first time. Choose
**More info**, then **Run anyway**.

If Anything closes by itself as it starts, before its window is seen, the
driver of the graphics card has most likely brought it down. Start it once
more: it notices, and draws its window with OpenGL from then on (see
[Where things are kept](#where-things-are-kept)). Should it still close,
tell it to use OpenGL from the start: run this in a terminal (Command
Prompt or PowerShell), then start Anything again.

```bat
setx ANYTHING_RENDERER glow
```

### Linux

Debian, Ubuntu and relatives:

```sh
sudo apt install ./anything_*_amd64.deb
```

Any distribution, without installing anything — the
[AppImage](https://appimage.org/) is one file that is the whole program:

```sh
chmod +x anything-<version>-x86_64.AppImage
./anything-<version>-x86_64.AppImage
```

Keep the file wherever you like (`~/Applications` is a common place) and
start it from there; deleting it is all there is to removing it. Run this
way, Anything puts itself into no application menu: that is the business of
the tools for AppImages, such as
[Gear Lever](https://github.com/mijorus/gearlever) or
[AppImageLauncher](https://github.com/TheAssassin/AppImageLauncher), if you
use one. **Start Anything when I sign in** in the settings works as it does
anywhere else, for the file where it is then.

The command line tool is in the same file. It is what runs when the file is
started under the name `anything-cli`, as through a link:

```sh
ln -s ~/Applications/anything-<version>-x86_64.AppImage ~/.local/bin/anything-cli
anything-cli search walrus
```

To start, an AppImage mounts what is in it, which takes FUSE (`fusermount`,
in the package `fuse3` or `fuse`; desktop distributions have it). Where
there is none — in a container, say — `APPIMAGE_EXTRACT_AND_RUN=1` in the
environment has it unpack itself for each run instead.

For distributions with an older C library (older than glibc 2.35), musl
distributions such as Alpine, or minimal environments without FUSE or host
graphics drivers, each release also includes a portable
[AnyLinux AppImage](https://github.com/pkgforge-dev/Anylinux-AppImages)
(`anything-<version>-anylinux-x86_64.AppImage`). It works the same way
(including `anything-cli` symlink dispatch and self-updates), bundles its own
C library and minimal Mesa drivers, and falls back from FUSE to extraction
automatically.

Any distribution, installed by a script:

```sh
tar xzf anything-<version>-linux-x86_64.tar.gz
cd anything-<version>-linux-x86_64
./install.sh            # into ~/.local; use `sudo ./install.sh --system` for /usr/local
```

`./install.sh --uninstall` removes it again.

However they arrive, the programs need nothing beyond the usual desktop
libraries (X11 or Wayland, OpenGL or Vulkan), which are those of your
system. Under X11 the window also asks for the X11 half of the keyboard
library (`libxkbcommon-x11`), which a desktop can be without, and for the
libraries for the pointer and for input devices. The `.deb` package
recommends them; the AppImage has them in it, and uses its own only where
the system has none. Where the keyboard library is missing all the same —
after `install.sh`, or a build from source — Anything says so when it is
started, and which package brings it (`libxkbcommon-x11-0` on Debian and
Ubuntu, `libxkbcommon-x11` on Fedora and Arch). The programs are built on Ubuntu 22.04 and so run
where the C library is that one's or newer (glibc 2.35, in distributions
since 2022), and not where it is another, as on Alpine.

### macOS

Open `anything-<version>-macos-universal.dmg` and drag **Anything** onto
**Applications**. It runs on macOS 11 (Big Sur) and newer, on Macs with
Apple's processors and on Macs with Intel's.

If the release you downloaded is not signed with a certificate from Apple —
its page says so — macOS will not open it the first time and says that it
"could not verify" the application. To open it all the same:

- try to open it once, then go to **System Settings › Privacy & Security**,
  scroll down to the line about Anything and press **Open Anyway** (on
  macOS 14 and older, Control-click Anything in the Applications folder and
  choose **Open** instead);
- or, in Terminal: `xattr -dr com.apple.quarantine /Applications/Anything.app`

After that it opens like any other application.

macOS asks before a program may read the Documents, Desktop and Downloads
folders, removable disks and network drives: the first time Anything indexes
one of them, say yes. To index everything in your home folder without being
asked folder by folder, add Anything under **System Settings › Privacy &
Security › Full Disk Access**.

The command line tool is inside the application, at
`/Applications/Anything.app/Contents/MacOS/anything-cli`.

### From source

With a current [Rust toolchain](https://rustup.rs) (1.96 or newer):

```sh
git clone https://github.com/prash-p/anything
cd anything
cargo build --release
# target/release/anything      the desktop application
# target/release/anything-cli  the command line tool
```

No system packages are required to build on Linux or Windows; on a Mac, the
Xcode command line tools (`xcode-select --install`). There,
`packaging/macos/package.sh target/release` makes `Anything.app` of the two
programs.

## Using Anything

Start Anything and pick the folders to index — your home folder is a good
start. Searching works straight away: file names appear first, and content
results fill in while the text of your documents is being read (the status
bar shows the progress).

A folder with nothing in it whose text you would search for — films,
photos, the backup of another computer — need not be read: untick **Read
file contents** before you choose it, and its files are found by name
only. Nothing of them is read then, from the first moment on. It is said
folder by folder, so the documents next to it are read all the same, and
it can be changed later in the settings, where every indexed folder has a
**Contents** box.

Folders of OneDrive, Google Drive, iCloud Drive or Dropbox can be among
them. Files that these keep online are found by name without being
downloaded, and can be read without staying on the disk; see [Cloud
folders](#cloud-folders).

Then just type.

| You type | You get |
| --- | --- |
| `report 2023` | files with both words in their name, folder or text |
| `"annual report"` | the exact phrase |
| `budget \| forecast` | either word (`OR` works too); a filter can be one of the two: `invoice \| ext:xlsx` |
| `report -draft` | "report" but not "draft" (`!draft` and `NOT draft` work too) |
| `rep*t` `b?dget` `*.pdf` | wildcards: `*` any characters, `?` one character; they match a whole word or a whole file name |
| `src/main` | a term with a path separator matches the full path |
| `ext:pdf` `ext:doc;docx` | only these file extensions |
| `type:spreadsheet` `type:audio;video` | a kind of file, or several: `folder`, `document`, `pdf`, `spreadsheet`, `presentation`, `text`, `code`, `image`, `audio`, `video`, `archive`, `executable`, `ebook` |
| `ext:!wav` `type:!folder` | all but these: a value after `!` is left out, as in `type:audio ext:!wav`. So it is in the other filters: `name:!draft`, `size:!empty` |
| `name:invoice` | in the file name only |
| `path:projects` | anywhere in the full path |
| `content:invoice` | in the text only (`text:` works too) |
| `regex:^IMG_\d+` | a regular expression |
| `folder:` `file:` | only folders, only files; with a name, those of that name: `folder:src`, `file:main;lib` |
| `in:video` | only what is in a folder of that name, or in a folder inside one: `in:video ext:avi`; see [Searching in a folder](#searching-in-a-folder) |
| `in:/mnt/video` | only what is in that one folder, said by its path: `in:/mnt/video ext:avi` |
| `in:~/Music;~/Videos` | in one of several folders; one after `!` is left out: `in:~/Videos;!~/Videos/tmp` |
| `size:>10mb` `size:1kb..5mb` | by size (also `empty`, `tiny`, `small`, `medium`, `large`, `huge`, `gigantic`) |
| `modified:today` `dm:7d` | by date: `today`, `yesterday`, `thisweek`, `lastmonth`, `3d`, `2w`, `6m`, `1y` |
| `modified:2024-03` `modified:2024-01..2024-06` | a day, month or year, or a range |

Words match from their beginning while you type (`repo` finds `report`), and
matching ignores upper and lower case and accents (`resume` finds `Résumé`).
In a file name a word may be anywhere (`port` finds `report.txt`); in the
text of files it is the beginning of a word, and a word that begins none
is looked for inside words when the search finds nothing otherwise (see
[Words inside words](#words-inside-words)).
The buttons next to the search box change that:

- **Everything ▾** — narrow the search down to a kind of file; see
  [Filters](#filters).
- **All / Names / Contents** — where to look.
- **Aa** — match upper and lower case exactly.
- **“ab”** — match whole words only.
- **.\*** — treat the search as a regular expression.

Click a column header to sort by name, folder, type, size or date; click
again to reverse, and a third time to return to sorting by relevance. The
**Type** column shows a file's extension, and sorting by it puts the
folders first and then the files of one kind next to each other.

`AND`, `OR` and `NOT` are operators in capital letters only: `budget AND
NOT draft` is `budget -draft`, while `this and that` looks for three
words. Words next to one another are and-ed as it is, so `AND` only says
what was meant anyway; each alternative is one word or one filter, so
`type:audio ext:mp3 | ext:flac` is the audio files that are either.

A filter and its value are written without a space between them:
`type:video`, not `type: video`, which looks for the word "video".
Anything says so when it sees the one where the other was likely meant.

None of this has to be remembered. **`F1`**, or the **?** next to the
settings, shows the words, the filters and the keys on one sheet in the
window; a click on an example there searches for it. And while a value is
typed after `type:` or `ext:`, a list under the search box shows what can
be written there: the kinds of files for `type:` (other words for them
lead to them: `pic` to `image`), and for `ext:` the extensions that your
files have, the most common first, each with the number of files that
have it. `Tab` writes out the first of the list, a click any of it; typing
on narrows the list and `Esc` puts it away. The arrow keys and `Enter`
stay with the results while it is there.

### Searching in a folder

Two filters are about folders, and they say different things. `folder:`
says what a result *is*: `folder:video` lists the folders named so.
`in:` says where a result *is*: `in:video` lists what those folders hold.

**By its name.** `in:` with a name after it lets through only what is in
a folder of that name: its files, its folders, and what those hold in
turn. `in:video ext:avi` lists the AVI files in every folder named
`video`, wherever it is.

- The name is matched as names are everywhere else: a part of it will do,
  and upper and lower case and accents do not count. `in:video` looks in
  `Video`, `Videos` and `Old videos` alike — in the folders that
  `folder:video` lists.
- A name that is slightly misspelt is put right when nothing is found
  otherwise, as any word is: `in:vidoes` looks in `Videos`, and says so.
- `*` and `?` make it exact: `in:video?` is `Videos` and `Video2`, not
  `Video`, and `in:"old videos"` has the space in quotes.
- The folders you chose to index count as well, and the folders they are
  in: `in:documents` finds what was indexed as `/home/ann/Documents`.
- A name that is no folder's holds nothing to find, and Anything says
  that there is no folder named like it.

**By its path.** A path after `in:` — anything with a `/` or `\` in it —
is one folder and no other: `in:/mnt/video ext:avi` lists the AVI files
there and nowhere else. On Windows, `in:D:\Video ext:avi`.

- The path is taken folder name by folder name, and here a part of a name
  will not do: `/mnt/video2` is another folder, and so is
  `/backup/mnt/video`.
- `~` is your home folder: `in:~/Music`.
- A path with spaces in it goes in quotes: `in:"/mnt/my films"`.
- `*` and `?` stand for characters of one folder name:
  `in:/mnt/vid*`, `in:~/Projects/*/src`.
- A path that does not begin at the top — with `/`, `~` or a drive — is
  the end of a path, wherever the folder is: `in:projects/atlas` is
  every folder `atlas` in a folder `projects`, and `in:video/` every
  folder named exactly `video`.
- A folder that is not in the index — mistyped, or on a drive that was
  never added under **Settings → Folders** — holds nothing to find, and
  Anything says that there is no such folder.

**Several of them.** Folders are separated by `;`, by name or by path,
and a folder after `!` is left out: `in:music;videos`,
`in:~/Music;~/Videos;!~/Videos/tmp`, `in:video;!tmp`. `-in:/mnt/video`
(or `in:!/mnt/video`) is everything that is not in there.

`folder:` lists folders whatever comes after it. A folder has no
extension and no size, so `folder:video ext:avi` can find nothing;
Anything says so, and that `in:video` is how the files in a folder are
asked for. With a path, `folder:projects/atlas` is the folders with that
in their own path, as a word with a `/` in it is looked for in the path
of any result.

> Before version 0.10, what is in a folder was asked for with `folder:`
> and the folder's path (`folder:/mnt/video ext:avi`). That is `in:` now.
> Filters and saved searches that were written the old way are read as
> they were meant, and Anything says what to write instead where it sees
> the old way typed.

### Filters

The list next to the search box — it says **Everything** until you choose
from it — narrows whatever you search for down to a kind of file:
**Documents**, **Images**, **Audio**, **Video**, **Archives** or
**Folders** — or, with a filter of your own, to what is in a folder. Type
`holiday`, choose **Video**, and only the videos among
the results are left; with nothing typed, a filter lists everything it
lets through, the newest first. **Everything** takes the filter off
again.

A filter stays on until you choose another, so while one is on the list
is lit like the other buttons that are on, and a search that finds
nothing under it says so and offers **Search everything**. In the list,
each filter has what it lets through next to its name.

**Filters of your own.** **Edit filters…** at the end of the list opens
**Settings → Filters**, where each filter is a line: its name, and what
it lets through. That is written like a search, and may be anything a
search may be:

| A filter for | lets through |
| --- | --- |
| videos, but only the two kinds you keep | `ext:mp4;mkv` |
| parity and checksum files | `ext:sfv;par;par2` |
| music and films together | `type:audio;video` |
| music, without the recordings | `type:audio ext:!wav` |
| photos, and no icons | `type:image size:>1mb` |
| what you worked on lately | `type:document modified:30d` |
| the films on one drive, and no others | `in:/mnt/video ext:avi;mkv;mp4` |
| two folders, without one that is in them | `in:~/Music;~/Videos;!~/Videos/tmp` |
| one project, wherever it is kept | `in:atlas` |

A filter that is a folder narrows a search down to that folder (see
[Searching in a folder](#searching-in-a-folder)): with it on, whatever you
type is looked for there and nowhere else, in names and in contents.

**Add filter** adds a line, the arrows put a filter further up or down in
the list, **Remove** takes it off, and the filters that Anything comes
with can be changed and removed like any other — **Restore the standard
filters** brings them back. A filter that says something the search
language does not know (`type:spaceship`) is told so on the spot.

Recent and saved searches remember the filter they were made under. On
the command line, `anything-cli search --filter video holiday` searches
under a filter and `anything-cli filters` lists and changes them; see
[Command line](#command-line). The filters are kept in `filters.json`
next to the settings (see [Where things are kept](#where-things-are-kept)).

### What you open comes first

Sorted by relevance, results are ordered by how well they match: a name
that is the word you typed before a name that begins with it, names before
text. Among results that match equally well, the ones you used before come
first — the more often and the more recently you used them, the more so.
Type `rep`, open `report-2024.xlsx` a few times, and `rep` lists it first.

"Used" means opened, shown in its folder or copied from Anything; what
you open elsewhere is not known to it. A file used once counts half as
much a month later. A file that only contains your words never passes one
that has them in its name, however often it was opened, and the list on
screen is not rearranged the moment you open something: the new order
shows from the next search on. Sorting by a column and `anything-cli` are
not affected.

Anything keeps this record for itself, in a file next to its settings
(see [Where things are kept](#where-things-are-kept)). **Settings →
General → Show files I open often first** switches it off and forgets the
record; **Forget** next to it forgets without switching off.

### Doing something with a result

Results are selected as in a file manager: a click selects one, `Ctrl`
with a click adds or removes one, `Shift` with a click selects everything
from the last one clicked. `Shift` with the arrow keys does the same from
the keyboard, and `Ctrl+A` selects all results once you are among them —
after an arrow key or a click on a result; while you are typing it selects
the text of the search, as everywhere. The status bar says how many are
selected; the preview shows the one the keyboard is on.

Right-click for what can be done with the selection, or use the keys:

- **Open** (`Enter`, or a double click) opens every selected file with the
  program for its kind. More than ten at once are opened only after asking.
- **Open with** offers the programs that say they open that kind of file,
  for one file at a time. On Linux these are the programs the desktop
  knows of (their desktop entries), on a Mac the ones the system offers
  (on macOS 11 only the one that opens the file anyway); on Windows,
  **Open with…** shows the system's own dialog for choosing.
- **Show in folder** (`Ctrl+Enter`) opens the file manager with the file
  selected.
- **Search in this folder** (for a file, **Search in its folder**) writes
  the folder into the search box as `in:` with its path, ready for what
  to look for there; until more is typed, it lists everything in the
  folder. See [Searching in a folder](#searching-in-a-folder).
- **Open terminal here** (**Open in Terminal** on Windows) opens a
  terminal in the folder, or in the folder of the file: Windows Terminal
  where it is installed and the command prompt otherwise; Terminal on a
  Mac; on Linux the terminal named in the environment variable
  `TERMINAL`, else `xdg-terminal-exec`, the terminal of the desktop
  (GNOME, KDE, Xfce, MATE, Cinnamon, LXQt, LXDE, Pantheon, COSMIC,
  Deepin), `x-terminal-emulator`, and then whichever of the common ones
  is installed.
- **Copy** (`Ctrl+C`) puts the files themselves on the clipboard, to paste
  them into a folder, a letter or a chat — a copy, as from the file
  manager. (With text selected in the preview, or in the search box while
  you are typing there, `Ctrl+C` copies that text.) On Linux the files are
  handed out by Anything itself for as long as it runs, which is how a
  clipboard works there: paste before you quit it. File managers disagree
  about the form files are copied in; Anything
  offers the one that GNOME Files and Dolphin read and the one that Nemo,
  Caja, Thunar and PCManFM read. GNOME Files before version 43 reads
  neither.
- **Copy full path** (`Ctrl+Shift+C`) and **Copy name** copy text, one line
  for each selected file.
- **Cut** (`Ctrl+X`) marks the selected files and folders to be moved:
  they turn pale, and the status bar says how many are cut. Nothing
  happens to them until they are pasted. **Paste into this folder** (for
  a file, **Paste into its folder**; `Ctrl+V`) then moves them there,
  folders with everything in them. With the key, they go into the one
  selected folder, or the folder of the one selected file; with nothing
  selected, into the folder the search is in (`in:` with its path).
  - A name the folder has already is never written over without asking:
    **Skip** leaves those where they are, **Keep both** brings them in
    under a numbered name (`letter (2).txt`), and **Replace** moves what
    is there to the trash first, where it can be put back from.
    **Cancel** moves nothing, and what was cut stays cut.
  - To another drive the files are copied and the originals removed once
    the copy is whole; the status bar says how far that is, and `Esc`
    stops it after the file it is at. On the same drive a move is a
    renaming, so a file that is kept online stays as it is.
  - `Esc` takes the cut back, and so does copying anything else, in
    Anything or in another program. What was cut is forgotten when the
    window is put away and when Anything quits.
  - What is cut can be pasted in the file manager as well, which moves
    the files then: for as long as they are cut here, they are on the
    clipboard of the system as files that were cut. Explorer reads that
    on Windows; on Linux GNOME Files, Dolphin, Nemo, Thunar and PCManFM
    do, and whatever else reads the clipboard as one of them. On a Mac
    the clipboard holds files without saying that they were cut: the
    Finder moves them with `Option+Cmd+V` (**Move Item Here**), and
    copies them with `Cmd+V`. Anything sees that the files have gone and
    no longer shows them as cut.
  - Once the cut is taken back, pasted here or forgotten, the files are
    off the clipboard again: a file manager does not move later what is
    no longer cut here. In an editor, pasting gives the paths.
  - The index hears of the move at once. (With text marked in the search
    box, `Ctrl+X` and `Ctrl+V` cut and paste that text.)
- **Undo move** (`Ctrl+Z`) takes the last move back, for two minutes
  after it: the status bar offers it for as long, and so does the menu of
  any result. Everything goes back to the folder it was in and to the
  name it had, the same way it came — from another drive as a copy, with
  the status bar saying how far it is and `Esc` stopping it; what is left
  then can still be taken back.
  - What **Replace** had moved to the trash comes back from there once
    its place is free again. On a Mac a program cannot look into the
    Trash: there it stays, and Anything says so.
  - Nothing is written over on the way back either. A file stays where
    the move put it if something else has its old name by now, or if the
    folder it was in is gone; one that was deleted since is not missed.
    Anything says what could not be put back, and goes on offering it:
    once the name is free again, `Ctrl+Z` puts the file back.
  - Once you have typed in the search box after the move, `Ctrl+Z` there
    takes back what you typed, as everywhere; among the results, and from
    the menu and the status bar, it is still the move.
  - Only a move is taken back, and only the last one. Renaming a file or
    moving one to the trash ends the offer, as do two minutes and
    quitting Anything.
- **Rename…** (`F2`) asks for another name for the one selected file or
  folder, with the name marked up to its extension. It stays in its
  folder; a name that another file there has is refused, and nothing is
  ever replaced. The index hears of the new name at once.
- **Move to trash** (to the Recycle Bin on Windows) always asks first, and
  has no key of its own. The files can be put back from there. On Linux a
  file on a drive that has no trash of its own cannot be moved to one;
  Anything says so and leaves the file where it is.
- **Exclude this folder…** (for a file, **Exclude the folder it is in…**)
  takes the folder out of the index, for results that should not be any;
  it asks first, and nothing happens to the files. See
  [Excluded folders](#excluded-folders).

**Drag** a result out of the window and drop it where files are taken: a
folder, a letter, a chat, an editor. The line under the pointer goes, or
the whole selection if that line is part of it. The files are offered to
be copied (or linked to), never to be moved: they stay where they were
found, whatever is done with them where they are dropped. `Esc` calls a
drag off, and so does letting go over something that takes no files. A
drop counts as a use of the file, like opening it (see
[What you open comes first](#what-you-open-comes-first)).

What goes along under the pointer is the system's affair: the files' icons
on Windows and on a Mac, a small sheet of paper under Wayland. Under X11
nothing goes along; the pointer itself shows whether what is under it
takes the files. On a touch screen a finger on the list scrolls it, as
before: dragging out takes a mouse or a touchpad. No more than 5,000 files
go at once.

On Linux, what is dropped (or pasted) is the address of the file, as
from a file manager. A program that is kept from your files — one
installed as a Flatpak without leave to read them — is told where the
file is and still cannot open it.

### Recent and saved searches

Press `↑` in the search box — or `Alt+↓`, or the clock next to the box —
for the searches you made before: the newest is marked, `↓` goes to older
ones, and `Enter` searches for the marked one again, in the manner it was
searched for (names or contents, upper and lower case, whole words,
regular expression, and the [filter](#filters) that was on). Typing puts
the list away.

There is no key that says "this is my search" in a program that searches
while you type. Anything takes a search to be one when you do something
with one of its results, or when it has stood for two and a half seconds
with results on screen; what you typed on the way to it is not kept. The
last fifty are remembered.

A search you need again and again can be **saved**: the star next to the
search box, or `Ctrl+D`. Saved searches are listed above the recent ones
and stay until you take the star off again.

In the list, `Shift+Delete` forgets the marked search (a saved one becomes
a recent one first, and is not touched by this key where recent searches
are not remembered), `Ctrl+D` saves it or takes it off, and the star and
the cross at the end of a line do the same for the mouse. **Forget recent
searches** at the bottom forgets them all; the saved ones stay.
**Settings → General → Remember recent searches** switches remembering
off, which also forgets them.

### The preview

Select a result, and the pane on the right shows what was found in it.

- **PDFs, scans, pictures, EPUB covers and CBZ comic pages are shown as
  they look**, a page at a time, with every match marked where it is
  written. That includes scanned pages and pictures, whose words come from
  text recognition. `F3` and `Shift+F3` step from match to match, turning
  the pages as they go; the arrows around "Page 3 of 12" turn them by
  hand; **−** and **+**, or `Ctrl` and the mouse wheel, change the size.
  **Text** shows the plain text of the document instead and **Page** the
  page again; the choice is remembered.
- **Other files are shown as their text**, with the matches highlighted.
  ZIP archives show a bounded content tree, and MP4/M4A/MOV files show
  basic media metadata.
- **Opening lands on the page.** `Enter` or **Open** opens a PDF at the page
  the preview is showing, when the viewer can be told the page: Evince,
  Atril, Xreader, Papers, Okular, zathura, qpdfview, MuPDF, Firefox and the
  Chromium family on Linux; Edge, Chrome, Firefox, Adobe Acrobat and Reader,
  SumatraPDF, PDF-XChange Editor, Foxit and Okular on Windows. Any other
  viewer shows the document from its beginning — as does every viewer on a
  Mac, where Preview cannot be told a page.

### Words inside words

In the text of files a word is looked for at the beginning of words. That
is what lets a search keep up with typing in an index of any size, and it
is nearly always what is meant; but `accountbalance` is no beginning of
`fetchAccountBalance`, and `versicher` none of `Krankenversicherung`.

So when a search finds nothing, and a word in it is the beginning of no
word in any file, Anything looks for the words that have it *in* them and
searches for those: a line above the results says "No word begins with
accountbalance — showing the words that have it in them, such as
fetchaccountbalance". This comes before the correction of misspelt words,
and under the same conditions: words of four letters or more, not in
quotes, not with **Aa** or **“ab”** on, and not where the correction is
switched off in the settings.

A search that finds something is shown as it is, and not added to: `balance`
lists the files with words that begin with it, and not those with
`AccountBalance` as well. `*balance*` asks for the inside of words whatever
else is found. (File names need none of this: there a word is found
wherever it is in the name.)

### Misspelt words

When a search finds nothing, Anything looks for the misspelt word and tries
again with the nearest words that do occur in your files: `recieve` shows
the results for `receive`, `quartely budgte` those for `quarterly budget`.
A line above the results says which words were replaced. A word is corrected
only if it finds nothing on its own, so a search that is empty merely
because its words never occur together stays empty.

Misspellings also occur *in* documents. If your search finds a few files but
a word in it is rare while a very similar word is common, the results are
shown as typed and the other spelling is offered above them — "Did you mean
receive?" — one click away.

Words of four letters or more may differ by one letter (changed, missing,
extra, or two neighbours swapped), words of eight or more by two. Shorter
words, numbers, and words in quotes are always taken exactly as typed, and
so is everything when **Aa** or **.\*** is on. The whole thing can be
switched off in the settings.

### Always at hand

The first time you close the window, Anything asks whether it should keep
running. If it does, it stays in the background: the index follows every
change on disk, and the window comes back instantly, with the search box
ready, when you

- press the shortcut, `Alt+Shift+Space` (press it again to put the window
  away);
- click the Anything icon in the notification area (right-click it for
  **Settings** and **Quit**) — on a Mac, the icon in the menu bar, or the
  one in the Dock;
- or simply start Anything again — there is only ever one Anything per
  index, and a second start brings the first one to the front.
  `anything some words` hands the search over as well.

`Esc` in an empty search box puts the window away, `Ctrl+Q` quits for good.
While hidden, Anything does nothing at all until a file changes or you call
it.

In the settings you can change the shortcut, switch all of this off, and
choose **Start Anything when I sign in** (it then starts without a window).

On a Mac the keys have other names: the shortcut is `Option+Shift+Space`, and
`⌘Q` quits. **Start Anything when I sign in** adds Anything to the programs
that macOS starts for you; from macOS 13 on, macOS shows a notice when that
happens and lists it under **System Settings › General › Login Items**. It
can be switched off there as well — Anything cannot see that switch, so its
own box stays ticked.

On Linux the icon needs a desktop with a tray for status icons: KDE, Xfce,
Cinnamon, LXQt and others have one; GNOME needs the AppIndicator extension. On Wayland,
programs are not allowed to listen for a shortcut themselves; add a keyboard
shortcut for the command `anything --toggle` in your desktop's settings
instead (the settings window shows the exact command and copies it for you).

### Keyboard

| Key | Action |
| --- | --- |
| `Alt+Shift+Space` | show or hide Anything, from anywhere (can be changed) |
| just type | search, from anywhere in the window |
| `↑` `↓` `PgUp` `PgDn` `Ctrl+Home` `Ctrl+End` | move through the results |
| the same with `Shift` | select more than one result |
| `Ctrl+A` | select all results (after moving into them; while typing, the text) |
| `Enter` | open what is selected (or the first result); a PDF at the page the preview shows |
| `Ctrl+Enter` | show it in the file manager |
| drag with the mouse | take the result, or the selection it is part of, to another program |
| `Ctrl+C` | copy the selected files themselves |
| `Ctrl+Shift+C` | copy their full paths |
| `Ctrl+X` | cut the selected files and folders, to move them |
| `Ctrl+V` | move what was cut into the selected folder (or the folder of the selected file, or the one searched in) |
| `Ctrl+Z` | take that move back, for two minutes after it (once you have typed again: among the results) |
| `F2` | rename the selected file or folder |
| `Tab` | after `type:` or `ext:`, write out the first of the list under the search box |
| `↑` in the search box, or `Alt+↓` | recent and saved searches |
| `Ctrl+D` | save the search, or no longer |
| `F3` / `Shift+F3` | next / previous match in the preview |
| `Ctrl` + mouse wheel | make the page in the preview larger or smaller |
| `Ctrl+P` | show or hide the preview |
| `Ctrl+F` or `Ctrl+L` | back to the search box |
| `Esc` | take back what was cut; then clear the search; in an empty box, put the window away |
| `F5` | check all folders for changes now |
| `Ctrl+,` | settings |
| `F1` | how to search: the words, the filters and these keys |
| `Ctrl+Q` | quit |

Right-click a result for these and more (see
[Doing something with a result](#doing-something-with-a-result)). On a Mac, `⌘` (Command) takes the
place of `Ctrl` in this table and `Option` that of `Alt`; `⌘H`, `⌘M` and
`⌘W` do what they do everywhere on a Mac.

### Settings

The settings have four pages: **Folders**, **Indexing**, **Filters** and
**General**.

- **Indexed folders** — add or remove folders at any time. **Read file
  contents**, under the list, is for the folder you add: without it the
  files of that folder are found by name only and none of them is read.
  **Contents**, next to each folder, changes that afterwards: ticked, its
  files are read; unticked, what was read of them is given up. The other
  folders are left as they are.
- **Excluded folders** — folders inside those that are left out, with
  everything in them; see [Excluded folders](#excluded-folders).
- **Index the text inside files** — switch off to index names only, in
  every folder. (For one folder, see **Indexed folders** above.)
- **Also try files of unknown type as plain text** — on by default; binary
  files are recognised and skipped.
- **Skip the contents of files larger than …** — larger files are still found
  by name (256 MB by default).
- **Include hidden files and folders** — off by default. Hidden are names
  that begin with a dot and, on Windows and on a Mac, what the system itself
  marks as hidden (on a Mac that includes the `Library` folder).
- **Update the index as files change** — on by default.
- **Check all folders for changes at every start, and from time to time** —
  on by default. Switched off, the index is taken as it is until you press
  `F5` or **Rescan now**; see [On a removable drive](#on-a-removable-drive).
- **List drives from their file table (NTFS)** — Windows only, off by
  default; see [Whole drives on Windows](#whole-drives-on-windows).
- **Read the contents of files that cloud storage keeps online** and
  **Leave files online that are larger than …** — off by default; see
  [Cloud folders](#cloud-folders).
- **Read the text in scanned documents**, **Read pictures as well**,
  **Languages** and **Read at most … scanned pages of a document** — see
  [Scanned documents and pictures](#scanned-documents-and-pictures).
- **Skip files and folders matching** — one pattern per line. A plain name
  such as `node_modules` or `*.tmp` matches anywhere; a pattern with a path
  separator such as `build/output` matches that path. For one particular
  folder, the list of excluded folders is the place.
- **Filters** — the list next to the search box, and your own in it; see
  [Filters](#filters).
- **Try similar words when nothing is found** — on by default; see
  [Misspelt words](#misspelt-words).
- **Show files I open often first** — on by default; see
  [What you open comes first](#what-you-open-comes-first).
- **Remember recent searches** — on by default; see
  [Recent and saved searches](#recent-and-saved-searches).
- **Theme** — light, dark, or follow the system.
- **Keep running when the window is closed**, **Start Anything when I sign
  in** and the **shortcut** — see [Always at hand](#always-at-hand).
- **Look for new versions** — on by default; see [New versions](#new-versions).

**Cancel** puts everything back the way it was when the settings opened.

### Excluded folders

A folder can be left out of the index, with everything in it: an archive
that only gets in the way, the copies a backup program keeps, a folder of
somebody else's. Nothing in an excluded folder is indexed, and so nothing
in it is found — not by name either. The files themselves are not touched.

- **Settings → Folders → Excluded folders** has the list. **Exclude
  folder…** opens a dialog to choose one, or type its path and press
  **Exclude**; **Remove** takes a folder off the list, and it is indexed
  again.
- **From a result.** Right-click a result that should not be one and choose
  **Exclude this folder…**, or for a file **Exclude the folder it is in…**.
- **At once.** What the index holds of the folder goes when it is excluded,
  and what is in it comes back when it is taken off the list.
- **One folder, as it is written.** An entry is the path of a folder, and
  nothing in it is a wildcard. Names that are to be skipped wherever they
  turn up — `node_modules`, `*.tmp` — are patterns, under **Settings →
  Indexing**.
- **Not an indexed folder.** A folder that was chosen for indexing, or one
  that holds such a folder, cannot be excluded: remove it from the indexed
  folders instead. A folder that is in none of the indexed folders can be
  on the list — it is shown paler — and counts once a folder above it is
  indexed.
- **A folder that is not there** — on a drive that is not connected, or
  deleted since — can be put on the list and taken off it by its path.

On the command line it is `anything-cli exclude`; see
[Command line](#command-line). The list is `"excluded_folders"` in
`config.json`.

### New versions

Once a day — the first time shortly after it starts — Anything asks the
[releases](https://github.com/prash-p/anything/releases) of this project
which version is the newest. When there is a newer one, a line above the
status bar says so:

- **Install and restart** fetches the new version, checks it, puts it in
  place and starts Anything again. It is offered where Anything was
  installed by its setup program (Windows), by its `install.sh` into your
  own account or as an AppImage in a folder you may change (Linux), or as
  an application in a folder you may change, such as Applications (macOS),
  and the release is signed. An AppImage is replaced where it is and keeps
  the name it has, whatever version that name mentions; give the file a
  name without one, such as `Anything.AppImage`, if that bothers you.
- Otherwise — the portable `.zip`, the Debian package, an installation for
  all users, a copy you built yourself — **Open the download page** takes
  you to the new version, and you install it the way you installed this
  one.
- **What's new** shows the release's page. **Later** asks again the next
  time Anything starts; **Skip this version** keeps quiet until there is a
  version after that one. Either way the new version stays on offer in the
  settings.

Nothing is fetched or installed unless you say so, and nothing is installed
that the release did not sign: the description of each release carries a
signature, the program is built with the key to check it, and a download is
only used if it is the very file that the description names (by its SHA-256
checksum).

What the request gives away is what any request does — the address of your
computer, to GitHub — and which version of Anything is asking
(`User-Agent: anything/<version>`). No identifier, no cookie, nothing about
your files. Untick **Look for new versions** on the **General** page of the
settings and Anything never uses the network at all; **Look now** on the
same page asks once, when you want it to.

## What is indexed

| Kind | Extensions |
| --- | --- |
| PDF | `pdf` |
| Word | `docx` `docm` `dotx` `dotm` `doc` `dot` |
| Excel | `xlsx` `xlsm` `xltx` `xltm` `xlsb` `xlam` `xls` `xlt` `xla` |
| PowerPoint | `pptx` `pptm` `potx` `potm` `ppsx` `ppsm` `ppt` `pot` `pps` |
| OpenDocument | `odt` `ods` `odp` `ott` `ots` `otp` `odg` `fodt` `fods` `fodp` |
| Other documents | `rtf` `epub` |
| Web pages | `html` `htm` `xhtml` `xht` `shtml` `mht` `mhtml` |
| Text | `txt` `md` `rst` `log` `csv` `tsv` `json` `xml` `yaml` `toml` `ini` `tex` `srt` `eml` `ics` `svg` and about 60 more |
| Source code | over 200 extensions: C, C++, C#, Java, Kotlin, Python, Rust, Go, JavaScript, TypeScript, PHP, Ruby, Swift, shell, SQL, … |
| Scans and pictures | scanned pages of `pdf` files; `jpg` `jpeg` `png` `tif` `tiff` `bmp` `gif` `webp` — see [below](#scanned-documents-and-pictures) |
| Anything else | found by name; read as text when it turns out to be text |

Text files may be UTF-8, UTF-16 or a legacy encoding such as Windows-1252 or
Shift-JIS; the encoding is detected. Up to 16 MB of text is indexed per file.

Not read: password-protected documents, the contents of archives, and
handwriting. These files are still found by name, and the status bar tells
you how many files had no readable text.

Files that cloud storage keeps online are found by name, and read only
when you switch that on, one at a time and without staying on the disk;
see [Cloud folders](#cloud-folders).

### Scanned documents and pictures

A scan is a picture of a page: the file holds no letters, only dots.
Anything notices such pages — whole documents, or single pages inside an
otherwise ordinary PDF — and reads them with text recognition (OCR).
Pictures are read the same way, which makes screenshots, photographed
letters and faxes searchable too.

- **It happens in the background.** Recognising a page takes a few seconds,
  so scans are read after everything else, the newest first, on a quarter
  of the processor's cores. The status bar shows what is being read and how
  much is left. Searching works meanwhile, a document's typed pages are
  found from the start, and scans join the results as they are done. Quit
  whenever you like: Anything carries on where it stopped, and no page is
  read twice.
- **Windows** reads with the recogniser that is part of Windows 10 and 11.
  It knows the languages that have *optical character recognition*
  installed — normally your display language; add others under *Settings ›
  Time & language › Language & region*, in the options of a language.
- **macOS** reads with the recogniser that is part of macOS (the one that
  finds the text in photos). There is nothing to install, and it knows a
  good number of languages — more on newer versions of macOS.
- **Linux** reads with [Tesseract](https://github.com/tesseract-ocr/tesseract)
  (version 4 or newer) once it is installed:

  ```sh
  sudo apt install tesseract-ocr                     # Debian, Ubuntu: English included
  sudo apt install tesseract-ocr-deu                 # … and one package per further language
  sudo dnf install tesseract tesseract-langpack-deu  # Fedora
  sudo pacman -S tesseract tesseract-data-eng        # Arch
  ```

  The `.deb` package recommends `tesseract-ocr`, so `apt` installs it along
  with Anything unless told otherwise. Tesseract is used on Windows as well
  when it is installed and Windows itself has no language to read with, and
  on a Mac (from Homebrew or MacPorts) should macOS itself read nothing.
- **Without a recogniser nothing breaks.** Scans are found by name, the
  status bar says how many are unread, and they are read once a recogniser
  is there — Anything looks for one every couple of minutes.
- **Languages.** Pages are read in the languages your system is set up for.
  Choose others under **Settings › Indexing** (Tesseract and macOS read up
  to three at a time, Windows one). A change applies to what is read from
  then on.
- **Limits.** The first 200 scanned pages of a document are read; the
  number can be changed, and `all` lifts the limit. Pictures of less than
  2 KB — icons — are left alone. A page that is upside down or on its side
  is read by Tesseract when its orientation data (`tesseract-ocr-osd`) is
  installed.

What was recognised is kept next to the index, so rebuilding the index, or
meeting a copy of the same file somewhere else, costs no second reading.
Like everything else, text recognition happens on your computer only.

### Cloud folders

OneDrive, Google Drive, iCloud Drive, Dropbox and their kind can keep a
file *online*: on the computer there is a placeholder with the file's name,
size and date, and the contents arrive when somebody opens it. That is how
a cloud folder that is larger than the disk fits on it — and why a search
program that simply read everything would download all of it and fill the
disk.

Anything does not do that. What it does instead, in one table:

| A file that is … | is found by its name | is found by what is in it |
| --- | --- | --- |
| on the computer | yes | yes |
| kept online, as Anything comes | yes — nothing is downloaded | only if it was read before, while it was on the computer |
| kept online, with *Read the contents of files that cloud storage keeps online* | yes | yes — it is fetched once, read, and handed straight back, so it takes up no room afterwards |

![A search for "forecast" over a home folder with a cloud drive in it](docs/screenshot-cloud.png)

<sub>The files with a small cloud on their icon are kept online. Their
text was read once and is found and shown from the index; the files
themselves are not on the computer.</sub>

#### Turning it on

1. **Index the cloud folder**, if it is not inside a folder you index
   already. **Settings → Folders** lists the cloud storage it finds on
   the computer, each with an **Add** button, and so does the welcome
   screen. From here on its files are found by name; nothing was
   downloaded for that.
2. **Settings → Indexing → Files kept online**: tick **Read the contents
   of files that cloud storage keeps online**, and set **Leave files
   online that are larger than …** (64 MB as it comes) to what your
   connection is good for. On the command line that is
   `anything-cli cloud on --max-size 64`.
3. **Leave Anything running.** It works through the files in the
   background, the newest first; you can search all the while, and files
   join the results as they are read. Reading a cloud folder for the first
   time takes as long as downloading it once.

The setting is off until you switch it on, because it uses your
connection: every file is downloaded once. Switching it off again
(`anything-cli cloud off`) stops the fetching and keeps what was read.

#### What you see

- **A small cloud on the icon** of every result that is kept online.
- **In the status bar**, on the right:
  - *1,234 online, by name only* — that many files are kept online and
    have not been read, because the setting is off. A click opens the
    setting.
  - *Reading files kept online · Budget 2025.xlsx · 310 to go* — the file
    that is being fetched and read just now, and how many are left.
  - *Listing cloud folders in …* — while a cloud drive that is a drive
    or a mount of its own is being listed: the `G:` of Google Drive on
    [Windows](#windows), a mount on Linux (see
    [below](#linux-a-cloud-drive-is-a-mount)).
  - *Online files not fetched*, in the colour of a warning — something
    keeps Anything from fetching; pointing at it says what, and `F5`
    tries again.
- **In Settings → Indexing**, a line with the numbers: how many files are
  kept online, how many of them are not read yet or larger than the
  limit, and how much was fetched since Anything started.
- **In the preview**, the text of an online file that was read, with the
  matches marked, as for any other file — it comes from the index, so
  nothing is fetched to show it. A file that was not read says so, and
  where the setting is. Showing a PDF or a picture as it looks would mean
  fetching it, so that waits until the file is on the computer.
- **On the command line**, `anything-cli cloud` shows the same numbers and
  the cloud folders of the computer, `anything-cli status` has a line
  *Online files*, and `search --json` says `"online": true` for a result
  that is kept online.

#### How Anything goes about it

- **Names: always, and nothing is downloaded.** What a placeholder knows
  is on the computer, so a file that is kept online is found by its name,
  size and date like any other. Indexing a cloud folder fetches nothing.
- **Contents: one file at a time.** A file is fetched, a copy of it is
  read, and the file is handed straight back to the cloud — before the
  copy is even taken apart — so that never more than one file is on the
  disk because of Anything. The text it read stays in the index: from
  then on the file is found by what is in it, online or not, and it is
  only fetched again when it has changed.
- **After everything else.** Files kept online are read when the files on
  the computer are done, the newest first. Quit whenever you like; a file
  that was being read just then goes back to the cloud at the next start.
- **With care for the disk and the connection.** Files larger than the
  limit are left online (they are still found by name), and nothing is
  fetched onto a disk with less than 1 GB to spare. When the cloud cannot
  be reached, Anything waits and tries again, after seconds at first and
  half an hour at most. Should a provider not take a file back, Anything
  fetches nothing more from that folder and says so, rather than fill the
  disk one file at a time; **Rescan now** or `F5` tries again.
- **What you keep on the device stays there.** A file marked *Always keep
  on this device*, or one that another program has open, is read and left
  alone. A file that is on the computer anyway is read like any other,
  with or without the setting, and what was read of it stays when you
  *free up space* afterwards.
- **Scans too.** Scanned documents and pictures that are kept online are
  read by [text recognition](#scanned-documents-and-pictures) in the same
  visit, when there is a recogniser.
- **Nothing in the cloud is changed, and no account is needed.** Anything
  talks to no cloud service and has no password of yours. It reads
  through the sync program that is installed already, the way opening the
  file in any program does; it never writes to a file, and what it read
  stays in the index on your computer.

#### Windows

OneDrive, Dropbox, iCloud Drive, Box and others use the cloud files that
are part of Windows 10 and 11 (*Files On-Demand*): a file with a cloud
next to it in the Explorer is kept online. Anything hands a file back the
way *Free up space* does it — at once where the provider allows that to
other programs, and otherwise by marking the file as not needed on this
device, which the provider then acts on.

The folder of OneDrive is in your home folder, so indexing the home folder
covers it; so are those of Dropbox, iCloud Drive and Box.

**Google Drive for desktop** does it another way. What it *streams* is on
a drive of its own — `G:`, unless you chose another letter, or a folder —
and nothing about a file there says whether its contents are on the
computer: opening it fetches them, into a cache that Google Drive looks
after. So Anything takes every file on that drive to be kept online:

- found by name always, and by what is in it with the setting on — read
  through a copy that is deleted afterwards, as everywhere else. There is
  nothing to hand back: what Google Drive keeps of a file it was asked
  for, and for how long, is Google Drive's business.
- The drive is recognised by what Windows says of it (a volume labelled
  *Google Drive*) and by where Google Drive's own settings say it is
  mounted, whatever the folders in it are called in your language.
  `anything-cli cloud` lists it, and **Settings → Folders** offers it.
- It is listed after everything else, while the status bar says *Listing
  cloud folders in …*: every folder of it is a question to Google Drive.
- A folder that Google Drive *mirrors* is a folder like any other: all of
  it is on the disk, and it is read as it comes.
- **If you indexed the drive with a version before 0.8.1:** indexing read
  every file on it, which had Google Drive download all of it. Now nothing
  on it is read unless the setting is on. What was read before stays
  searchable.

#### macOS

iCloud Drive, and the providers that macOS shows under *Locations* in the
Finder: OneDrive, Google Drive, Dropbox, Box. Their folders are in
`~/Library/CloudStorage`, and iCloud Drive in `~/Library/Mobile
Documents` — inside the Library, which is hidden, so indexing the home
folder does not reach them. Add them as folders of their own: **Settings →
Folders** offers the ones it finds. A file is handed back the way *Remove
Download* does it.

#### Linux: a cloud drive is a mount

There are no placeholders on Linux; a cloud drive is a mount — `rclone
mount`, onedriver, google-drive-ocamlfuse, gcsfuse, s3fs and the like —
and every file on it is fetched when it is read. Anything recognises such
mounts by their type and treats all their files as kept online: names
always, contents with the setting. `anything-cli cloud` lists the mounts
it found.

- **Listing takes the mount's time, and nothing waits for it.** Every
  folder of such a mount is a question to a server, so a large drive can
  take many minutes to list. Anything lists everything on the computer
  first and the mount last: your own files are found and read as fast as
  ever, the status bar says *Listing cloud folders in …* while the mount
  is gone through, and its files join the results as they are listed.
- **What the mount keeps of a file that was read is the mount's
  business** — with `rclone mount`, for instance, its `--vfs-cache-mode`
  and `--vfs-cache-max-size`. There is nothing for Anything to hand back.
- **A mount does not report changes made elsewhere** — on another
  computer, or in the browser. Those are picked up when the folders are
  gone through again: by `F5`, at the next start, and by itself twice a
  day while Anything runs (every half hour while the status bar says
  "partly live"). Each time the mount is listed anew, after everything
  else.
- Clients that keep everything on the disk (Dropbox, Insync, `onedrive`)
  are ordinary folders, read like any other. Network drives (NFS, SMB,
  SSHFS) are read as they always were.
- **If you indexed such a mount with an earlier version:** before 0.6,
  indexing it read every file on it, which downloaded all of it. Now
  nothing on it is read unless the setting is on. What was read before
  stays searchable.

#### Worth knowing

- Google Docs, Sheets and Slides (`.gdoc`, `.gsheet`, `.gslides`) are not
  files but links to documents that exist on Google's servers only. They
  are found by name.
- On a metered connection, leave the setting off, or lower the size
  limit.
- A file that changed is fetched again as a whole.
- The text that was read is kept in the index, compressed, like the text
  of every other file. Deleting the index forgets it, and the files are
  fetched again when it is rebuilt.
- In `config.json` the two settings are `"cloud_read"` and
  `"cloud_max_file_size_mb"`.

### Whole drives on Windows

Finding out what is on a drive normally means opening every folder on it,
which for a whole drive takes minutes. An NTFS drive — which is what
Windows itself is installed on — also keeps one table of all its files, and
reading that table from beginning to end takes seconds.
**Settings → Indexing → List drives from their file table (NTFS)** makes
Anything use it. The setting is off unless you switch it on.

- **Windows asks first.** Only an administrator may read the file table, so
  when you add a folder or press **Rescan now**, Windows asks whether
  Anything may. Say yes and the list comes from the table; say no, and the
  folders are gone through as before. Nothing is lost either way.
- **Only when you asked for the scan.** The check at start-up and the
  periodic re-scans never bring up that question: they go through the
  folders. (If Anything itself was started as administrator, every scan
  uses the table, and nobody is asked.) The same goes for `anything-cli`,
  which uses the table when it is run as administrator and never asks; the
  setting is `"ntfs_fast_scan": true` in `config.json`.
- **The same results.** What is listed, skipped and hidden follows the same
  rules as always, and links and junctions are still not followed. Files
  whose contents are kept in the cloud are listed without being fetched.
- **It is the list that is quick.** The text inside the files still has to
  be read, at the same speed as before; names are searchable at once.
- **Where it applies.** Folders on NTFS drives of this computer that have a
  drive letter, the whole drive or any part of it. Network drives, memory
  sticks formatted as FAT or exFAT, and anything else are gone through
  folder by folder, as before. So is a drive whose file table is damaged.
- **What runs as administrator.** Not Anything: it starts a helper that
  reads the table, hands over names, sizes and dates — never anything of
  what is in the files — and ends. Saying yes does let Anything see the
  names of all files on the drive, including those of other people who use
  the computer; it lists the folders you chose and nothing else.

### On a removable drive

Anything can live on a memory stick or an external disk together with its
index, and search that drive on whatever computer it is plugged into —
without going through the drive again each time.

**The index on the drive.** Make a folder named `anything-data` next to the
program: next to `anything.exe` from the `.zip`, next to the AppImage, next
to `Anything.app` on a Mac. Or start the program once with `--portable`,
which makes the folder. A program that finds this folder next to it keeps
its settings and its index in there and nowhere else, without being told
again, and `anything-cli` next to it does the same. Without the folder,
everything is [where it always was](#where-things-are-kept).

**Another drive letter, another computer.** Indexed folders are written
down by their full paths, and the same stick is `E:` on one computer and
`F:` on the next, `/media/ann/STICK` here and `/run/media/ben/STICK` there.
Anything therefore notes where its settings are kept, and when it finds
them somewhere else, the folders that came along are taken for the folders
they were. The index of `E:\Photos` is the index of `F:\Photos` from then
on: nothing is read again, the files you opened before still come first,
and the folders you left out are still left out. A folder that did not come
along — the documents of the computer the stick was set up on — stays as it
was written, and while it is not there its index is kept, as always.

This is not only for sticks. A home folder that was moved to a new computer
under another user name is found the same way, and so is any folder that
was moved or renamed together with the settings in it.

**Looking for changes only when you say so.** Normally every start of
Anything goes through all indexed folders to find what changed while it was
not running. That is quick on a built-in disk and slow on a large external
one, and on a drive whose contents only you change, with Anything running,
it finds nothing. Switch off **Settings → Indexing → Check all folders for
changes at every start, and from time to time**, and the index is taken as
it is:

- `F5`, or **Rescan now** in the settings, goes through the folders, and
  reads what is new or has changed. `anything-cli index` does the same.
- The status bar says when that was last done: **checked 3 days ago**.
- A folder you add is still indexed right away, and a folder whose first
  indexing was cut short is finished at the next start.
- Changes that happen while Anything is running are still followed as they
  happen, as long as **Update the index as files change** is on.
- On the command line the setting is `anything-cli rescans off` (and
  `rescans on`); in `config.json` it is `"rescan_automatically": false`.

Worth knowing:

- Folders follow the settings when both moved together, which on a
  removable drive means that the `anything-data` folder is on the same
  drive as the folders. An index in your home folder does not notice that a
  stick it indexes has another drive letter today.
- Anything knows where its settings were from the first time version 0.7
  runs with them. A stick that was set up with an older version is found
  again from its second journey on.
- A folder is taken to have come along when it is there under the new
  path. If it is there under the old path as well — the computer the stick
  is plugged into has a drive `E:` of its own — the one that holds the
  files of the index is the one that is meant. And a drive that is indexed
  as a whole stays what it is when only the `anything-data` folder is moved
  to another place on it.
- On a Mac, an application that was downloaded and never moved with the
  Finder is run by macOS from a copy somewhere else, where it finds no
  folder next to it. Move `Anything.app` to the drive with the Finder
  first.

## Command line

`anything-cli` works with the same index as the window.

```sh
anything-cli index ~/Documents ~/Projects    # add folders and bring the index up to date
anything-cli search quarterly report         # search names and contents
anything-cli search -c '"net revenue"' ext:pdf   # contents only, an exact phrase, in PDFs
anything-cli search -n -- '*.xlsx' -draft    # names only; `--` lets a term start with `-`
anything-cli search budget --json            # machine-readable output
anything-cli search budget -p | xargs -d '\n' ls -l   # paths only, for scripts
anything-cli search budget -0 | xargs -0 ls -l   # the same with a NUL after each path: safe for any file name
anything-cli search holiday in:video ext:avi  # only in folders named like that (and the folders in them)
anything-cli search holiday in:/mnt/video ext:avi   # in one folder only, by its path
anything-cli search 'type:audio;video' 'ext:!wav' -- -draft   # several kinds, all but one extension
anything-cli search --filter video holiday   # only what a filter lets through; without words, all of it
anything-cli filters                         # list the filters
anything-cli filters add Parity 'ext:sfv;par;par2'   # add one of your own, or change one; `filters remove`, `filters reset`
anything-cli filters add Films 'in:/mnt/video' 'ext:avi;mkv'   # a filter for what is in a folder
anything-cli status                          # what is indexed
anything-cli roots                           # list, add or remove indexed folders
anything-cli roots add /mnt/video --names-only   # add a folder to be found by name only: nothing in it is read; `--contents` has it read after all
anything-cli exclude add ~/Documents/Archive # leave a folder out of the index, with everything in it
anything-cli exclude                         # list the excluded folders; `exclude remove` indexes one again
anything-cli index ~ --exclude ~/Downloads   # add a folder, leaving one in it out from the start
anything-cli cloud                           # files that cloud storage keeps online, and the cloud folders on this computer
anything-cli cloud on --max-size 100         # read their contents too: fetch each once, read it, give it back; `cloud off` stops
anything-cli rescans off                     # look for changes only when asked (`index` asks); `rescans on` at every start again
anything-cli --portable index /media/me/STICK/Photos   # keep settings and index in `anything-data` next to the program, from now on
anything-cli watch                           # keep the index current until Ctrl-C
anything-cli index --no-ocr ~/Scans          # the same, leaving text recognition for a later run
anything-cli extract report.pdf              # print the text Anything reads from a file, scans included
anything-cli syntax                          # the search syntax
```

`search` exits with status 1 when nothing was found, so it can be used in
shell conditions. Useful options: `--filter`, `--limit`,
`--sort name|path|size|modified|type`, `--reverse`, `--case-sensitive`,
`--word`, `--regex`, `--exact` (no correction of misspelt words, and no
looking inside words), `--max-lines`, `-0`/`--print0` (paths only, each
ended by a NUL character and not a new line: a path can hold a new line,
and `xargs -0` takes them apart all the same). Matches are shown with their line number, or with their page
(`p. 12`) in documents that have pages. Notes about corrected words and
suggested spellings go to standard error, so they never end up in piped
output.

Only one program at a time updates the index. While Anything is running,
`anything-cli search` simply reads the index it maintains.

The desktop program itself takes a few options, mostly for shortcuts and
scripts:

```sh
anything quarterly report    # open the window with this search
anything --toggle            # show the window, or hide it if it is in front
anything --background        # start without a window (what "start when I sign in" runs)
anything --quit              # stop the Anything that is running
anything --portable          # keep settings and index next to the program from now on
```

If Anything is already running, each of these is passed on to it.

## Performance

Measured on a 4-core cloud machine with the release build. The test set is
40,000 files: Rust crate sources, the Python standard library and system
documentation — 880 MB on disk, of which 29,400 files have text to index.

| | |
| --- | --- |
| First index, names and contents | 7.3 s |
| Check again with nothing changed | 0.13 s |
| Index size | 285 MB (the text is stored compressed for previews) |
| Memory while indexing | about 600 MB at the peak |
| `tokio` (743 results) | 1.8 ms |
| `tokio runtime builder` | 2.5 ms |
| `"spawn blocking"` (phrase) | 1.3 ms |
| `serde ext:rs` (1,435 results) | 1.5 ms |
| `licen*` (6,163 results) | 5.5 ms |
| `regex:fn\s+spawn_blocking` | 205 ms |
| A complete `anything-cli search` run, including start-up | 20 ms |

Regular expressions and case-sensitive searches over contents are checked
against the stored text, which is why they take longer than word searches.

Listing a drive from its file table ([Whole drives on
Windows](#whole-drives-on-windows)) was measured on the same machine with
the image of an NTFS volume holding 300,000 files in 1,230 folders: the
table, 300 MB of it, is read and made into the list in 0.26 s. On a real
drive the time is what it takes to read the table from the disk, about
1 GB for every million files.

## How it works

Anything keeps two indexes side by side.

- **Names.** Every file and folder lives in a compact in-memory table that is
  searched with a parallel scan — fast enough for substring, wildcard and
  regular-expression matching over millions of paths, with no restrictions on
  what can be matched.
- **Contents.** Document text goes into an inverted index built on
  [tantivy](https://github.com/quickwit-oss/tantivy), with word positions for
  phrase search and the text itself stored compressed, so snippets and
  previews never have to open the original file.

A query is split into the parts each index can answer, both run, and the
results are merged: files whose name matches come first, then files that
match only in their text, each group ordered by how well it matches.

Indexing is incremental. A parallel directory walk compares each file's size
and modification time with the table, and only new or changed files are read.
Changes reported by the operating system are applied within a couple of
seconds.
The index is written in a crash-safe way: after a power cut or a kill, the
next start continues where the last complete commit left off.

Document parsers are run in a separate worker process with a time limit, so
a damaged file can never take down or freeze the program; it is recorded as
unreadable and skipped.

More detail is in [docs/ARCHITECTURE.md](docs/ARCHITECTURE.md).

## Where things are kept

| | Linux | Windows | macOS |
| --- | --- | --- | --- |
| Settings | `~/.config/anything/config.json` | `%APPDATA%\Anything\config\config.json` | `~/Library/Application Support/Anything/config.json` |
| Index and log | `~/.local/share/anything/` | `%LOCALAPPDATA%\Anything\data\` | `~/Library/Application Support/Anything/data/` |

Next to the settings, `update.json` holds what Anything remembers about new
versions (when it last looked, and a version you chose to skip),
`opened.json` which files you opened from Anything and when (for
[the order of results](#what-you-open-comes-first); at most 2,000 files),
`searches.json` your [recent and saved
searches](#recent-and-saved-searches), and `filters.json` your
[filters](#filters), once they are not the ones Anything comes with. All
of them can be deleted while Anything is not running, and none ever
leaves the computer. One that Anything cannot make sense of is not thrown
away: it is put aside under the same name with `.bad` at the end, and a
new one begun. `place.json` is a note of the folder the settings are in,
by which Anything tells that they were [carried somewhere
else](#on-a-removable-drive).

In the index folder, `fetched` holds the copy of the one file from [a
cloud folder](#cloud-folders) that is being read just then, and nothing
the rest of the time, and `checked.json` says when each indexed folder was
last gone through for changes.

The index can always be deleted; it is rebuilt on the next start.

A folder named `anything-data` next to the program takes the place of all
of the above: settings in it, the index in `anything-data/data` (see [On a
removable drive](#on-a-removable-drive)). Both programs also accept
`--data-dir <folder>` to keep settings and index in a folder of your
choosing, laid out the same way, and the environment variables
`ANYTHING_CONFIG_DIR` and `ANYTHING_DATA_DIR` name the two places
separately. What is said on the command line comes first, then the
environment, then the folder next to the program.

The window is drawn with the GPU (Vulkan, DirectX or Metal through wgpu) and
falls back to OpenGL by itself: when wgpu says that it cannot draw, and for
good once a graphics driver has brought Anything down while it was making
its window. `renderer.json` next to the settings is the note of that;
delete it to have the GPU tried again. To force one, set
`ANYTHING_RENDERER` to `wgpu` or `glow`.

## Good to know

- The index is only updated while Anything (or `anything-cli watch`) runs —
  which is all the time if you let it [stay in the background](#always-at-hand).
  Each start checks all folders for changes; with nothing changed that
  takes about a tenth of a second for 40,000 files. On a large or slow
  drive it takes longer, and can be [left to be asked
  for](#on-a-removable-drive).
- On Linux the number of folders that can be watched is limited by
  `fs.inotify.max_user_watches`. When the limit is reached the status bar
  shows "partly live" and the remaining folders are covered by periodic
  re-scans. To raise the limit:
  `echo fs.inotify.max_user_watches=1048576 | sudo tee /etc/sysctl.d/90-anything.conf && sudo sysctl --system`
- Network drives and removable disks can be indexed. While one is
  disconnected its files stay in the index, and they are checked again when
  it returns. A removable disk can also carry Anything and its index
  itself; see [On a removable drive](#on-a-removable-drive).
- Symbolic links and junctions are listed but not followed, so nothing is
  indexed twice.
- A file that cloud storage keeps online (a cloud next to it in the
  Explorer or the Finder, and a small cloud on its icon in Anything) is
  found by its name. Anything does not fetch it to read it unless you
  [ask for that](#cloud-folders), and reads it once it is on the
  computer.
- On a Mac, the Photos library is skipped — its insides are the Photos app's — and so
  are the parts of the disk where macOS shows the same files a second time
  (`/System/Volumes`).

## Development

```sh
cargo test --workspace            # unit and integration tests
cargo clippy --workspace --all-targets
cargo fmt --all
cargo build --profile fast        # optimised, but links in seconds; for trying things out
```

The workspace has three crates:

| Crate | |
| --- | --- |
| `crates/anything-core` | the engine: scanning, text extraction, both indexes, the query language, search |
| `crates/anything-cli` | `anything-cli` |
| `crates/anything-gui` | `anything`, the window (egui) |

The documents used by the tests are in `crates/anything-core/tests/fixtures`
and can be regenerated with `scripts/make_fixtures.py` (documents),
`scripts/make_ocr_fixtures.py` (scans and pictures),
`scripts/make_page_fixtures.py` (turned and cropped pages) and
`scripts/make_ntfs_fixtures.py` (NTFS volumes). `scripts/drag` drags files
out of the window for real, on screens that nobody sees
(`scripts/drag/linux-test.sh target/debug /tmp/drag` says what it needs),
and `scripts/clipboard` cuts files in the window and pastes them in real
file managers (`scripts/clipboard/linux-test.sh target/debug /tmp/clipboard`).
The icon is drawn in
`assets/logo.svg` and `assets/logo-small.svg`; the icon files under
`assets/` are made from the two by
`cargo run -p anything --example make_icons`. The demo video at
the top of this page is made by what is in `scripts/demo`, which says how.

### Building the downloads

```sh
# Linux archive, AppImages and Debian package
cargo build --release -p anything -p anything-cli
packaging/linux/package.sh
packaging/linux/appimage.sh             # needs squashfs-tools and curl, and the libraries that go into it
packaging/linux/appimage-anylinux.sh    # needs docker or podman (runs inside the pinned Arch container)
cargo deb -p anything --no-build        # needs cargo-deb

# Windows archive and installer (needs zip and NSIS; also works on Linux
# with executables cross-compiled for x86_64-pc-windows-gnu)
packaging/windows/package.sh target/release

# macOS application, as a disk image and as an archive (on a Mac)
packaging/macos/package.sh target/release
```

`.github/workflows/release.yml` builds all of these on GitHub's Linux,
Windows and macOS machines. Started by hand (Actions → Release → Run workflow) it keeps
them as the `downloads` artifact of that run; with **Publish** ticked, or
when a tag such as `v0.2.0` is pushed, it publishes them as a release, which
is also where installed copies look for new versions.
[docs/RELEASING.md](docs/RELEASING.md) has the whole procedure: the key that
releases are signed with, code signing for Windows and for macOS, and what
each takes.

Every push to `main` that changes code runs the tests on all three systems;
on the Macs the application is also put together, opened, and looked at
(`scripts/mac/window-test.sh`), and on Linux both AppImages are put together
and started, also the way a system without the libraries in them would
start them (`scripts/linux/appimage-test.sh` and
`scripts/linux/appimage-anylinux-test.sh`).

## Licence

[MIT](LICENSE)
