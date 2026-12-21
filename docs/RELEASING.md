# Releasing Anything

How a new version gets from this repository to the people who use it, and
what has to be set up once so that it arrives signed.

- [Making a release](#making-a-release)
- [How installed copies find it](#how-installed-copies-find-it)
- [The update key](#the-update-key) — once, before the first release that
  installed copies should be able to install by themselves
- [Code signing for Windows](#code-signing-for-windows) — once, to be rid of
  the "Windows protected your PC" notice
- [Code signing for macOS](#code-signing-for-macos) — once, to be rid of
  the "Apple could not verify" notice
- [The AppImage](#the-appimage) — nothing to set up; what it is made of
- [What has been tried, and what has not](#what-has-been-tried-and-what-has-not)

Nothing here is required. Without an update key the programs announce new
versions and leave installing them to the user; without a certificate the
Windows programs are unsigned and the application for macOS is signed
without a name; the README says how each is opened all the same.

## Making a release

1. Raise `version` in `Cargo.toml` (the one under `[workspace.package]`),
   run `cargo build` so that `Cargo.lock` follows, and describe the version
   in `CHANGELOG.md` under a heading `## <version>`. The text under that
   heading becomes the "What is new" of the release's page, which is what
   **What's new** in the program opens.
2. Commit, push, and wait for the tests (the *CI* workflow) to pass.
3. Publish, in one of two ways:
   - **Actions → Release → Run workflow**, on `main`, with **Publish as a
     release** ticked. The workflow makes the tag `v<version>` at that
     commit itself.
   - or push the tag: `git tag v0.2.0 && git push origin v0.2.0`. The tag
     has to match the version in `Cargo.toml`.

Run by hand *without* the tick, the workflow builds exactly the same files
and keeps them as the `downloads` artifact of the run, publishing nothing: a
rehearsal, and the way to get a build between releases.

The workflow (`.github/workflows/release.yml`):

| Job | Does |
| --- | --- |
| Check before building | version, tag and changelog agree; the update key and its secret belong together |
| Build for Linux | on Ubuntu 22.04, so that the programs also run on older systems; `.tar.gz`, `.AppImage` and `.deb` |
| Build for Windows | `anything.exe`, `anything-cli.exe` |
| Build for macOS | on a Mac: the programs for Apple's processors and for Intel's, joined into one; `Anything.app`, signed (and notarized, if that is set up), as a `.dmg` and a `.tar.gz` |
| Package and publish | signs the Windows programs, builds the `.zip` and the installer and signs it, writes `SHA256SUMS.txt`, writes and signs `latest.json`, publishes |

A version can be published once. To change a release, raise the version.

## How installed copies find it

An installed Anything asks for two small files:

```
https://github.com/prash-p/anything/releases/latest/download/latest.json
https://github.com/prash-p/anything/releases/latest/download/latest.json.minisig
```

`latest.json` is written by `packaging/release-manifest.py`: the version, the
address of the release's page, and for each download that a program can
install by itself its address, size and SHA-256 — the setup program for
Windows, the archive and the AppImage for Linux, the archive for macOS; a
copy asks for the kind that it came from. `latest.json.minisig` is its
signature, made by `packaging/sign-update.sh`. GitHub sends `latest/download`
on to the newest release that is neither a draft nor a pre-release, so a
release becomes *the* new version the moment it is published.

Two things follow:

- **The releases have to be readable without signing in.** While the
  repository is private they are not, and every installed copy is told "no
  such file": it then says nothing by itself, and **Look now** in the
  settings reports that the server has no such file. Either make the
  repository public, or publish the two files and the downloads somewhere
  else (next point).
- **Another place can be built in.** Set the repository *variable*
  `UPDATE_FEED` (Settings → Secrets and variables → Actions → Variables) to
  the `https` address of `latest.json`, and the programs of the next release
  look there instead. The signature is expected at the same address with
  `.minisig` appended. The description that the workflow writes still points
  at the files of the GitHub release; for other addresses, write it with
  `packaging/release-manifest.py <folder> <version> <https address of the folder>`
  and sign it with `packaging/sign-update.sh`.

Only `https` addresses are fetched, in the description as well as for the
description itself.

## The update key

An installed copy installs a new version only if `latest.json` is signed with
a key it was built with. The signature is a [minisign](https://jedisct1.github.io/minisign/)
signature; the key has two halves:

- the **public** half is in the source, in `packaging/update-key.pub`, and is
  built into the programs;
- the **secret** half signs releases. It is known to the release workflow as
  a secret and should exist nowhere else but in a safe place of yours.

Until the file holds a key, releases are unsigned in this sense, and the
programs built from them announce new versions without installing them.

### Making it

On your own computer, with minisign installed (`apt install minisign`,
`brew install minisign`, `scoop install minisign`):

```sh
minisign -G -p update-key.pub -s update-key.key
```

It asks for a password to protect the secret half with (add `-W` for a key
without one). With minisign 2 or later, add `-E`: the key has to be an
Ed25519 key, which is the kind that the programs check, and from version 2
on minisign makes another kind unless it is asked. Then:

1. Copy the contents of `update-key.pub` (two lines; the second is the key)
   to the end of `packaging/update-key.pub`, and commit that.
2. In the repository's settings — Secrets and variables → Actions → Secrets —
   add
   - `UPDATE_SIGNING_KEY`: the whole contents of `update-key.key`, and
   - `UPDATE_SIGNING_KEY_PASSWORD`: its password, if it has one.
3. Keep `update-key.key` and its password somewhere safe and off this
   computer — a password manager will do — and delete the copy you made it
   in.

From the next release on, the workflow signs `latest.json`, checks the
signature against `packaging/update-key.pub`, and the programs of that
release install later ones by themselves. The workflow refuses to build a
release when only one of the two is there — a key in the file without the
secret, or the other way round — because such a release could not be
updated.

Releases made before the key existed keep announcing new versions; their
users install one release by hand and are set from then on.

### If the key has to be replaced

Whoever has the secret half can make every installed copy install what they
like, so it deserves care; and if it is lost, the installed copies believe
no further release. Both are what the second key is for:
`packaging/update-key.pub` may hold several keys, a line each, and a program
believes a release signed with any of them.

To move from one key to another:

1. Make the new key. Add its public half to `packaging/update-key.pub`,
   *below* the old one, and release — still signed with the old secret.
   Programs from this release on believe both.
2. Some releases later, when few copies older than that are left, put the
   new secret into `UPDATE_SIGNING_KEY`. From then on releases are signed
   with the new key; copies older than step 1 no longer believe them and
   have to be updated by hand once.
3. Later still, remove the old public half from the file.

If the secret is lost or known to someone else, there is no step 1: put a
new key in the file alone, release, and tell users to install that release
by hand. A copy that does not believe a release changes nothing and says so
when asked (**Look now**: "the release is not signed as it should be").

## Code signing for Windows

Unsigned programs make Windows show "Windows protected your PC" before they
run for the first time, and some virus scanners look at them harder. A
signature from a certificate that Windows trusts is what removes the first
and helps with the second. (For a publisher that Windows has not seen
before, the notice can still appear at first, until enough people have run
the program; the signature is what lets that standing build up and carry
over from one version to the next.)

`packaging/windows/sign.sh` signs `anything.exe`, `anything-cli.exe`, the
uninstaller and the installer when the environment names a certificate, and
the release workflow hands it the following. All of them are optional; set
none and nothing is signed.

### A certificate in a signing service — the usual case

The keys of code-signing certificates sold today are not handed out as
files; they stay with a service or on a hardware token. The workflow uses
[jsign](https://ebourg.github.io/jsign/) for these, which knows Azure
Artifact Signing, Azure Key Vault, DigiCert ONE, SSL.com eSigner, AWS KMS,
Google Cloud KMS and others.

| Kind | Name | Value |
| --- | --- | --- |
| variable | `WINDOWS_SIGNING_STORETYPE` | the kind of store, as jsign names it: `TRUSTEDSIGNING`, `AZUREKEYVAULT`, `DIGICERTONE`, `ESIGNER`, `AWS`, `GOOGLECLOUD`, … |
| variable | `WINDOWS_SIGNING_KEYSTORE` | the store: an endpoint, a vault name, a region … |
| variable | `WINDOWS_SIGNING_ALIAS` | the key or certificate in the store |
| secret | `WINDOWS_SIGNING_STOREPASS` | what opens the store |
| variable | `WINDOWS_SIGNING_CERTFILE` | optional: path, in the repository, of a file with the certificate chain, for stores that do not hold it |
| variable | `WINDOWS_SIGNING_TSAURL` | optional: the timestamp server; DigiCert's by default |

What each store wants in these is in jsign's documentation, under the name
of the store.

**Azure Artifact Signing** (formerly Trusted Signing) is the least expensive
way to a certificate that Windows trusts — about 10 USD a month at the time
of writing — but not open to everyone: to organisations in a list of
countries, and to individual developers only in the United States and
Canada. Its
[quickstart](https://learn.microsoft.com/azure/artifact-signing/quickstart)
has the list as it stands; read that before anything else. Elsewhere, a
certificate from a certificate authority that offers signing as a service
is the way, with the store type that jsign has for it. Having made an
account, a certificate profile, and an app registration that holds the role
*Code Signing Certificate Profile Signer* on it:

| Name | Value |
| --- | --- |
| `WINDOWS_SIGNING_STORETYPE` | `TRUSTEDSIGNING` |
| `WINDOWS_SIGNING_KEYSTORE` | the endpoint of the account's region, such as `weu.codesigning.azure.net` |
| `WINDOWS_SIGNING_ALIAS` | `<account name>/<certificate profile name>` |
| `WINDOWS_SIGNING_STOREPASS` | `<tenant id>\|<client id>\|<client secret>` of the app registration, with the bars |

The service adds its own timestamp.

### A certificate in a file

For a certificate that does come with its key in a file (`.pfx` or `.p12`)
— from an organisation's own certificate authority, say — the workflow uses
[osslsigncode](https://github.com/mtrojnar/osslsigncode):

| Kind | Name | Value |
| --- | --- | --- |
| secret | `WINDOWS_CERTIFICATE` | the file, base64-encoded: `base64 -w0 certificate.pfx` |
| secret | `WINDOWS_CERTIFICATE_PASSWORD` | its password |

If both kinds are configured, the signing service is used.

### Trying it

Run the Release workflow by hand without publishing, and look at the
`downloads` artifact: in Windows, the **Digital Signatures** tab of the
properties of `anything-…-setup.exe` and of the programs in the `.zip`
names the certificate and a timestamp. On Linux:

```sh
osslsigncode verify anything-<version>-windows-x64-setup.exe
```

The same can be done without GitHub:

```sh
export WINDOWS_CERTIFICATE="$(base64 -w0 certificate.pfx)" WINDOWS_CERTIFICATE_PASSWORD=…
packaging/windows/package.sh <folder with anything.exe and anything-cli.exe> dist
```

## Code signing for macOS

macOS looks at a downloaded application before it opens it for the first
time. One that Apple has not seen is refused — "Apple could not verify
"Anything" is free of malware" — until its user allows it in System
Settings → Privacy & Security (**Open Anyway**). A second cost of a
signature without a name: macOS ties what a program was allowed (reading
the Documents folder, Full Disk Access) to its signature, and without a
name every version is a different program, so it asks again after each
update.

Both go away with a membership in the Apple Developer Program (99 USD a
year at the time of writing), which is the only source of the certificate
that macOS trusts. It takes two things: the application is *signed* with a
"Developer ID Application" certificate, and *notarized* — sent to Apple,
which looks through it and answers with a ticket that is attached to the
download.

`packaging/macos/sign.sh` does both when the environment says with what,
and the release workflow hands it the following. All are optional; set none
and the application is signed without a name ("ad hoc"), which is the least
that programs for Apple's processors need to run at all.

| Kind | Name | Value |
| --- | --- | --- |
| secret | `MACOS_CERTIFICATE` | the certificate with its key, exported from Keychain Access as a `.p12` file, base64-encoded: `base64 -i certificate.p12` |
| secret | `MACOS_CERTIFICATE_PASSWORD` | the password given when exporting |
| variable | `MACOS_SIGN_IDENTITY` | optional: the name of the certificate, `Developer ID Application: <name> (<team id>)`, if the file holds more than one |
| secret | `MACOS_NOTARY_KEY` | a key for the App Store Connect API (a `.p8` file from App Store Connect → Users and Access → Integrations), base64-encoded |
| variable | `MACOS_NOTARY_KEY_ID` | the id of that key |
| variable | `MACOS_NOTARY_ISSUER` | the issuer id shown on the same page |

With a certificate, the programs are signed with the hardened runtime and a
timestamp (both are conditions for notarizing), then the application, then
the disk image; with the notary key, the application and the disk image are
each sent to Apple and the ticket is attached. The certificate lives in a
keychain of its own for the minutes of signing, which is deleted afterwards.

### Trying it

Run the Release workflow by hand without publishing, and on a Mac look at
what is in the `downloads` artifact:

```sh
codesign -dv --verbose=2 Anything.app     # Authority=Developer ID Application: …
spctl --assess --type execute -v Anything.app   # accepted, source=Notarized Developer ID
xcrun stapler validate anything-<version>-macos-universal.dmg
```

Or without GitHub, on a Mac:

```sh
export MACOS_CERTIFICATE="$(base64 -i certificate.p12)" MACOS_CERTIFICATE_PASSWORD=…
packaging/macos/package.sh <folder with anything and anything-cli> dist
```

## The AppImage

`packaging/linux/appimage.sh` builds a portable
[AnyLinux AppImage](https://github.com/pkgforge-dev/Anylinux-AppImages) from
the same two programs as the archive. The file is called
`anything-<version>-x86_64.AppImage`: without `linux`, as the catalogue of
AppImages asks, since there are AppImages for nothing else.

Packaging runs inside a pinned Arch Linux container
(`ghcr.io/pkgforge-dev/archlinux@sha256:…`) — on Arch Linux natively, or
automatically via `docker`/`podman` on any other Linux host. Inside the
container, a commit- and SHA-256-pinned `quick-sharun.sh` (which itself
SHA-256-verifies `Anylinux-sharun`, `pkgforge-dev/appimagetool`, and
`cross-libc-dlopen`) deploys:

- `anything` and `anything-cli` behind `sharun` (`userland_execve` on the
  bundled dynamic linker, keeping `/proc/self/exe` inside `$APPDIR/bin`
  without setting `LD_LIBRARY_PATH`);
- glibc, `ld-linux`, and the runtime libraries Anything `dlopen`s on X11 and
  Wayland (`libX11`, `libxcb`, `libXcursor`, `libXi`, `libXrender`,
  `libXfixes`, `libXext`, `libXrandr`, `libxkbcommon`, `libxkbcommon-x11`,
  `xkeyboard-config`, `libwayland-client`, `libwayland-egl`,
  `libwayland-cursor`, `libdbus-1` with the `libsystemd` stub,
  `libfontconfig`, and the `libglvnd`/`libvulkan` dispatchers);
- `USE_HOST_DRIVERS=1` (`cross-libc-dlopen` + `gl-fwd`/`egl-fwd`/`gles-fwd`)
  so GPU drivers stay on the host and work across glibc/musl boundaries
  without bundling Mesa/LLVM;
- `uruntime` in front of a **hybrid SquashFS/DwarFS** payload
  (`SQUASHFS_METADATA_SIDECAR=1`): a fixed 128 KiB SquashFS metadata sidecar
  holding `.DirIcon`, `anything.desktop`, and a stub `AppRun` for
  SquashFS-only thumbnailers and desktop integration tools, followed by the
  DwarFS application payload.

To update the pinned packaging toolchain:

1. Pick a commit of `pkgforge-dev/Anylinux-AppImages` for
   `useful-tools/quick-sharun.sh`, compute its `sha256sum`, and update
   `quick_sharun_rev` and `quick_sharun_sha256` in
   `packaging/linux/appimage.sh`.
2. Optionally pull a newer `ghcr.io/pkgforge-dev/archlinux:latest`, inspect
   its digest (`docker inspect --format='{{index .RepoDigests 0}}'`), and
   update `arch_image` in `packaging/linux/appimage.sh`.
3. Rehearse a release without publishing (or run
   `scripts/linux/appimage-test.sh`).

### The catalogue of AppImages

[appimage.github.io](https://appimage.github.io/) lists AppImages, and
finds new ones in the releases of projects by itself. Its worker supports
hybrid SquashFS/DwarFS AppImages: it mounts the 128 KiB SquashFS metadata
sidecar to read `.desktop` and `.DirIcon`, extracts the DwarFS payload with a
pinned `uruntime`, runs `appdir-lint.sh`, and launches the application on an
800×600 Xvfb screen without a network.

Two things the catalogue remarks on are left as they are:

- **No update information.** The image names no place to update from for
  the general tools that update AppImages (`UPINFO` and `self-updater.hook`
  are intentionally omitted); Anything looks for its new versions itself
  (below).
- **A dark window.** The catalogue would like applications to start in a
  light theme unless the desktop asks for a dark one. Anything follows the
  system where the window toolkit can tell what the system wants, which
  under X11 it cannot, and is dark then.

An AppImage carries no signature of its own that anything here checks:
what an installed copy believes is, as for every other download, the
SHA-256 in the signed `latest.json`. Because `uruntime` uses the same ELF
`AI\x02` magic bytes and `appimage_extracted_` naming as `type2-runtime`,
existing installations upgrade in place to the AnyLinux AppImage without
manual steps. Installed copies find the AppImage by what `latest.json` says
it is, not by its name, so the name of the file can change between versions,
as it did with 0.5.0.

## What has been tried, and what has not

- Replacing an installed copy by a newer one, from the click to the new
  version running, has been run on Linux and — the Windows programs under
  Wine — with the Windows installer, against a release served from the same
  computer and signed with a key made for the trial.
- That a Windows computer believes GitHub's certificate through the
  system's own checking, and takes no answer from servers that show a
  certificate it should not accept, is tested on GitHub's Windows machines
  with every push (`the_real_feed_can_be_asked`; the second half only says
  something while those test servers can be reached).
- The AppImage has been made the way the workflow makes it and used on
  Ubuntu 24.04, on a screen that nobody sees (X11): started mounted and
  started unpacking itself, as the application and as the command line
  tool; ticked to start when signing in, which wrote the path of the image;
  and replacing itself by a newer one, from the click to the new version
  running under the old name, both ways, against a release served from the
  same computer and signed with a key made for the trial.
  `scripts/linux/appimage-test.sh` repeats the first half of that with
  every push that changes code, and on the image of every run of the
  Release workflow. **Nobody has used it at a desktop yet**, on Wayland, or
  on another distribution; what it needs there is what the archive needs,
  since the programs in it are the same.
- What the catalogue of AppImages does with an image has been done with
  one of version 0.5.0 on Ubuntu 24.04 without `libxkbcommon-x11` and
  `libxcb-xkb` installed, as on the catalogue's machine: started without a
  network on an Xvfb screen of 800×600, and once more by
  `firejail --noprofile --net=none --appimage`. The window was there within
  the first ten seconds both times, with the two libraries of the image in
  use; the catalogue's `appdir-lint.sh` found nothing that fails an image,
  its check of the file's name nothing at all, and its
  `check-screenshot.sh` only the dark window named under
  [The catalogue of AppImages](#the-catalogue-of-appimages). The program of
  version 0.4.2, with `libxkbcommon-x11` hidden from it, ends there with
  "Library libxkbcommon-x11.so could not be loaded", as it did for the
  catalogue. It has **not** been run on the catalogue's own machine, which
  only its pull request can do, and nothing was tried with the libraries of
  the image under Wayland, where the X11 ones are not asked for.
- Signing with a certificate from a file has been run with a self-made
  certificate: both programs, the uninstaller inside the installer, and the
  installer, with a timestamp, all verified afterwards.
- On macOS nothing has been tried by a person at a Mac: everything there
  runs on GitHub's Macs, with every push that changes code — macOS 15 on
  an Intel processor and macOS 26 on one of Apple's. Besides the tests,
  the application is put together as a release puts it together, its
  disk image opened and the application copied out of it, and then used
  through the screen: the window, the menus, the icon in the menu bar,
  the shortcut, opening and revealing results, the system's dialog for
  choosing a folder, starting when signing in (the launch agent that the
  settings write is handed to `launchd`), quitting
  (`scripts/mac/window-test.sh`).
- Replacing an installed application on a Mac by a newer one, from the
  click to the new version running, runs there as well
  (`scripts/mac/update-test.sh`): against a release served from the same
  machine over `https`, signed with a key made for the trial.
- Signing the Mac application with a certificate from a file runs there
  with a self-made certificate: the programs, the application and the disk
  image, with the hardened runtime and a timestamp, and the keychains of
  the machine as they were afterwards.
- **Signing with a Developer ID certificate and notarizing have not been
  run.** No membership in the Apple Developer Program was at hand. The
  calls to `notarytool` and `stapler` in `packaging/macos/sign.sh` are
  written from Apple's documentation. Expect to look at the log of the
  first run, and rehearse without publishing.
- What macOS asks its user cannot be tried on those machines: the question
  before a downloaded application is opened for the first time (only that
  `spctl` turns an application without a certificate away, as the README
  says it would), and the questions about reading Documents, Desktop and
  Downloads.
- **Signing through a signing service has not been run.** The call to jsign
  in `packaging/windows/sign.sh` is written from jsign's documentation; no
  account with such a service was at hand. Expect to look at the log of the
  first run, and rehearse without publishing.
- Releases used to be proposed to winget, Microsoft's catalogue of
  programs for Windows, by a last job of this workflow: from 0.3.0 (pull
  request 498268 of microsoft/winget-pkgs) to 0.9.2. That was given up at
  0.9.3. A proposal goes through a copy (fork) of the catalogue in the
  proposing account, the catalogue changes by the hour, and once the copy
  had fallen behind, wingetcreate would not propose from it ("Unable to
  create a reference to the forked repository"). What the catalogue has
  stays there. winget installs by running the setup program, so a copy it
  installed is offered new versions in the program like any other copy
  the setup program installed. The secret `WINGET_TOKEN` is not read any
  more.
- Version 0.3.0 was the first release published by this workflow, without
  an update key and without certificates. The steps up to the publishing
  itself run with every rehearsal — the job for macOS among them, whose two
  builds take about half an hour together.
