# VardeNet

A store-and-forward network layer above the [VardeFM](https://github.com/notepid/vardeFM)
modem. A Winlink program connects to VardeNet as it would to the modem, and VardeNet
carries its session to a station several radio hops away.

Status: first version. It has run on VardeFM's simulated FM link, not yet on the air.

```
Winlink program -- VardeNet A ~~radio~~ VardeNet B ~~radio~~ VardeNet C -- Winlink gateway
                   (VARA TCP)   session 1            session 2            (VARA TCP)
```

A session between two stations is a virtual circuit. Its bytes are cut into frames, and
the frames move one hop at a time in short, ordinary VardeFM sessions between
neighbouring nodes. Each node keeps a frame until the next one has confirmed it holds it.
A relay with one radio finishes with one neighbour, then calls the next; a relay with
[several radios](#several-radios) works on all of them at once. VardeFM's own digipeating
is not used, and VardeFM needs no changes.

- No limit on the number of hops.
- Each hop has its own error correction and its own speed.
- **Every station on the path runs VardeNet, both ends included.** A plain VardeFM
  station can still be called directly (see [Direct calls](#direct-calls)).
- It is a relayed live session, not a mailbox: both ends must be on the air.

## Install

Download the archive for your computer from the
[releases page](https://github.com/notepid/vardeNet/releases):

| Computer | Archive |
|---|---|
| Windows, 64-bit | `windows_amd64` |
| Linux PC, 64-bit (`uname -m` says `x86_64`) | `linux_amd64` |
| Raspberry Pi with 64-bit Raspberry Pi OS (`aarch64`) | `linux_arm64` |
| Raspberry Pi with 32-bit Raspberry Pi OS (`armv7l`) | `linux_armv7` |
| Mac with Apple Silicon | `darwin_arm64` |
| Mac with Intel processor | `darwin_amd64` |

Each archive holds the `vardenet` program, this README, the example configuration and
the licenses. The Linux ones also hold a systemd unit (`systemd/vardenet.service`). The
program needs nothing installed besides itself. Linux needs Debian 12 / Raspberry Pi OS
Bookworm / Ubuntu 22.04 or newer, macOS version 11 or newer. The programs are not
code-signed: Windows may ask before it runs one ("More info", then "Run anyway"), and
macOS needs `xattr -d com.apple.quarantine vardenet` after a download in a browser.

`checksums.txt` on the release page has the SHA-256 of every archive.

Or build it from source with a Rust toolchain: `cargo build --release`.

## Set up a node

1. Run the modem as before: `vardefm modem ...` (ports 8300 and 8301).
2. Write `vardenet.toml` (see [`examples/`](examples)):

   ```toml
   node = "LA2T-7"            # this node's own call sign on the air

   [net.LA2TNET]
   file = "la2tnet.toml"
   ```

   and the net's map, the same file at every node of the net:

   ```toml
   # Nodes that hear each other, as chains.
   links = [
     "LA1AAA-7 - LA2T-7 - LA3DDD-7",
     "LA2T-7 - LA5XYZ-7",
   ]

   # The call signs the programs use, and the node each one sits behind.
   [stations]
   "LA1AAA"  = "LA1AAA-7"
   "LA2T-10" = "LA3DDD-7"
   ```

3. Run `vardenet run`, and point the Winlink program at port **8400** where it had 8300.

The node's call sign must differ from the program's, so give it its own SSID. The program
may register at most four call signs with `MYCALL`: the modem takes five, and the node
needs one.

To call through the net, the program connects as usual. A target listed under
`[stations]` is routed by itself:

```
CONNECT LA1AAA LA2T-10
```

Naming the net as the "digipeater" does the same, and picks the net when a node is in
more than one:

```
CONNECT LA1AAA LA2T-10 VIA LA2TNET
```

Keep net names call-sign shaped (3 to 7 letters and digits, such as `LA2TNET`), because
programs check what is typed into the VIA field. VardeNet itself also takes `_` and `-`,
up to 9 characters.

### Commands

| Command | |
|---|---|
| `vardenet run [--config FILE] [--quiet]` | Run the node. |
| `vardenet check [--config FILE]` | Check the configuration and print the net as this node understands it. |
| `vardenet route CALL [--net NAME] [--from NODE]` | Print the path to a station or node. |

The configuration file defaults to `vardenet.toml` in the current folder. Other settings:
`listen = "127.0.0.1:8400"` (the data port is one higher), `modem = "127.0.0.1:8300"`,
and a `[timers]` table (`linger`, `setup`, `stall`, `idle`, in seconds; see the example).

### Several radios

A node may have several radios, each on its own VardeFM modem. Give every modem a name,
and say which one reaches which neighbour
(see [`examples/two-radios.toml`](examples/two-radios.toml)):

```toml
node = "LA2T-7"
direct = "vhf"                         # the modem for direct calls

[modem.vhf]
address = "127.0.0.1:8300"
[modem.uhf]
address = "127.0.0.1:8310"             # data port 8311: leave a gap between modems

[net.LA2TNET]
file = "la2tnet.toml"
modem = "vhf"                          # this net's neighbours are on this modem ...
neighbours = { "LA3DDD-7" = "uhf" }    # ... except these
```

- The net file does not change. It is the same at every node, and which radio a node uses
  for a neighbour is that node's own business. The two nodes of a link must of course use
  radios on the same frequency for each other.
- A net without `modem` uses the first modem in the file. So does `direct` when it is left
  out. Write `direct` above the first `[table]`, or TOML reads it as a key of that table.
- A modem that has been out of reach for 15 s is passed by: a circuit that has not yet
  started through one of its neighbours takes the shortest path that leaves on a modem
  which is there, if there is one. Otherwise it waits for the modem.
- Each modem holds its own link session. A relay with one radio towards each side keeps
  both sessions up and passes frames on while it is still receiving them.
- The node has the same call sign on every modem.
- A circuit that arrives on another radio than the one named here is answered on the radio
  it arrived on.
- The Winlink program sees one modem. Only the `direct` modem listens for the program's own
  call signs, and only its `PTT`, `BUSY` and `IAMALIVE` lines reach the program.
- `vardenet check` prints which neighbours are on which modem.

## What the program sees

VardeNet answers the same command set as VardeFM (`MYCALL`, `LISTEN`, `CONNECT`,
`DISCONNECT`, `ABORT`, `VERSION` and the ones VardeFM accepts without effect), with the
same replies and notifications.

- `CONNECTED <caller> <called> NARROW|WIDE` arrives when the called station's program has
  accepted. The called program gets `PENDING` first.
- `DISCONNECTED` after a `CONNECT`: the called program is not listening or is busy, there
  is no route, or nothing answered within `setup` (120 s).
- `BUFFER n` counts the bytes the next node has not taken over yet.
- `DISCONNECT` closes after everything written before it has been delivered. `ABORT`
  answers `DISCONNECTED` at once.
- `PTT`, `BUSY` and `IAMALIVE` come from the modem unchanged (with
  [several radios](#several-radios), from the modem for direct calls).

### Direct calls

- A `CONNECT` to a call sign that is in no net, or with real call signs after `VIA`, goes
  to the modem as it is: an ordinary VardeFM session.
- A station that calls one of the program's call signs directly gets an ordinary session
  with the program.
- While a direct session is up, the node cannot relay on that radio. Circuits through it
  wait, unless both their neighbours are on other radios.

## How it behaves on the air

- All of this is per radio: a node with several radios does it on each of them at the
  same time, with that radio's neighbours.
- A node calls the neighbour whose frames have waited longest. Both sides then send all
  they have for each other.
- A link session stays up while there is nothing to do elsewhere, for at most `linger`
  (20 s) without traffic. One hop therefore needs one session for a whole exchange.
- A node with traffic for another neighbour ends the session as soon as both sides have
  sent everything. The neighbour it left waits 10 to 20 s before calling it again.
- A failed call is tried again after 5 to 10 s, doubling up to 40 to 80 s.
- After three failed calls in a row, a circuit that has not started through that
  neighbour tries the next-shortest path. A circuit under way stays on its path.
- A frame that no neighbour takes for `stall` (300 s) breaks its circuit, and so does a
  circuit on which nothing moves at a node for `idle` (3600 s). Both programs get
  `DISCONNECTED`. `idle` is long because a relay takes a whole message from one neighbour
  before it passes any of it on, so the nodes further along see nothing meanwhile.
- A circuit may queue 1 MB at a node; more breaks it.

### What a hop costs

Measured with two real VardeFM modems on its simulated FM link at 20 dB CNR
(`cargo test --test simpair -- --nocapture`, simulated time):

| | Narrow | Wide |
|---|---|---|
| Circuit connected over one hop (session, `OPEN`, `ACCEPT`) | 6.6 s | 3.5 s |
| 5 bytes over a new link session | 5.8 s | 3.1 s |
| 4 kB one way and 6 kB back, session already up | 14.5 s | 8.9 s |

The second row is about what each relay with one radio adds every time the direction of
the traffic changes. A chain of one-radio nodes on real modems has not been measured:
VardeFM's `sim-pair` gives host ports to its two end stations only.

A relay with two radios sits between two such links, so that has been measured (narrow,
same test): the circuit over two hops connected in 13.2 s, and 4 kB one way and 6 kB back
took 23.9 s, against 14.5 s over one hop.

Whether Winlink programs' own timeouts accept the delay over several hops is not tested
yet.

## The protocol between nodes

A link session is a VardeFM session to the neighbour's node call sign. Both sides start
with `HELLO`. The frames are described at the top of [`src/frame.rs`](src/frame.rs).

- `OPEN`, `ACCEPT`, `DATA` and `CLOSE` are numbered per circuit and direction.
  `ACK n` means "I hold everything below n". What is not acknowledged when a session
  ends is sent again in the next one, and the receiver drops what it already has.
- `OPEN` carries the nodes it has passed. A node never sends it to one of them, so a
  circuit cannot loop.
- `RESET` breaks a circuit, with a reason. It also answers a frame for a circuit the
  node does not know, for example after a restart.
- `IDLE` says "nothing more for you", which lets either side end the session.

Circuits are kept in memory: restarting a node breaks the circuits through it.

## Not done yet

- Learning routes from neighbours (the `ROUTES` frame type is reserved). Today every
  node needs the net file.
- Finding neighbours by itself. VardeFM has no beacon or broadcast frame, so this needs a
  change in the modem.
- Leaving a long transfer to serve another circuit: on one radio, a relay takes
  everything a neighbour has queued before it turns to the next one.

## Development

```sh
cargo test                                   # all tests, a few seconds
cargo test --test fakeair -- --nocapture     # several hops on a pretend channel
cargo test --test simpair -- --nocapture     # real VardeFM modems: one hop, and a two-radio relay
cargo clippy --all-targets -- -D warnings
cargo fmt --check
```

The tests build VardeFM (fetched from GitHub at the tag in `Cargo.toml`) for its `sim-pair`
simulator; on Linux that needs the ALSA headers (`libasound2-dev`). The program itself
depends only on the modem's TCP interface.

- `src/node.rs`: the whole protocol as a state machine, with no sockets or clock.
- `src/net.rs`: the TCP server for the program and the client of each modem.
- `tests/fakeair.rs`: stands in for the modems, so several nodes run in simulated time.

### Releases

Every pull request and every push to `main` builds the archives for all platforms (`.github/workflows/build.yml`); they
are kept for a week under the run's artifacts. To publish a release:

1. Choose the version. A release that still works over the air with the nodes already
   out there is a patch version (0.1.0 → 0.1.1), whatever it adds. The minor version
   goes up (0.1.x → 0.2.0) only when old and new nodes can no longer work together.
2. Set `version` in `Cargo.toml`, run `cargo build` so `Cargo.lock` follows, and move the
   lines under `[Unreleased]` in `CHANGELOG.md` to a heading for the version.
3. Merge that, then tag the merged commit and push the tag:
   `git tag v0.1.1 && git push origin v0.1.1`.

The tag must match the version in `Cargo.toml`. The release workflow runs the tests,
builds the archives from scratch and publishes them with `checksums.txt`. A tag with a
suffix (`v0.1.1-rc1`) becomes a pre-release.

`cargo deny check` (licenses, sources and advisories of the dependencies) runs on every
push, and the advisories once a week. `about.toml` and `about.hbs` produce the
`THIRD-PARTY-LICENSES.html` of the archives.

## Licence

MIT or Apache-2.0, at your option.
