# What changed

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
