# onionshare

Share and browse directories over Tor, with a graphical interface or in the
terminal:

- **Browse**: file browser for a directory behind an address, for example an
  OnionShare share (`.onion`, over Tor) or a regular web server with a
  directory listing.
- **Share**: publishes a local directory as a Tor onion service, public by
  default. Optionally protected by a password or, strictest, by a Tor client
  auth key; visitors may upload files, and the share can offer a chat for
  everyone connected.

One instance can do both at the same time: share a directory and browse
someone else's share.

Version and changes: see [CHANGELOG.md](CHANGELOG.md).

## Building (Linux)

    sudo apt install tor
    ./build.sh            # or: ./build.sh --check (fmt, clippy and tests first)

The program is then `./onionshare` in this folder. It starts its own Tor
process; a running system Tor is not needed.

## Windows

Download `onionshare-<version>-windows-x86_64.exe` from the GitHub release
(see below), rename it to `onionshare.exe` if you like, and give it a
`tor.exe`: put the `tor` folder's content of the
[Tor Expert Bundle](https://www.torproject.org/download/tor/) next to
`onionshare.exe`, or install Tor Browser to its default place. Double-click
opens the window; in a terminal use `.\onionshare.exe serve …` and
`.\onionshare.exe browse …`. A console window opens next to the program
window, because the same program also serves the terminal.

To build it yourself on Windows, install Rust and run
`cargo build --release`; the program is `target\release\onionshare.exe`.

## Graphical interface

    ./onionshare

Without arguments a window with two tabs opens:

- **Browse**: enter the address, the private key for client-auth shares and
  the download folder, then "Connect". Click a folder to open it; the ⬇ button
  downloads a file. If the server asks for a password, a password field
  appears. If the share allows it, "⬆ Upload file …" uploads into the current
  folder, and a chat panel offers "Join the chat".
- **Share**: choose a directory, tick "Allow uploads", "Offer a chat",
  "Require a password" or "Also require a client auth key" if wanted, then
  "Start sharing". Address, key and the command for the other side can be
  copied. With chat enabled you take part as "host".

The "Tor circuits" button (while sharing, and while browsing with the
program's own Tor) shows the relays of the connection with their countries:
entry, middles, and the rendezvous point where the visitor's and the share's
circuits meet (or the exit for regular addresses). A share also lists the
circuits to its introduction points. The program reads this from its own Tor
process through a control socket in its temporary directory, readable only by
you. Countries come from Tor's GeoIP data.

Everything else works with arguments in the terminal, see `./onionshare --help`.

## Browsing in the terminal

    ./onionshare browse http://….onion/ --key PRIVATE_KEY
    ./onionshare browse https://example.org/files/
    ./onionshare browse ….onion -o ~/Downloads

- `--key`: private client auth key (52 base32 characters), as shown by
  OnionShare or `./onionshare serve`. A protected address cannot be reached
  without it.
- `--socks 127.0.0.1:9050`: use an existing Tor instead of starting one. Cannot
  be combined with `--key`.
- `--tor`: fetch regular domains over Tor too.
- `-o`/`--out`: download directory, otherwise the current directory.
- `--nick NAME`: your name in the chat (default `guest`).

Keys: `↑`/`↓` (or `j`/`k`) select, `Enter` opens a folder or downloads a file,
`←`/`Backspace` goes back one folder, `r` reloads, `q` quits. If the share
offers it, `u` uploads a file (enter its path) into the current folder and `c`
opens the chat (`Esc` goes back to the files). If the server asks
for a password (HTTP basic auth, for example onionserve), an input line appears.

Any page that links its entries below the current folder works: OnionShare,
`./onionshare serve`, onionserve, nginx, Apache, `python3 -m http.server`.
Folders are links ending in `/`. Existing files are never overwritten; the
download is then called `name (1).ext`.

## Sharing in the terminal

    ./onionshare serve ~/share
    ./onionshare serve ~/share --upload --chat
    ./onionshare serve ~/share --password
    ./onionshare serve ~/share --client-auth

The program shows the `.onion` address and the matching `browse` command. Stop
with `Ctrl+C`.

Protection, from the default to the strictest:

1. **Public** (default): anyone who knows the address has access. The address
   is 56 random characters and practically impossible to guess, so only people
   you give it to will find the share.
2. **Password** (`--password`): visitors also need a password you tell them.
3. **Client auth** (`--client-auth`): Tor itself only lets visitors in who have
   the private key the program shows, or a key from a keyshare (see below);
   Tor Browser asks for the key. Can be combined with a password.

The connection itself is always end-to-end encrypted by Tor, with or without
these options.

- The web server only listens on `127.0.0.1` on a random port; it is reachable
  only through Tor.
- Visitors never learn where the share runs: the onion service always uses
  Tor's full anonymous path, and answers carry no IP address, host name, user
  name or local path (errors are logged only locally). A test checks every kind
  of answer for such traces. The "Tor circuits" window is local only; nothing
  of it is sent to anyone.
- The address stays the same across starts (its key is in `.keys/service/`),
  so keys from keyshares keep working. Delete that folder for a new address.
  `--client-auth` creates a new key to hand out on every start.
- Not shared: hidden entries (leading dot) and symlinks that point outside the
  directory.
- After starting it can take a minute or two until the address is reachable.
- `--upload`: visitors may upload files into the shared directory and its
  subfolders. Existing files are never overwritten, hidden names are refused.
  There is no size limit, so anyone with access can fill the disk.
- `--password`: asks (hidden, twice) for a password of at least 8 characters
  that visitors must enter. It protects files, uploads and chat (HTTP basic auth, as in
  onionserve; the user name is ignored). Wrong guesses are answered one at a
  time, each after a second. The password is not printed; tell it to your
  visitors separately.
- `--chat`: a chat for everyone connected, at `/.chat/` (works in Tor Browser
  too, also without JavaScript). Messages are printed in the terminal.

## Chat

Like IRC, a client only sees what is said after it joined. Messages exist only
in the server's memory (the last 200, for the web page and clients catching
up) and are gone when the share stops; nothing is written to disk. There is no
protection against impersonation: anyone can pick any name.

## Keyshare

A public or password share can hand out keys, so the same people later get in
when the share runs with `--client-auth`:

1. The host shares with chat in the graphical interface. The chat panel lists
   who is connected with this program (Tor Browser visitors do not appear).
2. Right-click a name and choose "Keyshare".
3. The guest sees the offer and accepts ("Accept keyshare" in the window,
   `Ctrl+K` in the terminal chat). The guest's program creates its key pair in
   `.keys/` if there is none yet and sends only the public key. The host stores
   it in `.keys/guests/`.
4. From the next start with `--client-auth` on, Tor lets these guests in. The
   guest's program uses its key for this address by itself; `--key` is not
   needed. A share that is already running does not change.

Why this is safe enough: the key does not travel as a chat message but in its
own request from the guest straight to the share, and the share is the host's
own program. Tor makes sure the guest talks to that `.onion` address, and the
connection is end-to-end encrypted. The host only accepts a key from the guest
it offered the keyshare to; that guest proves it with a random session token
only its program knows. Only the public key leaves the guest's computer.

Who has a key is not checked against a person: anyone who is in the chat
under a name can accept an offer made to that name. Offer keyshares only to
people you recognize. To take a key back, delete its file in `.keys/guests/`
and restart the share.

## Data

`.keys/` beside the program (readable only by the owner, ignored by git):

- `client.key`: your own private key for other people's shares
- `known_shares`: addresses that accepted that key
- `service/`: the key of your share's onion address
- `guests/*.auth`: public keys of your guests

`~/.local/state/onionshare/` (or `$XDG_STATE_HOME/onionshare/`, on Windows
`%LOCALAPPDATA%\onionshare\`) holds the Tor data directories `tor-server/`
and `tor-client/`. They are kept so Tor starts faster. The `torrc`, the client
auth files and the port and cookie of Tor's control connection (local only)
live in a temporary directory (`/tmp/onionshare-…`, readable only by the
owner) that is deleted on exit. On Windows, folders in your profile and temp
folder are protected by Windows itself instead of file modes.

## Limitations

- Only single files can be downloaded or uploaded, not whole folders at once.
- Interrupted downloads are not resumed; the partial file is deleted.
- Only one instance per mode runs at a time (Tor locks its data directory).
  `serve` and `browse` can run at the same time.
- In the graphical interface a running Tor start cannot be cancelled, and
  `--socks` exists only in the terminal.
- If the key for a protected address is missing, the browser only reports a
  connection error.
- Keyshares can only be offered in the graphical interface, not by
  `./onionshare serve`.

## Tests

    cargo test
    cargo clippy --all-targets -- -D warnings

## Build pipeline (GitHub Actions)

`.github/workflows/build.yml` runs on every push to `main`, on every pull
request, on version tags (`v…`) and manually via "Run workflow":

- **linux**: `./build.sh --check` (format check, clippy, tests, release build),
  result as the artifact `onionshare-linux-x86_64`.
- **windows**: clippy, tests and release build on Windows, result as the
  artifact `onionshare-windows-x86_64`.
- **release**, only for a tag such as `v0.2.0`: checks that the tag matches the
  version in `Cargo.toml`, then publishes a GitHub release with both programs
  and this version's section of `CHANGELOG.md` as text.

Artifacts are under the run in the "Actions" tab; releases under "Releases"
on the repository page. The Linux file loses its executable bit on download:
`chmod +x onionshare-*-linux-x86_64`.

## Releasing a version

1. Raise `version` in `Cargo.toml` and add a section to `CHANGELOG.md`.
2. Commit, tag and push:

       git commit -am "Release 0.2.0"
       git tag v0.2.0
       git push origin main v0.2.0
