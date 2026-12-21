//! Opening a PDF at a page.
//!
//! Desktops have no common way to say "open this file at page 7": every
//! viewer has its own command line for it. So the program finds out which
//! viewer the desktop would start for a PDF, and when it is one whose
//! command line is known, starts it itself, with the page. Any other viewer
//! is handed the file the ordinary way and shows its beginning.
//!
//! Where each form comes from (pages count from 1 in all of them):
//!
//! | Viewer                          | Form                 | Source                      |
//! |---------------------------------|----------------------|-----------------------------|
//! | Evince, Atril, Xreader, Papers  | `--page-index=N`     | their option tables         |
//! | Okular                          | `-p N`               | its option table            |
//! | zathura                         | `-P N`               | zathura(1)                  |
//! | qpdfview                        | `file#N`             | qpdfview(1)                 |
//! | MuPDF                           | `file N`             | its `main` functions        |
//! | Firefox, Chromium and relatives | `file:///…#page=N`   | pdf.js, Chromium PDF viewer |
//! | Adobe Acrobat and Reader        | `/A "page=N" file`   | Adobe, "PDF open parameters"|
//! | SumatraPDF                      | `-page N file`       | its manual                  |
//! | PDF-XChange Editor              | `/A "page=N" file`   | its manual                  |
//! | Foxit PDF Reader and Editor     | `file /A page=N`     | Foxit's manual              |

/// What can be worked out without asking the system: testable anywhere.
#[cfg_attr(
    not(all(unix, not(target_os = "macos"))),
    allow(dead_code, unused_imports)
)]
pub(crate) mod entry {
    use crate::platform::file_uri;

    /// What a desktop entry (a `.desktop` file) says about its program.
    #[derive(Debug, Default, PartialEq)]
    pub struct Entry {
        /// The command line, with its field codes (`%f`, `%U`, …).
        pub exec: String,
        pub name: String,
        pub icon: String,
        /// Where the entry was read from.
        pub file: String,
    }

    /// How a viewer is told the page.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum PageArgument {
        /// One argument before the file: `--page-index=3`.
        Option(&'static str),
        /// Two arguments before the file: `-p 3`.
        OptionAndValue(&'static str),
        /// At the end of the file name: `file.pdf#3`.
        AfterName(char),
        /// An argument after the file: `file.pdf 3`.
        AfterFile,
        /// In the address of the file: `file:///file.pdf#page=3`.
        Address,
    }

    fn page_argument(program: &str) -> Option<PageArgument> {
        Some(match program {
            "evince" | "atril" | "xreader" | "papers" => PageArgument::Option("--page-index="),
            "okular" => PageArgument::OptionAndValue("-p"),
            "zathura" => PageArgument::OptionAndValue("-P"),
            "qpdfview" => PageArgument::AfterName('#'),
            "mupdf" | "mupdf-gl" | "mupdf-x11" => PageArgument::AfterFile,
            "firefox"
            | "firefox-esr"
            | "firefox-bin"
            | "librewolf"
            | "chromium"
            | "chromium-browser"
            | "chrome"
            | "google-chrome"
            | "google-chrome-stable"
            | "brave"
            | "brave-browser"
            | "brave-browser-stable"
            | "microsoft-edge"
            | "microsoft-edge-stable"
            | "vivaldi"
            | "vivaldi-stable"
            | "opera" => PageArgument::Address,
            _ => return None,
        })
    }

    /// Read the `[Desktop Entry]` group of a desktop entry.
    pub fn parse(text: &str, file: &str) -> Option<Entry> {
        let mut entry = Entry {
            file: file.to_string(),
            ..Entry::default()
        };
        let mut inside = false;
        let mut named = false;
        for line in text.lines() {
            let line = line.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            if line.starts_with('[') {
                if inside {
                    // The groups that follow describe other actions.
                    break;
                }
                inside = line == "[Desktop Entry]";
                continue;
            }
            if !inside {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                continue;
            };
            let value = unescape(value.trim_start());
            match key.trim_end() {
                "Exec" => entry.exec = value,
                "Icon" => entry.icon = value,
                "Name" if !named => {
                    entry.name = value;
                    named = true;
                }
                _ => {}
            }
        }
        (!entry.exec.is_empty()).then_some(entry)
    }

    /// The escapes every string of a desktop entry may hold.
    fn unescape(value: &str) -> String {
        let mut out = String::with_capacity(value.len());
        let mut chars = value.chars();
        while let Some(c) = chars.next() {
            if c != '\\' {
                out.push(c);
                continue;
            }
            match chars.next() {
                Some('s') => out.push(' '),
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                // Left for the quoting of the command line.
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        }
        out
    }

    /// Split a command line the way the desktop entry specification (and,
    /// for what the specification leaves open, a shell) does. `None` for a
    /// line with a quote that never ends.
    fn words(exec: &str) -> Option<Vec<String>> {
        let mut out = Vec::new();
        let mut word = String::new();
        let mut begun = false;
        let mut chars = exec.chars();
        while let Some(c) = chars.next() {
            match c {
                ' ' | '\t' | '\n' => {
                    if begun {
                        out.push(std::mem::take(&mut word));
                        begun = false;
                    }
                }
                '"' => {
                    begun = true;
                    loop {
                        match chars.next()? {
                            '"' => break,
                            '\\' => {
                                let escaped = chars.next()?;
                                if !matches!(escaped, '"' | '`' | '$' | '\\') {
                                    word.push('\\');
                                }
                                word.push(escaped);
                            }
                            other => word.push(other),
                        }
                    }
                }
                '\'' => {
                    begun = true;
                    loop {
                        match chars.next()? {
                            '\'' => break,
                            other => word.push(other),
                        }
                    }
                }
                '\\' => {
                    begun = true;
                    word.push(chars.next()?);
                }
                other => {
                    begun = true;
                    word.push(other);
                }
            }
        }
        if begun {
            out.push(word);
        }
        (!out.is_empty()).then_some(out)
    }

    /// The last part of a path, in small letters.
    fn base(word: &str) -> String {
        word.rsplit('/').next().unwrap_or(word).to_lowercase()
    }

    /// The program a command line starts, by its name: `evince` for
    /// `/usr/bin/evince %U`, for `env LANG=C evince %U` and for
    /// `flatpak run --command=evince org.gnome.Evince @@u %U @@`.
    ///
    /// Only these forms are seen through. A viewer started by something
    /// else is not recognised, and is opened without a page.
    fn program(words: &[String]) -> Option<String> {
        let mut rest = words.iter().map(String::as_str);
        let mut first = rest.next()?;
        if base(first) == "env" {
            first = rest.find(|word| !word.starts_with('-') && !word.contains('='))?;
        }
        if base(first) != "flatpak" {
            return Some(base(first));
        }
        // flatpak run [options] application [arguments]
        for word in rest {
            if let Some(command) = word.strip_prefix("--command=") {
                return Some(base(command));
            }
            if word == "run" || word.starts_with('-') {
                continue;
            }
            // org.gnome.Evince
            return word.rsplit('.').next().map(str::to_lowercase);
        }
        None
    }

    /// A command line with its field codes filled in.
    struct Expanded {
        arguments: Vec<String>,
        /// The first argument that holds the file,
        file: Option<usize>,
        /// and whether it holds nothing else.
        alone: bool,
    }

    fn expand(words: &[String], entry: &Entry, path: &str) -> Expanded {
        let mut expanded = Expanded {
            arguments: Vec::with_capacity(words.len() + 2),
            file: None,
            alone: false,
        };
        for word in words {
            if word == "%i" {
                if !entry.icon.is_empty() {
                    expanded.arguments.push("--icon".into());
                    expanded.arguments.push(entry.icon.clone());
                }
                continue;
            }
            let mut argument = String::with_capacity(word.len());
            let mut holds_file = false;
            let mut chars = word.chars();
            while let Some(c) = chars.next() {
                if c != '%' {
                    argument.push(c);
                    continue;
                }
                match chars.next() {
                    Some('%') => argument.push('%'),
                    Some('f' | 'F') => {
                        argument.push_str(path);
                        holds_file = true;
                    }
                    Some('u' | 'U') => {
                        argument.push_str(&file_uri(path));
                        holds_file = true;
                    }
                    Some('c') => argument.push_str(&entry.name),
                    Some('k') => argument.push_str(&entry.file),
                    // The icon inside an argument, and the codes of old:
                    // they stand for nothing.
                    Some('i' | 'd' | 'D' | 'n' | 'N' | 'v' | 'm') => {}
                    Some(other) => {
                        argument.push('%');
                        argument.push(other);
                    }
                    None => argument.push('%'),
                }
            }
            if argument.is_empty() && word.starts_with('%') {
                continue;
            }
            if holds_file && expanded.file.is_none() {
                expanded.file = Some(expanded.arguments.len());
                expanded.alone = word.len() == 2;
            }
            expanded.arguments.push(argument);
        }
        expanded
    }

    /// The command that starts the viewer of `entry` with `path` at `page`
    /// (counted from 1), or `None` when it is not known how this viewer is
    /// told the page.
    pub fn command(entry: &Entry, path: &str, page: u32) -> Option<Vec<String>> {
        let words = words(&entry.exec)?;
        let how = page_argument(&program(&words)?)?;
        let Expanded {
            mut arguments,
            file,
            mut alone,
        } = expand(&words, entry, path);
        let at = file.unwrap_or_else(|| {
            // A command line that names no place for the file takes it last.
            arguments.push(path.to_string());
            alone = true;
            arguments.len() - 1
        });
        // Flatpak hands files into the sandbox between such marks:
        // `@@ file @@` or `@@u address @@`.
        let marked = at > 0 && matches!(arguments[at - 1].as_str(), "@@" | "@@u");
        let closed = marked && arguments.get(at + 1).is_some_and(|word| word == "@@");
        let before = at - usize::from(marked);
        match how {
            PageArgument::Option(option) => arguments.insert(before, format!("{option}{page}")),
            PageArgument::OptionAndValue(option) => {
                arguments.insert(before, option.to_string());
                arguments.insert(before + 1, page.to_string());
            }
            PageArgument::AfterFile => {
                arguments.insert(at + 1 + usize::from(closed), page.to_string());
            }
            // These change the argument itself, which is only possible
            // when it is the file and nothing else, and when nothing takes
            // the argument for the name of a file to be handed on.
            PageArgument::AfterName(_) | PageArgument::Address if marked || !alone => return None,
            PageArgument::AfterName(mark) => arguments[at] = format!("{path}{mark}{page}"),
            PageArgument::Address => arguments[at] = format!("{}#page={page}", file_uri(path)),
        }
        Some(arguments)
    }

    /// The command that starts the program of `entry` with the file at
    /// `path`. `None` for a command line that cannot be read.
    pub fn open_command(entry: &Entry, path: &str) -> Option<Vec<String>> {
        let words = words(&entry.exec)?;
        let Expanded {
            mut arguments,
            file,
            ..
        } = expand(&words, entry, path);
        if file.is_none() {
            // A command line that names no place for the file takes it last.
            arguments.push(path.to_string());
        }
        Some(arguments)
    }

    /// Where the entry with this identifier may be, below a folder of
    /// applications: `kde-okular.desktop` may be `kde/okular.desktop`.
    pub fn places(id: &str) -> Vec<String> {
        let mut out = vec![id.to_string()];
        for (dash, _) in id.match_indices('-') {
            out.push(format!("{}/{}", &id[..dash], &id[dash + 1..]));
        }
        out
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        fn entry(exec: &str) -> Entry {
            Entry {
                exec: exec.into(),
                name: "Viewer".into(),
                icon: "viewer-icon".into(),
                file: "/usr/share/applications/viewer.desktop".into(),
            }
        }

        fn line(exec: &str, path: &str, page: u32) -> Option<String> {
            command(&entry(exec), path, page).map(|arguments| arguments.join("|"))
        }

        #[test]
        fn entries_are_read() {
            let text = "# A viewer\n\
                        [Desktop Entry]\n\
                        Name=Document Viewer\n\
                        Name[de]=Dokumentenbetrachter\n\
                        Exec = evince %U\n\
                        Icon=org.gnome.Evince\n\
                        MimeType=application/pdf;\n\
                        \n\
                        [Desktop Action new-window]\n\
                        Name=New Window\n\
                        Exec=evince --new-window\n";
            let entry = parse(text, "/usr/share/applications/org.gnome.Evince.desktop").unwrap();
            assert_eq!(entry.exec, "evince %U");
            assert_eq!(entry.name, "Document Viewer");
            assert_eq!(entry.icon, "org.gnome.Evince");
            // Not an entry, and an entry that starts nothing.
            assert_eq!(parse("Exec=evince %U\n", "x"), None);
            assert_eq!(parse("[Desktop Entry]\nName=Nothing\n", "x"), None);
            // Only the first group counts.
            assert_eq!(
                parse("[Other]\nExec=a\n[Desktop Entry]\nName=b\n", "x"),
                None
            );
        }

        #[test]
        fn command_lines_are_split_as_the_specification_says() {
            let split = |exec: &str| words(&unescape(exec));
            assert_eq!(split("evince %U").unwrap(), ["evince", "%U"]);
            assert_eq!(
                split(r#""/opt/My Viewer/view" --title "a \"b\" \$c" %f"#).unwrap(),
                ["/opt/My Viewer/view", "--title", "a \"b\" $c", "%f"]
            );
            // The escapes of strings come first: two backslashes are one.
            assert_eq!(split(r#"view "C:\\\\dir""#).unwrap(), ["view", r"C:\dir"]);
            assert_eq!(split(r"view a\sb").unwrap(), ["view", "a", "b"]);
            assert_eq!(split("sh -c 'exec view \"$@\"' sh %F").unwrap().len(), 5);
            assert_eq!(split("view \"\" %f").unwrap(), ["view", "", "%f"]);
            assert_eq!(split("view \"never closed"), None);
            assert_eq!(split("   "), None);
        }

        #[test]
        fn any_program_can_be_started_with_a_file() {
            let path = "/home/me/Annual report.pdf";
            let uri = "file:///home/me/Annual%20report.pdf";
            let open =
                |exec: &str| open_command(&entry(exec), path).map(|arguments| arguments.join("|"));
            assert_eq!(open("gimp-2.10 %U").unwrap(), format!("gimp-2.10|{uri}"));
            assert_eq!(open("gedit %F").unwrap(), format!("gedit|{path}"));
            assert_eq!(
                open("code --unity-launch %f").unwrap(),
                format!("code|--unity-launch|{path}")
            );
            // The name and the icon of the entry go where they are asked for.
            assert_eq!(
                open("view --caption %c %i %u").unwrap(),
                format!("view|--caption|Viewer|--icon|viewer-icon|{uri}")
            );
            // No place for a file: it goes last.
            assert_eq!(open("less").unwrap(), format!("less|{path}"));
            assert_eq!(open("view \"never closed"), None);
        }

        #[test]
        fn every_viewer_gets_the_page_its_own_way() {
            let path = "/home/me/Annual report.pdf";
            let uri = "file:///home/me/Annual%20report.pdf";
            for viewer in ["evince", "atril", "xreader", "papers"] {
                assert_eq!(
                    line(&format!("{viewer} %U"), path, 7).unwrap(),
                    format!("{viewer}|--page-index=7|{uri}")
                );
            }
            assert_eq!(
                line("okular %U", path, 7).unwrap(),
                format!("okular|-p|7|{uri}")
            );
            assert_eq!(
                line("zathura %U", path, 7).unwrap(),
                format!("zathura|-P|7|{uri}")
            );
            assert_eq!(
                line("qpdfview --unique %F", path, 7).unwrap(),
                format!("qpdfview|--unique|{path}#7")
            );
            assert_eq!(
                line("mupdf %f", path, 7).unwrap(),
                format!("mupdf|{path}|7")
            );
            assert_eq!(
                line("mupdf-gl -I %f", path, 7).unwrap(),
                format!("mupdf-gl|-I|{path}|7")
            );
            for browser in [
                "firefox",
                "chromium",
                "google-chrome-stable",
                "brave-browser",
            ] {
                assert_eq!(
                    line(&format!("/usr/bin/{browser} %u"), path, 7).unwrap(),
                    format!("/usr/bin/{browser}|{uri}#page=7")
                );
            }
            // A browser asked for a file gets its address all the same.
            assert_eq!(
                line("firefox %f", path, 7).unwrap(),
                format!("firefox|{uri}#page=7")
            );
        }

        #[test]
        fn a_number_sign_in_a_name_is_not_taken_for_the_page() {
            assert_eq!(
                line("firefox %u", "/tmp/draft #2.pdf", 3).unwrap(),
                "firefox|file:///tmp/draft%20%232.pdf#page=3"
            );
        }

        #[test]
        fn unknown_viewers_are_left_to_the_desktop() {
            assert_eq!(line("xournalpp %f", "/a.pdf", 2), None);
            assert_eq!(line("libreoffice --draw %U", "/a.pdf", 2), None);
            // Started by something that is not seen through.
            assert_eq!(line("firejail evince %U", "/a.pdf", 2), None);
            assert_eq!(line("sh -c 'evince \"$1\"' sh %f", "/a.pdf", 2), None);
            // A name that only looks like a viewer's.
            assert_eq!(line("evince-previewer %U", "/a.pdf", 2), None);
            assert_eq!(line("", "/a.pdf", 2), None);
            assert_eq!(line("\"evince %U", "/a.pdf", 2), None);
        }

        #[test]
        fn the_program_is_found_behind_env_and_flatpak() {
            assert_eq!(
                line(
                    "env BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/evince_evince.desktop /snap/bin/evince %U",
                    "/a.pdf",
                    4
                )
                .unwrap(),
                "env|BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/evince_evince.desktop|/snap/bin/evince|--page-index=4|file:///a.pdf"
            );
            // Between the marks is what Flatpak hands into the sandbox; the
            // page goes before them.
            assert_eq!(
                line(
                    "/usr/bin/flatpak run --branch=stable --arch=x86_64 --command=evince --file-forwarding org.gnome.Evince @@u %U @@",
                    "/a.pdf",
                    4
                )
                .unwrap(),
                "/usr/bin/flatpak|run|--branch=stable|--arch=x86_64|--command=evince|--file-forwarding|org.gnome.Evince|--page-index=4|@@u|file:///a.pdf|@@"
            );
            assert_eq!(
                line(
                    "flatpak run --file-forwarding org.kde.okular @@ %f @@",
                    "/a.pdf",
                    4
                )
                .unwrap(),
                "flatpak|run|--file-forwarding|org.kde.okular|-p|4|@@|/a.pdf|@@"
            );
            assert_eq!(
                line(
                    "flatpak run --file-forwarding com.example.mupdf @@ %f @@",
                    "/a.pdf",
                    4
                )
                .unwrap(),
                "flatpak|run|--file-forwarding|com.example.mupdf|@@|/a.pdf|@@|4"
            );
            // An address with a page is not a file that can be handed in.
            assert_eq!(
                line(
                    "flatpak run --command=firefox --file-forwarding org.mozilla.firefox @@u %u @@",
                    "/a.pdf",
                    4
                ),
                None
            );
            assert_eq!(line("flatpak run", "/a.pdf", 4), None);
            assert_eq!(line("env A=b", "/a.pdf", 4), None);
        }

        #[test]
        fn the_other_field_codes_are_filled_in_or_dropped() {
            assert_eq!(
                line("okular %i -caption %c %k %U", "/a.pdf", 2).unwrap(),
                "okular|--icon|viewer-icon|-caption|Viewer|/usr/share/applications/viewer.desktop|-p|2|file:///a.pdf"
            );
            assert_eq!(
                line("evince %m %v 100%% %f", "/a.pdf", 2).unwrap(),
                "evince|100%|--page-index=2|/a.pdf"
            );
            let mut plain = entry("evince %i %f");
            plain.icon.clear();
            assert_eq!(
                command(&plain, "/a.pdf", 2).unwrap(),
                ["evince", "--page-index=2", "/a.pdf"]
            );
        }

        #[test]
        fn a_command_line_without_a_place_for_the_file_takes_it_last() {
            assert_eq!(line("zathura", "/a.pdf", 9).unwrap(), "zathura|-P|9|/a.pdf");
            assert_eq!(
                line("firefox --new-window", "/a.pdf", 9).unwrap(),
                "firefox|--new-window|file:///a.pdf#page=9"
            );
            assert_eq!(line("mupdf", "/a.pdf", 9).unwrap(), "mupdf|/a.pdf|9");
        }

        #[test]
        fn a_file_inside_an_argument_is_only_touched_from_outside() {
            assert_eq!(
                line("evince --file=%f", "/a.pdf", 2).unwrap(),
                "evince|--page-index=2|--file=/a.pdf"
            );
            assert_eq!(line("firefox --url=%u", "/a.pdf", 2), None);
            assert_eq!(line("qpdfview --file=%f", "/a.pdf", 2), None);
        }

        #[test]
        fn entries_may_lie_in_a_folder_named_by_their_prefix() {
            assert_eq!(
                places("org.gnome.Evince.desktop"),
                ["org.gnome.Evince.desktop"]
            );
            assert_eq!(
                places("kde-okular-pdf.desktop"),
                [
                    "kde-okular-pdf.desktop",
                    "kde/okular-pdf.desktop",
                    "kde-okular/pdf.desktop"
                ]
            );
        }
    }
}

/// The same for Windows: which arguments its viewers want.
#[cfg_attr(not(windows), allow(dead_code))]
mod shell {
    /// The arguments, quoted as they are to stand on the command line, that
    /// make `program` show `path` at `page` (counted from 1). `None` for a
    /// program that is not known to take a page.
    pub fn arguments(program: &str, path: &str, page: u32) -> Option<String> {
        if path.contains('"') {
            return None;
        }
        let name = program
            .rsplit(['\\', '/'])
            .next()
            .unwrap_or(program)
            .to_lowercase();
        let name = name.strip_suffix(".exe").unwrap_or(&name);
        Some(match name {
            "acrobat" | "acrord32" => format!("/A \"page={page}\" \"{path}\""),
            "pdfxedit" => format!("/A \"page={page}\" \"{path}\""),
            "foxitpdfreader" | "foxitreader" | "foxitpdfeditor" => {
                format!("\"{path}\" /A page={page}")
            }
            "okular" => format!("-p {page} \"{path}\""),
            "msedge" | "chrome" | "firefox" | "brave" | "vivaldi" | "opera" | "librewolf" => {
                format!("\"{}#page={page}\"", file_url(path)?)
            }
            // The portable builds carry their version in the name.
            _ if name.starts_with("sumatrapdf") => format!("-page {page} \"{path}\""),
            _ => return None,
        })
    }

    /// The address of a file on a drive or on a share:
    /// `file:///C:/Users/me/a%20b.pdf`, `file://server/share/a.pdf`.
    pub fn file_url(path: &str) -> Option<String> {
        let (host, rest) = if let Some(share) = path.strip_prefix(r"\\?\UNC\") {
            (true, share)
        } else if let Some(plain) = path.strip_prefix(r"\\?\") {
            (false, plain)
        } else if let Some(share) = path.strip_prefix(r"\\") {
            (true, share)
        } else {
            (false, path)
        };
        let mut url = String::from(if host { "file://" } else { "file:///" });
        if host {
            if rest.is_empty() || rest.starts_with(['\\', '/']) {
                return None;
            }
        } else {
            let mut start = rest.chars();
            let drive = start.next().is_some_and(|c| c.is_ascii_alphabetic());
            if !drive || start.next() != Some(':') || !matches!(start.next(), Some('\\' | '/')) {
                return None;
            }
        }
        for (index, &byte) in rest.as_bytes().iter().enumerate() {
            match byte {
                b'\\' | b'/' => url.push('/'),
                // The colon of the drive.
                b':' if !host && index == 1 => url.push(':'),
                _ if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~') => {
                    url.push(byte as char);
                }
                _ => url.push_str(&format!("%{byte:02X}")),
            }
        }
        Some(url)
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const FILE: &str = r"C:\Users\me\Annual report.pdf";

        #[test]
        fn every_viewer_gets_the_page_its_own_way() {
            let acrobat = r"C:\Program Files\Adobe\Acrobat DC\Acrobat\Acrobat.exe";
            assert_eq!(
                arguments(acrobat, FILE, 7).unwrap(),
                r#"/A "page=7" "C:\Users\me\Annual report.pdf""#
            );
            assert_eq!(
                arguments("AcroRd32.exe", FILE, 7),
                arguments(acrobat, FILE, 7)
            );
            assert_eq!(
                arguments(r"C:\Program Files\SumatraPDF\SumatraPDF.exe", FILE, 7).unwrap(),
                r#"-page 7 "C:\Users\me\Annual report.pdf""#
            );
            assert_eq!(
                arguments(r"D:\Tools\SumatraPDF-3.5.2-64.exe", FILE, 7),
                arguments("sumatrapdf.exe", FILE, 7)
            );
            assert_eq!(
                arguments(
                    r"C:\Program Files\Tracker Software\PDF Editor\PDFXEdit.exe",
                    FILE,
                    7
                )
                .unwrap(),
                r#"/A "page=7" "C:\Users\me\Annual report.pdf""#
            );
            assert_eq!(
                arguments("FoxitPDFReader.exe", FILE, 7).unwrap(),
                r#""C:\Users\me\Annual report.pdf" /A page=7"#
            );
            assert_eq!(
                arguments("okular.exe", FILE, 7).unwrap(),
                r#"-p 7 "C:\Users\me\Annual report.pdf""#
            );
            let edge = r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe";
            for browser in [edge, "chrome.exe", "firefox.exe", "brave.exe"] {
                assert_eq!(
                    arguments(browser, FILE, 7).unwrap(),
                    r#""file:///C:/Users/me/Annual%20report.pdf#page=7""#
                );
            }
        }

        #[test]
        fn unknown_programs_are_left_to_windows() {
            assert_eq!(
                arguments(r"C:\Windows\System32\OpenWith.exe", FILE, 7),
                None
            );
            assert_eq!(arguments("", FILE, 7), None);
            assert_eq!(arguments("notacrobat.exe", FILE, 7), None);
            // A browser cannot be given what has no address.
            assert_eq!(arguments("msedge.exe", r"reports\a.pdf", 7), None);
            // Nothing that would end the quotes early.
            assert_eq!(arguments("acrobat.exe", "C:\\a\" /x \".pdf", 7), None);
        }

        #[test]
        fn files_have_addresses() {
            assert_eq!(
                file_url(r"C:\Users\me\a b.pdf").unwrap(),
                "file:///C:/Users/me/a%20b.pdf"
            );
            assert_eq!(
                file_url(r"d:\x\50% #1 [é].pdf").unwrap(),
                "file:///d:/x/50%25%20%231%20%5B%C3%A9%5D.pdf"
            );
            assert_eq!(
                file_url(r"\\server\share\dir\a.pdf").unwrap(),
                "file://server/share/dir/a.pdf"
            );
            assert_eq!(
                file_url(r"\\?\C:\very\long\a.pdf").unwrap(),
                "file:///C:/very/long/a.pdf"
            );
            assert_eq!(
                file_url(r"\\?\UNC\server\share\a.pdf").unwrap(),
                "file://server/share/a.pdf"
            );
            assert_eq!(file_url(r"a.pdf"), None);
            assert_eq!(file_url(r"C:a.pdf"), None);
            assert_eq!(file_url(r"\\"), None);
            assert_eq!(file_url(""), None);
        }
    }
}

/// Start the viewer of PDFs with `path` at `page` (counted from 1). `false`
/// when that is not possible: the file is then to be opened as any other.
#[cfg(all(unix, not(target_os = "macos")))]
pub fn start_at_page(path: &str, page: u32) -> bool {
    let Some(entry) = linux::viewer() else {
        return false;
    };
    let Some(command) = entry::command(&entry, path, page) else {
        log::debug!("{}: not known to take a page", entry.file);
        return false;
    };
    match linux::start(&command) {
        Ok(()) => true,
        Err(reason) => {
            log::warn!("cannot start {}: {reason}", command[0]);
            false
        }
    }
}

#[cfg(windows)]
pub fn start_at_page(path: &str, page: u32) -> bool {
    use std::os::windows::process::CommandExt;

    let Some(program) = windows::viewer() else {
        return false;
    };
    let Some(arguments) = shell::arguments(&program, path, page) else {
        log::debug!("{program}: not known to take a page");
        return false;
    };
    match std::process::Command::new(&program)
        .raw_arg(arguments)
        .spawn()
    {
        Ok(_) => true,
        Err(e) => {
            log::warn!("cannot start {program}: {e}");
            false
        }
    }
}

#[cfg(not(any(windows, all(unix, not(target_os = "macos")))))]
pub fn start_at_page(_path: &str, _page: u32) -> bool {
    false
}

#[cfg(all(unix, not(target_os = "macos")))]
pub(crate) mod linux {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    use std::path::PathBuf;
    use std::process::{Command, Stdio};
    use std::sync::mpsc;
    use std::time::Duration;

    use super::entry::{self, Entry};

    /// A viewer that does not know its arguments gives up at once; one that
    /// is still running after this long, or has ended well (having handed
    /// the file to a window that was open already), has taken them.
    const TRIAL: Duration = Duration::from_millis(600);
    /// No desktop entry is anywhere near this long.
    const MAX_ENTRY_BYTES: u64 = 1 << 20;

    /// The desktop entry of the program that opens PDFs.
    pub fn viewer() -> Option<Entry> {
        let mut query = Command::new("xdg-mime");
        query
            .args(["query", "default", "application/pdf"])
            .stdin(Stdio::null())
            .stderr(Stdio::null());
        crate::appimage::clean_child(&mut query);
        let asked = query.output().ok()?;
        let id = String::from_utf8(asked.stdout).ok()?;
        let id = id.trim();
        if !id.ends_with(".desktop") || id.contains('/') {
            return None;
        }
        for folder in application_folders() {
            for place in entry::places(id) {
                let file = folder.join(place);
                let Ok(opened) = std::fs::File::open(&file) else {
                    continue;
                };
                let mut text = String::new();
                if opened
                    .take(MAX_ENTRY_BYTES)
                    .read_to_string(&mut text)
                    .is_err()
                {
                    continue;
                }
                return entry::parse(&text, &file.to_string_lossy());
            }
        }
        None
    }

    /// The folders desktop entries are kept in, the user's own first.
    pub fn application_folders() -> Vec<PathBuf> {
        data_folders()
            .into_iter()
            .map(|base| base.join("applications"))
            .collect()
    }

    /// The folders programs share their data in (`$XDG_DATA_DIRS` and its
    /// kin), the user's own first.
    pub fn data_folders() -> Vec<PathBuf> {
        let set = |name: &str| std::env::var_os(name).filter(|value| !value.is_empty());
        let home = set("HOME").map(PathBuf::from);
        let mut bases: Vec<PathBuf> = Vec::new();
        match (set("XDG_DATA_HOME"), &home) {
            (Some(own), _) => bases.push(own.into()),
            (None, Some(home)) => bases.push(home.join(".local/share")),
            (None, None) => {}
        }
        match set("XDG_DATA_DIRS") {
            Some(shared) => bases.extend(std::env::split_paths(&shared)),
            None => bases.extend(["/usr/local/share".into(), "/usr/share".into()]),
        }
        // Where Flatpak and Snap put the entries of their programs, should
        // the session not list these folders.
        if let Some(home) = &home {
            bases.push(home.join(".local/share/flatpak/exports/share"));
        }
        bases.push("/var/lib/flatpak/exports/share".into());
        bases.push("/var/lib/snapd/desktop".into());
        let mut folders: Vec<PathBuf> = Vec::new();
        for base in bases {
            if base.is_absolute() && !folders.contains(&base) {
                folders.push(base);
            }
        }
        folders
    }

    /// Start a viewer and leave it running on its own.
    pub fn start(command: &[String]) -> Result<(), String> {
        let (program, arguments) = command.split_first().ok_or("an empty command")?;
        let mut cmd = Command::new(program);
        cmd.args(arguments)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            // Not to be stopped along with this program from a terminal.
            .process_group(0);
        crate::appimage::clean_child(&mut cmd);
        let mut child = cmd.spawn().map_err(|e| e.to_string())?;
        let (tx, ended) = mpsc::channel();
        let waiting = std::thread::Builder::new()
            .name("viewer".into())
            .spawn(move || {
                let _ = tx.send(child.wait());
            });
        if waiting.is_err() {
            // Nobody waits for it; it runs all the same.
            return Ok(());
        }
        match ended.recv_timeout(TRIAL) {
            Ok(Ok(status)) if !status.success() => Err(format!("it gave up at once ({status})")),
            _ => Ok(()),
        }
    }
}

#[cfg(windows)]
mod windows {
    use windows_sys::Win32::UI::Shell::{AssocQueryStringW, ASSOCF_NONE, ASSOCSTR_EXECUTABLE};

    /// The program Windows starts for a PDF.
    pub fn viewer() -> Option<String> {
        let kind: Vec<u16> = ".pdf\0".encode_utf16().collect();
        let mut program = vec![0u16; 2048];
        let mut length = program.len() as u32;
        // SAFETY: `kind` ends with a zero, and `program` has room for the
        // `length` characters the function is told it may write.
        let result = unsafe {
            AssocQueryStringW(
                ASSOCF_NONE,
                ASSOCSTR_EXECUTABLE,
                kind.as_ptr(),
                std::ptr::null(),
                program.as_mut_ptr(),
                &mut length,
            )
        };
        if result != 0 {
            return None;
        }
        // Up to the zero that ends it. The length that comes back is not
        // to be relied on: not every implementation sets it.
        let end = program.iter().position(|&unit| unit == 0)?;
        let program = String::from_utf16(&program[..end]).ok()?;
        (!program.is_empty()).then_some(program)
    }

    #[cfg(test)]
    mod tests {
        #[test]
        fn windows_can_be_asked_for_the_viewer() {
            // Whatever this computer opens PDFs with, if anything.
            let viewer = super::viewer();
            eprintln!("PDFs are opened with {viewer:?}");
            if let Some(program) = viewer {
                assert!(!program.is_empty() && !program.contains('\0'));
                // Known or not, a program gets arguments or none: no panic.
                let _ = super::super::shell::arguments(&program, r"C:\a b.pdf", 3);
            }
        }
    }
}
