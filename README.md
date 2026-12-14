# NSM: an HPC-aware service connectivity tool

NSM (NERSC Service Mesh) is a connection broker for environments where compute
nodes cannot accept inbound connections from the outside. Services *publish*
themselves to a broker that has a fixed address; jobs *claim* a service by a
shared key and receive its address; the broker keeps both sides alive with
heartbeats and re-pairs clients when a service disappears.

One binary, `nsm`, is the broker, the service side, the client side and a REST
control plane. It speaks four transports (raw TCP, TCP+TLS, HTTP, HTTPS) with
one protocol.

## Contents

- [Downloads](#downloads)
- [Building](#building)
- [How it works](#how-it-works)
- [Quickstart](#quickstart)
- [Command-line reference](#command-line-reference)
- [TLS](#tls)
- [REST control plane](#rest-control-plane)
- [Monitoring](#monitoring)
- [Logging](#logging)
- [Deployment](#deployment)
- [Notes for HPC systems](#notes-for-hpc-systems)
- [Testing](#testing)
- [Documentation](#documentation)

## Downloads

Prebuilt binaries are on the
[releases page](https://github.com/JBlaschke/nsm_rs/releases): one tarball
per platform, holding the binary, this README, the changelog, the license
and `docs/`, with its SHA-256 sum next to it. A versioned release,
`nsm-<version>-<platform>.tar.gz`, is published when a `vX.Y.Z` tag is
pushed. The pre-release tagged
[`dev`](https://github.com/JBlaschke/nsm_rs/releases/tag/dev) holds the
same set as `nsm-dev-<platform>.tar.gz`, built from the newest commit on
`main` and replaced on every push, so its addresses never change:

```bash
curl -LO https://github.com/JBlaschke/nsm_rs/releases/download/dev/nsm-dev-x86_64-unknown-linux-gnu.tar.gz
curl -LO https://github.com/JBlaschke/nsm_rs/releases/download/dev/nsm-dev-x86_64-unknown-linux-gnu.tar.gz.sha256
sha256sum -c nsm-dev-x86_64-unknown-linux-gnu.tar.gz.sha256
tar -xzf nsm-dev-x86_64-unknown-linux-gnu.tar.gz
nsm-dev-x86_64-unknown-linux-gnu/nsm --version
```

Take the platform whose suffix fits your system:

| Tarball suffix | Runs on |
|---|---|
| `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu` | Linux with glibc 2.28 or newer (RHEL 8, Ubuntu 20.04, Debian 10, SLES 15 SP3, and newer) |
| `x86_64-unknown-linux-gnu-glibc2.17`, `aarch64-unknown-linux-gnu-glibc2.17` | Linux with glibc 2.17 or newer (RHEL and CentOS 7, and newer) |
| `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl` | any Linux: static, no dynamic dependencies |
| `x86_64-apple-darwin` | macOS 10.12 or newer on Intel |
| `aarch64-apple-darwin` | macOS 11 or newer on Apple silicon |
| `x86_64-unknown-freebsd` | FreeBSD 14 or newer |

A binary built against an older glibc runs on every newer one, so the
`glibc2.17` build is the one for a system whose `ldd --version` is below
2.28, and the musl build the one for a minimal image. Every build uses the
same TLS crypto provider, `aws-lc-rs`, with post-quantum key exchange
(`X25519MLKEM768`) preferred. The binaries workflow
([`.github/workflows/binaries.yml`](.github/workflows/binaries.yml)) builds
all of them from one commit and runs each where it can run, on every push
to `main`, on a release tag and on a pull request that changes the build.

## Building

```bash
cargo build --release
```

Dependencies are vendored under `vendor/` and `.cargo/config.toml` points Cargo
at them, so a clean checkout builds without network access
(`cargo build --offline`). One binary is produced: `target/release/nsm`. The
minimum supported Rust is 1.88 (`rust-version` in `Cargo.toml`, edition 2024);
CI builds and tests on it as well as on stable.

TLS uses [rustls](https://github.com/rustls/rustls) with the `aws-lc-rs` crypto
provider, which compiles AWS-LC's C sources, so a build needs a C compiler
(cmake is not needed). A static musl build also needs a C compiler for musl,
such as `musl-gcc` from Debian's and Ubuntu's `musl-tools`:

```bash
rustup target add x86_64-unknown-linux-musl
cargo build --release --target x86_64-unknown-linux-musl
```

For the kernel headers that let such a binary fall back to `/dev/urandom` on
kernels older than 3.17, see the `linux-musl` job in
[`.github/workflows/binaries.yml`](.github/workflows/binaries.yml).

## How it works

```text
                 publish (key K)                     claim (key K)
  service  ───────────────────────►  broker  ◄───────────────────────  client
  :9000    ◄──── heartbeats ────────  :12000  ──────── heartbeats ────►
  hb :12010                                                             hb :12020
                                        ▲
        client ◄─────────────── "here is service K: host:9000" (claim reply)
        client ◄── send TEXT ── operator     text is relayed via the broker and
        service ◄── TEXT on the next heartbeat;   `collect` reads it back
        (and the other way round: send to the service, collect at the client)
```

- The **broker** (`nsm listen`) is the only party with a fixed, well-known
  address. It keeps a registry of services and clients and never carries the
  service's data traffic: a client connects to the service directly, using the
  address the broker handed it.
- A **service** (`nsm publish`) registers under a rendezvous **key** together
  with the port its real service listens on. A **client** (`nsm claim`) asks
  for a service under the same key and gets one service's `host:port`,
  exclusively, until the client goes away.
- Every party runs a small listener on its **bind port** (the heartbeat
  endpoint): a port chosen with `--bind-port`, or one the operating system
  picks when the flag is left out. The broker dials it every heartbeat
  interval (two-sided heartbeats); with `--ping` the party pings the broker
  instead (one-sided, for parties behind NAT). A party that stops answering
  is removed after a configurable number of failures; a party that stops
  hearing from its broker exits with an error.
- If a service disappears, its client is re-paired with another service that
  published under the same key, and learns the new address on its next
  heartbeat; if there is none, the client is removed and its process exits.
- `nsm send` hands a short text to either party; the party relays it through
  the broker and its peer (a client's service, or the client holding a
  service) receives it on its next heartbeat. `nsm collect` reads the last
  text a party received; `nsm peer` reads the service a client is paired
  with.
- `nsm store` reads and writes a small key-value **store** that a client and
  the service it holds share, through either party's bind address or, with
  `--key`, at the broker by rendezvous key, for a script that knows the key
  but not where the parties listen. The broker keeps the only copy, one
  store per claim: it starts empty when the claim is granted, survives a
  re-pairing (the replacement service reads everything written before) and
  is dropped when the client goes away. A **store key** names an entry and
  is unrelated to the rendezvous key. One entry, `nsm_mesh_data`, is the
  broker's own: where the claim's parties listen.
- Every registration reply carries a **registration token** (128 random bits)
  known only to the broker and that party. Pings, relayed messages and the
  broker's heartbeats must present it, so a peer that knows an id or the
  rendezvous key cannot inject text, re-pair a party or keep a dead one alive.
  The token never appears in a service handle, a job view or a log.

[`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) describes the code,
[`docs/PROTOCOL.md`](docs/PROTOCOL.md) the messages and the timing rules.

## Quickstart

A complete session on one machine. Every party needs one local address to
advertise; `-i 127.` selects the loopback address on Linux and macOS alike
(see [address selection](#address-selection)).

```bash
nsm listen --bind-port 12000 -i 127. --ip-version 4
```

```bash
nsm publish 127.0.0.1:12000 --bind-port 12010 --service-port 9000 \
    --key 1234 -i 127. --ip-version 4
```

```bash
nsm claim 127.0.0.1:12000 --bind-port 12020 --key 1234 -i 127. --ip-version 4
# prints: 127.0.0.1:9000
```

```bash
nsm send 127.0.0.1:12020 --msg "job 17"
nsm collect 127.0.0.1:12010        # prints: job 17     (after the next heartbeat)
nsm peer 127.0.0.1:12020           # prints: 127.0.0.1:9000
nsm send 127.0.0.1:12010 --msg "ready"
nsm collect 127.0.0.1:12020        # prints: ready      (after the next heartbeat)
```

```bash
nsm store put 127.0.0.1:12020 step --value 5   # prints the write's version, e.g. 1
nsm store get 127.0.0.1:12010 step             # prints: 5    (at once, no heartbeat needed)
nsm store list 127.0.0.1:12010                 # prints: step
```

To watch the broker while this runs, start it with `--admin-bind
127.0.0.1:9108` as well and ask `nsm status 127.0.0.1:9108` (see
[Monitoring](#monitoring)).

`publish` and `claim` keep running: they are the party. Stop them with Ctrl-C
(or SIGTERM), which unregisters nothing but stops answering heartbeats, and
the broker removes the party after the failure threshold. The same session
over HTTP: start the broker with `--transport http` and give the parties
`http://127.0.0.1:12000`.

### Without choosing ports

The same session without naming a heartbeat port anywhere: the operating
system picks one for each party, and a script that knows the key and the
broker's address asks the broker where the parties ended up.

```bash
nsm publish 127.0.0.1:12000 --service-port 9000 --key 1234 -i 127. --ip-version 4
nsm claim 127.0.0.1:12000 --key 1234 -i 127. --ip-version 4
```

```bash
nsm store get 127.0.0.1:12000 nsm_mesh_data --key 1234
# prints one line of JSON, for example:
# {"nsm_key":"1234","nsm_service_id":1,"nsm_service_address":"127.0.0.1","nsm_service_port":9000,"nsm_service":"127.0.0.1:9000","nsm_mesh_service_address":"127.0.0.1","nsm_mesh_service_port":54321,"nsm_mesh_service":"127.0.0.1:54321","nsm_client_id":2,"nsm_mesh_client_address":"127.0.0.1","nsm_mesh_client_port":54322,"nsm_mesh_client":"127.0.0.1:54322"}
```

```bash
nsm store put 127.0.0.1:12000 step --value 5 --key 1234   # the claim's store, by key
nsm store get 127.0.0.1:12000 step --key 1234             # prints: 5
nsm store list 127.0.0.1:12000 --key 1234                 # your keys and the broker's nsm_ keys
nsm store get 127.0.0.1:12000 nsm_mesh_client --key 1234  # prints: 127.0.0.1:54322
                                                          # (every field is a key too)
nsm send "$(nsm store get 127.0.0.1:12000 nsm_mesh_client --key 1234)" --msg "job 17"
```

`--key` names the rendezvous key and makes the address the broker's; the
operation then applies to the one claim under that key, or to its one
service while nobody holds it. With several claims under one key the broker
refuses and lists them, and `--party-id ID` picks one. `send`, `collect`
and `peer` still take a party's address, which is what the broker's keys
hand out.

## Command-line reference

```text
nsm [--log-level FILTER] <COMMAND>
```

| Command | Purpose | Prints on stdout |
|---|---|---|
| `nsm list-interfaces [--ip-version 4\|6] [-v]` | interfaces on this host | one name per line |
| `nsm list-ips [-n IFACE] [-i PREFIX] [--ip-version 4\|6] [-v]` | addresses on this host | one address per line |
| `nsm listen --bind-port PORT [--transport tcp\|tls\|http\|https] [--admin-bind ADDR] [options]` | run the broker | nothing |
| `nsm publish BROKER --service-port PORT --key KEY [--bind-port PORT] [--ping] [options]` | register a service and keep it registered | nothing |
| `nsm claim BROKER --key KEY [--bind-port PORT] [--ping] [options]` | pair with a service and stay paired | the service's `host:port`, one line per pairing |
| `nsm collect PARTY [options]` | the last text a party received from its peer | the text |
| `nsm peer PARTY [options]` | the service a client is paired with | the service's `host:port` |
| `nsm send PARTY --msg TEXT [options]` | hand text to a party for delivery to its peer | nothing |
| `nsm store get ADDR STORE_KEY [--key RENDEZVOUS [--party-id ID]] [--json] [options]` | read one entry of the store a client shares with its service | the value (exit 3 when the key is not set) |
| `nsm store put ADDR STORE_KEY --value TEXT [--if-version N] [--key RENDEZVOUS [--party-id ID]] [--json] [options]` | set an entry, replacing what was there; with `--if-version`, only if the key is at version N (0: not set) | the write's version (exit 4 when the condition does not hold) |
| `nsm store delete ADDR STORE_KEY [--if-version N] [--key RENDEZVOUS [--party-id ID]] [--json] [options]` | remove an entry; succeeds whether or not it was set; with `--if-version`, only if the key is at version N | nothing (stderr says which; exit 4 when the condition does not hold) |
| `nsm store list ADDR [--key RENDEZVOUS [--party-id ID]] [--json] [options]` | every key in the store | one key per line, sorted |
| `nsm status ADMIN [--json] [--parties] [--watch SECS] [--admin-token TOKEN] [options]` | a broker's usage statistics, from its admin listener | a summary, or the status document as one JSON line |
| `nsm serve [--bind ADDR] [--token TOKEN] [options]` | REST control plane | nothing |

`nsm <command> --help` lists every option with its default. The snake_case
spellings `list_interfaces` and `list_ips` are accepted as aliases. `collect`
and `send` accept a hidden `--key` for compatibility with old scripts; it is
ignored.

**Addresses.** `BROKER`, `PARTY` and `ADDR` are `host:port` (raw TCP),
`tls://host:port`, `http://host:port` or `https://host:port`; the transport
follows from the scheme, and a party's own listener uses the same family as
its broker (TCP for `host:port` and `tls://`, HTTP for `http://` and
`https://`). `PARTY` is a party's heartbeat address; `ADDR`, for `nsm
store`, is one too, or the broker's address when `--key` names the
rendezvous key. IPv6 literals are written in brackets: `[fe80::1]:12000`.
`listen` has no peer, so it takes `--transport`. A party's `--bind-port`
may be left out, or given as 0: the operating system then picks a free port
for its heartbeat listener. The broker and the parties print the address
they actually bound on stderr (`nsm: client registered as 2 (heartbeats on
127.0.0.1:54321)`).
`ADMIN`, for `nsm status`, is a broker's admin listener (what `--admin-bind`
named): `host:port` or `http://host:port`, plain HTTP only.

**Keys.** `KEY`, the rendezvous key of `publish`, `claim` and `store --key`,
is 1 to 64 characters from `A-Z a-z 0-9 . _ - : /` and does not start with
`-`: one shell word that never needs quoting, such as `1234`, `job-17` or
`run.3/step:a`. Two keys are the same when their text is (`1234` and `01234`
are different keys). The numeric keys of earlier versions are keys like any
other, written the same way.

**Exit codes and output.** 0 on success; 1 when an operation fails at run time
(a message prefixed `nsm: ` goes to stderr); 2 for a command-line error; 3 when
the party answered but has nothing to report yet (`collect` before the first
text, `peer` before the pairing, `store get` of a key that is not set), so a
polling script can tell "not yet" from "failed"; 4 when a `store put` or
`store delete` with `--if-version` did not find the key at the version it
named, so nothing changed and a script can read the key again and retry.
Exit 1 from a `send`, a `store put` or a `store delete` means the outcome is
unknown, not that nothing changed: the broker may have applied it before the
reply was lost (read the key to find out). Asking a service for its peer
fails with a message naming the party's role. Stdout carries only a command's
result, so it can be captured by scripts; logs and status lines go to stderr.
A stdout nobody reads any more (a closed pipe) makes the command exit 1, with
one exception: `nsm claim` exits 1 when its first line (the service address)
cannot be written, but a reader that goes away after that only stops the
re-pairing lines, and the party keeps running.

### Shared store

A client and the service it holds share one small key-value store, kept by
the broker for as long as the claim lasts. `nsm store` reaches it through
either party's bind address (`ADDR`, as `PARTY` for `send` and `collect`),
or at the broker by rendezvous key (`ADDR` is then the broker's address and
`--key` names the key); both parties see every write at once, without
waiting for a heartbeat. A **store key** is 1 to
128 characters from `A-Z a-z 0-9 . _ - : /` and does not start with `-`, so
it never needs quoting (a rendezvous key follows the same rule, capped at
64 characters); it has nothing to do with the rendezvous key that `--key`
names. A value is any text, including empty text. How much a store
holds is the broker's `--max-store-bytes` (see [limit
options](#limit-options)); a put that does not fit is refused.

- `get` prints the value followed by a newline; a key that is not set prints
  `nsm: KEY is not set` on stderr and exits 3.
- `put` prints the write's version, a number that only grows; `--value`
  takes text starting with `-` as it is.
- `delete` prints nothing on stdout and says `nsm: deleted KEY` or
  `nsm: KEY was not set` on stderr; both are exit 0.
- `--if-version N` makes a `put` or a `delete` conditional: it is applied
  only if the key's current version is N, and `--if-version 0` only if the
  key is not set (a `delete` with 0 of a key that is not set succeeds and
  removes nothing). The condition is checked by the broker in the same step
  as the write, so of two writers that read the same version only one gets
  through. When the condition does not hold, nothing changes, stdout stays
  empty, stderr says `nsm: KEY is at version V` or `nsm: KEY is not set`,
  and the exit status is 4. Without `--if-version` the last writer wins.
  The broker and the party the command goes through must both have
  conditional writes: one that predates them drops the condition, applies
  the write anyway and answers as if it held, so restart long-running
  parties on the new binary before relying on `--if-version`.
- `list` prints the keys, one per line, in sorted order: yours and the
  broker's own `nsm_` keys (next), so a store never lists as empty.
- The broker's own keys say where the claim's parties listen.
  `get nsm_mesh_data` prints all of it as one line of JSON, built from the
  broker's registry when asked: `nsm_service_address` and
  `nsm_service_port` (the service's data-plane endpoint, what `claim`
  printed), `nsm_mesh_service_address` and `nsm_mesh_service_port` (the
  service's heartbeat address), `nsm_mesh_client_address` and
  `nsm_mesh_client_port` (the client's), each endpoint also as one string
  (`nsm_service`, `nsm_mesh_service`, `nsm_mesh_client`, the form `send`,
  `collect` and `store` take), and `nsm_key` with the two party ids. Every
  one of those fields is a key of its own too, so
  `get nsm_mesh_client_port` prints the port and nothing else. A side that
  is not there is `null` in the JSON and "not set" (exit 3) as a key: at a
  service nobody holds yet, `get nsm_mesh_client` waits the way `get ready`
  does, and at a client whose service died it is the service's keys that
  are missing until the re-pairing. `list` shows these keys with yours
  (their version is 0), `put` and `delete` refuse them (exit 1), and they
  count against no budget.
- `--key RENDEZVOUS` addresses the store at the broker instead: `ADDR` is
  then the broker's address, and the operation applies to the one claim
  under that rendezvous key, or to its one service while nobody holds it
  (which reads as empty and refuses writes, as through the party). A key
  with several clients, or with no client and several services, is refused
  with the ids listed (exit 1), and `--party-id ID` then names one party of
  the claim meant, a client or a service. Whoever knows a rendezvous key
  can already publish a service under it, so this gives the key no new
  power; it does make the store reachable from wherever the broker is.
- `--json` prints the broker's reply instead, as one line:
  `{"client":8,"revision":3,"applied":true,"entries":[{"key":"step","value":"5","version":3}]}`,
  the same body `POST /v1/store` returns. `client` is the id of the client
  whose claim owns the store (`null` at a service nobody holds), `applied`
  is false only for a write whose `--if-version` did not hold (the entry is
  then the key's current one), and `list` carries every value. Stderr and
  the exit status stay the same.

A service nobody holds yet reads an empty store (so `get` of your keys
exits 3, and `list` shows the broker's keys alone) and is refused writes
(exit 1, `not claimed`). The store is readable and writable by
anyone who can reach a party's bind address, as `send` and `collect` are:
it is not a place for secrets.

Some job-script recipes, with the service's bind address in `$SERVICE_HB` and
the client's in `$CLIENT_HB`:

```bash
# Finding the parties from a script that knows only the key and the broker:
# the service and the client chose no heartbeat port, and the broker tells
# where they listen. A side that has not registered yet reads as "not set"
# (exit 3), so the script waits for the client the way it waits for any key.
B=10.0.0.1:12000
K=1234
until CLIENT_HB=$(nsm store get "$B" nsm_mesh_client --key "$K"); do
    [ $? -eq 3 ] || exit 1
    sleep 2
done
SERVICE_HB=$(nsm store get "$B" nsm_mesh_service --key "$K") || exit 1
nsm send "$CLIENT_HB" --msg "job 17"
# The store needs no party address at all:
nsm store put "$B" step --value 5 --key "$K" > /dev/null
```

```bash
# A readiness flag: the service waits until the client has staged its input.
# Exit 3 means "not set yet"; anything else is a real failure.
until nsm store get "$SERVICE_HB" ready > /dev/null; do
    [ $? -eq 3 ] || exit 1
    sleep 2
done
```

```bash
# Handing over an input path: the client writes it, the service reads it.
nsm store put "$CLIENT_HB" input/path --value "$SCRATCH/run17/in.h5" > /dev/null
nsm store put "$CLIENT_HB" ready --value yes > /dev/null
input=$(nsm store get "$SERVICE_HB" input/path)
```

```bash
# A checkpoint that survives a service failover: the store belongs to the
# claim, not to the service, so the spare the broker re-pairs the client
# with reads what the dead service wrote. A service is not claimed until the
# broker pairs a client with it, and until then its store reads as empty
# ("client" is null), so the service first waits to be claimed:
while :; do
    reply=$(nsm store list "$SERVICE_HB" --json) || exit 1
    case $reply in
        *'"client":null'*) sleep 2 ;;
        *)                 break ;;
    esac
done
# Then it resumes from the checkpoint, or starts at step 0 if there is none:
if step=$(nsm store get "$SERVICE_HB" checkpoint); then
    echo "resuming after step $step"
elif [ $? -eq 3 ]; then
    step=0
else
    exit 1
fi
# And it records its progress after every step:
nsm store put "$SERVICE_HB" checkpoint --value "$step" > /dev/null
```

The wait is what makes the recipe work: without it, a spare reads its store
before the broker has re-paired the client with it, gets exit 3 and starts
again from step 0.

```bash
# A counter both sides add to without losing an update (compare and set):
# read the count and its version, write the count plus one only if the key
# is still at that version, and read again when another writer got there
# first (exit 4). --json carries the version; a count is only digits, so
# shell patterns take the reply apart.
while :; do
    reply=$(nsm store get "$CLIENT_HB" done --json)
    case $? in
        0)
            count=${reply#*\"value\":\"}
            count=${count%%[!0-9]*}
            version=${reply##*\"version\":}
            version=${version%%[!0-9]*}
            ;;
        3)  # not set yet: create it
            count=0
            version=0
            ;;
        *)  exit 1 ;;
    esac
    nsm store put "$CLIENT_HB" done --value $((count + 1)) \
        --if-version "$version" > /dev/null
    case $? in
        0) break ;;
        4) ;;  # someone else wrote first: read again
        *) exit 1 ;;
    esac
done
```

```bash
# First one wins: any number of scripts, at the client or at the service,
# may try to take a task, and only the put that finds the key not set
# (--if-version 0) is applied; the others exit 4 and change nothing. The
# owner is read back whatever the put answered, because a put that failed
# with exit 1 may still have been applied.
me="$HOSTNAME:$$"
nsm store put "$SERVICE_HB" task/17/owner --value "$me" --if-version 0 > /dev/null
owner=$(nsm store get "$SERVICE_HB" task/17/owner) || exit 1
if [ "$owner" = "$me" ]; then
    echo "task 17 is mine"
else
    echo "task 17 was taken by $owner"
fi
```

### Address selection

Every party advertises exactly one local address to the broker. When the host
has several, narrow the choice; an ambiguous selection is refused with the
candidates listed.

| Option | Meaning |
|---|---|
| `-n, --name IFACE` | take the address from this interface (`eth0`, `hsn0`, `lo0`) |
| `-i, --ip-start PREFIX` | only addresses whose text starts with `PREFIX` (`10.128.`, `127.`) |
| `--ip-version 4\|6` | only this address family (both are considered when omitted) |

### TLS options

| Option | Environment | Meaning |
|---|---|---|
| `--tls-cert PEM` | `CERT_PATH` | certificate chain this process presents when it serves TLS |
| `--tls-key PEM` | `KEY_PATH` | private key matching `--tls-cert` |
| `--root-ca PEM` | `ROOT_PATH` | CA bundle used to verify peers (`--root_ca` is accepted as an alias) |
| `--system-roots` | | trust the platform certificate store instead of `--root-ca` (off by default) |
| `--tls` | | serve TLS on a party's own listener; needs the certificate and key |

See [TLS](#tls) for which side needs what.

### Timing options

Seconds, fractions allowed (`--heartbeat-interval 0.5`). Available on every
command that talks to peers; the defaults live in the `nsm::config` module.

| Option | Default | Meaning |
|---|---|---|
| `--heartbeat-interval SECS` | 2 | time between heartbeats (broker to party) or pings (party to broker) |
| `--heartbeat-timeout SECS` | 3 | how long one heartbeat may take before it counts as failed |
| `--fail-threshold N` | 5 | consecutive failed heartbeats after which the broker removes a party |
| `--ping-staleness SECS` | 20 | silence after which a pinging party is removed |
| `--broker-watchdog SECS` | 30 | silence after which a party gives up on its broker and exits |
| `--request-timeout SECS` | 6 | deadline for one request/response exchange |
| `--connect-timeout SECS` | 5 | deadline for connecting, including the TLS handshake |

With the defaults a silent two-sided party is removed after about 25 seconds
(five heartbeats of up to three seconds, two seconds apart). Registration is
retried six times one second apart, and a claim waits 1.5 seconds for a
service to appear before it is refused; these two are not overridable.

### Limit options

On `listen` and `serve`.

| Option | Default | Meaning |
|---|---|---|
| `--max-frame-bytes BYTES` | 65536 | largest message accepted on any transport (at least 1024); `listen` needs at least `--max-store-bytes` plus 4096, so 20480 with the default store budget and never less than 4352 |
| `--max-connections N` | 1024 | connections a listener serves at once; more wait in the accept queue |
| `--max-registrations N` | 10000 | services plus clients a broker holds at once (broker only) |
| `--max-store-bytes BYTES` | 16384 | budget of each claim's shared store, 256 to 32768, counting every entry as its JSON-encoded key and value plus 64 bytes (broker only) |

### Admission options

On `listen`.

| Option | Default | Meaning |
|---|---|---|
| `--max-registrations-per-host N` | 64 | registrations accepted per advertised host |
| `--require-matching-host` | off | refuse a party whose advertised address is not the one it connected from |

`--require-matching-host` stops a peer from pointing the broker's heartbeats at
a third party; leave it off when parties sit behind NAT or advertise a
different interface on purpose.

### Admin options

On `listen`. See [Monitoring](#monitoring).

| Option | Default | Meaning |
|---|---|---|
| `--admin-bind ADDR` | off | serve `GET /metrics` (Prometheus), `GET /v1/status` (JSON) and `GET /healthz` on this address, over plain HTTP |
| `--admin-token TOKEN` (`NSM_ADMIN_TOKEN`) | none | bearer token every request to the admin listener must carry; required unless `--admin-bind` is a loopback address |

## TLS

Which side needs what:

| Process | Needs |
|---|---|
| broker with `--transport tls` or `https` | `--tls-cert` and `--tls-key`; `--root-ca` to dial parties that serve TLS |
| party (`publish`, `claim`) talking to a TLS broker | `--root-ca` (or `--system-roots`) to verify the broker; `--tls-cert`/`--tls-key` if it serves TLS itself |
| `collect`, `peer`, `send`, `store` against a party that serves TLS | `--root-ca` (or `--system-roots`) |
| `serve` | the same material, handed to the parties it starts |

A party serves TLS on its own listener when asked with `--tls`, or
automatically when its broker speaks TLS and a certificate and key are
configured. The broker then dials the party's heartbeat endpoint over TLS and
verifies it against `--root-ca`.

Trust anchors are operator configuration. An internal mesh should name its own
CA with `--root-ca` rather than accept every public one; `--system-roots` is
an explicit opt-in, and a host with no platform store at all (common on
compute nodes and minimal images) reports a configuration error rather than
silently trusting nothing. Trust anchors never travel over the wire, and a
connection configured for TLS never falls back to plaintext. The TLS
configuration is checked before anything is dialled, so a missing trust root
is reported as such.

Certificates must name the host the peers dial (`127.0.0.1` and `localhost`
for local tests; the node's DNS name or IP on a cluster). TLS 1.2 and 1.3 are
accepted; HTTP transports negotiate `http/1.1` through ALPN. Mutual TLS
(authenticating parties to the broker by certificate) is not implemented yet
([#7](https://github.com/JBlaschke/nsm_rs/issues/7)).

## REST control plane

`nsm serve` exposes the same operations over HTTP for orchestrators
(a Kubernetes sidecar, a workflow engine):

| Route | Purpose |
|---|---|
| `GET /healthz` | liveness |
| `GET /v1/interfaces`, `GET /v1/ips` | local addresses, with the same filters as the CLI |
| `POST /v1/publish`, `POST /v1/claim` | start a party as a background *job*; `202` with the job |
| `GET /v1/jobs`, `GET /v1/jobs/{id}`, `DELETE /v1/jobs/{id}` | list, inspect and stop jobs |
| `POST /v1/collect`, `POST /v1/send` | the `collect` and `send` operations |
| `POST /v1/store` | the `store` operations, with the operation in the body |

It binds `127.0.0.1:8080` by default. Binding any other address requires
`--token` (or `NSM_TOKEN`), which clients send as `Authorization: Bearer
<token>` on every request, including `/healthz`. Request bodies never carry
file paths: TLS material comes from the `serve` process's own flags. Bodies
are limited to 64 KiB. Every route, field and status code is documented in
[`docs/REST_API.md`](docs/REST_API.md).

## Monitoring

A broker started with `--admin-bind` reports what it holds and what it has
done on a second, plain-HTTP socket that parties never use:

```bash
nsm listen --bind-port 12000 -i 127. --ip-version 4 --admin-bind 127.0.0.1:9108
curl -s http://127.0.0.1:9108/metrics      # Prometheus text exposition
curl -s http://127.0.0.1:9108/v1/status    # one JSON document: counts, per key,
                                           # per host, every party
nsm status 127.0.0.1:9108                  # the same document as a summary for a shell
```

`nsm status` prints one block: the broker, how long it has been up, the
parties it holds by role, key and host, the stores, and what it has done
since it started (registrations granted and refused, removals, re-pairings,
heartbeats, requests, store operations). `--parties` adds one row per
registered party, `--json` prints the document as one line for scripts,
and `--watch SECS` repeats until interrupted, each block headed by a
timestamp:

```text
broker 127.0.0.1:12000   nsm 0.1.0, protocol 3   up 1h 02m 03s, since 2026-10-01T10:00:00Z
parties      3 services (1 unclaimed), 2 clients, 2 keys; 0 in ping mode, 5 heartbeat tasks, 0 failing; 5 of 10000 registrations
stores       2 stores, 4 entries, 420 bytes (16384 per store at most)
since start  registrations 5 granted, 1 refused (no_service 1)
             removals 0 services, 0 clients; re-pairings 0
             heartbeats 9300 acknowledged, 2 failed; mean round trip 2.0 ms
             requests 9315 answered, 3 refused, 0 failed
             store ops 40: 40 applied, 0 not applied, 0 refused
keys         key  services unclaimed clients
             1234        2         0       2
             99          1         1       0
hosts        host     parties
             10.0.0.7       3
             10.0.0.9       2
```

Gauges (parties by role and liveness mode, unclaimed services, failing
parties, stores and their bytes) are read from the registry at the moment
of the request; counters (requests by kind and outcome, registrations
granted and refused by reason, removals by role and reason, re-pairings,
heartbeats with a round-trip histogram, store operations) count since the
broker started. Every metric is `nsm_*` with labels from closed sets, so a
job array cannot blow up the time series; per-key and per-host counts are
in the status document instead. Binding the admin listener anywhere but
loopback requires `--admin-token` (`NSM_ADMIN_TOKEN`), sent as
`Authorization: Bearer <token>` on every request. The metrics, the status
document and scrape configuration are described in
[`docs/MONITORING.md`](docs/MONITORING.md).

## Logging

| Variable | Purpose |
|---|---|
| `NSM_LOG_LEVEL` | log filter: `trace`, `debug`, `info`, `warn` (default), `error`, or a `tracing` directive such as `nsm=debug` |
| `NSM_LOG_STYLE` | `auto` (default; colour only on a terminal), `always`, `never` |
| `--log-level FILTER` | the same as `NSM_LOG_LEVEL`, taking precedence |

Logs go to stderr; stdout carries only a command's result. Message payloads and
tokens are never logged. Other environment variables: `CERT_PATH`, `KEY_PATH`,
`ROOT_PATH` (defaults for the TLS flags), `NSM_TOKEN` (default for `nsm
serve --token`) and `NSM_ADMIN_TOKEN` (default for `nsm listen
--admin-token`). A template is in [`.env.example`](.env.example).

## Deployment

**Docker.** The [`Dockerfile`](./Dockerfile) builds a static musl binary and
runs it as an unprivileged user on Alpine:

```bash
docker build -t nsm .
docker run --rm -p 12000:12000 nsm
```

The default command runs a broker over HTTP on port 12000, advertising the
container's `eth0` address; override the command for other setups. For TLS,
mount the certificate and key, set `CERT_PATH`/`KEY_PATH` and append `--tls`.

**Compose.** `docker compose up --build` runs the same broker; see
[`compose.yaml`](./compose.yaml) for the TLS variant.

**Monitoring stack.** [`deploy/monitoring/`](./deploy/monitoring/README.md)
runs Prometheus and Grafana on loopback with the `NSM broker` dashboard
provisioned (`docker compose up`, or `podman compose up`), scraping a broker
on the host or, with `--profile broker`, one inside the stack.
[`scripts/monitoring-local.sh`](./scripts/monitoring-local.sh) does the same
without containers, for an interactive HPC node: `fetch` the two release
tarballs once, then `start`, `status`, `stop`. See
[`docs/MONITORING.md`](docs/MONITORING.md#running-prometheus-and-grafana-locally).

**Kubernetes.** The broker is a plain Deployment with one Service on its bind
port; parties inside the cluster reach it by DNS name, parties outside through
whatever ingress exposes that port (TCP, not HTTP-only, unless the broker runs
`--transport http`). The RBAC notes and the one committed manifest are in
[`deploy/k8s/`](deploy/k8s/README.md). Run `nsm serve` as a sidecar when a
controller should start parties over HTTP.

## Notes for HPC systems

- **Static binary.** Take a release's `musl` tarball, or build for a musl
  target (see [Building](#building)); the result has no dynamic dependencies
  and runs on compute nodes with a minimal image. On a login node with an old
  glibc (`ldd --version` below 2.28), the `glibc2.17` tarball runs too.
- **Offline builds.** `vendor/` and `.cargo/config.toml` make every build
  offline; no registry access is needed on the login or build node.
- **Interface selection.** Nodes usually have several interfaces (management,
  high-speed network, loopback). Select the one the other parties can reach
  with `-n hsn0` or `-i 10.128.`, and check with `nsm list-ips -v`.
- **Firewalls and NAT.** The broker's bind port must be reachable from every
  party. Two-sided heartbeats additionally need the parties' bind ports
  reachable from the broker; when they are not (parties behind NAT, or a
  broker outside the cluster), run the parties with `--ping` so all traffic
  flows from the party to the broker. A party that leaves `--bind-port` out
  gets a port from the kernel's ephemeral range (32768 to 60999 on Linux by
  default); a site whose firewall opens only a fixed range to compute nodes
  should name a port in that range with `--bind-port`.
- **Timing.** The defaults detect a dead party in about 25 seconds. Batch
  jobs with long scheduler pauses may need a larger `--fail-threshold` or
  `--heartbeat-timeout`; use the same values on the broker and its parties.
- **Job scripts.** `nsm claim` prints the service address once paired and
  then keeps running; start it in the background, read its first stdout
  line, and stop it when the job ends. If the service dies and the broker
  re-pairs the client, the new address follows as one more line, so a script
  that keeps reading (or takes the last line) always holds the current
  service. It exits 1 when the broker is lost or no replacement service
  exists. A script that starts later, or on another node, finds both
  parties' heartbeat addresses with `nsm store get BROKER nsm_mesh_data
  --key KEY`, and reaches the store with `nsm store ... BROKER --key KEY`,
  so nobody has to pass heartbeat ports around.

## Testing

```bash
cargo test --offline                                 # unit, integration and doc tests
cargo test --offline --test stress -- --ignored      # 50 services and 50 clients on one broker
cargo deny --all-features check                      # advisories, licenses, sources, duplicates
cargo llvm-cov --offline --summary-only              # line coverage (CI enforces a floor)
```

Unit tests live next to the code; the randomized address and framing tests
draw from a seeded generator in `src/testing.rs`, so a failure names the
iteration that produced it. Under `tests/`, `e2e.rs` runs a broker with
services and clients over all four transports, `rest.rs` exercises every
control-plane route, `admin.rs` checks the metrics and the status document
against what a cluster did, `cli.rs` drives the built binary through
complete sessions, and `stress.rs` is the load test. CI runs all of this on Linux and
macOS with both crypto providers, plus rustfmt, clippy, rustdoc, cargo-deny,
cargo-machete, a Docker build and a coverage floor (`.github/workflows/ci.yml`).
[`CONTRIBUTING.md`](./CONTRIBUTING.md) has the details.

## Documentation

| Document | Contents |
|---|---|
| [`docs/ARCHITECTURE.md`](docs/ARCHITECTURE.md) | crate layout, components, concurrency and error rules |
| [`docs/PROTOCOL.md`](docs/PROTOCOL.md) | wire format, every message, sequence diagrams, timing and re-pairing rules |
| [`docs/REST_API.md`](docs/REST_API.md) | the control plane's routes, bodies and status codes |
| [`docs/MONITORING.md`](docs/MONITORING.md) | the admin listener: every metric, the status document, scraping |
| [`CONTRIBUTING.md`](./CONTRIBUTING.md) | building, testing, dependency and protocol changes |
| [`CHANGELOG.md`](./CHANGELOG.md) | what changed, including every breaking change |
| [`docs/history/2026-refactor/`](docs/history/2026-refactor/PLAN.md) | the 2026 refactor: its plan, its audit of the previous code, and the decisions D1 to D12 the code cites |
| [`docs/history/2026-peer-text/`](docs/history/2026-peer-text/PLAN.md) | the 2026 peer-address and two-way text work: its plan and the decisions P1 to P10 (D13 to D16 in the architecture guide) |
| [`docs/history/2026-shared-store/`](docs/history/2026-shared-store/PLAN.md) | the 2026 shared-store work: its plan and the decisions S1 to S12 (D17 to D20 in the architecture guide) |
| [`docs/history/2026-monitoring/`](docs/history/2026-monitoring/PLAN.md) | the 2026 monitoring work: its plan and the decisions M1 to M10 (D21 to D24 in the architecture guide) |
| [`docs/history/2026-discovery/`](docs/history/2026-discovery/PLAN.md) | the 2026 discovery-by-key work: its plan and the decisions L1 to L10 (D25 to D28 in the architecture guide) |
| [`docs/history/2026-text-keys/`](docs/history/2026-text-keys/PLAN.md) | the 2026 rendezvous-keys-as-text work: its plan and the decisions K1 to K5 (D29 to D31 in the architecture guide) |

API documentation (`cargo doc`) and these pages are published by CI to
<https://jblaschke.github.io/nsm_rs/> (the repository's Pages source must be
set to "GitHub Actions" for the deploy step to take effect). Tagging `vX.Y.Z`
runs the release workflow: the binaries of the table under
[Downloads](#downloads), a vendored source tarball for air-gapped builds,
and the container image on GHCR.

## License

NSM is distributed under the BSD 3-Clause License; see [`LICENSE`](./LICENSE).
