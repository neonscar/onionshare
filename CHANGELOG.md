# Changelog

Versions follow [Semantic Versioning](https://semver.org/). Before 1.0 a new
feature or a change in behavior raises the middle number (0.x.0), a bug fix the
last one (0.x.y). The version lives in `Cargo.toml`; `./onionshare -V` shows it.

## 0.2.1

- Fixed: a chat test failed now and then (first seen on Windows) because it
  expected two clients that join at the same moment in a fixed order. The
  participant list itself was right: it is ordered by joining time.

## 0.2.0

- The version is shown in the window title and at the bottom of the window.
- Windows: the app is built for Windows. It looks for `tor.exe` next to
  `onionshare.exe`, in `PATH` and in Tor Browser's default folders; Tor's
  data lives in `%LOCALAPPDATA%\onionshare`. File names with `\` or `:` in a
  URL are refused there.
- Tor's control connection (for "Tor circuits") is now a local TCP port with
  cookie authentication instead of a Unix socket, so it works on Windows too.
- The build pipeline also builds and tests on Windows. Pushing a tag such as
  `v0.2.0` publishes a GitHub release with the Linux and Windows binaries.

## 0.1.1

- Fixed: sharing failed with "Permissions on directory … are too permissive"
  when `.keys/service` or another key folder already existed with a looser
  mode, for example from an older run or a copy. Such folders are now set to
  owner-only (0700) before every start.

## 0.1.0

First version.

- Graphical interface by default (`./onionshare`), everything also in the
  terminal (`./onionshare serve`, `./onionshare browse`).
- Browse: file browser for directories behind an address, `.onion` over Tor
  (with client auth keys and passwords) or regular web servers with a
  directory listing. Compatible with OnionShare and onionserve.
- Share: a local directory as a Tor onion service. Public by default,
  optionally with a password (`--password`) and, strictest, Tor client auth
  (`--client-auth`). The onion address stays the same across starts.
- Uploads into a share (`--upload`) and an IRC-like chat for everyone
  connected (`--chat`), kept only in memory.
- Keyshare in the chat: the host offers it to a guest, who then gets in later
  with client auth without entering a key. Keys live in `.keys/`.
- "Tor circuits" window: relays of the connection with their countries.
- Visitors never learn the host's IP address, host name, user name or local
  paths; a test checks every kind of answer.
- `build.sh` and a GitHub Actions pipeline (format, clippy, tests, release
  build).
