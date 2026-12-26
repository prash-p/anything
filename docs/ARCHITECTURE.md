# How Anything is built

This document describes the design for people who want to change the code.
Each module also starts with a comment that explains it in more detail.

## Overview

```
crates/anything-core   the engine (a library, no user interface)
crates/anything-cli    anything-cli, a command line front end
crates/anything-gui    anything, the desktop window (egui / eframe)
```

Both programs are thin layers over `anything_core::engine::Engine`.

```
 walker threads ──listings──▶ ┌─────────────┐ ──jobs──▶ extraction threads
 file watcher ────events────▶ │ coordinator │ ◀─texts── (worker processes)
 window / CLI ───commands───▶ └─────────────┘
                                │        │
                         file table   content index
                                │        │
                             searches (any thread)
```

## Two indexes

### The file table (`table.rs`, `matcher.rs`)

Every file and folder under the indexed folders is a row in an in-memory
table laid out as a struct of arrays. Two byte arenas hold all names end to
end: one exactly as on disk, one *folded* (lower case, accents removed).

A name search is a SIMD substring scan (`memchr::memmem`) over the folded
arena, in parallel over fixed-size chunks; hits are mapped back to rows
through the offset arrays. There is no per-file allocation and no pointer
chasing, which is why substring, wildcard and regular-expression searches
over all names take milliseconds. Filters (extension, type, size, date) are
cheap per-row checks.

Rows have a stable, increasing id. Deleting sets a tombstone; compaction
keeps the order, so id lookups stay a binary search. The table is saved to
`files.bin` with a checksum and loaded in one read at start-up.

### The content index (`content.rs`, `tokenizer.rs`)

Document text is indexed with [tantivy]. A document has the fields `id`
(the table row id), `name`, `path` and `body`; the body is tokenised with
positions (for phrases) and stored LZ4-compressed (for snippets, previews
and for verifying case-sensitive and regular-expression searches).

The tokenizer splits on anything that is not a letter or digit, folds case
and accents, indexes CJK characters one by one (so CJK queries become phrase
queries), and truncates very long tokens. Because people search while they
type, words match by prefix unless whole-word matching is requested.

[tantivy]: https://github.com/quickwit-oss/tantivy

### Searching both (`query.rs`, `search.rs`, `textmatch.rs`)

`query.rs` parses the search box text. Parsing never fails: whatever is not
recognised as syntax is searched for literally, and problems worth
mentioning are returned as warnings.

`search.rs` runs the name side against the table and the content side
against tantivy, applies the query's filters to both, and merges the
results: name matches rank above content-only matches; within each group
results are ordered by match quality and then by modification time.

How well a name matches is a scale of a few steps (`match_quality`): 100
for a name that is the word, 95 for one without its extension, 80 for one
that begins with it, 60 for one with a word that begins with it, 40 for
one that has it anywhere. A search of several words is judged by its best
word in the name, and where all of them are in the name one after the
other, as typed (`Bits and Bobs`, `bits_and_bobs`, `BitsAndBobs` for `bits and
bobs`), by all of them together as one word, with a step more for being
together. A name match whose text matches as well gains at most 10 points
for it (`content_bonus`): enough to decide between names that match about
equally well, not to put one that matches worse above one that matches
better. Text scores grow with the size of the index, as words become rare
among more documents, and none of that is seen in tests with a dozen
files. When the text used to count up to 100, every file whose name held
one of the words, in a folder whose name held the others, was listed
above the folder named exactly what was searched, which has no text of
its own.

Alternatives (`a | b`) may be of different kinds: a word, which the content
index can look for, next to a filter or a file-name pattern, which only the
entry itself answers (`invoice | *.xlsx`). The name side evaluates such a
group as it is. The content side enforces a group through its words, so a
document that meets the group by its extension and the rest of the query by
its text would be missed; for each such group the query is therefore asked
a second time with the group reduced to its other alternatives, which are
checked against the entries of what the index finds (`content_variants`).
The number of groups split this way is capped.

A wildcard pattern matches a whole word (in a name or in the text), a whole
file name, or a file name without its extension — never a part of a word.

One word of a query is nearly always one atom of one group. That is what
lets any word be excluded (`-word`, `NOT word`) or be an alternative
(`a | word`), and it is kept so on purpose:

- `ext:mp3;!wav` and `type:!audio` are worked out as sets while parsing,
  and come to one atom (which may be a negated one).
- `in:/mnt/video;~/Music;!/mnt/video/tmp` is one atom, `In`, with the
  folders to be in and the folders to be in none of. The matcher turns each
  list into one regular expression over folder paths and evaluates it once
  for every directory of the table, as it does for terms that may match a
  parent folder; per entry the test is a lookup by the entry's directory.
  The paths are compared name by name (`/mnt/video` is not `/mnt/video2`),
  from the top if they begin there and as the end of a path otherwise.
- `in:video`, a folder said by its name and not by its path, is one atom
  too: the name as a term of `Scope::Folder`, which is asked of the
  folders an entry is in and never of the entry. The matcher compiles the
  term as it compiles one for a name (so a part of a name, a wildcard,
  whole words and exact case all mean what they mean there), asks it of
  every directory of the table once, hands the answer down from each
  folder to the folders in it, and comes to the same per-directory lookup
  as `In`. Being a text term, it is corrected like one when the search
  finds nothing (`in:vidoes`). The folders that were chosen to be indexed
  have no entry and no name in the table; of their paths every folder
  name is asked.
- `folder:src` is one atom as well: the name, with `is_dir` saying that
  only a folder may match it. (It used to be two groups, "a folder" and
  "this name", which could neither be excluded as a whole nor be an
  alternative.)

`folder:` says what an entry is and `in:` where it is, and neither does
the other's work. Until 0.10 `folder:` with a path after it meant what
`in:` means: one word for two questions, told apart by whether there was
a separator in the value. A path after `folder:` is now what a path is in
any name term, looked for in the entry's own path. Searches that were kept
in the old form (`filters.json` and `searches.json` of format 1) are
rewritten as they are read (`query::folder_paths_to_in`); the format
number is what says which of the two a kept `folder:/mnt/video` means.

Only a list of names with some left out (`folder:a;!b`), or a list of
names that is excluded, comes to several groups. As such it cannot be an
alternative: an alternative is in one group, so the others of that group
would have to be repeated in each, and the search counts on a word being
there once — one term has to be found in the text, two may be found in
name and folder between them. The parser says so instead.

A query whose parts make sense while the whole cannot (`folder:video
ext:avi`: folders that are files with an extension) gets a warning that
says what was most likely meant, `in:video` (`Query::contradiction`); it
is looked for again once a filter has been joined to what was typed. So
does a path after `folder:` next to something else to look for
(`folder:/mnt/video holiday`), which is the old way of asking for what is
in a folder.

### Filters (`filters.rs`)

A filter is a name and a piece of the search language (`ext:mp4;mkv`,
`type:image size:>1mb`). A request carries the filter's text beside what
was typed (`SearchRequest::filter`); `search.rs` parses the two apart and
joins the groups, so that a result has to match both. They are parsed
apart for two reasons: a filter is written in the search language also
while the search box holds one regular expression, and only what was
typed is looked at for misspelt words — a filter's words are somebody's
considered words, and a correction is told in terms of what was typed.

The list is the user's and not about the index, so it is not in
`config.json`, which only the owner of the index may write: it is
`filters.json` next to the settings, read by the window and by the
command line alike. The standard list is kept by there being no file, so
that it can change with a later version for everybody who never changed
it.

### What was opened (`usage.rs`)

The window tells the engine which results the user opened, showed in their
folder or copied (`Engine::record_use`), and a search that asks for it
(`SearchOptions::favor_used`; the window does, the command line does not)
lists those entries higher when it sorts by relevance.

Each use adds one to a weight that halves every thirty days, so that a
file opened daily last year gives way to one opened twice this week. The
weight becomes a bonus of `20 · log2(1 + weight)`, at most 60 — about the
difference between a name that *is* the word and one that merely contains
it, so use decides between results that match about equally well and does
not overrule the match. A result found only in the text stays below every
result found by name, as before.

The record is a small JSON file next to the settings (`opened.json`), not
part of the index: it is the user's, and it outlives an index that is
deleted and rebuilt. It names files by their path. For searching, the
weights are needed by row of the file table; they are worked out once for
each state of the table and hour of the clock and kept (`Usage::rows`).
An entry also carries the row id it had, as a hint that is believed only
if the path at that row is still the entry's; when the hints are stale —
the index was rebuilt — one pass over the table finds the rows again
(`Usage::repair`). Entries too light to matter are dropped, and the
lightest ones when there are more than 2,000.

`textmatch.rs` answers "where in this text": it produces the snippets in the
result list and the highlight ranges in the preview.

### Misspelt words (`fuzzy.rs`)

Typo tolerance is built so that it costs nothing when a search succeeds.
Only a search without results is examined: each plain word of the query is
looked up on its own, and a word that matches nothing is replaced by the
nearest words that exist. "Nearest" is the Damerau–Levenshtein distance,
computed by a small automaton (`levenshtein_automata`) that is run in two
places: along the term dictionary of the content index, which visits only
the terms that can still match, and over the words of all file names in the
table, in parallel. Candidates at the smallest distance are ranked by how
often they occur, and rare ones next to a common one are dropped, because
they are mostly misspellings themselves. The query is rewritten with the
replacements as alternatives and run again; the result says what was
replaced, and highlighting follows the corrected words automatically.

If that finds nothing, a second attempt also replaces words that do exist
but are rare next to a far more common near word — a misspelling that
somebody else made in a document.

Before a word is taken for misspelt, it is asked whether it is a word at
all, or part of one. The content index finds a word by the beginning of a
term, so `accountbalance` finds nothing where the text says
`fetchAccountBalance`, which the tokenizer keeps as one term. A word of
the failed search that is the beginning of no term is therefore looked
for *inside* terms: a substring automaton (Knuth–Morris–Pratt, a state for
each byte of the word that was matched so far) is run along the term
dictionary, as the Levenshtein automaton is. Unlike that one it can leave
no part of the dictionary out, so the segments of the index are gone
through side by side, the walk ends as soon as the search is no longer
wanted, and its answer is kept for the second attempt. If terms hold the
word, the
word becomes the wildcard `*word*` in the rewritten query — every term
that holds it, not just the ones named in the note — and the correction
is marked `inside`, so that the interfaces say "no word begins with …"
and not "nothing found for …". Only where no term holds it is a near
spelling looked for.

This is done at search time, and only for a search that failed, on
purpose. Cutting such terms apart when they are indexed (at capital
letters, at digits) would find them at once, but it changes what is in
the index: every installed copy would have to read every file again —
and fetch every file that a cloud folder keeps online — for a case that
a second look at the dictionary answers in a few milliseconds.

The same test gives "did you mean": after a search with few results, the
interface asks `Engine::suggest` on the search thread, once the results are
already on screen. A suggestion is only made if the other spelling, searched
for with the rest of the query unchanged, finds more. `query::plain_terms`
reports where the plain terms are in the query string, so the suggestion is
the user's own text with just those words replaced.

## Keeping the index current (`engine.rs`, `walk.rs`, `watch.rs`)

One coordinator thread owns all index changes and is driven by channels.

1. **Scan.** Walker threads list directories in parallel. The coordinator
   compares each listing with the table: new rows are added, vanished ones
   removed, and files whose size or modification time changed are marked
   *pending*.
2. **Extract.** Pending files are handed to a pool of extraction threads
   through a bounded queue. Each result is added to the content index; rows
   are marked *indexed* only after the commit that contains their text.
3. **Watch.** File system notifications (inotify, ReadDirectoryChangesW,
   FSEvents via the `notify` crate) are debounced and turned into small
   re-listings of the affected directories. On Linux, watches are placed
   per directory as the scanner visits them; when the kernel's limit is
   reached, the remainder is covered by periodic re-scans. A notification
   from a folder that is not indexed is dropped when it arrives, and a
   re-listing that finds the folder as the table has it changes nothing:
   the table is saved when it changed. Both matter where the index is
   inside an indexed folder (the program on a removable drive): the one
   watch of Windows and macOS reports the program's own writes there, and
   every save of the table would be the reason for the next. The
   program's own folders are left out by the path the program has for
   them and by the path at which an indexed folder holds them
   (`DataPaths::own_folders`): behind a link, as Scoop installs the
   program, the two differ, and a link is not gone into.

Whether the contents of a file are read is decided while listing as well,
and folder by folder: an indexed folder can be one whose files are found
by name only (`names_only` in the configuration, said when the folder is
added). A walk has one policy, so a scan of such a folder, and the
re-listing of a directory in it, are given the policy with reading
switched off, and its files get no kind to be read as; nothing later in
the pipeline has to know. When that is changed for a folder, that folder
is gone through again and no other: its files become pending, or what was
read of them is deleted.

What is left out is decided while listing (`walk.rs`, `config.rs`): the
folders of the system, what the settings exclude, and what the system marks
as hidden — a leading dot, the hidden attribute on Windows, the Finder's
hidden flag on macOS. The settings exclude in two ways. *Patterns*
(`exclude`) are compared with every name, or with every path, folded as
names are for searching. *Excluded folders* (`excluded_folders`) are single
folders by their paths, compared as the file system compares names (by
case on Linux, without on Windows and macOS) and with nothing in them
taken for a wildcard. Like the folders of the system they are not gone
into from above — the listing meets the folder in the folder that holds it
and passes it by — so a folder that was chosen for indexing is indexed
wherever it lies, and the settings refuse to exclude one, or a folder that
holds one. A change to either list is a change of the rules: the indexed
folders are listed again, and what the listing no longer shows leaves the
index with everything below it. A file that cloud storage keeps online is
listed like any other, with a mark that says so (`Meta::online`): reading
it is the business of a lane of its own, see [Files kept
online](#files-kept-online-cloudrs-cloudfoldersrs).

A file is considered changed when its size or modification time differs, so
a re-scan of an unchanged tree does no reading at all.

What a full scan did not see is removed at its end, with two exceptions
that both are about folders that only seem to be empty. A folder that
could not be listed for another reason than not being there keeps what
the index has below it. And a scan whose own folder is not there at the
end removes nothing at all: a drive that is pulled out on the way looks
like one folder after the other having been deleted, and is treated like
a folder that is not there when its scan begins — it is listed among the
missing ones, and its index is kept for when it is back.

### When the folders are gone through (`checked.rs`)

A full scan of an indexed folder happens for one of these reasons: the
folder was added, the rules of what is indexed changed, the user asked
(`F5`, **Rescan now**, `anything-cli index`), the engine started, the
clock says so (every 12 hours where everything is watched, every 30
minutes where not), or the watcher lost events. The last three are the
engine's own idea, and `rescan_automatically` in the configuration turns
all three off: the index is then taken as it is until somebody asks.
`EngineOptions::check_now` is the asking of a program that was started to
bring the index up to date, which is what `anything-cli index` is.

Taking an index as it is supposes that it is one. A folder whose first
scan never came to its end — the program was closed in the middle — has
rows in the table and nothing that says they are all of them. So the end
of every full scan is put on record, by folder, in `checked.json` in the
index folder, and at the start a folder without a record is gone through
whatever the configuration says; so is everything when the table could
not be loaded. The record is written right after the table is saved and
never before, so that a time in it is never newer than what the table on
disk holds, and it is deleted with a table that was lost. It also lets
the status say since when all folders have been gone through
(`Status::last_checked`), which is what the status bar shows to somebody
who decides for themselves when to look again.

A scan does two things besides listing that have to be done without it.
It notices that a folder is not there, so that the settings can say so:
at the start, folders that are not scanned are looked at once for that.
And on Linux it is the scan that places the watches, folder by folder
(see above). For folders that are not scanned the watches are placed on
the folders the table knows instead, on a thread of their own
(`take_as_found`): what the index has is followed, and what was made
while nobody looked is not in the index and is not watched, until
somebody asks. The same is done when watching is switched on while the
program runs, which used to take effect at the next start only.

### An index that was carried somewhere else (`place.rs`)

Indexed folders are written down by their full paths: in `config.json`,
in the directory records of the table, in `opened.json`. A full path is
only good where it was written. A memory stick that holds the program,
its index and the folders is `E:` on one computer and `F:` on the next;
a home folder restored under another user name is the same folder under
another path.

`place.json` next to the settings notes the folder the settings are in.
When `Engine::open` finds them in another one, the two are compared from
the end: of `E:\Tools\anything-data` and `F:\Tools\anything-data`,
`Tools\anything-data` is common, and what is left says that `E:\` became
`F:\` (`Move::between`). An indexed folder under the old path whose
counterpart under the new one is a folder *that is there* becomes that
counterpart (`place::follow`), and the excluded folders and path patterns
inside it go along. A folder without a counterpart stays as written: it
was somewhere else all along. Paths are handled as text in parts, with
the separator and the case rule of the system as parameters, so the
Windows cases are tested on Linux.

Both may be there, the folder as written and its counterpart
(`place::came_along`). When one lies inside the other, nothing went
anywhere: the settings were moved into a folder further down on a drive
that is indexed as a whole, and `E:\` has not become `E:\Tools`.
Otherwise the table is asked for some names of what it has right in the
folder, and the folder is the one of the two in which more of them are
found — the old `E:\` is a disk of the computer the stick is plugged into
now, and has none. With as many in both, a copy, the one next to the
settings is meant.

For the folders that followed, the engine then moves what goes by their
paths: `FileTable::move_root` rewrites the directory records below the
root (rows, ids and the content index are untouched, so nothing is read
again), `Usage::follow` and `Checked::follow` rename their entries. The
writer of the index puts this on disk in an order that a crash cannot
turn into a loss: the table first, then the configuration, then the two
records, and the note last. A table that is ahead of its configuration
is brought in line by the next start, which derives the same moves and
finds nothing left to move in the table; a configuration ahead of its
table would have had the folders removed from the index as "no longer
configured". An engine that only reads — `anything-cli search`, a second
window — follows in memory and writes nothing, and applies the moves
again to every table it reloads.

Two limits. The comparison is between places of the *settings*: an index
kept in the home folder does not notice that a stick it indexes has
another drive letter today (that would take knowing drives apart from
their letters). And the content index stores the folder path of each
document as text, for searches that mix words from the path with words
from the contents; that text is not rewritten, so the words of the part
of a path that changed (`ann`, `ben`) are matched as they were when the
file was read, until it is read again. Names and paths as such are
matched from the table and are right at once.

### Where things are kept (`config.rs`)

`DataPaths` says where the settings and the index are. On the command
line `--data-dir` names one folder for both; otherwise
`DataPaths::for_program` decides: the environment variables first, then
the folder `anything-data` next to the program if there is one, then the
places of the system. "Next to the program" is next to the application
bundle on a Mac and next to the AppImage for a program that came out of
one (`program_file`; the window has its own account of the image it runs
from, `appimage.rs`). `--portable` makes the folder and is otherwise the
same as finding it.

### Listing a drive from its file table (`ntfs/`)

On Windows, step 1 can take the listings of a whole NTFS drive from the
master file table instead of opening every folder (the setting
`ntfs_fast_scan`, off by default). What comes out is the same stream of
listings the walk produces, a folder before the folders in it, so nothing
after step 1 knows the difference.

**Reading the table (`ntfs/mod.rs`).** This part is plain parsing over
anything that can be read and sought, on any system, which is what makes it
testable: the boot sector says how the volume is laid out; the first record
of the table says where the table itself lies, if need be through further
records (a table that has grown in very many steps lists its pieces in an
attribute list); then the table is read in large pieces. Each record gives
a file or folder its dates, attributes and size, and one name for every
folder it is in. A few things need care:

- Every record carries a check on each of its sectors. A record that was
  being written while it was read fails that check and is read again; one
  that stays damaged means nobody can say what is missing, so there is no
  snapshot at all and the folders are gone through instead.
- A file with too many attributes for one record continues in others, which
  are folded into it. Names kept only for old programs (`PROGRA~1`) are
  dropped. A file with several hard links is listed under each name.
- A name refers to its folder by record number and by how often that record
  has been reused. Both must match, or a name read before a folder was
  deleted could end up in whatever got the record next.
- Links, junctions and placeholders for files kept elsewhere are not judged
  from the table: for those, and only those, the file system is asked, with
  the same code the walk uses. Files that Windows keeps compressed look like
  links in the table and are recognised as the ordinary files they are.
- Nothing read from the disk is trusted: lengths and offsets are checked
  against the record, the record against the table, the table against the
  volume. The tests feed it records with every byte of the header changed.

**A snapshot of a volume that keeps changing (`ntfs/scans.rs`,
`engine.rs`).** The table is read in seconds, but the listings made from it
are applied over a longer time, and all of them show the volume as it was
at the start. Three things keep the index right all the same. Windows is
asked to write out what it still holds in memory before the table is read.
The folders are watched before the table is read (on Windows one watch
covers a whole tree), so every later change is reported. And every folder
in which something changed while a table was in use is listed once more
from the file system when the scan is over — otherwise a listing from the
table could arrive after the news of a deletion and bring the file back.
One reading of a volume serves all the folders on it that are scanned in a
row.

**Who may read it (`ntfs/windows.rs`).** Only an administrator can open a
volume. If Anything is run by one, it reads the table itself. If not, and
the scan was asked for by the person at the computer (a folder was added,
*Rescan now*), it starts its own executable once more as a helper with the
rights of an administrator, for which Windows asks. Scans that the engine
starts itself never ask, and neither does `anything-cli`; they go through
the folders. A refusal is remembered for the folders scanned in the same
row, so the question comes once.

The helper is the only code of the project that ever runs with more rights
than its user, and it is kept correspondingly small:

- It accepts a drive letter and the name of a pipe (thirty-two hexadecimal
  digits), and exits on anything else. It reads no settings, writes no
  files and no logs.
- It opens the volume for reading, and a second time only to have Windows
  flush it. It never writes to a volume.
- It sends names, sizes, dates and attributes in a format that can hold
  nothing else. The raw table, which contains the contents of small files,
  never leaves the helper.
- It connects to the pipe with a security level that does not let the
  other end act in its name.

The program that asked creates the pipe with a name nobody can guess, for
one local connection; takes the list only from the very process it started;
checks every length in it; and takes no more memory than has arrived. If
the helper ends without connecting, the wait ends too.

What this does not prevent, by its nature: whoever is allowed to start the
helper learns the names of all files on the volume. That takes an
administrator's consent, which is why it is asked for and why the setting
is off by default.

### Crash consistency

Row ids tie the two stores together, so the order of writes matters:

1. the table is saved before a content commit whenever rows were created
   since the last save, so an id in the content index is never reused;
2. a row is marked indexed only after the commit that contains its text;
3. at start-up, documents without a row are dropped and rows whose document
   is missing are queued again.

Killing the program at any point therefore loses at most the work since the
last commit, never the index.

### One writer

A lock file makes sure only one process updates an index. Any further
process (a second window, `anything-cli search` while the window is open)
opens the index read-only and reloads it when the writer commits.

## Reading documents (`extract/`, `worker.rs`)

| Format | Code |
| --- | --- |
| PDF | `extract/pdf.rs`, using `pdf_oxide` |
| DOCX, XLSX, PPTX, DOC, XLS, PPT | `extract/office.rs`, using `office_oxide` |
| OpenDocument, EPUB | `extract/zipdoc.rs`, with the XML turned into text by `extract/markup.rs` |
| RTF | `extract/rtf.rs` |
| HTML | `extract/markup.rs`, a forgiving markup-to-text scanner |
| Plain text | `extract/plain.rs`: BOM and encoding detection (`chardetng`, `encoding_rs`), binary detection |

Every parser runs inside `catch_unwind`. Because document parsers handle
untrusted and often damaged input, everything except plain text and HTML is
additionally parsed in a **worker process**: the program's
own executable started with a special argument (which is why `main` of both
programs begins with `anything_core::worker::run_if_worker()`). The parent
sends requests over stdin/stdout, enforces a time limit that grows with the
file size, and starts a new worker when one crashes or is killed. A file
that cannot be read is recorded as such and not tried again until it
changes.

The text of a PDF keeps its pages apart (a form feed between them, as
`pdftotext` writes it), which is what lets a match say which page it is on.

## Reading scans (`ocr/`)

Some pages have no text to extract: they are pictures of text. Reading them
is a different kind of work — seconds for a page instead of milliseconds for
a document — so the engine has a second lane for it.

```text
  first lane (extraction)                 second lane (recognition)
  ───────────────────────                 ─────────────────────────
  PDF ─▶ text of every page ─┬─▶ index    scanned pages ─▶ draw ─▶ recognise ─┐
         + which pages are   │                  ▲                             │
           scans ────────────┼──────────────────┘          text of the whole ◀┘
  picture ───────────────────┘                             document ─▶ index
```

- **Finding scans** (`extract/pdf.rs`). While a PDF's text is extracted,
  every page with little or no text is classified by `pdf_oxide` (is the
  page covered by an image?), and pages whose text is unreadable (fonts
  without a usable character map) are caught by its quality check. A
  document with such pages is indexed at once with the text it has, and
  marked `Scanned` in the file table; pictures (`ContentKind::Image`) go to
  the second lane directly.
- **Drawing pages** (`ocr/picture.rs`). A page is rendered at 200 dpi by
  `pdf_oxide`'s renderer and turned into a grey picture; picture files are
  decoded with the `image` crate (respecting the EXIF orientation, every
  page of a multi-page TIFF).
- **Recognising** (`ocr/tesseract.rs`, `ocr/winrt.rs`, `ocr/vision.rs`).
  `Recognizer` is one of three back ends found at run time: the recogniser
  that is part of Windows (`Windows.Media.Ocr`), the one that is part of
  macOS (the Vision framework's `VNRecognizeTextRequest`, which answers
  with lines; they are cut into words along the boxes it gives for each
  range of characters), or the `tesseract` program, which is given the
  picture on its standard input and answers with words and their boxes.
  Tesseract is asked a second time, with orientation detection, when
  the words it saw on a page — the ones it discarded included — come back
  with little confidence: the sign of a page that is sideways or upside
  down. (The words it kept do not tell: on a full page read upside down,
  enough of them come out convincing by chance.)
- **Remembering** (`ocr/cache.rs`). Every page that was read is appended to a
  small file under `ocr/` in the data directory, named by a hash of the
  file's size and samples of its content together with the recogniser and
  its languages. A copy of a document, a restored backup or a rebuilt index
  therefore costs no second reading, and a long document that was
  interrupted carries on at the page where it stopped. The words keep their
  positions on the page.
- **Scheduling** (`engine.rs`). The second lane has few threads of its own
  (a quarter of the cores, at most four) and never holds up the first. It
  takes the newest documents first and draws up its queue anew whenever
  something arrives, so a scan saved a minute ago does not wait behind an
  archive of old ones. What it produces replaces the document's entry in
  the content index (own text and recognised text, page by page), and the
  row moves from `Scanned` to `Indexed` — after the commit, as always.
  Commits are spaced out while only this lane is at work.
- **Isolation.** Drawing and recognising run in the worker process like
  every other parser, one page per request with its own time limit.

Without a recogniser the lane simply stays empty: scans keep their `Scanned`
mark, and the engine looks for a recogniser again every two minutes while
any are waiting.

## Files kept online (`cloud.rs`, `cloudfolders.rs`)

Cloud storage can leave a placeholder on the computer in place of a file:
name, size and date are there, the contents come when the file is read —
and then they stay, which is why such files must not be read like others.
An index that read a cloud folder would download it.

What can be had without the contents is had without them: the listing
shows a placeholder like any file, so it is found by name from the first
scan. For the contents there are two ways. One is to ask the provider's
servers to search (Microsoft Graph, the Drive API): no download at all,
but an account and a token for every provider, an answer only while
online, and somebody else's idea of matching. The other is to let the
text through the computer once and keep it — which is what an index is.
Anything does the second, and so stays what it is: one index, one way of
searching, nothing sent anywhere.

```text
  third lane (one thread)
  ───────────────────────
  placeholder ─▶ copy the bytes ─▶ give the original back ─▶ read the copy ─▶ index
                 (data/fetched)     (a placeholder again)     text, and scanned    │
                                                              pages if somebody    ▼
                                                              can read them      delete the copy
```

- **What "online" is** (`cloud.rs`, `CloudFiles`). On Windows, a file with
  one of the attributes `RECALL_ON_DATA_ACCESS`, `RECALL_ON_OPEN` or
  `OFFLINE`: the placeholders of the cloud files filter (OneDrive, Dropbox,
  iCloud Drive, Box) and what older software marks as kept elsewhere — or
  any file on the drive that Google Drive for desktop streams to, which
  marks nothing: its files have the attributes of files on a disk, and
  reading one downloads it. That drive is told by its volume
  (`cloudfolders::stream_drives`): a FAT32 file system with the label
  "Google Drive" (or "account - Google Drive"), which no real disk can
  have, the label being longer than FAT32 allows; and the place that
  `PerAccountPreferences` under `HKCU\Software\Google\DriveFS` names as
  `mount_point_path`, a drive letter or a folder. Like a mount on Linux it
  is far (`is_far`), reading from it leaves nothing to give back
  (`fetches_in_place` is false for its paths), and its files stay marked
  online after they were read. On
  macOS, `SF_DATALESS`: iCloud Drive and every File Provider. On Linux
  there are no placeholders; a file is online when it is on a mount whose
  type says cloud (`fuse.rclone`, `fuse.onedriver`, … — the list is in
  `cloudfolders.rs`), told by its device number. Network file systems of
  the ordinary kind are not on the list.
- **The table** keeps the mark in a flag bit (`FLAG_ONLINE`). A row keeps
  its content state whatever becomes of the mark, so a file that was read
  and then sent away by its owner stays searchable; `pending_content` and
  `awaiting_recognition` pass online rows by, and `awaiting_fetch` lists
  them.
- **Fetching** (`cloud::fetch`). The bytes are copied to
  `data/fetched/copy-<id>.<ext>` (readable by the user alone), and the
  original is given back before the copy is so much as parsed: a slow
  parser, or text recognition over two hundred pages, holds no disk space
  of the cloud folder. Before the first byte is asked for, a note with the
  file's path is written next to the copies; a run that ends in between
  finds it at the next start and gives the file back then
  (`cloud::recover`). Size and date are compared before and after, and a
  file that changed meanwhile is neither indexed nor sent away — somebody
  is working on it.
- **Giving back.** Windows: a provider says, when it registers its folder,
  whether other programs may turn its files back into placeholders
  (`CF_HYDRATION_POLICY_MODIFIER_AUTO_DEHYDRATION_ALLOWED`), and
  `CfGetSyncRootInfoByPath` tells. Where they may, it is done at once:
  `CfDehydratePlaceholder` on a handle from `CfOpenFileWithOplock`, which
  lets go the moment another program opens the file. Where they may not,
  the file is marked `UNPINNED`, which is how any program says "not needed
  here", and the provider frees the space itself; `fetch` waits to see it
  done. The question is asked first because `CfDehydratePlaceholder` does
  not refuse where it is not allowed: it waits for the provider, holding
  the very lock that keeps the provider from acting, for as long as the
  caller lives — the provider test found that out. `cldapi.dll` is loaded
  when first needed, so the program starts on a Windows without it. A file
  that is pinned, in use or not in sync stays, and that is no failure.
  These calls get a long path (248 UTF-16 units and more, the bound of
  `std::fs`) made absolute and with `\\?\` in front (`cloud::verbatim`),
  as `std::fs` gives it for the read: Windows finds a path longer than
  `MAX_PATH` without the prefix only where long paths are switched on for
  the whole computer, and until 0.9.1 a file that had been read could not
  be given back ("cannot find the path specified").
  macOS:
  `NSFileManager.evictUbiquitousItem(at:)`, which is *Remove Download*;
  the thread first allows itself to materialise dataless files
  (`setiopolicy_np`), since a process started by `launchd` is otherwise
  refused. Linux: nothing to give back — what a mount keeps is its cache.
- **Scheduling** (`engine.rs`). One thread, one file at a time, the next
  only when it is known what became of the last; newest first, drawn up
  anew whenever something arrives. The lane is off unless the
  configuration asks for it (`cloud_read`), skips files above
  `cloud_max_file_size_mb`, and leaves a gigabyte of the disk alone. A
  file that cannot be fetched pauses the lane (5 s, 30 s, … 30 min) and is
  itself left for an hour: one bad file does not stop the rest, and a
  missing connection is not hammered. A file that is not taken back stops
  the lane for the indexed folder it is in, until the person says to try
  again (saving the settings, or a rescan) — the failure that would
  otherwise fill a disk one file at a time. Marks and commits work as in
  the other lanes.
- **Scans** that are kept online are read while their copy exists: the
  lane borrows the second lane's reader (`read_pages`), and what was
  recognised goes to the same cache, which is keyed by the contents and so
  serves the file wherever it is kept. Without a recogniser, documents are
  fetched once for their text and marked `Scanned`, pictures are not
  fetched at all, and both wait for one.
- **Elsewhere.** `extract_document` and `PageViewer::view` refuse a file
  whose contents would come to stay (`cloud::stays_when_read`): a file can
  go online between being listed and being read. The first two lanes hand
  such a file over to the third instead of calling it unreadable, and
  they ask before they read (`not_here`), about any file that is kept
  online, also where reading would leave nothing behind: an index made
  before a drive was known for cloud storage has its files down as files
  of a disk until the drive is listed again, and reading them meanwhile
  would download them. The
  preview shows the stored text and draws no pages of a file that is
  online.
- **Listing** (`walk.rs`). Placeholders are listed from the disk, like any
  other file, and the folders that hold them are gone into like any other
  folder. On Windows they are reparse points, which the walk must not
  take for links: a link (a symbolic link, a junction, a volume mounted
  as a folder) is what the system calls a *name surrogate*, and that is
  what is not followed; the tag of cloud files is none. Windows keeps the
  reparse points of cloud files from programs that are no part of it,
  with one exception: the folder that is registered with the filter — the
  folder of OneDrive — shows the attribute to whoever lists the folder it
  is in. Until 0.8.1 the walk left out every folder with the attribute,
  and so all of OneDrive whenever the home folder was indexed. A mount is
  not listed from the disk: every folder of it is a question to a
  server, and one answer can take as long as a thousand folders of the
  disk. The walk therefore keeps two piles of folders, those that are
  near and those that are far (`CloudFiles::is_far`: on Linux under the
  mount point of a cloud drive, on Windows on the drive that Google Drive
  streams to), and takes from the second only when the
  first is empty; while near folders are still being listed, and so may
  bring more, half the threads stay out of the far ones. Before that, a
  walk that came by the mount went into it with every thread, and the
  folders of the disk that were still on the pile waited until the whole
  drive was listed — nothing of them was found or read for that long. The
  engine notes when the listings that arrive are far ones
  (`Status::scanning_cloud`), so that a scan which takes an hour says why.
- **Cloud folders** (`cloudfolders.rs`) are looked for where the providers
  put them, to be offered for indexing — which matters on macOS, where
  they are inside the hidden Library.

Not done: Google's own documents (`.gdoc` and the like) are pointers, not
files, and reading them would take the Drive API. Ranges of a file are not
fetched; the parsers want whole files.

## Showing pages (`pageview.rs`)

The preview shows a PDF or a picture as it looks, and marks the matches on
it. Three things come together for that, and none of them knows where on a
page a match of the *text* is:

- **The picture of the page.** `pageview::draw` renders one page with
  `pdf_oxide` at the size the pane needs (at most 4096 pixels a side and
  12 million in all), or decodes a picture file and shrinks it to fit. It
  runs in the worker process (`PageViewer`), so a page that crashes the
  renderer costs a worker and not the window.
- **The words on the page and where they are.** For typed pages they are
  put together from single letters and their boxes (`typed_words`): the
  letters are the one thing `pdf_oxide` reports in the page's own
  coordinates whichever way the page is turned. `Frame` then does what the
  renderer does with the crop box and `/Rotate`, so that the boxes land on
  the ink. For scanned pages and pictures the words are the ones the
  recogniser found, taken from the recognition cache
  (`Engine::recognized_page`; the cache keeps a list of the recognisers
  that have written to it, so that a page read last week in another
  language is still found).
- **The matches.** The preview knows the matches as ranges of the document's
  text, and which page each is on (`Preview::page_at`). `pageview::locate`
  finds them on the page by their letters, not by counting: the text of a
  page and its words rarely agree on order, on hyphenation at line ends or
  on where one word stops and the next begins. A match becomes a `Needle`
  (its letters, and whether it begins and ends a word), and every place the
  needle is written becomes a `Spot` with one box per line. The n-th match
  of a word on a page is shown at its n-th place.

All positions are fractions of the page (`UNITS`), so one drawing serves
any size on screen, and a page is only drawn again when the pane has become
noticeably wider or narrower.

`scripts/make_page_fixtures.py` writes the test document for this: pages
turned by 90, 180 and 270 degrees and a cropped one, each with words in
known places (`tests/pageview.rs` checks that there is ink under every word
box).

## The window (`crates/anything-gui`)

The window is an immediate-mode egui application.

- `app.rs` — the frame: search bar, status bar, keyboard handling, and the
  polling that turns engine state into what is shown.
- `renderer.rs` — what the window is drawn with. wgpu first; OpenGL when
  `eframe::run_native` returns an error for wgpu (no usable GPU API).
  A graphics driver can also end the program from inside wgpu as the
  window is made, which no error reports and no handler survives, so
  `main` notes each window it makes with wgpu in `renderer.json` next to
  the settings, and the note is deleted once the first frame has been
  drawn (a pass that begins after a completed frame, seen by a callback
  on the egui context) or once `run_native` returns. A note found at a
  start was left by a program that ended in between: from then on
  OpenGL, until the note is deleted or wgpu, asked for by name, draws a
  frame. Windows made hidden (`--background` on macOS) are not noted:
  a program that ends long after its start would be taken for one that
  wgpu brought down.
- `results.rs` — the result table. Rows are virtual: only visible rows are
  laid out, and their snippets are fetched by a small pool that always
  serves the most recently requested rows first.
- `preview.rs` — the preview pane: the page with its matches marked for
  PDFs and pictures (drawn on a thread of its own, see above), the text in
  parts for everything else, so that very large documents stay responsive.
- `openpage.rs` — opening a PDF at a page. There is no common way to ask
  for that, so the module finds the viewer the desktop would start (the
  default desktop entry on Linux, the associated program on Windows) and,
  for the viewers whose command line it knows, starts it with the page;
  everything else is opened the ordinary way (on macOS always: Preview
  cannot be told a page). The table of viewers and the
  building of command lines are plain functions with tests.
- `selection.rs` — which rows are selected: the rules of every file
  manager (click, Ctrl, Shift, the keyboard) as plain functions over row
  numbers. When the list changes under a selection, `results.rs` carries
  it over by the ids of its entries.
- `openwith.rs` — the programs a file can be opened with. On Linux that is
  what the desktop's own files say: the kind of the file from the MIME
  database's `globs2`, kinds that are a special case of another from
  `subclasses`, and the programs for a kind from `mimeapps.list` and
  `mimeinfo.cache`, in the order the specification gives them. On macOS
  the system is asked; Windows only has a dialog to show.
- `moving.rs` — files that are cut and pasted into another folder. It
  knows nothing of the window: `plan` looks at what would happen (what
  is in the folder already, what is gone, a folder into itself, names
  that are taken) and `carry_out` does it, with the answer to the one
  question a taken name asks. Nothing is written over: a file that
  replaces another arrives under a free name, the other goes to the
  trash, and only then does the newcomer take the name; if the trash
  refuses, both are kept. A move is a renaming; where the folder is on
  another drive the renaming says so, and the files are copied — times,
  rights and links as they were — and removed where they were once the
  copy is whole, and a copy that fails or is stopped is taken away
  again. Both run on a thread of their own and tell the window through a
  channel; afterwards `Engine::paths_changed` is told of both places.

  What was moved is kept for two minutes (`Undo` in `app.rs`), and
  `take_back` moves it to where it was: the pairs of the move the other
  way round, the last first, by the same rules — a name that is taken by
  now is not written over, another drive is a copy. What had made room
  comes back from the trash once the file that replaced it has left:
  `platform::put_back_from_trash` looks the trash through for what went
  there from that path last (on Windows and where the desktop keeps a
  trash by the freedesktop rules; macOS shows a program nothing of its
  Trash, so there it is said where the file is). What a taking back did
  not get to because it was stopped, and what could not go back for now,
  is left to be taken back still. The key
  is the one a text field takes typing back with: it is about the move
  among the results, and in the search box until something is typed
  there (`undo_means_the_move`).

  What is cut is a list in `app.rs` and, as text, on the clipboard. The
  toolkit hands over what `Ctrl+V` pastes only as text, and says nothing
  at all when the clipboard holds none, so the key means "move the
  files" exactly when the text that arrives is the text that was put
  there: whatever was copied since, here or elsewhere, has taken the cut
  back by then (`clipboard_keys`).
- `cutclip/` — what is cut, on the clipboard of the system, where the
  file manager pastes it. One rule holds on all three systems: the files
  are there as files that were cut for exactly as long as the window
  shows them as cut. `offer` puts them there together with their paths as
  text (the text above); what it returns says whether the clipboard is
  still ours (`still`) and takes the files off it again if it is
  (`withdraw`), which `forget_cut` does: after `Esc`, a paste here, the
  window put away, the end of the program. Otherwise a file manager would
  move, some time later, what nobody remembers having cut. The other way
  round, `look_at_cut` in `app.rs` forgets the cut when the clipboard has
  become somebody else's, and when the files are no longer where they
  were cut, because a file manager has moved them (asked once a second,
  off the thread of the window: not every file manager empties the
  clipboard after it has pasted). Where the files cannot be put on the
  clipboard, the text alone is, by the toolkit, and the cut is for this
  window only.
  - Windows (`windows.rs`): `CF_HDROP` with `Preferred DropEffect` set to
    a move, which is how Explorer itself says "cut", and
    `CF_UNICODETEXT`. Whether the clipboard is still ours is its sequence
    number.
  - macOS (`macos.rs`): one pasteboard item for each file, with its
    address (`public.file-url`), the first one with the text as well. A
    pasteboard has no word for "cut": the Finder moves what it holds
    with `Option+Cmd+V` and copies it with `Cmd+V`. Whether it is still
    ours is its change count.
  - Linux: `fileclip.rs`, with the word `cut` where it otherwise says
    `copy`.
- `fileclip.rs` — files on the clipboard of a Linux desktop, where the
  program that copied hands out the contents itself: a thread that owns
  the X11 selection (or, where Wayland lets a program without the
  keyboard set the clipboard, the library for that) and answers in the
  forms that file managers read: the list of addresses, the form of
  GNOME and its relatives, whose first line says `copy` or `cut`, the
  mark by which KDE tells the two apart, and the paths as text under
  every name that text goes by. (Under Wayland the library would add
  those names itself, to the first form that looks like text, which is
  the list of addresses: a window that asked for text got addresses or
  paths as chance had it. So it is told not to, and each name is given
  the paths.) For copying, the clipboard library of the window toolkit
  does it on Windows and macOS. Moving to the trash is the `trash` crate
  on all three.
- `dragout/` — dragging files out of the window, which the window
  toolkit cannot do: it only takes drops. `results.rs` decides that a
  drag began (the mouse went eight points from where it was pressed on a
  line; a finger scrolls instead), `app.rs` starts it at the end of the
  frame and hears how it ended. Each system has its own source, all of
  them offering the files to be copied or linked to and never moved:
  - `x11.rs` speaks the drag protocol (XDND, version 5 down to 3) itself,
    on a connection and a thread of its own. The window toolkit keeps the
    pointer for as long as the button is down, so the thread asks the
    server where the pointer is, finds the window under it that takes
    drops, and tells it what `fileclip.rs` would put on the clipboard. The
    window sets the pointer's shape from what the target answers.
  - `wayland.rs` joins the toolkit's connection with a queue of its own,
    as the clipboard library does, to hear the serial of the last press
    of the button — a drag has to be started with it — and hands the
    compositor a data source and a small picture. It joins once, with the
    first window, and stays until the program ends, through all the
    windows that Wayland makes of one (see *Hiding* below): a data device
    cannot be given back safely. The compositor tells every data device
    of a program what is on the clipboard, in an object that it numbers
    itself; told to a device that this side has let go of, the object is
    never made here, the two sides disagree about the numbers from then
    on, and the connection ends ("not a valid new object id") — the
    toolkit's connection, so that no window could be made any more. A
    window that goes only takes what was known of it along: the surface
    under the pointer, the press, the drag.
  - `windows.rs` asks the shell for the object that stands for the files,
    the one a folder window drags, and lets the shell run the drag. That
    is a call that returns when the drag is over, and hands out the
    thread's messages itself until then. It is made between frames, from
    a message to a window that nobody sees: made while a frame is being
    drawn, it kept that frame from being finished and one processor busy
    asking for it again. The window itself takes no drops, so that what
    is let go of at home has gone nowhere.
  - `macos.rs` begins a dragging session of the window's view with the
    files' addresses and icons, and looks at where it ended: the window
    toolkit takes files dropped on its own window.

  Where the system carries the drag (all but X11) the window never sees
  the button come up; `app.rs` tells the toolkit that it did, or the next
  click would be taken for the end of this one.
- `recall.rs` — recent and saved searches (`searches.json` next to the
  settings) and the list of them under the search box. When a search
  counts as one is decided in `app.rs` (something was done with a result,
  or it stood for a while with results) and what is kept of the typing
  that led to it in `Searches::remember`.
- `complete.rs` — what can be written after `type:` and `ext:`, in a list
  under the search box while one of them is typed. Which value is being
  typed at the cursor, what is offered for it and how it is written into
  the search are plain functions with tests; the kinds are a table that a
  test holds against `Category::parse`, and the extensions are counted in
  the file table (`FileTable::extension_counts`, one pass over a column)
  when the index has changed since they were last asked for. The list
  takes two keys, Tab and Escape, before the search box sees them: the
  arrows and Enter are the results'.
- `help.rs` — the sheet that says how to search (`F1`). Its examples are
  a table, and a test parses every one of them, so that the sheet cannot
  promise what the search does not understand.
- `platform.rs` — what is asked of the desktop: opening and showing
  files, the trash, renaming, a terminal. On Linux there is no one way
  to open a terminal, so the candidates are a list — the one named in
  `TERMINAL`, `xdg-terminal-exec`, the desktop's own, Debian's
  `x-terminal-emulator`, then the common ones — and the first that
  starts and does not end unhappily within a moment is it. Here is also
  the question asked before any window is made: whether the window will
  be an X11 one and the library for its keyboard is missing, which the
  window toolkit answers by ending the program.
- `settings.rs` — the settings dialog and the first-run screen. The
  filters page changes a copy of the list; **Save** writes it and hands
  it to the window, which holds the name of the filter that is on
  (`UiState::filter`) and looks the filter up for every search, so that a
  filter that was renamed or removed narrows nothing down.
- `workers.rs` — two tiny primitives: `Latest` (a worker that only ever runs
  the newest job; used for searches and previews, so typing never waits for
  an outdated search) and `Stack` (a last-in-first-out pool; used for
  snippets).
- `icons.rs`, `theme.rs` — the icons of files and buttons are painted as
  shapes, so the program needs no symbol fonts. The application icon is a
  drawing, `assets/logo.svg` (and `assets/logo-small.svg`, bolder and
  without the fine parts, for sizes up to 40 dots). The files that the
  systems want — `anything.ico`, `anything.icns`, the PNG files of the
  Linux icon theme — and the few pictures that the program carries for its
  window and the tray are made from the drawings by
  `examples/make_icons.rs` and committed; a test there fails when they
  are no longer what the drawings give.

Nothing on the UI thread blocks: searches, snippets, previews and folder
dialogs all run on worker threads, and a search that is no longer wanted is
cancelled through a shared flag.

### In the background (`desktop/`)

The tray icon, the global shortcut and a second start of the program all
end the same way: somebody asks for the window. `Desktop` is a small queue
of such requests (`Command`: show, toggle, settings, quit) that any thread
can push to. While a window exists a request wakes it and is handled in
`App::logic`, which eframe also runs for a hidden window; while there is
none, `main` blocks on the queue.

- **One instance** (`ipc.rs`). Each index has an endpoint derived from its
  data directory: a Unix socket in `$XDG_RUNTIME_DIR` (or another directory
  only the user can write to), a named pipe on Windows. A starting program
  first tries to hand its request over as one line of JSON; only if nobody
  answers does it open the index and listen itself. A socket file left
  behind by a crash is recognised by the unanswered ping and replaced.
- **Hiding.** On Windows, macOS and X11 the window is hidden and shown
  again, so it comes back at once and exactly as it was left. eframe runs the
  interface of a hidden window whenever a repaint is asked for, so `ui`
  returns early while hidden and nothing asks again: an idle hidden window
  costs no processor time. Wayland has no hidden windows: there the window
  is really closed, `eframe::run_native` returns, and `main` calls it again
  for the next request (the event loop is reused, and with it the
  connection to the compositor: whatever else the program keeps on that
  connection has to outlast the windows, as `dragout/wayland.rs` does).
- **macOS** (`mac.rs`). An application there is more than its window: it
  has the menu bar, an icon in the Dock, and is talked to by the system in
  Apple events. So on macOS the program always has a window, also when it
  is started with `--background`: the window is made transparent before it
  is first shown, hidden in the first pass of `App::logic`, and the
  application is told not to come to the front. Everything else is set up
  once the toolkit has made the application (`Desktop::attach`; doing it
  earlier would give the toolkit an application that is not its own): the
  menus (About, Settings, Hide, Quit; Close, Minimize, Zoom), the icon in
  the menu bar (`NSStatusItem`), and handlers for the two Apple events
  that matter — *reopen* (a click on the icon in the Dock, or opening the
  application again) shows the window, *quit* (the Dock's menu, signing
  out, shutting down) becomes `Command::Quit`. Hiding the window also
  hides the application (`NSApplication::hide`), which is what gives the
  keyboard back to the program that had it; showing unhides and activates
  it. Because the system may end the application without the event loop
  ever returning, what `main` does after the window — stopping the updater,
  removing the socket, closing the index — is also registered as a closure
  (`Desktop::at_the_end`) that runs when the application is about to
  terminate, whichever comes first, and once.
- **Getting the keyboard.** A window that shows itself is not necessarily
  given the keyboard. The request carries what proof there is that the user
  asked — the time of the key press on X11, the activation token of the
  launching program on Wayland — and for a moment after showing, the window
  keeps asking: through the toolkit, and on X11 with a `_NET_ACTIVE_WINDOW`
  message marked as a direct user request. On Windows a second instance
  passes its right to the foreground on before it sends its request.
- **Tray icon.** Windows: a hidden window on a thread of its own receives
  the icon's and the shortcut's messages (`win.rs`). Linux: a
  StatusNotifierItem over D-Bus (`tray.rs`, the `ksni` crate), which needs
  no GTK; where no tray host is running, the icon appears when one starts.
  macOS: an item in the menu bar with a menu, as described above.
- **Shortcut** (`hotkey.rs`). `RegisterHotKey` on Windows; on X11 a passive
  key grab on the root window, once for every combination of Caps Lock and
  Num Lock (`x11.rs`); on macOS `RegisterEventHotKey`, the one way to have
  a shortcut there that needs no permission from the user. It takes key
  codes, which name places on the keyboard, so a letter is first looked up
  in the keyboard layout that is in use (`UCKeyTranslate`). All three
  report whether another program already has the combination. Under
  Wayland nothing can be grabbed, which is what `anything --toggle` is
  for. The default is Alt+Shift+Space, Option+Shift+Space on a Mac (where
  Option with a letter types a character, so Option alone is accepted
  only with keys that type nothing).
- **Starting at login** (`autostart.rs`). The system's own list is the only
  record: the `Run` key of the registry (honouring a switch-off in Task
  Manager), an XDG autostart entry, or on macOS a launch agent — a property
  list in `~/Library/LaunchAgents` that names the program inside the
  application bundle. The command carries `--background`, and `--data-dir`
  when the index is not in the default place. (A copy that macOS runs from
  a place of its own choosing, as it does with an application opened
  straight from the downloads folder, is not registered: the path would
  not exist the next day.)
- **From an AppImage** (`appimage.rs`). The AppImage for Linux
  (`packaging/linux/appimage.sh`) is the runtime of the AppImage project
  with a SquashFS image behind it, which holds the two programs, the menu
  entry, the icons and an `AppRun` that starts the window — or the command
  line tool, when the image was started under the name `anything-cli`.
  What the programs are linked with is the system's, and so is what a
  window is made of. The window toolkit, though, loads a handful of
  libraries by name when it starts under X11, and one of them — the X11
  half of the keyboard library, `libxkbcommon-x11` — is on no system whose
  desktop has no use for it; without it the program ended before it had a
  window. The image carries these libraries in `usr/lib/anything`, with a
  list (`families`) that says which belong together and in which order
  they are loaded. Before the window is made the program asks the system
  for each family's library, as the toolkit would, and where the system
  has none it loads the family from the image by the paths of its files:
  a library that is loaded is the one that anybody asking for its name
  gets. So the libraries of the system are used wherever there are any,
  the two halves of the keyboard library are always of one build, and no
  search path goes into the environment, where the programs that Anything
  starts would inherit it. The runtime
  mounts the image on a temporary folder and tells the program in its
  environment where the image is (`APPIMAGE`) and where it is mounted
  (`APPDIR`). The program believes that only when it finds itself under
  that folder, since any program started from an AppImage inherits the
  same words; then the image is what starts at login and what a new
  version replaces. Having read them, it takes the runtime's variables out
  of its environment and marks the files that the runtime left open to be
  closed in its children, so that the programs it opens documents in are
  neither told that they are an AppImage nor keep the image mounted after
  Anything has ended.
- **From an AnyLinux AppImage** (`packaging/linux/appimage-anylinux.sh`).
  Each release also ships a portable
  [AnyLinux AppImage](https://github.com/pkgforge-dev/Anylinux-AppImages)
  (`anything-<version>-anylinux-x86_64.AppImage`) built with `quick-sharun`,
  `Anylinux-sharun`, `uruntime`, and pkgforge's minimal LLVM-free Mesa
  drivers (`mesa-nano` + Vulkan). When `SHARUN_DIR` matches `APPDIR`,
  `appimage.rs` records the copy as an AnyLinux AppImage (so the updater
  fetches `"anylinux-appimage"` from `latest.json`), keeps the runtime and
  `HOST_*`/`REAL_*` variables intact for `anylinux.so`'s automatic child
  environment cleaning, and still marks inherited file descriptors
  close-on-exec. A small hook (`99-anything-dispatch.hook`) preserves
  positional search queries such as `anything anything-cli` without editing
  `AppRun.sh`.

### New versions (`update/`)

The one part of Anything that uses the network, and the one part that
changes the program itself; it is built to do little and to believe less.

- **What a release says** (`feed.rs`). A release publishes `latest.json` —
  the version, the address of its page, and for each download a program can
  install by itself its address, size and SHA-256 — and a
  [minisign](https://jedisct1.github.io/minisign/) signature of exactly
  those bytes. The program is built with the public keys in
  `packaging/update-key.pub` and reads a description only after one of them
  has verified it; a build without a key takes nothing from the description
  but the version number, and offers nothing but the download page whose
  address is built in. Addresses in a description have to be `https`.
- **Fetching** (`fetch.rs`). `ureq` with `rustls`, the certificates that the
  system trusts, and the proxy of the system or the environment. `https`
  only, also after a redirection; a description of at most 256 KiB, a
  download of exactly the size that was signed. The request carries the
  program's name and version as `User-Agent` and nothing else.
- **When** (`mod.rs`). One thread, mostly asleep: a first look 45 seconds
  after the start, then once every 24 hours, with the time of the last look
  kept in `update.json` next to the settings. A look that fails without
  having been asked for is tried again after an hour and not mentioned.
  The thread owns the state (`Phase`: nothing known, newest, available,
  fetching, installing, failed), and the window shows a copy of it.
- **Installing** (`install.rs`) happens only on a click, and depends on how
  this copy came to be where it is. Installed by the setup program
  (Windows; recognised by the folder that the installer recorded in the
  registry): the new setup program is downloaded, its checksum compared,
  and started as `setup.exe /S /UPDATE`, which waits for Anything to end,
  replaces it, leaves the shortcuts as they are and starts it again.
  Installed by `install.sh` under a prefix that the user may write to
  (Linux): the archive is unpacked, the new program is asked for its
  version, and a detached shell runs the new `install.sh`, waits for the old
  program to end and starts the new one. Running from an AppImage in a
  folder that the user may write to (Linux; `appimage.rs` says how that is
  told): the new image is copied next to the old one under a hidden name,
  must begin as an AppImage begins and say the new version when asked, and
  a detached shell renames it over the old one — one step, which leaves
  the running program what it was started from — waits for the old program
  to end and starts the image. Running from an application
  bundle (macOS; `Anything.app/Contents/MacOS/anything`, in a folder the
  user may write to): the archive is unpacked, the bundle in it must be
  one — both programs, an `Info.plist` that names the version, and the new
  program must say the same version when asked — and a detached shell
  waits for the old program to end, moves the old bundle aside, the new one
  into its place, and opens it (putting the old one back if that fails).
  Anything else — the portable archive, a package of the distribution, a
  build from source — is only told about the new version. The version being installed is noted in
  `update.json` first, so that the next start can say whether it worked.
- **Showing it** (`ui.rs`): a line above the status bar, and a section of
  the settings.

The updater is given its parts — where to fetch from, the keys, the clock,
what installs — as values (`Parts`), so the tests run the real thread
against a shelf of files, a key made on the spot and an installer that only
takes notes.

## Testing

- Unit tests live next to the code (`cargo test --workspace`).
- `crates/anything-core/tests/extract_fixtures.rs` reads one real document
  of every supported format.
- `crates/anything-core/tests/engine.rs` drives a whole engine against a
  temporary directory: scanning, incremental updates, live watching,
  crash recovery, read-only followers.
- `crates/anything-core/tests/pageview.rs` draws pages that are upright,
  turned and cropped, and checks that the words are where the ink is.
- `crates/anything-core/tests/ocr.rs` reads scanned fixtures with whatever
  recogniser the computer has; `tests/reading.rs` drives the engine's second
  lane, mostly with a stand-in for Tesseract (a shell script) so that the
  order of work, the cache and the failure cases can be told exactly.
  Without a recogniser the tests that need one skip themselves.
- The reader of NTFS file tables (`ntfs/tests.rs`) is tested three ways:
  with records and whole small volumes built byte by byte, including the
  damaged and the absurd; with images of real volumes made by another
  implementation of NTFS (ntfs-3g; `tests/fixtures/ntfs`), each with a list
  of what that implementation says is on it; and, on Windows
  (`tests/file_table.rs`), by indexing a folder of the drive the tests run
  on both ways and comparing the results. `tests/file_table.rs` also drives
  the engine with a stand-in for the drives of the computer, to pin down
  when it asks and what it does with a table that is out of date.
  `crates/anything-cli/tests/file_table.rs` runs the helper as a second
  process over a real pipe. The Windows tests that need a real drive need
  the rights of an administrator, which the CI machines have; elsewhere
  they say that they were skipped. What no test can do is answer the
  question Windows asks: the helper is started there without it.
- Files kept online are tested in three layers. `cloud.rs` has unit tests
  of fetching, giving back and recovery against a stand-in for the system.
  `crates/anything-core/tests/online.rs` drives the engine's third lane
  with a cloud that is none: ordinary files of which a stand-in says
  "online", which notes every fetch and release and can be told to refuse,
  to be unreachable, or to have a full disk. And on Windows
  `crates/anything-cli/tests/cloud_files.rs` is a cloud provider: it
  registers a folder with the system's cloud files filter, fills it with
  placeholders and serves their contents, while the real `anything-cli`,
  in a process of its own, lists the folder (nothing may be fetched for
  that), reads it, and has to leave every file a placeholder again — once
  with a provider that lets others free the space, once with one that
  does it itself when asked. It runs where the folder can be registered,
  which CI requires (`ANYTHING_REQUIRE_CLOUD_FILES`). There is no such
  test for macOS: a File Provider is an application extension with
  entitlements, which a test cannot bring along, so what is tested there
  is the flag, the refusal for an ordinary file, and everything above the
  system through the stand-in.
- `crates/anything-cli/tests/cli.rs` runs the command line program end to
  end.
- The updater (`crates/anything-gui/src/update/`) is tested against a web
  server on the same computer for everything about fetching, against
  signatures made by the `minisign` program itself
  (`update/fixtures`) as well as by a key of the test's own, and with the
  real `install.sh` for replacing an installed copy; AppImages and
  application bundles are stood in for by scripts. One test goes out to
  the network — only where `ANYTHING_TEST_NETWORK` is set, as it is in CI —
  to see that the system's certificates are consulted the way they should
  be, on Windows in particular.

- Three tests in `crates/anything-gui/src/platform.rs` move real files
  to the trash, bring one back from it, and put real files on the
  clipboard, and read each back. They
  change what belongs to whoever sits at the computer, so they run only
  where `ANYTHING_TEST_DESKTOP` is set, as it is in CI. (A Linux build
  machine has no desktop, hence no clipboard: there the clipboard test
  says so and passes. With a display — `Xvfb` will do — it runs.)
- Moving what was cut is tested with real files in a folder of the
  test's own (`moving.rs`): every answer to a taken name, the order in
  which a file is replaced, a copy that breaks off half-way. The way to
  another drive is tested twice: by calling the copying itself, and, on
  Linux where `/dev/shm` is another file system than the one for
  temporary files, by really moving there and back. Taking a move back
  is tested the same way.
- The keys of the list of searches are tested by running the toolkit
  without a window and handing it key presses (`recall.rs`).
- Dragging out is tested by dragging: the scripts in `scripts/drag` start
  the program with an index of three files, move the pointer the way a
  hand does — press on a line, go in steps, let go — and drop on a window
  of another program that writes down what it was given. Then they read
  that: which files arrived, that they were to be copied, that the window
  saw them coming; and that nothing arrives after `Esc`, over a window
  that takes no files, or over nothing. `linux-test.sh` does it on screens
  that nobody sees, once under X11 (`Xvfb`, `xdotool`; windows made with
  GTK 3 and with Qt 5, which speak the protocol in their own words) and
  once under Wayland (`sway` without a screen; the hand is
  `virtual-pointer/`, a small program for compositors that let programs
  move the pointer). `windows-test.ps1` and `mac-test.sh` move the real
  pointer of the CI machines, into a window made with Windows Forms and
  one made with AppKit. CI runs all three after the tests and keeps their
  screenshots.

- Cutting is tested by pasting where people paste: the scripts in
  `scripts/clipboard` start the program with three files, cut them with
  the keys, and paste them in the file managers themselves. Then they
  look where the files are: moved; copied, where they were copied; and
  untouched after `Esc`, after a paste in the window that was taken back,
  after another program copied something, after the window was put away
  and after the program ended. They also read the clipboard, form by
  form. `linux-test.sh` does it under X11 with each of PCManFM, Thunar,
  Nemo, GNOME Files and Dolphin that is installed, and under Wayland
  (`sway`) with Thunar, where it also cuts, pastes in the window and
  takes back five times over, since what the window was given to paste
  there used to be a matter of chance. `windows-test.ps1` asks Explorer
  twice, by the verb of a folder that its menu's "Paste" comes to and in
  a window of its own with `Ctrl+V`; `mac-test.sh` presses
  `Option+Cmd+V` and `Cmd+V` in a window of the Finder. CI runs all
  three. The tests in `cutclip/mod.rs` put files on the real clipboard
  and read them back with the clipboard library, on all three systems.

- That the window comes back is tested by closing it and asking for it
  again, five times over: `scripts/linux/window-test.sh` does it under X11
  (the window is hidden and shown) and under Wayland (each time a new
  window), on screens that nobody sees. The Wayland half has a keyboard
  (`wtype`) and something on the clipboard (`wl-copy`): a screen without
  them is not what a desk is like, and it was what a compositor says
  about the clipboard to the window with the keyboard that once kept the
  second window from coming. The drags under Wayland end with one out of
  a window that was closed and asked for again.
  `scripts/windows/window-test.ps1` closes and asks again on the CI
  machine for Windows, where nobody who works on Anything can try it; on
  a Mac `scripts/mac/window-test.sh` has done so all along.

- The AppImage is tested by starting it: `scripts/linux/appimage-test.sh`
  takes one as `packaging/linux/appimage.sh` writes it, looks at what is
  in it, and starts it both ways that an AppImage starts — mounted, where
  the computer has FUSE, and unpacking itself — as the command line tool
  through a link by its name, and as the application in the background,
  which has to take itself for that image, keep the image and its mount
  from the processes it starts, and leave nothing mounted when a second
  start tells it to quit. Then it starts the image on a screen of its own
  (Xvfb) and waits for the window: once as the computer is, and once with
  an empty file in the place of the system's `libxkbcommon-x11`, in a
  mount namespace of its own, which is how a system without that library
  looks to the program; the log has to say that the library of the image
  was used. It also checks the list of libraries against what is in the
  image, loads them in the order of the list, and has `appstreamcli`
  validate the description for software catalogues. CI runs it on an
  image of the debug build, and the release workflow on the image it is
  about to publish.

- On a Mac nothing is tried by hand: nobody who works on Anything has one.
  The whole suite runs in CI on both kinds of Mac (Apple's processors and
  Intel's), and after it `scripts/mac/window-test.sh` uses the built
  application the way a person would, on the runner's screen: it opens
  `Anything.app`, and asks the window system (`scripts/mac/look.swift`)
  what there is to see — the window, the program in front, the icon in the
  menu bar — after showing and hiding, the shortcut, a second opening,
  the menus, and quitting. Buttons are pressed the way a screen reader
  presses them (egui describes its widgets to the system through
  AccessKit), which is how the script ticks the box for starting when
  signing in, hands the launch agent that this writes to `launchd` and
  watches what `launchd` starts, and how it gets to the system's dialog
  for choosing a folder. `scripts/mac/update-test.sh` lets the installed
  application replace itself by a build that claims a later version,
  served as a release from the same machine. The screenshots are kept
  with the run. The same job builds the downloads from a debug build and
  checks them (`iconutil`, `codesign`, the disk image), and signs with a
  certificate made on the spot to try the path a real one would take.

The same tests run on Windows and macOS in CI. Locally they can be run for Windows
under Wine:

```sh
rustup target add x86_64-pc-windows-gnu
CARGO_TARGET_X86_64_PC_WINDOWS_GNU_RUNNER=wine \
    cargo test --target x86_64-pc-windows-gnu -p anything-core -p anything-cli
```
