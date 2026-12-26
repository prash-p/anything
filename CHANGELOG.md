# What changed

## Unreleased

- **What is cut can be pasted in the file manager**
  ([#47](https://github.com/prash-p/anything/pull/47)). In 0.13.0 files
  that were cut could only be pasted in Anything itself: the clipboard
  held their paths as text, which a file manager makes nothing of. Now
  they are on the clipboard as files that were cut, and pasting them in
  the file manager moves them:
  - on Windows in Explorer;
  - on Linux in GNOME Files, Dolphin, Nemo, Thunar and PCManFM, under X11
    and under Wayland;
  - on a Mac in the Finder, which moves what is on the clipboard with
    `Option+Cmd+V` and copies it with `Cmd+V` (a Mac's clipboard does not
    say that files were cut).
- The files are on the clipboard for exactly as long as they are cut:
  after `Esc`, a paste in Anything, or when the window is put away or
  Anything quits, they are taken off it, so that a file manager cannot
  move later what is no longer cut. When a file manager has moved them,
  Anything no longer shows them as cut.
- Under Wayland, files that were copied in Anything were pasted into a
  text field as their paths at one time and as their addresses
  (`file://…`) at another, as chance had it. Now it is always the paths,
  as it is under X11.

## 0.13.0

- **Files and folders can be cut and pasted, to move them**
  ([#42](https://github.com/prash-p/anything/issues/42)). **Cut**
  (`Ctrl+X`, or in the menu of a result) marks the selected files and
  folders, which turn pale; **Paste into this folder** (`Ctrl+V`) moves
  them into the selected folder, the folder of the selected file or the
  folder that is searched in.
  - A name that the folder has already is asked about: **Skip**, **Keep
    both** (the newcomer gets a number, `letter (2).txt`) or **Replace**
    (what was there goes to the trash, never away for good). Nothing is
    ever written over.
  - To another drive the files are copied and then removed where they
    were; the status bar shows how far the move is, and `Esc` stops it.
  - `Esc` takes the cut back, as does copying something else. What was
    cut is forgotten when the window is put away or Anything quits.
  - The index knows the new places at once.
- **A move can be taken back.** **Undo move** (`Ctrl+Z`, the menu of a
  result, or the status bar) takes the last move back for two minutes
  after it.
  - Everything goes to the folder it was in and to the name it had; from
    another drive as a copy, which `Esc` stops.
  - What **Replace** had put in the trash comes back from there. On a
    Mac it stays in the Trash, and that is said.
  - Nothing is written over on the way back: where a name is taken by
    now, the file stays where the move put it, and can be taken back
    once the name is free.
  - In the search box `Ctrl+Z` is about the move until something is
    typed there, and about the typing after that; among the results it
    is always the move. Renaming a file or moving one to the trash ends
    the offer.
- **For programs that are built on `anything-core`** — nothing changes
  for Anything itself:
  - **A recogniser of text that the program brings along.** Text in
    scans and pictures was read by the system (Windows, macOS) or by
    Tesseract, each reached from the engine itself. A program can now
    hand the engine a recogniser of its own (`ocr::HostRecognizer`, with
    `Recognizer::hosted`), as an app for Android does, whose recogniser
    only the app can call.
  - **The crate builds by itself.** It asks for the `std` feature of
    `log`, which it uses and so far got from the other crates of a
    program.

## 0.12.0

- **A portable AnyLinux AppImage is now included alongside the regular
  Linux AppImage** ([#21](https://github.com/prash-p/anything/issues/21)).
  `anything-0.12.0-anylinux-x86_64.AppImage` brings its own C library,
  windowing libraries and minimal Mesa graphics drivers, and unpacks
  itself automatically where FUSE is absent — so Anything runs on Linux
  distributions with an older glibc (older than 2.35), musl distributions
  such as Alpine, and minimal environments without host graphics drivers.
  - The existing `anything-0.12.0-x86_64.AppImage` stays as it was.
  - Both AppImages support `anything-cli` symlink dispatch and self-update
    to their own matching download from `latest.json`.
- **On Linux, interface fonts follow `XDG_DATA_HOME` and `XDG_DATA_DIRS`**
  (falling back to `/usr/local/share` and `/usr/share`), so user-installed
  fonts and distributions with non-standard data directories are picked up
  automatically.

## 0.11.0

- **A word is found inside the words of a file's text when no word begins
  with it.** In the text of files a word is looked for at the beginning
  of words, which is what makes searching while you type quick; so
  `accountbalance` found nothing in a file that says
  `fetchAccountBalance`, and `versicher` nothing in one that says
  `Krankenversicherung`. Now a search that finds nothing is tried again
  with such a word looked for inside words, before a misspelling is
  looked for; a line above the results says "No word begins with
  accountbalance — showing the words that have it in them, such as
  fetchaccountbalance", and `anything-cli` says the same.
  - It is done only for a search that would find nothing, like the
    correction of misspelt words, and under the same conditions: words of
    four letters or more, not in quotes, and not with **Aa**, whole
    words, `--exact` or the setting switched off. A search that finds
    something is shown as it is; `*balance*` asks for the inside of words
    whatever else is found, as it always did.
  - Nothing about the index changed for it: no file is read again.
- **The window says how to search.** `F1`, or the **?** next to the
  settings, shows the words, the filters and the keys on one sheet; a
  click on an example searches for it.
- **After `type:` and `ext:` a list shows what can be written there**: the
  kinds of files for `type:` (`pic` leads to `image`), and for `ext:` the
  extensions that your files have, the most common first, each with how
  many files have it. `Tab` writes out the first of the list, a click
  any of it, typing narrows it, and `Esc` puts it away. The arrow keys
  and `Enter` stay with the results.
- **More to do with a result**, in its menu:
  - **Search in this folder** (for a file, **Search in its folder**)
    writes `in:` with the folder into the search box, ready for what to
    look for there.
  - **Rename…** (`F2`) gives the file or folder another name where it
    is. A name that is taken is not replaced, and the index hears of the
    new name at once.
  - **Open terminal here** opens a terminal in the folder: Windows
    Terminal or the command prompt on Windows, Terminal on a Mac, and on
    Linux the terminal named in `TERMINAL`, else the one of the desktop,
    else whichever is installed.
- **`anything-cli search -0`** (`--print0`) prints the paths with a NUL
  character after each instead of a new line, for `xargs -0` and the
  like: a path may hold anything else, a new line too.
  `anything-cli search -0 ext:log | xargs -0 rm`.
- **On Linux, a missing `libxkbcommon-x11` is said in words.** A window
  on an X11 display needs this library for the keyboard, and not every
  system has it; the program built from source or unpacked from the
  `tar.gz` then ended the moment it was to show its window, with nothing
  to see for whoever had not started it in a terminal. Now it says what
  is missing and which package brings it (`libxkbcommon-x11-0` on Debian
  and Ubuntu), and `install.sh` says so when it installs. The `.deb`
  recommends the library and the AppImage brings it along, so they were
  not affected.

## 0.10.1

- **Anything indexed its own index, and wrote it to disk without end**,
  where the folder of its settings and index is reached through a link
  and the folder the link leads to is indexed
  ([#30](https://github.com/prash-p/anything/issues/30)). That is the
  program as Scoop installs it on Windows, with `C:\` indexed: `current`
  there is a junction to the folder of the version, and `anything-data`
  in it a junction to `scoop\persist\anything\anything-data`. Anything
  left its own folders out by the path it had come by. A link is not gone
  into, so the folders were never met by that path; they were met in
  `persist`, where they really are, and indexed like anything else — and
  every save of the index was a change there to save the index for. The
  same held for a symbolic link on Linux and macOS. Now the folders are
  left out where they really are as well.
  - Whoever put the real folder among the **Excluded folders** to get by
    can take it off again.
  - What was indexed of the folder goes the next time the folders are
    gone through: at the next start, or with `F5` where that is switched
    off.

## 0.10.0

- **`in:` searches inside folders, and `folder:` only ever lists
  folders.** Until now `folder:` meant two things: with a name
  (`folder:video`) the folders named so, and with a path
  (`folder:/mnt/video`) what is in that folder. Whether there was a `/`
  in what followed decided which, and there was no way to say "what is in
  the folders named video" without knowing where they are. Now the two
  are two words:
  - `in:video` is what is in a folder of that name, or in a folder inside
    one — every folder whose name matches, wherever it is. The name is
    matched like any name: a part of it will do (`in:video` looks in
    `Video`, `Videos` and `Old videos`), case and accents do not count,
    `*` and `?` work, and a name that is misspelt is put right when
    nothing is found otherwise (`in:vidoes`). These are the folders that
    `folder:video` lists. A name that is no folder's is said to be
    missing.
  - `in:/mnt/video`, `in:~/Music`, `in:projects/atlas` and `in:D:\Video`
    are what `folder:` with a path used to be: one folder, by its path.
    Lists and exclusions work as before, and names and paths may be mixed:
    `in:~/Music;videos;!tmp`.
  - `folder:` with a path now lists folders too: those with that path in
    their own, as a word with a `/` in it is looked for in any path.
  - **Filters and saved or recent searches written the old way keep
    meaning what they meant.** `folder:/mnt/video ext:avi` in
    `filters.json` or `searches.json` is read as `in:/mnt/video ext:avi`,
    and written so the next time the file is. Typed the old way,
    `folder:/mnt/video holiday` or `folder:video ext:avi` gets a note
    that says what to write instead (`in:/mnt/video`, `in:video`).
  - `in:` used to be another word for `path:`. `path:` is as it was.
- **A Type column in the results**, between the folder and the size: the
  file's extension. A click on its header sorts by it, with the folders
  first, as `anything-cli search --sort type` always could.

## 0.9.3

- **A folder named exactly what was searched for could be listed far down,
  below hundreds of files that matched worse.** Searching `bits and bobs`
  listed the folder `Bits and Bobs` only after the files in it whose names
  hold `and` somewhere (s**and**y, h**and**out, l**and**ing): with several
  words, some may be found in the folder a file is in, so those files are
  found by name as well. Their text has the words too, and what the text
  matched was added to how well the name matched, up to as much again. In
  a large index, where words are rare among many documents, the text
  scores high; a folder has no text. `folder:bits and bobs`, which lists
  only folders, put it first.
  - What the text matched now adds a little, enough to decide between
    names that match about equally well, never enough to put a name that
    matches worse above one that matches better.
  - The words of a search that are found in a name one after the other,
    as they were typed, are judged together: `Bits and Bobs`,
    `bits_and_bobs` and `BitsAndBobs` are names that are the search, and
    `annual_report_v2.docx` comes before `annual budget and report.xlsx`
    for `annual report`. Until now a name was as good as its best word, so
    `Bits and Bobs` counted as a name that begins with `bits`.

## 0.9.2

- **Anything could close by itself at every start, before its window was
  seen**, where the graphics driver crashes as the window is being made
  with the GPU: reported from Windows 11 with Intel HD Graphics 620, an
  access violation in its Vulkan driver, `igvk64.dll`. Anything draws with
  OpenGL instead when the GPU says that it cannot draw, but a driver that
  crashes says nothing: it takes the program with it, every time. Now a
  note is left as the window is made with the GPU, and taken away once
  the window is drawn. A start that finds the note was preceded by one
  that ended in between, and draws the window with OpenGL, then and from
  then on. The start that crashes still crashes; the ones after it work.
  - The note is `renderer.json` next to the settings. Deleting it has the
    GPU tried again.
  - Setting the environment variable `ANYTHING_RENDERER` to `glow` still
    has OpenGL used from the first start (on Windows: `setx
    ANYTHING_RENDERER glow` in a terminal). The README says so where it
    tells how to install on Windows.

## 0.9.1

- **On Windows, a file deep in a cloud folder was read and then could not
  be given back**, and after it nothing more was fetched from the folder:
  "A file from C:\Users\… could not be given back to the cloud after it
  was read (The system cannot find the path specified. (os error 3))".
  That is a file whose path is longer than 260 characters, which a
  folder of OneDrive for work or school (`OneDrive - <organisation>`, and
  the SharePoint libraries next to it) has plenty of. Reading went
  through Rust's own file functions, which put `\\?\` in front of a long
  path; giving back asked Windows directly, without it, and Windows does
  not find a long path that way unless the computer is set to allow long
  paths, which few are. Now a long path is given with `\\?\` there too.
  - The file it happened to stays on the computer: **Free up space** on
    it in the Explorer sends it back. Press `F5` (or save the settings)
    for fetching from the folder to start again.

## 0.9.0

- **A folder can be added to be found by name only.** Where a folder is
  added there is a tick box now, **Read file contents**: on the first
  screen, and in **Settings → Folders** under the list. Unticked, the
  files of that folder are found by their names and nothing of them is
  read — not for a moment: until now a folder was read from the instant
  it was chosen, and the only way to stop that was a setting for all
  folders, found afterwards.
  - It is said folder by folder. A drive of films next to a folder of
    documents: the one by name, the other read.
  - It can be changed later: every folder in **Settings → Folders** has a
    **Contents** box. Ticked, the files of that folder are read; unticked,
    what was read of them is given up. Only that folder is gone through
    again.
  - On the command line: `anything-cli roots add <folder> --names-only`,
    and `--contents` to have a folder read after all. `anything-cli
    status` says which folders are indexed by name only. A folder that is
    named again without either stays as it is.
  - **Index the text inside files** (Settings → Indexing) is what it was:
    switched off, no folder is read.
  - On a removable drive the setting goes along with the folder when the
    drive has another letter.

## 0.8.2

- **The index was written to disk again and again, for as long as the
  program ran**, where the index is inside a folder that is indexed: the
  program on a removable drive with its `anything-data` folder next to it
  and the drive indexed, on Windows and macOS. `files.tmp` in the data
  folder was seen to come and go a few times a second. Saving the index
  is a change on the drive; Anything was told of it like of any other,
  rightly left it out of the index, and saved the index all the same —
  which was a change on the drive. Now what happens in a folder that is
  not indexed is not looked at, and the index is saved when something in
  it changed.
  - The same held, once each time, for any file in an indexed folder that
    was touched and stayed as it was: the whole index was written for it.
    It is not any more.
  - While the contents of files are being read, the index is still saved
    every half minute, and once more when the reading is done.

## 0.8.1

Two things about [cloud folders](README.md#cloud-folders) on Windows.

- **The folder of OneDrive was left out when the folder above it was
  indexed** — which is how it is indexed as a rule: it is in the home
  folder. Nothing in it was found, by name or otherwise. Windows marks
  the folder of a cloud provider the way it marks links, and Anything,
  which does not follow links, took it for one. (Indexing the OneDrive
  folder by itself worked, which is what the tests did.) Now only what
  really stands for a folder elsewhere — a symbolic link, a junction — is
  not followed. Rescan (`F5`) or restart, and the files are there: found
  by name at once, and read as the setting for files kept online says.
- **The drive that Google Drive for desktop streams to (`G:`) was read
  like a disk**, which had Google Drive download every file on it; no
  file there counted as kept online. Google Drive marks nothing: a file
  on that drive looks like a file on a disk until somebody opens it. The
  drive itself is recognised now — by its label, and by where Google
  Drive's settings say it is mounted, a letter or a folder — and every
  file on it counts as kept online: found by name, and read only with
  **Read the contents of files that cloud storage keeps online**, one at
  a time, through a copy that is deleted afterwards.
  - The drive is listed after everything on the computer, like a cloud
    drive that is mounted on Linux, and **Settings → Folders** and
    `anything-cli cloud` offer it whatever its folders are called (it was
    looked for by a folder named *My Drive*, which is *Meine Ablage* in
    German).
  - What was read of its files by an earlier version stays searchable.
    What Google Drive keeps on the computer of a file that was read is
    its own business; it looks after the size of its cache itself.
  - A folder that Google Drive mirrors is a folder like any other, as
    before.

## 0.8.0

- **Searching in a folder.** `folder:` with a path after it lets through
  only what is in that folder — its files, its folders, and what those
  hold: `folder:/mnt/video ext:avi` lists the AVI files there and nowhere
  else, in the search box and as a filter of one's own. It found nothing
  before: `folder:` meant "folders only" whatever came after it, and no
  folder has an extension.
  - The path is taken folder name by folder name (`/mnt/video2` is another
    folder), `~` is the home folder, a path with spaces goes in quotes
    (`folder:"/mnt/my films"`), and `*` and `?` stand for characters of
    one folder name. A path that does not begin at the top is the end of
    one: `folder:projects/atlas`, or `folder:video/` for every folder
    named `video`.
  - **Several folders, and folders left out.** `folder:~/Music;~/Videos`
    is what is in either, and a folder after `!` is left out:
    `folder:~/Videos;!~/Videos/tmp`.
  - A folder that is not in the index — a mistyped path, a drive that
    was never added — is said to be missing, as it would otherwise look
    like a folder with nothing of the kind in it.
  - Without a path, `folder:video` still lists the folders of that name.
    Asked for an extension, a size or a kind of file as well, it can find
    nothing; that is said now, with how the files in a folder are asked
    for — in the status bar, under **No results**, where a filter is
    edited, and on the command line.
- **Several kinds of file.** `type:audio;video` is everything that is
  either, as `ext:mp4;mkv` is for extensions. (It was understood before,
  and written down nowhere.)
- **All but these.** A value after `!` is left out: `type:audio ext:!wav`
  is the audio files that are not WAV, `type:!folder` everything but
  folders, `ext:!tmp;!bak` neither of the two. So it is in the other
  filters: `name:!draft`, `path:!node_modules`, `size:!empty`,
  `modified:!today`.
- **`AND` and `NOT`**, next to `OR`: `budget AND NOT draft`, `type:audio
  NOT ext:wav`. In capital letters only; in small letters, and in quotes,
  they are words to search for like any other.
- A filter written apart from its value — `type: video`,
  `folder: /mnt/video` — still looks for the word after the space, as it
  has to (`Name: Ann`, pasted from a letter, is no filter); but it is
  said now that nothing comes after the filter, and how the two are
  written together.
- `folder:src;lib` and `file:main;lib` take several names.
- `-folder:src`, and `folder:src` as an alternative (`budget |
  folder:src`), mean what they say. The first let files through whose name
  had `src` in it, and the second asked for the name whichever alternative
  was met.
- Under **No results**, the window says what the search cannot mean (an
  unknown `type:`, a size or date that cannot be read), and not only in
  the status bar.

## 0.7.0

- **Filters.** A list next to the search box narrows whatever is searched
  for down to a kind of file with one click: **Documents**, **Images**,
  **Audio**, **Video**, **Archives**, **Folders** — or **Everything**
  again. With nothing typed, a filter lists all it lets through, the
  newest first.
  - **Your own.** **Edit filters…** at the end of the list, or **Settings
    → Filters**: add a filter, change one of those that came with the
    program, put them in another order, remove one. A filter is a name
    and what it lets through, written like a search and free to be
    anything a search may be: `ext:mp4;mkv` for a video filter with less
    in it, `ext:sfv;par;par2` for parity files, `type:image size:>1mb`.
    What a filter cannot mean is said while it is typed.
  - While a filter is on, the list is lit like the other buttons that
    are on; a search that finds nothing under it says so and offers
    **Search everything**; and a search handed over from outside
    (`anything some words`) is one of everything.
  - Recent and saved searches remember the filter they were made under.
  - On the command line: `anything-cli search --filter video holiday`
    (`-f`), `anything-cli search --filter images` for all of them,
    `anything-cli filters` to list them, and `filters add NAME SEARCH`,
    `filters remove NAME`, `filters reset`.
  - The filters are kept in `filters.json` next to the settings, once
    they are not the standard ones any more.
- **On a removable drive.** Anything can be carried about on a memory
  stick or an external disk together with its index, and finds the drive
  as it was indexed on whatever computer it is plugged into.
  - **The index next to the program.** A folder named `anything-data` next
    to the program — next to `anything.exe` from the `.zip`, next to the
    AppImage, next to `Anything.app` — holds settings and index from then
    on, without `--data-dir` having to be given at every start. Make the
    folder, or start the program once with `--portable`, which makes it.
    `anything-cli` next to it uses the same folder.
  - **Another drive letter, another computer.** Anything notes where its
    settings are kept (`place.json` next to them). Found somewhere else —
    `F:` instead of `E:`, `/run/media/ben/STICK` instead of
    `/media/ann/STICK`, a home folder under another name — the indexed
    folders that came along are taken for the folders they were: their
    index is kept as it is, nothing is read again, what was opened before
    still comes first, and the folders left out inside them still are.
    Folders that did not come along stay as they were written; where a
    folder is there under both paths, the one with the indexed files in
    it is the one that is meant.
  - **Looking for changes only when asked.** **Settings → Indexing →
    Check all folders for changes at every start, and from time to time**
    can be switched off. The index is then taken as it is — nothing is
    gone through at the start or by the clock — until `F5`, **Rescan
    now** or `anything-cli index` asks, and the status bar says when that
    was last done. A folder that was just added, or whose first indexing
    was cut short, is still gone through by itself, and changes that
    happen while Anything runs are still followed. `anything-cli rescans
    off` and `rescans on` are the setting on the command line, and
    `anything-cli status` shows when the folders were last checked.
- A drive that is unplugged while Anything is going through it keeps its
  index. The folders that could no longer be listed were taken for
  deleted before, and their files had to be read again when the drive
  was back.
- Switching **Update the index as files change** on while Anything is
  running now takes effect at once, not at the next start.

## 0.6.0

- **Cloud folders.** Files that OneDrive, Google Drive, iCloud Drive,
  Dropbox and their kind keep *online* — a placeholder on the computer,
  the contents in the cloud — can now be searched by what is in them,
  without keeping them on the disk.
  - They are found by name as before, and indexing a cloud folder still
    downloads nothing.
  - **Settings → Indexing → Read the contents of files that cloud storage
    keeps online** makes Anything fetch such files one at a time, read
    them, and hand each straight back to the cloud, so that it takes up no
    room afterwards. What was read stays in the index: the file is found
    by its contents from then on, and is fetched again only when it
    changes. Off unless switched on, since every file is downloaded once.
  - It happens in the background, after everything else, the newest files
    first; the status bar shows which file and how many are left. Files
    larger than 64 MB stay online (the size can be changed), nothing is
    fetched onto a disk with less than 1 GB to spare, and a connection
    that is gone is waited for. A file marked to be kept on the device, or
    open in another program, is read and left where it is. Should a
    provider not take a file back, nothing more is fetched from that
    folder, and the settings say so.
  - Scanned documents and pictures that are kept online are read by text
    recognition in the same visit.
  - What was read of a file stays when its space is freed afterwards
    (*Free up space*, *Remove Download*). Before, such a file lost its
    contents in the index.
  - **Settings → Folders** and the welcome screen offer the cloud folders
    found on the computer. On a Mac they are inside the hidden Library
    (`~/Library/CloudStorage`, and iCloud Drive in `~/Library/Mobile
    Documents`), where indexing the home folder does not reach them.
  - On Linux, where a cloud drive is a mount (`rclone mount`, onedriver,
    google-drive-ocamlfuse, gcsfuse, s3fs and others), the files of such a
    mount count as kept online: found by name, and read only with the
    setting on. **This is a change**: before, indexing such a mount read
    every file on it, which downloaded all of it.
  - Such a mount is listed after everything else. It answers one folder
    at a time, over the network, and a scan that went into it as it came
    by kept the folders of the disk waiting behind it — for minutes, or
    for hours on a large drive. Now what is on the computer is listed and
    read first, and the status bar says *Listing cloud folders* when only
    the mount is left.
  - On the command line: `anything-cli cloud` shows what is kept online
    and which cloud folders the computer has, `cloud on [--max-size MB]`
    and `cloud off` change the setting; `status` has a line for it, and
    `search --json` says `"online"` for every result.
  - In `config.json` the settings are `"cloud_read"` and
    `"cloud_max_file_size_mb"`.
  - Not read: Google Docs, Sheets and Slides (`.gdoc`, `.gsheet`,
    `.gslides`), which are links to documents on Google's servers and not
    files.
  - Anything talks to no cloud service and needs no account: it reads
    through the sync program that is installed, as opening a file does.
- The preview no longer tries to draw the pages of a file that is kept
  online, which would have fetched it; it shows the text that was read.
- **Settings → Index** said *0 B on disk* for as long as the first scan
  of a new index took. The size is now brought up to date whenever what
  was read is saved.

## 0.5.1

- **Reading contents no longer stops for good when Windows refuses a file
  of the index.** Windows does not let a file be replaced while another
  program has it open, and virus scanners open the files of the index
  right after they are written. One refusal ("Access is denied") ended
  the writing of the index until the next start, while the window went on
  showing "Reading contents" at the same file, and the files read just
  before were counted as searchable without being so. Now a refused file
  is tried again for two seconds; if writing fails all the same, it is
  begun again after a pause, the files read in vain are read once more,
  and meanwhile the status bar says **Cannot write the index** (with the
  reason when the pointer is on it), as does `anything-cli status`.

## 0.5.0

- **Excluded folders.** A folder can be left out of the index, with
  everything in it: nothing in it is indexed, and so nothing in it is
  found. **Settings → Folders → Excluded folders** has the list — choose a
  folder in a dialog, or type its path — and a right click on a result
  that should not be one offers **Exclude this folder…**, or for a file
  **Exclude the folder it is in…**. What the index holds of the folder
  goes at once; taken off the list, the folder is indexed again. The files
  themselves are not touched.
  - On the command line: `anything-cli exclude add <folder>…` and
    `exclude remove <folder>…`; `anything-cli exclude` lists them, `status`
    shows them, and `index <folder> --exclude <folder>` leaves one out from
    the start.
  - An entry is one folder, as its path is written: nothing in it is a
    wildcard. The patterns under **Settings → Indexing**, which skip a
    name wherever it turns up, are as they were.
  - A folder that was chosen for indexing, or one that holds such a
    folder, cannot be excluded; it is removed from the indexed folders
    instead.
  - In `config.json` the list is `"excluded_folders"`.
- **The AppImage starts on a system without `libxkbcommon-x11`.** Under X11
  the window needs the X11 half of the keyboard library, which not every
  system has; where it was missing, the AppImage ended at once
  with "Library libxkbcommon-x11.so could not be loaded". That is also why
  the catalogue of AppImages, [appimage.github.io](https://appimage.github.io/),
  could not list Anything. The AppImage now brings that library, and the
  few others that the window asks for by name under X11, and uses its own
  only where the system has none.
- **The AppImage is called `anything-…-x86_64.AppImage`**, without `linux`
  in its name, as the catalogue asks. Nothing changes for a copy that is
  in use: it keeps the name its file has, and finds the new version as
  before.
- The AppImage describes itself to software catalogues (AppStream), and
  the `.deb` package recommends the libraries for the pointer and for
  input devices under X11 as well.
- In the settings, a folder that could not be added no longer keeps
  **Save** from saving after the path was corrected or taken out again.

## 0.4.3

- **Whole words in names, after any dash or quotation mark.** Searching
  names for whole words found `report` in `annual-report.txt` but not in
  `annual—report.txt` or `“report”.txt`: every character outside plain
  ASCII counted as part of a word, punctuation included. Now a name is cut
  into words as its contents are — at dashes, quotation marks and other
  punctuation from any script, while letters such as `é` still belong to
  the word — and such a name is ranked as one in which the search begins
  a word. Searching is as fast as before.
- **Dates before 1677 in `modified:`.** `modified:1601` (`<1650`, `..1660`
  and the like) found every file. The index keeps times from 1677 on, and
  the end of such a range went round to the far future; now only the files
  whose own date is before 1677 are found.

## 0.4.2

- **Under Wayland the window comes back.** With **Keep running when the
  window is closed** switched on, the window was asked for again — from
  the tray icon, with the shortcut of the desktop, or by starting Anything
  once more — and came up empty and stopped answering, sooner or later
  and on KDE the first time; then "Anything cannot create its window.
  Found no glutin configs…", and the program ended. Under Wayland a
  window that is closed is gone and the next one is new, and the part of
  the program that listens for files being dragged out of the window was
  given up and made again with each of them, which a compositor that has
  something to say about the clipboard does not put up with. It now
  stays for as long as the program runs.
  - Windows, macOS and X11 were not affected: there the window is hidden
    and shown again.
- When the window cannot be made, the message says what went wrong first,
  and not only what OpenGL had to say after it.

## 0.4.1

- **An AppImage for Linux.** `anything-…-linux-x86_64.AppImage` is the
  whole program in one file that runs on any distribution of the last few
  years (the README says which): allow it to run (`chmod +x`), start it,
  and delete it to be rid of it. Nothing is installed.
  - `anything-cli` is in the same file: a link to the file by that name
    runs it.
  - **Start Anything when I sign in** starts the file where it is.
  - A new version is installed with a click, as for the other downloads:
    the file is replaced where it is — from the next version on, as this
    is the first one there is an AppImage of.
  - The programs that Anything opens your files in are not told that they
    belong to an AppImage, and do not keep it mounted after Anything has
    ended.
- Nothing else changed in the programs.

## 0.4.0

- **What you open comes first.** Among results that match equally well, the
  files you opened from Anything before are listed first — the more often
  and the more recently, the more so. A match in a name still comes before
  a match in the text, sorting by a column is as it was, and so is
  `anything-cli`. The record is a file next to the settings; **Settings →
  General → Show files I open often first** switches it off, and **Forget**
  empties it.
- **Several results at once.** Results are selected as in a file manager:
  `Ctrl` or `Shift` with a click, `Shift` with the arrow keys, `Ctrl+A`.
  `Enter` opens them all (after asking, for more than ten), and the menu
  of a result is about the whole selection.
- **Copy the files themselves.** `Ctrl+C`, or **Copy** in the menu, puts
  the selected files on the clipboard, to paste them into a folder, a
  letter or a chat. `Ctrl+Shift+C` copies their paths, as before.
- **Drag results out of the window.** Drop a result, or the selection it
  is part of, on a folder, a letter, a chat or an editor. The files are
  offered to be copied or linked to, never moved.
- **Open with.** The menu of a result offers the programs that open that
  kind of file (on Windows, the system's dialog for choosing one).
- **Move to trash.** In the menu of a result, always after asking; the
  files can be put back from the trash.
- **Recent searches.** `↑` in the search box, `Alt+↓`, or the clock next
  to the box lists what you searched for before; `Enter` searches for it
  again, in the manner it was searched for. **Settings → General →
  Remember recent searches** switches it off.
- **Saved searches.** The star next to the search box, or `Ctrl+D`, keeps
  a search at the top of that list until you take the star off again.
- In an empty search box, `↑` used to select the last result; it now opens
  the list of searches when there is one to show.

## 0.3.1

- **New versions install themselves.** Releases are signed from this one
  on, and a copy of this version or a later one installs the next with one
  click on **Install and restart** — as far as the way it was installed
  allows, as before: the setup program on Windows, `install.sh` in your own
  folders on Linux, the application on a Mac. Version 0.3.0 and older ones
  tell you that there is a new version and leave installing it to you:
  install this one by hand, once.
- Nothing else changed in the programs.

## 0.3.0

- **Anything for the Mac.** Anything runs on macOS 11 and later, on Macs
  with Apple's processors and with Intel's: the window, the command line
  tool, and everything the other systems have.
  - It is an ordinary application, `Anything.app`, installed by dragging it
    from the disk image to Applications. `anything-cli` is inside it.
  - It stays at hand with an icon in the menu bar; `Option+Shift+Space`
    shows and hides the window from anywhere, and so does a click on its
    icon in the Dock. It can start when you sign in.
  - Scans and pictures are read by the text recognition that is part of
    macOS — nothing to install — in the languages of the system.
  - What the Finder hides is left out unless hidden files are asked for,
    files that iCloud keeps only online are listed without being
    downloaded, and names with accents are found however they are typed.
  - A new version is installed with one click, as on the other systems.
  - The application is not yet signed with a certificate from Apple, so
    macOS has to be told once that it may be opened; the README says how.
- **A new icon.** A magnifier with a bolt in its lens, and lines of text on
  their way into it: for a search that is fast and looks inside files. It
  is a drawing now (`assets/logo.svg`), from which the icons of all three
  systems are made.
- **Folders on removable drives on Linux.** A folder under `/run/media`,
  where many desktops put USB sticks and external drives, could not be
  indexed: everything under `/run` was left out. Only the folders of the
  system itself are left out now.

## 0.2.1

- **Excluded words on the command line.** A search given to `anything-cli`
  as one quoted argument found nothing when it had an excluded word in it:
  `anything-cli search -- "report -draft"` was taken as the phrase
  "report draft" instead of "report" without "draft". An argument with an
  excluded word (`-draft` or `!draft`) is now searched for as it is typed
  in the window; arguments of plain words are a phrase as before. Searches
  typed in the window, and words given as separate arguments, were not
  affected.
- **`OR` and wildcards on the command line.** The same happened to a quoted
  argument with `OR` or a wildcard in it: `anything-cli search "budget OR
  invoice"` and `anything-cli search "b?dget 2026"` were taken as phrases
  and found nothing. Both are now searched for as they are typed in the
  window. (A question mark at the very end of an argument is still
  punctuation, so a quoted question stays a phrase.)
- **Alternatives of different kinds.** `report | ext:jpg` and
  `invoice | *.xlsx` found only the files with the word and left out the
  ones that met the other alternative. With a further word, as in
  `kitchen invoice | *.xlsx`, the spreadsheets with "kitchen" in their text
  were missing as well. An alternative can now be a word, a wildcard or any
  filter, in the window and on the command line.
- **Wildcards with other words.** `kitchen *.xlsx` found nothing, although
  `kitchen ext:xlsx` found the spreadsheets that mention a kitchen. A
  wildcard on file names now works together with words that are in the
  text.
- **Wildcards match words of file names.** A wildcard had to match a whole
  file name, extension included, so `b?dget` did not find
  `Budget 2026.xlsx` and `IMG_44??` did not find `IMG_4417.jpg`. A wildcard
  now matches a whole word of a name, the name without its extension, or the
  whole name — the way it already matched words in the text — and the
  matching word is marked in the list. It still does not match a part of a
  word: for that, type the part itself.

## 0.2.0

- **Always at hand.** Anything can stay in the background with an icon in
  the notification area, and a shortcut — `Alt+Shift+Space` unless you
  choose another — shows and hides the window from anywhere. It can start
  when you sign in, and a second start brings up the window that is already
  there.
- **Scanned documents and pictures.** Scanned PDFs, faxes, photographed
  letters and screenshots are read by text recognition in the background:
  with what Windows has built in, and with Tesseract on Linux.
- **The page itself.** A PDF, a scan or a picture is shown as it looks, with
  every match marked where it is written, and `Enter` opens the document at
  that page.
- **Misspelt words.** When nothing is found, similar words are tried:
  `recieve` finds `receive`, and the window says so.
- **Whole drives in seconds on Windows.** As an option, the list of an NTFS
  drive is taken from the drive's own file table instead of from every
  folder in turn.
- **New versions.** Anything asks once a day which version is the newest and
  says when there is one. Where it was installed by its setup program
  (Windows) or its `install.sh` (Linux) and the release is signed, one click
  installs the new version and starts it. It can be switched off under
  Settings → General.
- **Signed releases.** The release workflow signs the Windows programs and
  the installer when a certificate is configured, and signs the description
  of each release that the installed programs read.

## 0.1.0

The first version: file names and the text inside files in one search box;
PDF, Word, Excel, PowerPoint, OpenDocument, RTF, e-books, web pages and
plain text; phrases, wildcards, regular expressions and filters; an index
that follows changes on disk; a window and a command line tool, for Linux
and Windows.
