//! What a release says about itself, and whether to believe it.
//!
//! Every release publishes a small description of itself, `latest.json`:
//!
//! ```json
//! {
//!   "product": "anything",
//!   "version": "0.3.0",
//!   "notes": "https://…/releases/tag/v0.3.0",
//!   "packages": [
//!     { "platform": "windows-x86_64", "kind": "installer",
//!       "url": "https://…/anything-0.3.0-windows-x64-setup.exe",
//!       "size": 9437184, "sha256": "…" }
//!   ]
//! }
//! ```
//!
//! and next to it `latest.json.minisig`, a [minisign] signature over those
//! very bytes. A program that was built with the public half of the signing
//! key believes a description only with that signature, and a download only
//! when it has the size and the SHA-256 that the description gives. A
//! program built without a key believes nothing but the version number, and
//! does nothing with it but say so.
//!
//! [minisign]: https://jedisct1.github.io/minisign/

use std::fmt;

use minisign_verify::{PublicKey, Signature};

/// The `product` of a description that is meant for this program.
pub const PRODUCT: &str = "anything";
/// No description is longer than this.
pub const MANIFEST_LIMIT: u64 = 256 * 1024;
/// No signature is longer than this.
pub const SIGNATURE_LIMIT: u64 = 8 * 1024;
/// No download is larger than this, whatever a description says.
pub const PACKAGE_LIMIT: u64 = 1024 * 1024 * 1024;

/// A version of the program: three numbers, as in `1.4.0`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Version(pub u32, pub u32, pub u32);

impl Version {
    /// Exactly three numbers with dots between them. Releases that are not
    /// numbered so (previews, for one) are not for the updater.
    pub fn parse(text: &str) -> Option<Version> {
        let mut numbers = text.split('.').map(|part| {
            let plain =
                !part.is_empty() && part.len() <= 9 && part.bytes().all(|b| b.is_ascii_digit());
            if plain {
                part.parse::<u32>().ok()
            } else {
                None
            }
        });
        let version = Version(numbers.next()??, numbers.next()??, numbers.next()??);
        match numbers.next() {
            None => Some(version),
            Some(_) => None,
        }
    }

    /// The version of this program.
    pub fn current() -> Version {
        Version::parse(env!("CARGO_PKG_VERSION")).expect("the version of this program")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.0, self.1, self.2)
    }
}

/// What kind of file a download is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// The setup program for Windows.
    Installer,
    /// An archive: for Linux the programs with their `install.sh`, for a
    /// Mac the application.
    Archive,
    /// The AppImage for Linux.
    AppImage,
    /// The AnyLinux AppImage for Linux (bundled C library and graphics stack).
    AnyLinuxAppImage,
}

impl Kind {
    fn parse(text: &str) -> Option<Kind> {
        match text {
            "installer" => Some(Kind::Installer),
            "archive" => Some(Kind::Archive),
            "appimage" => Some(Kind::AppImage),
            "anylinux-appimage" => Some(Kind::AnyLinuxAppImage),
            _ => None,
        }
    }
}

/// One download of a release.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Package {
    /// The system it is for, such as `windows-x86_64`.
    pub platform: String,
    pub kind: Kind,
    pub url: String,
    pub size: u64,
    pub sha256: [u8; 32],
}

/// A release, as far as it is believed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Release {
    pub version: Version,
    /// Where to read what is new. Only from a signed description.
    pub notes: Option<String>,
    /// The downloads. Only from a signed description.
    pub packages: Vec<Package>,
}

impl Release {
    /// The download for a system, if the release has one of that kind.
    pub fn package_for(&self, platform: &str, kind: Kind) -> Option<&Package> {
        self.packages
            .iter()
            .find(|package| package.platform == platform && package.kind == kind)
    }
}

/// Why a description is not believed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FeedError {
    /// It is not signed with the key of this program.
    Signature(String),
    /// It does not say what a description has to say.
    Format(String),
}

impl fmt::Display for FeedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FeedError::Signature(why) => {
                write!(f, "the release is not signed as it should be ({why})")
            }
            FeedError::Format(why) => write!(f, "the release is not described as expected ({why})"),
        }
    }
}

/// The keys that releases may be signed with, from text in the form of
/// minisign public key files: a key to a line. The remark that minisign
/// writes above a key, empty lines and lines that start with `#` are passed
/// over. No key at all is how a build without a key is made; more than one
/// is how a key is replaced by another, with both believed for a while.
pub fn parse_keys(text: &str) -> Result<Vec<PublicKey>, String> {
    text.lines()
        .map(str::trim)
        .filter(|line| {
            !line.is_empty() && !line.starts_with('#') && !line.starts_with("untrusted comment:")
        })
        .map(|line| PublicKey::from_base64(line).map_err(|e| e.to_string()))
        .collect()
}

/// The keys this program was built with, if it was built with any. They
/// are in the file `packaging/update-key.pub` of the source.
pub fn built_in_keys() -> Vec<PublicKey> {
    match parse_keys(include_str!("../../../../packaging/update-key.pub")) {
        Ok(keys) => keys,
        Err(e) => {
            // A test of this module keeps such a file from being released.
            log::error!("the update key of this build is not a key: {e}");
            Vec::new()
        }
    }
}

/// An address that may be fetched: `https` and nothing odd in it.
pub fn is_https(url: &str) -> bool {
    url.len() <= 2048
        && url.len() > "https://".len()
        && url.starts_with("https://")
        && url.bytes().all(|b| b.is_ascii_graphic())
}

/// Read a description. With keys, `signature` must be a signature of
/// exactly these bytes by one of them; without (`None`), only the version
/// is taken from the description.
pub fn read_release(
    manifest: &[u8],
    signed: Option<(&[PublicKey], &str)>,
) -> Result<Release, FeedError> {
    if let Some((keys, signature)) = signed {
        let signature =
            Signature::decode(signature).map_err(|e| FeedError::Signature(e.to_string()))?;
        // Signatures of the old kind, over the bytes themselves instead of
        // their hash, are not made by the release and not accepted.
        let mut refused = "there is no key to check it with".to_string();
        let mut accepted = false;
        for key in keys {
            match key.verify(manifest, &signature, false) {
                Ok(()) => {
                    accepted = true;
                    break;
                }
                Err(e) => refused = e.to_string(),
            }
        }
        if !accepted {
            return Err(FeedError::Signature(refused));
        }
    }
    let format = |why: &str| FeedError::Format(why.to_string());
    let value: serde_json::Value =
        serde_json::from_slice(manifest).map_err(|_| format("it is not JSON"))?;
    if value.get("product").and_then(|v| v.as_str()) != Some(PRODUCT) {
        return Err(format("it is for another program"));
    }
    let version = value
        .get("version")
        .and_then(|v| v.as_str())
        .and_then(Version::parse)
        .ok_or_else(|| format("it names no version"))?;
    let mut release = Release {
        version,
        notes: None,
        packages: Vec::new(),
    };
    if signed.is_none() {
        return Ok(release);
    }
    release.notes = value
        .get("notes")
        .and_then(|v| v.as_str())
        .filter(|url| is_https(url))
        .map(str::to_string);
    let packages = value.get("packages").and_then(|v| v.as_array());
    for package in packages.into_iter().flatten() {
        // Kinds of downloads that a later version may add are passed over.
        if let Some(package) = read_package(package) {
            release.packages.push(package);
        }
    }
    Ok(release)
}

fn read_package(value: &serde_json::Value) -> Option<Package> {
    let text = |name: &str| value.get(name).and_then(|v| v.as_str());
    let url = text("url").filter(|url| is_https(url))?;
    let size = value.get("size").and_then(|v| v.as_u64())?;
    if size == 0 || size > PACKAGE_LIMIT {
        return None;
    }
    Some(Package {
        platform: text("platform")?.to_string(),
        kind: Kind::parse(text("kind")?)?,
        url: url.to_string(),
        size,
        sha256: parse_sha256(text("sha256")?)?,
    })
}

fn parse_sha256(hex: &str) -> Option<[u8; 32]> {
    let hex = hex.as_bytes();
    if hex.len() != 64 {
        return None;
    }
    let digit = |b: u8| (b as char).to_digit(16).map(|d| d as u8);
    let mut hash = [0u8; 32];
    for (byte, pair) in hash.iter_mut().zip(hex.chunks_exact(2)) {
        *byte = digit(pair[0])? << 4 | digit(pair[1])?;
    }
    Some(hash)
}

#[cfg(test)]
pub mod testing {
    //! Releases for the tests, signed with a key made on the spot.

    use minisign::KeyPair;
    use minisign_verify::PublicKey;
    use sha2::{Digest, Sha256};

    pub struct Signer {
        pair: KeyPair,
    }

    impl Signer {
        pub fn new() -> Signer {
            Signer {
                pair: KeyPair::generate_unencrypted_keypair().unwrap(),
            }
        }

        /// The public key, as the program holds it.
        pub fn key(&self) -> PublicKey {
            PublicKey::from_base64(&self.pair.pk.to_base64()).unwrap()
        }

        /// The public key as a key file.
        pub fn key_file(&self) -> String {
            self.pair.pk.to_box().unwrap().into_string()
        }

        pub fn sign(&self, data: &[u8]) -> String {
            minisign::sign(None, &self.pair.sk, data, Some("a release"), None)
                .unwrap()
                .into_string()
        }
    }

    pub fn sha256_hex(data: &[u8]) -> String {
        Sha256::digest(data)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    /// A description of a release with one download for each system.
    pub fn manifest(version: &str, base: &str, installer: &[u8], archive: &[u8]) -> Vec<u8> {
        serde_json::to_vec_pretty(&serde_json::json!({
            "product": "anything",
            "version": version,
            "published": "2026-12-03",
            "notes": format!("{base}/notes/{version}"),
            "packages": [
                {
                    "platform": "windows-x86_64", "kind": "installer",
                    "url": format!("{base}/anything-{version}-setup.exe"),
                    "size": installer.len(), "sha256": sha256_hex(installer),
                },
                {
                    "platform": "linux-x86_64", "kind": "archive",
                    "url": format!("{base}/anything-{version}.tar.gz"),
                    "size": archive.len(), "sha256": sha256_hex(archive),
                },
                {
                    "platform": "linux-x86_64", "kind": "appimage",
                    "url": format!("{base}/anything-{version}.AppImage"),
                    "size": archive.len(), "sha256": sha256_hex(archive),
                },
                {
                    "platform": "linux-x86_64", "kind": "anylinux-appimage",
                    "url": format!("{base}/anything-{version}-anylinux.AppImage"),
                    "size": archive.len(), "sha256": sha256_hex(archive),
                },
                // One download for both kinds of Mac.
                {
                    "platform": "macos-aarch64", "kind": "archive",
                    "url": format!("{base}/anything-{version}-macos.tar.gz"),
                    "size": archive.len(), "sha256": sha256_hex(archive),
                },
                {
                    "platform": "macos-x86_64", "kind": "archive",
                    "url": format!("{base}/anything-{version}-macos.tar.gz"),
                    "size": archive.len(), "sha256": sha256_hex(archive),
                },
            ],
        }))
        .unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::testing::*;
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(Version::parse("0.2.0"), Some(Version(0, 2, 0)));
        assert_eq!(Version::parse("12.0.345"), Some(Version(12, 0, 345)));
        for odd in [
            "",
            "1",
            "1.2",
            "1.2.3.4",
            "1.2.x",
            "1..3",
            ".1.2",
            "1.2.3-beta",
            "v1.2.3",
            "1.2.+3",
            " 1.2.3",
            "1.2.3 ",
            "1.2.99999999999",
            "-1.2.3",
        ] {
            assert_eq!(Version::parse(odd), None, "{odd:?}");
        }
        assert!(Version(0, 10, 0) > Version(0, 9, 9));
        assert!(Version(1, 0, 0) > Version(0, 99, 99));
        assert!(Version(0, 2, 1) > Version(0, 2, 0));
        assert_eq!(Version(0, 2, 10).to_string(), "0.2.10");
        // The version of this program is one.
        assert_eq!(Version::current().to_string(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn the_key_of_this_build_is_a_key_or_none() {
        // A key file that is not a key would make a release that believes
        // no update at all; rather no release.
        parse_keys(include_str!("../../../../packaging/update-key.pub")).unwrap();
    }

    #[test]
    fn key_files() {
        let signer = Signer::new();
        let file = signer.key_file();
        assert!(file.starts_with("untrusted comment:"));
        assert_eq!(parse_keys(&file).unwrap().len(), 1);
        // The key alone, and with remarks around it.
        let key = file.lines().nth(1).unwrap();
        assert_eq!(parse_keys(key).unwrap().len(), 1);
        assert_eq!(
            parse_keys(&format!("# the key\n\n{key}\n")).unwrap().len(),
            1
        );
        // No key.
        assert!(parse_keys("").unwrap().is_empty());
        assert!(parse_keys("# no key yet\n\n").unwrap().is_empty());
        // Two: the files of both, one after the other.
        let other = Signer::new().key_file();
        assert_eq!(
            parse_keys(&format!("{file}\n# the next\n{other}"))
                .unwrap()
                .len(),
            2
        );
        // Not a key, alone or among keys.
        assert!(parse_keys("certainly not a key").is_err());
        assert!(parse_keys(&format!("{key}\nnot a key")).is_err());
    }

    #[test]
    fn any_of_the_keys_will_do() {
        let (old, new) = (Signer::new(), Signer::new());
        let manifest = manifest("0.3.0", "https://example.org/d", b"setup", b"archive");
        let both = [old.key(), new.key()];
        for signer in [&old, &new] {
            let signature = signer.sign(&manifest);
            assert!(read_release(&manifest, Some((&both[..], &signature))).is_ok());
        }
        // A third key is none of them, and no keys believe nothing.
        let signature = Signer::new().sign(&manifest);
        assert!(matches!(
            read_release(&manifest, Some((&both[..], &signature))),
            Err(FeedError::Signature(_))
        ));
        let signature = old.sign(&manifest);
        assert!(matches!(
            read_release(&manifest, Some((&[][..], &signature))),
            Err(FeedError::Signature(_))
        ));
    }

    #[test]
    fn a_release_that_is_not_signed_by_the_key_is_refused() {
        let signer = Signer::new();
        let manifest = manifest("0.3.0", "https://example.org/d", b"setup", b"archive");
        let signature = signer.sign(&manifest);
        let key = signer.key();
        let refused = |manifest: &[u8], key: &PublicKey, signature: &str| {
            matches!(
                read_release(manifest, Some((std::slice::from_ref(key), signature))),
                Err(FeedError::Signature(_))
            )
        };
        // Another key.
        assert!(refused(&manifest, &Signer::new().key(), &signature));
        // The signature of something else.
        let other = signer.sign(b"something else");
        assert!(refused(&manifest, &key, &other));
        // No signature to speak of.
        assert!(refused(&manifest, &key, ""));
        assert!(refused(&manifest, &key, "<html>Not found</html>"));
        // One byte changed, anywhere.
        for at in (0..manifest.len()).step_by(7) {
            let mut changed = manifest.clone();
            changed[at] ^= 1;
            assert!(refused(&changed, &key, &signature), "byte {at}");
        }
        // A signature changed.
        let mut lines: Vec<String> = signature.lines().map(str::to_string).collect();
        lines[2] = "trusted comment: another release".to_string();
        assert!(refused(&manifest, &key, &lines.join("\n")));
        // And unchanged, it is accepted.
        assert!(read_release(&manifest, Some((&[key][..], &signature))).is_ok());
    }

    #[test]
    fn signatures_of_the_old_kind_are_refused() {
        // Made by `minisign -S -l`, which signs the bytes themselves.
        let key = parse_keys(include_str!("fixtures/key.pub")).unwrap();
        let manifest = include_bytes!("fixtures/latest.json");
        let old = include_str!("fixtures/latest.json.legacy.minisig");
        assert!(matches!(
            read_release(manifest, Some((key.as_slice(), old))),
            Err(FeedError::Signature(_))
        ));
    }

    #[test]
    fn what_minisign_itself_signs_is_accepted() {
        // The files are made by the script that makes a release, with the
        // minisign program; see fixtures/README.
        let key = parse_keys(include_str!("fixtures/key.pub")).unwrap();
        let manifest = include_bytes!("fixtures/latest.json");
        let signature = include_str!("fixtures/latest.json.minisig");
        let release = read_release(manifest, Some((key.as_slice(), signature))).unwrap();
        assert_eq!(release.version, Version(9, 8, 7));
        let installer = release
            .package_for("windows-x86_64", Kind::Installer)
            .unwrap();
        assert_eq!(
            installer.url,
            "https://example.org/downloads/v9.8.7/anything-9.8.7-windows-x64-setup.exe"
        );
        assert_eq!(installer.size, 19);
        let archive = release.package_for("linux-x86_64", Kind::Archive).unwrap();
        assert_eq!(
            archive.url,
            "https://example.org/downloads/v9.8.7/anything-9.8.7-linux-x86_64.tar.gz"
        );
        assert_eq!(
            release.notes.as_deref(),
            Some("https://example.org/notes/v9.8.7")
        );
    }

    #[test]
    fn a_system_may_have_downloads_of_more_than_one_kind() {
        let signer = Signer::new();
        let manifest = manifest("0.3.0", "https://example.org/d", b"setup", b"archive");
        let signature = signer.sign(&manifest);
        let release = read_release(&manifest, Some((&[signer.key()][..], &signature))).unwrap();
        let url = |kind| {
            release
                .package_for("linux-x86_64", kind)
                .map(|package| package.url.as_str())
        };
        assert_eq!(
            url(Kind::Archive),
            Some("https://example.org/d/anything-0.3.0.tar.gz")
        );
        assert_eq!(
            url(Kind::AppImage),
            Some("https://example.org/d/anything-0.3.0.AppImage")
        );
        assert_eq!(
            url(Kind::AnyLinuxAppImage),
            Some("https://example.org/d/anything-0.3.0-anylinux.AppImage")
        );
        assert_eq!(url(Kind::Installer), None);
        assert!(release
            .package_for("windows-x86_64", Kind::AppImage)
            .is_none());
    }

    #[test]
    fn without_a_key_only_the_version_is_taken() {
        let manifest = manifest("0.3.0", "https://example.org/d", b"setup", b"archive");
        let release = read_release(&manifest, None).unwrap();
        assert_eq!(
            release,
            Release {
                version: Version(0, 3, 0),
                notes: None,
                packages: Vec::new(),
            }
        );
    }

    #[test]
    fn descriptions_that_say_too_little() {
        let read = |text: &str| read_release(text.as_bytes(), None);
        let format = |text: &str| matches!(read(text), Err(FeedError::Format(_)));
        assert!(format(""));
        assert!(format("<html>Not found</html>"));
        assert!(format("[]"));
        assert!(format("{}"));
        assert!(format(r#"{"version": "0.3.0"}"#));
        assert!(format(r#"{"product": "something", "version": "0.3.0"}"#));
        assert!(format(r#"{"product": "anything"}"#));
        assert!(format(r#"{"product": "anything", "version": 3}"#));
        assert!(format(
            r#"{"product": "anything", "version": "0.3.0-beta"}"#
        ));
        assert!(read(r#"{"product": "anything", "version": "0.3.0"}"#).is_ok());
    }

    #[test]
    fn downloads_that_cannot_be_used_are_passed_over() {
        let signer = Signer::new();
        let good = serde_json::json!({
            "platform": "linux-x86_64", "kind": "archive",
            "url": "https://example.org/a.tar.gz", "size": 10, "sha256": "ab".repeat(32),
        });
        let with = |name: &str, value: serde_json::Value| {
            let mut package = good.clone();
            package[name] = value;
            package
        };
        let without = |name: &str| {
            let mut package = good.clone();
            package.as_object_mut().unwrap().remove(name);
            package
        };
        let manifest = serde_json::to_vec(&serde_json::json!({
            "product": "anything",
            "version": "1.0.0",
            "notes": "http://example.org/not-safe",
            "packages": [
                with("url", "http://example.org/a.tar.gz".into()),
                with("url", "ftp://example.org/a.tar.gz".into()),
                with("url", "https://example.org/a b".into()),
                with("url", "file:///etc/passwd".into()),
                with("kind", "something new".into()),
                with("size", 0u64.into()),
                with("size", (PACKAGE_LIMIT + 1).into()),
                with("size", "10".into()),
                with("size", (-10i64).into()),
                with("sha256", "ab".repeat(31).into()),
                with("sha256", "xy".repeat(32).into()),
                with("sha256", 5u64.into()),
                without("platform"),
                without("sha256"),
                serde_json::Value::from("not a package"),
                with("platform", "windows-x86_64".into()),
            ],
        }))
        .unwrap();
        let signature = signer.sign(&manifest);
        let release = read_release(&manifest, Some((&[signer.key()][..], &signature))).unwrap();
        assert_eq!(release.notes, None);
        assert_eq!(release.packages.len(), 1);
        assert_eq!(release.packages[0].platform, "windows-x86_64");
        assert_eq!(release.packages[0].sha256, [0xab; 32]);
    }

    #[test]
    fn addresses() {
        assert!(is_https("https://example.org/a"));
        assert!(!is_https("https://"));
        assert!(!is_https("http://example.org/a"));
        assert!(!is_https("HTTPS://example.org/a"));
        assert!(!is_https("https://example.org/a\nb"));
        assert!(!is_https(" https://example.org/a"));
        assert!(!is_https(&format!(
            "https://example.org/{}",
            "a".repeat(2100)
        )));
    }
}
