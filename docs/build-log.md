# ekip: format, design choices and build log

This is the record of how ekip was built, step by step: the on-disk format ("On disk", "The calls"), every choice made where the design was silent, and what each step and each review changed. It is long and written in build order. For what ekip is and how to start it, read the README at the root.

Mentions of "the blueprint" are to the design document the build followed, and mentions of files under `review/` other than `BACKLOG.md` are to review notes; neither is in this repository. Commands are shown as they were when each part was written: `ekip tools --install` is now `ekip harness install`.

Steps 1 and 2 of the swarm harness build order: the log and its calls, the node that wakes
agents, runs their bodies and answers their calls over MCP, and real harnesses driven over ACP
in a sealed habitat. Step 1 is described first, as it was written. Step 2a has its own part,
"Step 2a: wakes, bodies and the calls over MCP", which also says what it changed in what comes
before it: the format number, one more kind of grant, and a subscription that may be a timer
alone. Step 2b has its own part after that, "Step 2b: real harnesses over ACP in a sealed
habitat": the sandbox, the egress proxy, the ACP body, sign-in, and what the first runs with
Claude Code and Codex showed.

Each writer has its own signed, append-only file, and each event in it names the one before, so
a file is a hash chain. Those files are the truth. A SQLite index beside them is built from them
and can be deleted at any time. Four calls work on the log: `emit`, `query`,
`fetch`, `subscribe`. A small set of grants and spaces decides who may call what. An importer turns
a session recorded by the swarm-scope recorder into such a log.

The specification is the blueprint (Draft 2.6 when this was written), a design document kept outside this repository. This file states the on-disk format precisely
enough to write a second reader, lists every choice made where the blueprint is silent, and says
where the blueprint could not be built as written.

`ekip` is a working name. It is written once, as the package name in `Cargo.toml`: the binary, the
swarm's folder (`.ekip`), the state folder, its environment variable (`EKIP_STATE`) and the help
text derive from it. The library is called `kernel`. To rename,
change that line and the workspace member in `../Cargo.toml`, and rename this folder.

## Try it

```bash
cargo build --release
cargo test
```

```bash
ekip init --as ada                          # in an empty folder: you are its person and hold the root grant
ekip id scout                               # a key pair for an agent; prints its identity
ekip person <key> --as ada                  # say that another key is a person too
ekip space board --as ada
ekip grant write --to scout --in board --as ada
ekip grant read  --to scout --in board --as ada
ekip emit --in board --body "a note" --tag note --as scout     # prints the event id
ekip query --in board --as scout            # events as JSON lines, then {"cursor": ...}
ekip query --refs <id> --as ada             # which events refer to this one
ekip fetch <hash> --as scout                # an event as JSON, or a blob as its bytes
ekip subscribe --in board --tag mention --timer 60000 --as scout
ekip import ~/.swarm-scope/events/<session>.jsonl --as ada
ekip verify                                 # read every file again, list what is wrong
ekip rebuild --accept <writer>              # after a file was lost for good: take that writer's file as it is
ekip status
```

And since step 2a:

```bash
ekip body answerer /path/to/scripted answerer      # a command this node may run as an agent's body
ekip serve                                         # the node: wakes agents, runs bodies, answers their calls. Until interrupted.
ekip spawn --seed "answer whoever mentions you" --body answerer --name bea \
           --grant read:board --grant write:board --as ada         # prints the agent: its record and its identity
ekip grant spawn --to bea --body answerer --as ada # let an agent create agents, for the bodies named
ekip lens '{"filters":[{"tainted":false}],"limit":8192}' --as bea  # what bea sees at a wake
ekip digest bea                                    # what bea would be handed if it woke now. Writes nothing.
ekip subscribe --timer 0 --as bea                  # arm an agent by hand: it wakes after the node's shortest timer
```

And since step 2b (more under "Try it" in its part):

```bash
ekip tools --install                               # the ACP adapters of Claude Code and Codex, pinned
ekip secret set claude                             # a credential, read from standard input, never shown
ekip body claude --harness claude                  # a harness as a body, sealed in its habitat by `serve`
ekip sessions                                      # how each session ended and what it used
```

`ekip serve` has options for the batching window, the rest between an agent's sessions, the
shortest timer, and how many sessions, agents and mentions it allows: see "The node" in the
part on step 2a.

A refused call exits with status 2 and says why. `--time` prints the elapsed milliseconds.

## On disk

In the folder the swarm was started in:

```
.ekip/
  root                 the id of the swarm's first event, 64 hex digits and a newline
  log/<writer>.jsonl   one file per writer, one event per line          (the truth)
  blobs/<aa>/<rest>    bytes stored under their hash                    (the truth)
  index.sqlite         the index                                        (rebuilt from the above)
```

In a folder of the user's own, outside the swarm's folder:

```
<state>/<root id>/
  node.key             this node's secret key
  keys/<name>.key      secret keys of the writers this node signs for
  agents/<name>.key    secret keys of the agents it runs (step 2a), apart from the others
  heads                what this node has seen of each writer
```

`<state>` is the environment variable `EKIP_STATE` when set, else `$XDG_STATE_HOME/ekip`, else
`~/.local/state/ekip`. The folders are mode 700 and the key files mode 600. Nothing secret and
nothing that is this node's memory is in the swarm's folder: what runs in that folder, such as an
agent in a sandbox rooted there, can read the log and cannot sign for anyone. A state folder
inside the swarm's folder is refused.

`root`, `log/` and `blobs/` are what two nodes of the same swarm have in common. `heads` has one
line per writer, `<writer> <count> <id>`: how many events of that writer this node has seen and
the id of the last. It is not a cache. It cannot be rebuilt from the files, because it is what
the files are checked against (see "A file that went backwards").

A key file holds the 32-byte Ed25519 seed as 64 lower-case hex digits and a newline. An identity,
of a writer or of a node, is the Ed25519 public key as 64 lower-case hex digits. Upper-case hex
is invalid everywhere.

**Hashes and signatures are tagged.** Every hash is BLAKE3 with 256 bits of output, written as 64
lower-case hex digits, and every signature is Ed25519. Each is made over a short ASCII tag, one
zero byte, then the data, so that the same bytes can never count as two kinds of thing:

| Use | Input |
| --- | --- |
| the id of an event | `event`, 0x00, the canonical form |
| the hash of a blob | `blob`, 0x00, the bytes |
| the message a writer signs | `sig`, 0x00, the 32 bytes of the id |
| the message a node signs | `stamp`, 0x00, the stamp's fields (below) |

A blob is stored at `blobs/<first two hex digits of its hash>/<the other 62>`. The file content is
the bytes, nothing else. A blob whose bytes no longer hash to its name is an error, not a result.
The hash of the empty blob is `953cf33a1d91a0c4f258950a9da2b99480e1e7e67c2217806d63b5d0b72dfb8f`.

### A line

A writer's file is UTF-8. Its name is `<writer>.jsonl`, where `<writer>` is the writer's identity.
Every line ends with one line feed and is one JSON object with a member `event` and, optionally,
a member `stamp`. Key order and whitespace inside a line do not matter. These make a line
invalid: any unknown member, at any level; `null` anywhere, since an optional member is either
absent or has a value; a carriage return before the line feed.

`event`, what the writer wrote and signed:

| Member | Type | Meaning |
| --- | --- | --- |
| `id` | hash | BLAKE3 of the canonical form below |
| `at` | `[ms, counter]` | hybrid clock: wall milliseconds since 1970 (at most 2^53 − 1), then a counter (below 2^32). The writer id, `by`, is the third component |
| `by` | identity | who wrote it. Must equal the file's name |
| `via` | hash, optional | the id of the record that allows this event: the grant used to write, or, on a person record, the record that makes its writer a person |
| `in` | hash, or `"kernel"` | the space: the id of the event that created it, or the kernel's own space |
| `prev` | hash, optional | the id of this writer's previous event. Absent on its first |
| `refs` | array of hashes | events or blobs this event answers, checks, replaces or builds on |
| `tags` | array of strings | free words. Each is at most 128 bytes and holds no control character, nor U+2028 or U+2029 (since the review of step 2a) |
| `weight` | integer, optional | magnitude at most 2^53 − 1 |
| `verdict` | `"holds"` or `"fails"`, optional | |
| `body` | string, or `{"blob": hash}` | free text in the line, or bytes in the blob store |
| `sig` | 128 hex digits | Ed25519 signature by `by` |

`stamp`, what the kernel added:

| Member | Type | Meaning |
| --- | --- | --- |
| `node` | identity | the node that stamped |
| `origin` | `"person"`, `"admitted"`, `"internal"` or `"outside"` | where the event came from |
| `tainted` | boolean | the session that wrote it had read outside content |
| `sig` | 128 hex digits | Ed25519 signature by `node` |

### Canonical form, id, signature

The canonical form of an event is one JSON object holding the writer's fields except `id` and
`sig`:

- keys in this order: `at`, `body`, `by`, `in`, `prev`, `refs`, `tags`, `verdict`, `via`,
  `weight` (ascending byte order);
- `prev`, `verdict`, `via` and `weight` are left out when absent, and `null` never appears;
- no whitespace anywhere;
- integers in decimal with no leading zeros, a minus sign only for a negative `weight`;
- arrays in the order the writer gave;
- strings as UTF-8 between double quotes, with exactly these escapes: `\"`, `\\`, `\b`, `\f`,
  `\n`, `\r`, `\t`, and `\u00xx` in lower-case hex for every other character below U+0020.
  Nothing else is escaped: not `/`, not U+007F, not non-ASCII characters.

For this shape that is RFC 8785 (JSON Canonicalization Scheme) restricted to integers.

- `id` is the hash of `event`, a zero byte, and those bytes.
- `sig` is the Ed25519 signature (RFC 8032, no prehash, no context) over `sig`, a zero byte, and
  the 32 raw bytes of the id, not its hex. Verification is strict: small-order keys and
  non-canonical encodings are rejected.
- A stamp's `sig` is the node's Ed25519 signature over `stamp`, a zero byte, and the UTF-8 bytes
  of `{"id":"<id>","node":"<node>","origin":"<origin>","tainted":<true|false>}`, with no
  whitespace.

A vector to test a reader against, with the writer's seed being the byte `07` thirty-two times.
More are in `tests/golden.rs`, including one with escapes and non-ASCII text.

```
writer     ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c
canonical  {"at":[1764770000001,0],"body":{"blob":"0101010101010101010101010101010101010101010101010101010101010101"},"by":"ea4a6c63e29c520abef5507b132ec5f9954776aebebe7b92421eea691446d22c","in":"kernel","prev":"1212121212121212121212121212121212121212121212121212121212121212","refs":[],"tags":[],"verdict":"fails","weight":-5}
id         099b836fc58036f8e320f7ddb3d87515d8091ccdfb0dc8a5ef07efe6cda1c730
sig        de13824c5525742632af2e7dd1bea8860a02de378ad70c3b0719afb5030e27b03a8c9532d466a45ab58f17dcd0217dbf8ff13d6884ab643b8d9abd2184815f01
```

And a stamp, with the node's seed being the byte `09` thirty-two times:

```
node     fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618
fields   {"id":"9c52fe8a29ae398a05db35579deeb087847e778cd0f4fbe5fe871d6ee5202f37","node":"fd1724385aa0c75b64fb78cd602fa1d991fdebf76b13c58ed702eac835e9f618","origin":"internal","tainted":true}
sig      d6554ad528b726adc2fe9396238bf726a8c7c10e029a2da763f1c596307144556157f26079d099d422df7257d096881d5ff041e3b0aa0276003874ca3a52a60a
```

### Reading the files

Reading has two passes. A line that fails a check is left out of the log, recorded with its
writer, its line number (from 0, counting every line) and the reason, and reading goes on with
the next line. `ekip verify` lists these lines.

**Pass 1, each file on its own, each line in order.** The line is kept when all of these hold:

1. it does not end with a carriage return, it is UTF-8, and it parses as the object described
   above, with no unknown member and no `null`;
2. `event.by` equals the file's name;
3. every hash has the right shape, every number is in range, and every tag is a label (at most
   128 bytes, no control character, no line or paragraph separator);
4. `id` is the hash of the canonical form;
5. `sig` verifies;
6. if there is a stamp, its `sig` verifies against `stamp.node`;
7. `prev` is the id of the last kept line before it in this file, and is absent when there is
   none;
8. `at` is strictly greater than `at` of the previous kept line of this file;
9. no kept line of any file has the same `id`.

Rule 7 makes the kept lines of a file a chain, and it decides how skipping and chaining live
together. A line that is skipped for another reason (half-written, not JSON, not this writer's)
is not a link: the next event names the last kept line, and the chain passes over it. A line that
was a link and no longer verifies takes everything after it along, since each later line names
an id that is no longer kept. A line that names an event which already has a successor, or names
nothing when the file already has events, is a fork: the branch that comes first in the file
stands, the other is rejected with what was built on it. An event that pass 2 finds not allowed
is still a link: it is signed and chained, only not permitted.

**Pass 2, all kept events together, in merged order.**

The merged order is defined over the events kept by pass 1. An event depends on the events whose
ids appear in its `prev`, `refs`, `via` and `in`, when those are among the kept events. Those
dependencies are read from the envelope alone. Whether an event is allowed is judged from its body
too, and one that can never be allowed has no place (below). Start with nothing placed. Repeatedly, among the events whose
dependencies are all placed, place the one with the smallest `(at[0], at[1], by, id)`, comparing
`by` and `id` as byte strings. A cycle cannot occur, since an id is a hash of the ids it names.
The root is placed first.

An event that can never be allowed is left out as soon as its dependencies are placed, without
waiting for its turn by the clock, and what names it no longer waits for it. (Until 0.2.2 it kept
its place. The index as it is written never knew of it, so an allowed event that named one with a
clock far ahead sat in one place live and in another after a rebuild, and the last budget set
could change.) Three records are judged also by what they do not name: a space an agent makes, by
how many there are; a promotion, by the kinds its outbox was last given; and (since 0.2.4) an open
agent, when the giver of its writer's grant also wrote a sealed agent record for the writer's key,
by whether the writer is a person. Refused, from a writer who holds the grant each takes, such a
record keeps its turn, and the node reads the files again
after a write that belongs before it. No other refused line causes that. An accepted one dated
ahead does, and some take no grant (a timer): `review/BACKLOG.md`. (`tests/order_live.rs`)

The signed lines and the format did not change with this in 0.2.3, and what they are read as can:
the first open builds the index again, and a swarm whose rebuilt index gave one budget, ceiling or
grant may give another, the one the running node had. An older build still reads the old order.

When every writer's clock was ahead of everything it had read, this is the order of the hybrid
clocks. When a clock was behind, an event still comes after what it refers to. Wall time alone
never decides.

Going through the events in that order, each is checked against the rules below. One that fails
is left out, with the reason "not allowed: ...". The valid events, numbered from 1 in merged
order, are the log.

Every rule looks only at events the event depends on, directly or through them. That is why a
record of the kernel names in `refs` whatever it rests on besides its `via`. So whether an
event is valid never depends on a clock: with the same files, any assignment of clocks gives the
same valid events, in a possibly different order. (`tests/order.rs` checks this as a property.)

Rules for an event whose `in` is not `"kernel"`:

- the space exists: `in` is the id of a valid `space` record;
- `via` is the id of a valid grant whose holder is `by`, and that grant is a root grant or a
  write grant on this space;
- if the space is private, `by` is its owner;
- there is no `verdict` (see the choices below).

Rules for an event in the kernel's space. Its body must be inline text holding one of these JSON
objects, with no other member, and no `verdict`:

| Body | Valid when | Effect |
| --- | --- | --- |
| `{"op":"root","format":2}` | its id is the content of the `root` file, it has no `via`, and `format` is 2 | its writer is a person, and holds a root grant that may be passed on |
| `{"op":"person","key":K}` | `via` is the record that makes the writer a person: the root event if the writer wrote it, or a person record whose `key` is the writer | `K` is a person. Nothing else follows: no grant, no right to anything |
| `{"op":"space","name":S,"rule":"open"}` or `{"op":"space","name":S,"rule":"private","owner":K}` | `via` is a root grant held by the writer. A private space names an owner, an open one does not. `S` is a label, like a tag (since the review of step 2a) | a space whose id is this event's id |
| `{"op":"grant","to":K,"what":W,"space":ID,"pass":B,"bodies":[...]}` with `W` one of `root`, `read`, `write`, `spawn`; `space` present when `W` is `read` or `write`, absent otherwise; `bodies` optional, and only when `W` is `spawn` | `via` is a grant held by the writer that may be passed on and is either a root grant or a grant of the same `what` on the same space, and, for a spawn grant that names bodies, one whose bodies include these. Or (step 2a) `via` is a key record the writer wrote, `space` is the agent record it answers, and `K` is the writer: an agent takes its own journal. The space exists and is named in the event's `refs`. A write grant on a private space goes only to its owner | `K` holds the grant; `pass` says whether `K` may pass it on; `bodies` limits a spawn grant to those bodies |
| `{"op":"subscribe","filter":F,"timer":MS,"cursor":C}`, each optional, `filter` or `timer` present; `timer` at most 2^53 − 1 | there is no `via`. `F` is well formed and `C` is a cursor. Every space the filter names is the kernel's or exists and is named in `refs`, and `refs` names a grant held by the writer that is a root grant or a read grant on that space | a recorded subscription. With no `filter` it is a timer alone: no event fires it. With a `cursor` the filter matches only past it (step 2a) |

Step 2a adds five records: `agent`, `key`, `lens`, `wake` and `close`. They are in "Format 2" below.

In every record, an optional member is absent or has a value, never `null`. An open space has no
`owner` member at all.

A filter `F` is an object with any of: `in` (array of spaces: any of them), `by` (array of
identities: any of them), `tags` (array: all of them), `refs` (one hash), `origin`, `tainted`.
It is well formed when every space is `"kernel"` or a hash, every identity is one, and `refs` is
a hash.

**Format and unknown records.** The root record says which format the swarm is written in. This
document describes format 2: the envelope, the canonical form and the tags of format 1, unchanged,
the five records above, and the five of step 2a. A node opens only the formats it knows, and
refuses the others whole: `open` fails with "this swarm is written in format N, and this build
reads format 2". This build does not open a swarm of format 1: none exists to carry over.

Within a format the set of records is closed, and a node does not skip what it does not
understand. An event in the kernel's space whose body is not one of the ten records, or has a
member they do not have, is treated in one of two ways:

- Its `via` is a grant its writer holds, or the record that makes its writer a person. Then it
  may be a record of a later format that changes who is allowed what, a revocation for instance.
  The node stops: every call fails, naming the writer and the line, until a build that
  understands the record reads the log. `ekip verify` and `ekip status` still answer.
- It rests on nothing its writer holds. Then it is not valid, like any event its writer may not
  write, and reading goes on. A key nobody gave anything to cannot stop a node.

Either way the event remains a link of its writer's chain. Anything a reader would have to
understand differently, a new record included, is a new format number, and every record that
changes who may do what must rest on a grant or a person record through `via`, so that an older
node stops at it. How a swarm moves from one format to the next is not decided yet.

**Who is a person.** The key that wrote the root event, and every key a person has named with a
`person` record. Holding a grant, the root grant included, makes nobody a person. A node stamps
`person` on what a person writes and `internal` on everything else it writes.

**What a stamp counts for.** A node believes only the stamps it signed itself: `stamp.node` equals
its own identity. For every other event, with a stamp from another node or with none, the node
counts the origin as `outside` and `tainted` as true. So the same files give the same events and
the same order on every node, and each node its own view of where they came from.

A node's own stamp also says that the event went through its `emit`, where `refs` are checked.
So a reference, in `refs` or as a blob body, lets others fetch the item only when it sits in an
event this node stamped. In any other event it is recorded, can be queried, and opens nothing.

### A file that went backwards

A chain shows a break in the middle. It cannot show that its end is missing: a file cut after
any line, or an older copy of it, is a complete and valid chain. So the node remembers, in
`heads` in its state folder, how far it has seen each writer: a count and the id at that count. Whenever it reads a
file again, the file's chain must still have that id at that position.

| What happened to the file | What the node sees | What it does |
| --- | --- | --- |
| It lost its last lines, or an older copy replaced it, or it is gone | fewer kept events than it has seen | every call fails: "holds N events where this node has seen M: it lost its last lines or is an older copy" |
| Another history replaced it, at least as long | a different id at the position it remembers | every call fails: "event number M is not the one this node has seen: another history (a fork)" |
| A second branch was appended to it | lines that name an event which already has a successor | those lines are rejected as "fork", the first branch stands, calls go on |
| It grew | the remembered id in place, more after it | the node remembers the new end |

While a file is behind what the node has seen, no call reads or writes anything, on any space.
`ekip verify`, `ekip status` and the library's `rejected`, `lost` and `head` still answer. Putting
the newer file back ends it with nothing to decide. `ekip rebuild --accept <writer>` ends it the
other way: the node forgets what it had seen of that one writer and takes its file as it is.
Every other writer is still held to what the node has seen, so accepting one loss never hides
another. A line of `heads` with a count of zero makes the file damaged, which is an error. Deleting the index does not
forget anything, and neither does deleting the whole swarm folder's index and blobs: `heads` is a
separate file, outside the folder.

This protects a node against a file going backwards from what that node has seen. A node that
never saw the longer file cannot know it existed.

### The index

`index.sqlite` is not part of the format. It is rebuilt whenever a writer's file differs from
what was indexed in size, in modification time, or in the time of its last change of any kind
(which a copy that preserves the modification time cannot preserve), when the root or the node
key differs, and on `ekip rebuild`. It is never the only copy of anything, so it is written without syncing to disk.

## The calls

| Call | Does | Refused when |
| --- | --- | --- |
| `emit(space, body, refs, tags, weight?, verdict?)` | appends an event to the caller's file. The kernel picks the grant (`via`), a write grant on the space if the caller holds one, else its root grant, and sets `prev` and `at` | the caller holds no write grant on the space; a ref names something the caller could not itself fetch at that moment; the space is private and the caller is not its owner; a `verdict` is given; the space is the kernel's |
| `query(filter, cursor, limit)` | returns matching events the cursor has not passed, in merged order, and a new cursor. Never waits | the filter names a space that does not exist, or one the caller holds no read grant on |
| `fetch(hash)` | returns one stored item: an event, or a blob's bytes | no event in a space the caller can read is the item, or, stamped by this node, names it in `refs` or has it as its body |
| `subscribe(filter, timer?)` | records the filter and the timer, and names in `refs` the grants that let the caller read the spaces and the spaces. The node's wake loop reads them (step 2a) | the filter names a space that does not exist, or one the caller cannot read |
| `grant(to, what, space?, pass)` | passes a permission on | the caller does not hold it with the right to pass it on |
| `create_space(name, rule, owner?)` | creates a space; the owner of a private one gets its read and write grants | the caller holds no root grant |
| `name_person(key)` | says that a key is a person | the caller is not a person |

The first four are the blueprint's. `grant` is here in its smallest form because without it no
grant could exist. `spawn` came with step 2a. Emit's second refusal in the blueprint, "out of energy", is
not built: energy is a later step.

A filter that names no space is never refused. It covers the spaces the caller can read. A
filter that is not well formed, or a timer above 2^53 − 1, is an error, not a refusal.

**A call happens whole or not at all.** Nothing a call produces reaches a file, a line or a blob,
until the call has succeeded; a refused call leaves no trace. A call made of several steps, such
as creating a private space and granting it to its owner, or a batch, is one call. A step that is
refused inside a batch that goes on is undone alone. (If the disk fails while a finished call is
being written out, lines of some writers may be there and others not. Each is a valid line.)

**The clock.** A new event's `at` is later than every event in the log whose clock is at most
five minutes ahead of this node's wall clock, and later than its writer's previous event. An
event from further ahead is read and kept like any other, and sorts where its clock puts it, but
no clock follows it. A clock never wraps: when the counter is used up the milliseconds move on
by one. A writer whose own file has reached `[2^53 - 1, 2^32 - 1]` can write no more, and is told
so; nobody else is affected. No event is rejected for its clock being far ahead, so the same
files give the same events on every node.

**Taint.** A session that reads an outside or tainted event is tainted. A blob is as clean as the
cleanest event this node stamped that carries it as its body: who else carries it or refers to
it changes nothing, since its bytes are what they are.

**The cursor** says, for each writer, how many lines of its file the reader has passed. As text:
`<writer>:<count>` joined by commas, and the empty string is the beginning. A page that is not full
moves the cursor past everything indexed. A full page moves it past what the merged order places
at or before the last event returned. A cursor belongs to the filter it was made with.

## The importer

`ekip import <file> --as <person>` reads a swarm-scope recorder file and writes it through the
same calls as anyone else. The importer must be a person holding a root grant, and the whole
import is one call: it is written entirely or not at all. The kernel never reads those lines; the importer does.

- The session becomes an open space named `scope:<session>`. Importing it twice is refused.
- Each recorded agent becomes a writer: a key named `scope-<first 8 of the session>-<agent>` and
  read and write grants on the space. Read, because its events refer to events of the session.
- A line of kind `human` from the agent `main`, whose text is not an injected notice, is written
  by the person, so it is stamped `person`. Everything else is written by its agent and stamped
  `internal`. A `human` line of a subagent is the brief its parent wrote, not a person.
- Lines are written in the order of their `ts`, not of the file: the recorder appends transcript
  events in batches after the fact.
- Where hooks and the transcript recorded the same message or tool call, the hook's line is kept
  and the transcript's is skipped, as the recorder's own reader does.
- `tags`: the kind, plus `tool:<tool>` and `mark:<mark>` where present.
- `refs`: an agent's events name the person's message (main) or the `agent_start` (subagent) they
  follow; a person's message names the last event of the main agent; a tool call with a `child`
  names that subagent's first and last events.
- `body`: the recorder's line, byte for byte. Lines over 4096 bytes are blobs.
- `at` is the time of the import, not the recorded time. The recorded time stays in the body.

## Choices made where the blueprint is silent

1. **Identity is a key.** `by` is an Ed25519 public key. Names such as `ada` are file names in
   `keys/` on one node and appear nowhere in the log.
2. **Hash and signature.** BLAKE3-256 and Ed25519, as suggested, each over a tag (`event`,
   `blob`, `sig`, `stamp`), a zero byte, and the data. The working name is in no signed byte.
3. **The clock.** `at` is `[ms, counter]` and the writer id breaks ties. The node keeps one clock
   for all its writers. Another writer's clock moves it forward only when it is at most five
   minutes ahead of the wall clock (one constant, `CLOCK_AHEAD_MS`). A clock never wraps.
4. **Integers only.** The canonical form has no floating-point number. `weight` is an integer,
   and what it means, and how it decays, is left to the step that adds marks.
5. **Body.** A string in the line, or the hash of a blob. Through the calls, text up to 4096
   bytes stays in the line; longer text and all bytes go to the blob store.
6. **`refs` name events or blobs**, both by hash, and only ones the writer could fetch when it
   wrote. (Reversed after review. Before: any hash, seen or not.)
7. **A space is named by the id of the event that created it.** Its name is a label. Two nodes can
   create two spaces called `board` before they meet; then the name is ambiguous and the id is
   used. The kernel's space is the fixed word `kernel`.
8. **`via` is absent** on the root event and on subscriptions, which use no grant.
9. **The stamp sits on the event's line** as a separate object signed by the node. A line with an
   invalid stamp is rejected. A line with no stamp, or another node's, counts as outside.
10. **A person is the writer of the root event, or a key a person has named.** Their events are
    stamped `person` and are never tainted. Everyone else's are `internal`, a root holder's
    included. Nothing in this step stamps `admitted` (no gates) or writes `outside` on purpose
    (no adapters); `outside` appears only as what an unstamped or foreign-stamped event counts
    for.
11. **Taint follows a session.** A session is one caller's sitting: once `query` or `fetch` hands
    it an outside or tainted event, everything it writes is stamped tainted. On the command line a
    session is one command, so taint does not carry from one command to the next.
12. **Grants.** Three kinds: `root`, `read` and `write` on one space. Read and write are
    independent. Root covers every space and says nothing about who holds it. A grant carries
    `pass`, the right to pass it on. No limits, no expiry, no revocation yet.
13. **Spaces.** Only a root holder creates one. A private space has one writer: no write grant on
    it can go to anyone else, and the root holder cannot write to it either. Reading it takes a
    read grant like any other space.
14. **Verdicts.** The field is in the envelope so the format does not change later. Since no
    verifier can be assigned yet, every event carrying one is refused.
15. **Fetch covers events and blobs**, and gives the same refusal for an item that does not exist
    as for one the caller may not have.
16. **Subscriptions** are events in the kernel's space, written by the subscriber. Each names
    in `refs` the grants and spaces it rests on. The timer is milliseconds from when it was
    written. They accumulate; which one counts is for the wake step (decided in step 2a: a wake
    spends them, choice 40).
17. **Invalid lines are skipped, not fatal**, and what was chained to them goes with them. Later
    lines are still read, and are kept when they follow the last kept line. So a stray line costs
    nothing, and a damaged event costs the rest of that writer's file.
18. **Durability.** The lines of a call are written when it has succeeded, one `write` per
    writer's file, opened for appending. No `fsync`.
19. **Unknown members and unknown records are invalid.** The format has a number, written in the
    root record, and a node opens only the formats it knows. There is no version number in a
    line.
20. **A blob enters the log only as the body of an event.** There is no separate call to store
    bytes: nobody could fetch such a blob, so under the `refs` rule nobody could refer to it. To
    attach several, emit each as an event and refer to those. Blobs are never collected.
21. **What a node has seen is a file of its own**, `heads`, outside the index and outside the
    swarm's folder, so that deleting the index or changing its tables forgets nothing.
22. **A file that went backwards stops every call**, not only those touching that writer. Blunt,
    and the simplest thing that cannot be missed.
23. **The `refs` rule is for callers; the kernel's own records are exempt.** The rule is
    applied at `emit` and carried by the stamp, not checked again when a file is read. A record
    of the kernel names in `refs` the records it rests on: a grant its space, a subscription its
    grants and its spaces. The kernel fills these in, as it fills in `prev`, `via` and `in`, and
    its writer need not be able to fetch them: they are records of the kernel's space, which a
    writer names without reading. This opens nothing, since a reference counts for `fetch` only
    for those who can read the space it is in, and the kernel's space is read with a root grant.
24. **Keys are kept per user, per swarm**, under the swarm's root id. So one account runs one
    node per swarm. A second folder of the same swarm on the same account must be given a state
    folder of its own, or the two would share a key and a memory.
25. **An unknown record stops a node only when it rests on something.** See "Format and unknown
    records". The other choice, stopping at any unknown record, would let any key stop any node
    its file reaches.
26. **Accepting a loss is per writer.**

## Two holes closed after review

Findings 3 and 4 of the first version were about the envelope. Both are changed here, at the owner's
decision of 3 December 2026.

**Finding 3, the fetch rule could be satisfied by the caller.** `refs` were chosen by the writer
and checked by nobody, so a caller that knew a hash and could write to any space it read could
refer to the item and then fetch it. Now `emit` refuses a ref the writer could not itself fetch
at that moment: an unknown hash, or an item reachable only through a space it cannot read. A
reference still publishes an item to the readers of the space, and that is the point of it, but
only someone who already has access can publish. Three things had to follow for the rule to be
consistent:

- A reference counts for `fetch` only in an event this node stamped. `emit` runs on one node, and
  a line written around the kernel or on another node was checked by nobody this node believes.
  Checking `refs` again when reading files was the alternative. It would make an event invalid
  whenever the file it refers to has not arrived yet, and it could not cover a blob named as a
  body, so it was not built.
- The separate call to store a blob is gone (choice 20).
- The importer gives each agent a read grant as well.

**Finding 4, "append-only" could not be checked from the envelope.** Now every event carries
`prev`, the id of its writer's previous event, inside the signed fields, and each node remembers
how far it has seen each writer. A file that lost its last lines, was replaced by an older copy,
or holds another history is detected on its own node and when it arrives from elsewhere at a
node that has seen further. "A file that went backwards" above says how each case behaves.

## What the outside review changed

An outside review of the version with `prev` (commit 455fa68) found eight problems of format. All
eight were reproduced by a test that failed before the fix; the tests are in `tests/review.rs`
and `tests/order.rs`. Every change below alters ids or the layout. No log existed to migrate.

1. **A clock at the end of its range stopped the node.** One signed line at `[2^53 - 1, 2^32 - 1]`
   from a writer with no grant made every later write overflow. Now the clock is checked
   arithmetic, a far-ahead clock moves nobody's clock, and the write path applies the reader's
   own rules for a line before it writes one.
2. **A clock could make a valid record invalid.** A subscription or a grant placed before the
   grant or space it needed was rejected. Now a record of the kernel names what it rests on
   (in `refs`, see 13), and validity depends on nothing else.
3. **A reference could taint a clean blob for everyone.** Now a blob is as clean as its cleanest
   carrier stamped by this node.
4. **A refused call could leave a line on disk.** Creating a private space wrote the space and
   then failed on the grant. Now nothing reaches a file until the call has succeeded.
5. **An event id and a blob hash were the same function.** A blob holding an event's canonical
   form had that event's id. Now all four uses of a hash or a signature are tagged.
6. **Holding the root grant made a person.** A person could turn an agent into one by passing
   root on. Now a person is the writer of the root, or named by a person in a record of its own.
7. **Secret keys and the node's memory were in the swarm's folder.** Now they are in a per-user
   state folder outside it.
8. **No version.** Now the root record carries the format number, a node refuses a format it does
   not know, and the set of kernel records is closed within a format.

The full text of the review had seven more, each again reproduced first (item 14 on a copy of the
reviewed commit, since its fix had already landed with item 4):

9. **The reader was looser than this document.** An open space with a non-hash `owner` was
   accepted, `null` was read as absent, and a line ending in CRLF was read. All three are now
   invalid.
10. **`heads`.** A count of zero made the node panic; it is now a damaged file. Accepting a loss
    forgot every writer, so it also accepted any other file that had gone backwards; it now
    takes one writer.
11. **Filters and timers.** A timer above 2^53 − 1 was stored as a negative number, a root holder
    could name a space that does not exist, and a filter's writers and reference were not
    checked to be ids. All are refused or errors now, in the calls and in the files.
12. **An unknown record was skipped.** An older node would have ignored a future revocation and
    carried on. Now it stops, when the record rests on something its writer holds.
13. **The merged order read bodies.** After item 2, a kernel record's dependencies were taken
    from its body. Now they are in `refs`, and no body is read to order events.
14. **A failed import left lines behind**, as a failed `create_space` did. Covered by item 4.
15. **A copy of the same length with its old modification time went unnoticed** until `verify`.
    Now the time of the file's last change of any kind is compared too.

## Where the blueprint did not hold as written

**1. "The kernel never reads the body" against grants, spaces and subscriptions.** The files are
the only truth and the index is rebuilt from them, so every grant, space and subscription has
to be in a file, as an event. The envelope has nowhere to put "to whom, what, on which space".
The same will be true of energy, which the blueprint itself describes as "an event with a from,
a to, an amount and a reason". Built here: one reserved space, `kernel`, where the bodies are
the kernel's own records and are parsed strictly. In every other space the rule holds: the body
is never read.

**2. A cursor cannot be a position in the merged order.** Logs merge when read, so an event from a
laptop that was offline lands in the middle of the order, behind any position a reader already
passed, and would never be delivered. Built here: the cursor counts lines per writer, which
never skips and can be computed from the files alone.

**3 and 4** are closed: see the section above.

**5. "Internal" does not travel.** A stamp is trusted only from one's own node or the relay, so on
a second laptop every event written on the first counts as outside and taints whoever reads it.
That is what the blueprint says, and it means that until the relay step two people's agents
reading a shared space are all tainted.

**6. An import cannot keep the recorded times in `at`.** The clock of a file only moves forward
and the person who imports already has later events, so imported events carry the time of the
import. Replay with decay (the marks step) needs the recorded time, which today is only in the
body.

Found while closing 3 and 4:

**7. Not all of a node's state is "files that are the truth" or "an index rebuilt from them".**
Whether a file lost its end cannot be read from the file. It takes a memory of how far the node
had seen, which is neither shared truth nor rebuildable. `heads` is the first state of that third
kind. It also only knows what this node saw: a node that receives an old copy first has nothing
to compare it with. Heads signed by their writers and passed between nodes would cover that.

**8. A key writes from one node.** Two nodes appending to the same writer's file each extend the
same `prev`, which is a fork. So a person with two laptops is two writers, each with its own key
and its own root grant. The blueprint's "two laptops never write the same file" already implied
it; with `prev` it is enforced.

**9. Whatever carries files between nodes must check before it writes.** The kernel reads the
files as it finds them. A carrier that puts an older or forked copy on disk stops the node until
the file is restored or a person accepts the loss. `Kernel::head` gives a carrier what it needs
to refuse such a file instead.

**10. References do not travel either.** Like stamps (finding 5), a reference made on another
node opens nothing here, so a teammate's attachment cannot be fetched by local agents until this
node trusts some other node's stamps.

Found while making the review's changes:

**11. A valid event far in the future costs a re-read on every write.** It stays last in the
merged order while everything written afterwards belongs before it, so each call that writes
ends by reading the files again to place its events (half a second for 9,000 events). A writer
with a grant can cause this with one line. Inside a batch, events written after such an event
appear last to a query until the batch ends. Placing an event in the index without a full
re-read would remove the cost.

**12. `via` now means "the record that allows this event"**: usually a grant, on a person record
the record that makes its writer a person. The envelope's own description, "the grant used to
write", is narrower than what the field has to carry.

**13. The root grant is still everything but a name.** A root holder that is not a person can
create spaces, read everything and pass root on. The blueprint holds a new grant for a person's
answer; nothing here does yet.

## Step 2a: wakes, bodies and the calls over MCP

Step 2 of the build order is "bodies and sandboxes". It is built in two parts, at the owner's
decision. This is 2a: everything that needs no model and no real harness. A node runs for a
swarm folder. It wakes agents, hands each a digest, runs its body in a habitat, answers its calls
over MCP, and closes the session when the body ends. Agents coordinate with no polling, and
there is no call an agent could wait in. Part 2b drives real harnesses over ACP in a sealed
habitat. Nothing of it is built; the two traits in `src/body.rs` are where it goes.

An outside review of the first version (commit ea99449) found nine problems and settled five
points of design. This part describes the code after it. "What the outside review of step 2a
changed", below, lists each item.

| File | Holds |
| --- | --- |
| `src/lens.rs` | the lens, the pinned rule, ranking and selection, the digest and its text. Pure functions |
| `src/wake.rs` | who wakes next and when. A pure function |
| `src/agent.rs` | spawn, the lens record, what should wake an agent, building a digest, the wake and close records |
| `src/body.rs` | the `Body` and `Habitat` traits, a command as a body, a folder as a habitat, what the node remembers of both |
| `src/node.rs` | the running node: sessions, tokens, the wake loop, a tool call |
| `src/tools.rs` | the seven tools: names, descriptions, argument shapes |
| `src/serve.rs` | the node's thread and the MCP server |
| `src/bin/scripted.rs` | agents with a fixed script |

Step 1's files changed in few places: `kernel.rs` (the new records, the `spawn` grant and its
bodies, a subscription's timer and cursor, `Session::taint`, the name of a space), `index.rs`
(their rules and tables), `event.rs` (what a tag may hold), `store.rs` (the folder of agent
keys), `import.rs` (tags made from a recording), `lib.rs`, `main.rs`, and eight lines of step 1's
tests where the format number or a record is written out.

### What is new on disk

```
.ekip/
  log/<node>.jsonl     the node is a writer now: its wake and close records
  habitats/<16 hex>/   one folder per agent, named by the start of its record's id

<state>/<root id>/
  agents/<name>.key    the secret keys of the agents this node runs, apart from keys/
  bodies.json          the commands this node may run as bodies, by name
  tainted              the habitats a tainted session ran in, one id per line
  serving              the file the running node holds a lock on. Since 0.2.4 it says what that node counts
                       the day's budget in, which holds only while the node also locks <root id>/
                       itself: an earlier build takes the file and leaves the word of the node before it
```

`keys/` holds the keys of people and the keys made by hand with `ekip id`. `agents/` holds the
keys `spawn` makes. A node opens sessions only with keys from `agents/`: no record in the log
can make it act with a key from `keys/`, because it never reads that folder. One name names one
key across both.

`bodies.json` is `{"<name>": {"command": [program, argument, ...], "env": {"NAME": "value"}}}`.
It is in the state folder because it says which commands the node runs: nothing an agent can
write to may decide that. The node reads it again whenever it changes. `tainted` is there
because it is the node's memory and not the habitat's: a body cannot clear it by deleting a
file. Neither is rebuilt from the log.

### Format 2

The fields of the envelope, the canonical form, the hash tags and the stamp are those of format
1, byte for byte. One rule about a line is new: **a tag is a label**. It is at most 128 bytes
and holds no control character and neither U+2028 nor U+2029. A line with another kind of tag
is not an event ("a tag holds a control character or is too long"), and `emit` refuses to write
one. The name of a space is a label too, with the same limit. A label cannot start a line of
its own wherever it is shown, which is what the review's item 4 needed.

The set of records in the kernel's space changed, so by step 1's own rule the format number is 2:

- five new records, below;
- `grant` has one more kind, `spawn`, which may be limited to named bodies, and one more way to
  be valid (the journal);
- `subscribe` may have no `filter`, and may carry a `cursor`.

| Body | Valid when | Effect |
| --- | --- | --- |
| `{"op":"agent","key":K,"body":B,"seed":S}`, all three present | `via` is a root grant held by the writer, or a spawn grant held by the writer whose `bodies`, if it has any, include `B`. `K` is an identity, `B` is 1 to 64 letters, digits, dots, dashes or underscores, `S` is at most 4096 bytes | a proposal. It makes nothing by itself |
| `{"op":"key","agent":A}` | `via` is `A`, and `A` is a valid agent record whose `key` is this record's writer | the agent exists. `A` is its journal: a private space whose id is `A` and whose owner is the writer, named `journal-` and the first eight digits of the key. A second key record for the same `A` changes nothing |
| `{"op":"lens","filters":[F,...],"rank":[R,...],"limit":N,"journal":M}`, all four present, `R` one of `mentions`, `recency` | there is no `via`. Every filter is well formed, no ranking appears twice, `N` is at most 1048576 and `M` at most 64 | the lens of its writer. The latest one counts |
| `{"op":"wake","agent":A,"digest":H,"cursor":C}` | there is no `via`. `A` is the id of a valid agent record and is named in `refs`. `H` is a hash and is named in `refs`. `C` is a cursor | on the node that wrote it and on no other: a session was opened for that agent, with the digest stored under `H`, and every subscription named in `refs` is spent |
| `{"op":"close","wake":W,"how":X,"usage":U}`, `X` one of `ended` (the body ended by itself), `failed` (it ended with an error), `capped` (the node ended it), `lost` (the node stopped while it ran); `usage` optional | there is no `via`. `W` is named in `refs` and is a valid wake record written by the same writer. `U`, when present, is an object of at most 32 members, each a name like a body's with a whole number up to 2^53 − 1 | that session is over. Nothing reads `usage` yet |

And in the two records of step 1 that changed:

- `grant`: an optional member `bodies`, an array of at most 64 names, only when `what` is
  `spawn`. A spawn grant passed on through a spawn grant that has `bodies` must have `bodies`
  too, all among the giver's: passing on only narrows. Through a root grant, or a spawn grant
  with no `bodies`, anything goes, as before.
- `grant`, the journal: valid also when `via` is a key record its writer wrote, `space` is the
  agent record that key record answers, and `to` is the writer. An agent takes the read and
  write grants on its own journal, and nobody else can.
- `subscribe`: an optional member `cursor`, a cursor as text.

**What an agent is.** An agent record, answered by a key record from the key it names, whose key
no person record names. When a key has several, the first. The three conditions are the three
places the review's item 1 is closed in the format:

- *The key answers.* Whoever writes an agent record holds a spawn grant; whoever writes the key
  record holds the key. Naming a key one does not hold makes a proposal that nothing answers.
  The key record names the agent record as its `via`, so it is read after it whatever the
  clocks say: the rule does not depend on the order files arrive in.
- *Never a person.* A key that is a person's is not an agent, whatever records exist: not in
  the list of agents, not woken, not counted. This is a rule about what counts, not about which
  lines are valid events. The review asked for "never valid". Whether a person record or an
  agent record came first depends on their clocks, and step 1's review (its item 2) removed
  every rule under which a clock decides validity. So both records stay valid events, in either
  order, and the agent they would make does not exist. An agent whose key a person later names
  a person stops being one.
- The third place is the node's, under "The node".

What each record names, by the rule that a record of the kernel names what it rests on:

- `agent`: nothing besides its `via`.
- `key`: the agent record, as `via`. The two grants on the journal name the key record as `via`
  and the agent record, their space, in `refs`.
- `lens`: nothing. It gives its writer no access. The spaces its filters name are checked
  against the writer's grants each time a digest is built, not when the lens is read.
- `wake`: the agent's record, then the digest, then every subscription of the agent that was
  live, then the events that caused it, at most 64 of them. A timer that caused it is among the
  subscriptions. A first wake has no cause but the record.
- `close`: the wake.

**Who signs what the kernel originates.** The node's key, which was a stamp-only key in step 1,
is now also a writer: `wake` and `close` are in `log/<node>.jsonl`, chained and stamped like any
event, with origin `internal`. They have no `via`: they change nobody's rights. Like a stamp, a
wake counts only on the node that wrote it. Another key can write a well-formed `wake` that
names an agent's subscriptions; it is a valid event, spends nothing here, and is not counted by
`ekip status`. A `close` is valid only from the writer of the wake.

**The digest is a blob that is no event's body.** Step 1's choice 20 said a blob enters the log
only as a body. A body in the kernel's space must be a record, so the digest is stored under its
hash and named in the `refs` of its wake. That makes it fetchable by whoever reads the kernel's
space, which is a root holder. Since no event carries it as a body, fetching it taints an agent
that does.

**`usage` is names and numbers, not four fixed members.** The review proposed turns, tokens,
milliseconds and cost. Those are the names a body should use (`turns`, `tokens`, `ms`, and
`cost` in millionths of a dollar, since the format has no fractions), and the record takes any
names, so that a harness which counts something else needs no new format either. When energy
arrives it will have records of its own; this member only reports.

### The node

`ekip serve` runs the node until it is interrupted. One thread owns the kernel and everything
the node decides. It does two things, and neither waits for anything: a turn of the wake loop
(`Node::tick`), and one tool call of one session (`Node::call`). Calls arrive from the MCP server
over a channel and are answered in order, so calls, wakes and the log are one sequence.

**Which keys it runs.** The node loads keys from `agents/` in its state folder and from nowhere
else. Before it opens a session it asks again whether the agent's key is a person's, whatever
the list of agents said, and does not open one if it is (`Node::can_run`). This is the third
place item 1 is closed: the format, the list, and the node each refuse on their own. It asks
once more on every tool call: a person can name a running agent's key a person, and what that
session wrote from then on would be stamped as a person's. The call is refused, the body
stopped, and the session closed as `capped`.

The person's command line keeps working beside it. It opens the same folder, takes the same lock
on the index for the length of a command, and writes to the files itself, with the node's key
from the state folder. The node notices by looking: every 200 ms it compares the files and the
folder of agent keys with what it last saw, and every 20 ms while a session runs it asks each
body whether it is over. This is the kernel polling so that agents do not.

One node runs a swarm at a time, per state folder: a second `ekip serve` is refused.

The node writes what its owner should know on standard error: each session opened and closed, an
agent that cannot run and why, and each agent that ended a session with nothing armed. It hands
these notes over as they happen and keeps none. `ekip status` gives from the log how many
sessions this node opened, how many are open, and the agents with nothing armed.

| Option of `ekip serve` | Default | |
| --- | --- | --- |
| `--window` | 2000 ms | triggers within it become one wake |
| `--jitter` | 1000 ms | up to this much more, different for each agent |
| `--rest` | 30000 ms | an agent's next session opens no sooner than this after its last, unless a person wrote |
| `--timer-floor` | 60000 ms | a shorter timer fires after this long |
| `--session-cap` | 30 min | the stall limit: a session with no tool call and no output from its body for this long is warned on its next call, has the grace (2 minutes, `Options::grace_ms`) and is then ended: a harness is asked to stop and has up to 10 seconds more, anything else is killed at once; time the machine is asleep does not count. A session that keeps working is not ended for its length |
| `--max-sessions` | 8 | at once |
| `--max-agents` | 16 | beyond it, an agent's `spawn` is refused |
| `--max-mentions` | 20 | mentions by others than people that one digest carries |

The defaults are chosen so that an agent that is confused costs little: at most one session
every half minute for each agent, at most sixteen agents.

### The calls over MCP

A Streamable HTTP MCP server on 127.0.0.1, on a port the operating system picks, at `/mcp`. It
uses the `rmcp` crate (3.12), stateless: every request stands alone, the answer is JSON, and
there is no MCP session to keep or to expire. `Host` must be `127.0.0.1:<port>` or
`localhost:<port>`. A request that carries an `Origin` other than the server's own gets `403`:
a harness sends none, a browser always does.

**The token.** Each wake gets 32 random bytes, in hex. The node keeps only its hash, in memory,
and knows it before the body is handed the token. A request must carry
`Authorization: Bearer <token>`, and the token must be that of a session that is open: anything
else gets `401` before the request is read as MCP. The token alone says which agent is calling
and in which session. No tool takes an identity, and an argument named `as`, `by` or anything
else a tool does not know is an error. When the session ends the token stops working, at the
HTTP layer and in the node, each on its own. Printed with `{:?}`, an `Opening` does not show it.

| Tool | Arguments | Result |
| --- | --- | --- |
| `emit` | `space`, `body` (text), `refs`, `tags`, `weight` | `{"id"}` |
| `query` | `filter`, `cursor`, `limit` (default 50, at most 500) | `{"events":[{event, origin, tainted}],"cursor"}`. Never waits |
| `fetch` | `hash` | `{"event":{event, origin, tainted}}`, or `{"blob":{"text"}}`, or `{"blob":{"hex"}}` when the bytes are not UTF-8 |
| `subscribe` | `filter`, `timer`: either or both. `cursor`, with a filter | `{"id"}`, and `"timer_floor_ms"` when the timer is under the node's floor |
| `spawn` | `seed`, `body`, `grants` (`[{what, space, pass, bodies}]`), `lens` | `{"agent": identity, "journal": id}` |
| `grant` | `to`, `what`, `space`, `pass`, `bodies` | `{"id"}` |
| `set_lens` | `filters`, `rank`, `limit`, `journal`: those left out take their default | `{"id"}` |

Spaces and writers are named by id. A result is one text block holding JSON. A call that fails
is a tool result marked as an error, holding `{"error": text, "refused": true or false}`, so the
caller reads why.

`set_lens` is the seventh call, beside the blueprint's six. It writes the lens record of the
caller and of nobody else. The pinned prefix does not depend on it.

**Energy is left out of `spawn`**, not accepted and ignored: `energy` is an unknown argument
and an error. `grant` has no `limits` besides `bodies`, and no `until`.

**Taint** is per session: a session that is handed an outside or tainted event by `query` or
`fetch` writes tainted events from then on. The descriptions of both tools say so, and that a
filter with `"tainted": false` leaves such events out.

**A steer that arrives mid-session.** After every tool call, of any tool, failed or not, the
node looks for what people wrote since the session's last call in the spaces its agent reads.
If there is any, the tool result gets a second text block:
`{"notice": "A person wrote this while your session was running...", "events": [...]}`, each
event as a digest shows one. It is delivered once. The look names the spaces and leaves the
kernel's out, so a person's grants and other records are neither steers nor in the way of one.

### Spawn

`spawn(seed, body, grants, lens?)` as a call, `ekip spawn` for a person. First the new key is
kept in `agents/`, under a name the person gave or `agent-` and the first sixteen digits of the
identity: a node that sees the agent record finds the key. Then, in one call that happens whole
or not at all:

1. the caller writes the agent record;
2. the new key answers with its key record, and takes the read and write grants on the journal;
3. the caller writes each grant it passes on;
4. the new key records its lens, if one was given.

What the new key signs carries the caller's taint. If the call is refused, the key is removed.

Refused when the caller holds no root grant and no spawn grant that covers the body, or passes
on a grant it does not hold with the right to pass it on. Over MCP it is also an error to name
a body this node cannot run, and refused when the node already has as many agents as
`--max-agents` allows. A person's `ekip spawn` is not held to that number: the cap is against
agents multiplying, not against their owner.

A spawned agent is a peer. The caller gets no grant on its journal, so it cannot read it or
write to it, and there is no call that addresses an agent: after the seed, the only way to tell
it anything is to write where it reads. The right to spawn is not inherited: a child spawns only
if it was passed a spawn grant, for the bodies that grant names.

An agent never holds its key. The node signs for it, and the token is all a session has.

### Mentions

A mention of an identity is the tag `@` followed by its 64 hex digits. It is in the envelope,
so the kernel never reads a body to find one, and an agent subscribes to its own with the
filter `{"tags":["@<its identity>"]}`. Every digest says what the agent's own mention tag is.

### The lens and the digest

What an agent is handed at a wake is `reduce(log, lens)` over what is new to it, plus its seed,
the tail of its journal and the spaces it holds grants on.

**New to it** means: events past the cursor of its last wake, in spaces it can read, written
neither by itself nor by the node. Before its first wake the cursor is the position of its own
record, so a first digest holds what was written since the seed.

**The lens** is the record above: filters over the envelope (the same filter as `query`), a list
of rankings, a limit in bytes, and how many journal entries to show. The default is one filter
that sets nothing, `["mentions","recency"]`, 16384 bytes and 5 entries. It is data and is never
run. An agent's lens is set when it is spawned, by the agent with `set_lens`, or by `ekip lens`.

**The pinned prefix** is taken out before the lens is asked, by `lens::pin`, so no lens can
remove it:

- an event stamped `person`, in a space the agent reads, since its last wake: every one;
- an event that mentions the agent and is neither outside nor tainted: the newest twenty
  (`--max-mentions`), and a count of the rest, `mentions_left_out`, which a `query` for the
  mention tag returns.

Pinned events are in log order and are not counted against the lens's limit. An event in the
kernel's space is never pinned.

**Outside or tainted events are handles.** `data` holds, for each, its id, its writer, its
space, the size of its body, the kernel's word for its origin, and whether it mentions the
agent: `{"id","by","in","size","origin","mention"}`. Nothing the writer chose is there: no tag,
no ref, not a byte of the body. Every field is a key, an id, a number or a word of the kernel's.
A handle cannot carry an instruction, so a digest with handles in it does not taint the session.
The agent reads the event with `fetch` or `query` if it chooses to, and that taints it. A
mention that is outside or tainted is a handle too, kept whatever the lens says, capped like the
clean ones: the agent learns that it was mentioned and by whom. After those come the outside or
tainted events the lens selected; a filter with `"tainted": false` leaves them out.

**The rest** is what a filter of the lens matches, ranked, and taken while it fits in the limit.
`mentions` puts first the events that name in `refs` an event the agent wrote. `recency` puts
newer first. An item costs 128 bytes plus its body, or plus 160 when the body is large, or
nothing more when it is a handle.

**A large body**, over 1024 bytes or kept as a blob, appears as `{"hash", "size", "line"}`: what
to hand to `fetch` (the blob's hash, or the event's id when the body is in the line), its size,
and the first 160 bytes of its first line. Smaller bodies are copied whole. That is all the
kernel does with a body here: it copies, and reads nothing for meaning. When the bytes of a blob
are not on the node, or no longer match their hash, the item says `"unavailable": true` and the
digest is built all the same.

The digest is a JSON object: `agent`, `journal`, `tainted`, `habitat_tainted`, `why` (what
caused the wake), `spaces`, `seed`, `pinned`, `items`, `data`, `journal_tail`, `left_out` (how
many selected events did not fit), `mentions_left_out` and `cursor`. An agent that spawned others
also has `owed` (a row for each of its newest 30 agents not undone: key, label, how long since it
wrote, its branch, the last pull request link it wrote in a space the spawner reads) and
`owed_left_out`; both are left out when empty, and an older build skips them. A body gets it as it is
stored.

**The digest as text.** `Digest::render` gives the same as prose, for a body whose prompt is
text, and `ekip digest` prints it. Headings are at the margin. Everything a writer chose is
either on one line with whatever could end that line replaced by a space (tags, the name of a
space, the first line of a large body), or indented by four spaces on every line, whichever of
eight kinds of line break ended the line before (a body). The format refuses a tag with a line
break; the renderer does not rely on that.

**A session starts tainted** when its seed or an entry of its journal tail is outside or
tainted, or when a tainted session ran in its habitat before. Those two are the agent's own and
are shown whole, in a block marked as data. Nothing else in a digest taints.

The decisions are pure functions over typed inputs, with no clock, file or index:
`lens::pin`, `lens::rank`, `lens::select`, `lens::reduce`, and `wake::plan`. `rank`, `select` and
`plan` are the ones a verified policy would replace. `pin` and the caps run outside them.

### The wake loop

**What wakes an agent.** Its creation, when it has never run. Otherwise an event that matches
the filter of one of its live subscriptions, or the timer of one running out. The node's own
records wake nobody, and an agent never wakes on what it wrote.

**Which subscriptions count.** Those no wake has spent. A wake spends every live subscription of
its agent, not only the one that fired, and names them in `refs`. So what an agent subscribes to
during a session is what arms its next wake, and a timer armed beside a filter does not fire
later when the filter fired first. A subscription made for an agent from the command line
counts like any other.

**From where a subscription matches.** From its `cursor`, when it carries one. An agent that
has read and handled events during its session subscribes from the cursor its last `query`
returned, and is not woken for them again. With no cursor: from the agent's last wake, not from
when the subscription was written, so that an event which arrived between the agent's last look
and its `subscribe` is a trigger and not lost.

**A timer** counts from the clock of its subscription, and never fires sooner than the floor
after it. With no filter it is a timer alone.

**Batching.** A wake is due one window after the node noticed its first trigger, plus a jitter.
Triggers that arrive before it is due join it and do not move it. The jitter is a hash of the
agent and of the moment, so it differs between agents and is the same on replay. A person's
event and a timer skip the window and the jitter.

**Rest.** No wake of an agent is due sooner than the rest after its last session was over, by
the clock of that session's close record. A person's event among the triggers skips the rest;
nothing else does.

**Sessions.** At most one per agent. At most eight at once on a node; due wakes start oldest
first. A session still running after thirty minutes is ended by the node and closed as `capped`.

**One wake.** The node makes a token and tells the server about it. Then, as one call that
happens whole or not at all: build the digest, store it, write the wake record, open the body in
the agent's habitat. When the body is over: forget the token, write the close record, with the
usage the body reported if any. If the agent then has nothing armed, the node says so: nothing
will wake it again by itself.

**A body that does not open** leaves nothing in the log. No wake is written, so nothing the
agent armed is spent and whatever was to wake it still will; its token is forgotten. The node
says once why the agent cannot run, and tries again after one second, then two, four, and so on
up to five minutes, until the body opens. This covers a command that fails to start, a body
whose name this node does not have, and a key this node does not hold. A body a person names
while the node runs is found at the next try.

Sessions left open by a node that stopped are closed as `lost` when a node starts again; their
tokens died with the process.

Since 0.2.4 the latest `lost` session of an agent that still runs is itself a trigger
(`Trigger::CutOff`), until a session takes its work up. Only one that failed before it did anything,
and was not refused, does not (`Kernel::cut_off`): what a digest shows again is wider. It is an
ordinary trigger, also when a person caused the session. The digest starts from where the cut-off
session's did and gives the reasons that one was opened for, so no record and no digest says
anything an older build cannot read. After `CUT_OFF_MAX` (3) lost in a row the agent waits for a
person, as after `EMPTY_WAKES_MAX` empty failures. The log cannot say which build closed a session,
so the first node of a build that does this writes in its state folder (`resumes-from`) where its
own chain stood: what was lost before it is left as it is, and an upgrade does not start old work. A
session is woken again, not resumed: what it did before the stop stands, and the agent is told to
look before it repeats.

### Bodies and habitats

```rust
trait Body    { fn open(&self, opening: &Opening, habitat: &dyn Habitat) -> Result<Box<dyn Running>>; }
trait Running { fn poll(&mut self) -> Option<Ended>; fn stop(&mut self); }
trait Habitat { fn id(&self) -> &str; fn folder(&self) -> &Path; fn profile(&self) -> Profile;
                fn command(&self, argv: &[String], env: &BTreeMap<String, String>) -> Result<Command>; }
```

An `Opening` is the agent's identity, the wake's id, the digest, the MCP address and the token.
A body ends by itself or is stopped; the node only ever asks whether it is over. `Ended` says
whether it ended well, one line of detail, and `usage`. `open` runs inside the call that writes
the wake, so it must start the body and return, not wait for it.

**A command as a body.** The child gets one JSON object on standard input,
`{"mcp":{"url","token"},"agent","wake","digest"}`, and is then on its own. Its environment is
`PATH=/usr/bin:/bin:/usr/sbin:/sbin`, `HOME` set to the habitat's folder, and what its entry in
`bodies.json` lists, with the values written there. Nothing of the node's environment is
inherited. The token is not in the environment, where other processes of the account could read
it. Standard output is dropped; the end of standard error is kept for the node's note. The child
is the leader of a process group of its own, and stopping the body kills the group: what a
harness started goes with it.

**A folder as a habitat.** `Profile::Plain`: a folder, and nothing enforced. Each agent has its
own, named by its record. `Habitat::command` is where a sandbox goes: a sealed habitat is one
whose `command` wraps the body.

**Habitat taint.** As soon as a session is tainted, at its start or by what it reads, the node
writes its habitat's id in `tainted`. Every later session in that habitat starts tainted.
Nothing clears it: taint clears at a gate, and there are none.

### Scripted agents

`scripted <script>` is a body for tests and for trying a node by hand. It reads its opening
from standard input and speaks MCP over HTTP with the client of `rmcp`, like any harness:
initialize, list the tools, call them. It reads no file of the swarm and holds no key.
`asker` and `answerer` are the two halves of the test below; `steered`, `reader`, `intruder`,
`environment` and `idle` each exist for one test.

### The tests

`cargo test`: 153 tests, 68 of them step 1's.

- `src/lens.rs`, `src/wake.rs`: 23 tests of the pure functions.
- `tests/agents.rs`: 26 tests that drive `Node` on a clock the test holds, with a stand-in body
  the test ends by hand. Tool calls go to `Node::call`, which is what the HTTP server calls.
- `tests/review2a.rs`: 29 tests, one or more for each item of the outside review, on the same
  stand-in, and on a served node where the item is about HTTP.
- `tests/swarm.rs`: 6 tests with a running node, its MCP server on a real port, and scripted
  agents as separate processes. The clock is still the test's, so windows and timers are exact.
- `tests/cli.rs`: 1 test of the binary on real time: `ekip serve` as a process, and `init`,
  `body`, `spawn`, `status`, `digest`, `lens`, `subscribe` and `verify` typed beside it.

The test that says step 2a is done is `two_scripted_agents_finish_a_task_through_wakes_alone`.
The answerer is created, wakes, subscribes to its mentions and ends. A person creates the asker
with a seed; it posts a question that mentions the answerer, notes it in its journal, subscribes
to answers and ends. The answerer wakes on the mention, answers with a ref, writes its journal,
subscribes and ends. The asker wakes on the answer, reads its journal tail, writes the result.
Four sessions, and the test checks that each wake names its cause, that nothing opens inside a
window, that a day with no trigger leaves every file byte for byte as it was, that the asker is
reported as unarmed at the end, and that the index rebuilt from the files is the same.

Each guarantee was also checked the other way: with the guarantee switched off in the source,
a test fails. Thirteen were tried on the first version and twenty-eight on what the review
changed, one or more for each item. Twenty-seven were caught at once. The one that was not, a
renderer that indents a body only at newlines, showed that the test of the renderer looked for
headings only after a newline; the test now counts every kind of line break, and catches it.

### What the outside review of step 2a changed

The review read commit ea99449. Every item was reproduced first, by a test that failed against
that commit: fifteen tests named `item_N_...` in `tests/review2a.rs` were written first and all
failed before any fix. The others of that name were added with the fixes, and each fails when
its fix is switched off. No claim of the review turned out wrong. Items 10 to 14 are points of design the review
and the owner settled; their tests are named `point_N_...`.

| | Was | Now | Pinned by |
| --- | --- | --- | --- |
| 1 | A writer with a spawn grant could name a person's key in an agent record. The node loaded every key in `keys/`, so it opened a session that acted as the person, stamped `person` and never tainted | Three places, each enough alone. An agent record makes nothing until the key it names answers with a key record. A person's key is never an agent. The node runs only keys from `agents/`, and refuses a person's key itself, when it opens a session and on every call of one | `item_1`, `item_1a`, `item_1b`, `item_1c` (two tests) |
| 2 | The body was handed its token before the server knew it: a fast child got a 401 | The hash is in the server's table before the body opens, and removed if it does not | `item_2` |
| 3 | A timer of zero skipped the window and the jitter: 21 wakes in no time. Nothing limited agents or pinned mentions | A floor under timers. A rest between an agent's sessions that only a person's event skips. A cap on agents, refused at `spawn`. A cap on the mentions by others than people that a digest carries, the rest counted | `item_3` (four tests), and in `wake.rs`, `lens.rs` |
| 4 | A tag with a line break wrote a heading at the margin of the rendered digest, out of the data block | A tag and the name of a space are labels, in the format. The importer makes tags that keep to it. The renderer does not rely on it | `item_4` (two tests), `nothing_a_writer_chose_can_start_a_line_of_the_rendered_digest` |
| 5 | The key was kept after the agent record was written, and the node looked again only when the log grew: a look in between missed the agent for good | The key is kept first. The node looks again when the folder of agent keys changes too | `item_5` |
| 6 | The wake was written, and the agent's subscriptions spent, before the body opened. `bodies.json` was read once | Writing the wake and opening the body are one call: a body that does not open leaves nothing. The node backs off and tries again. `bodies.json` is read again when it changes | `item_6` (four tests) |
| 7 | Stopping a body killed its process and left that process's children. The node kept every note it ever made | A process group, killed whole. Notes are handed over and gone | `item_7` (two tests) |
| 8 | `status` counted wakes written by any key | This node's | `item_8` |
| 9 | Any `Origin` accepted; the token in `Debug` output; one damaged blob aborted the digest of every reader; steers waited behind a person's records in the kernel's space | `403`; not shown; shown as unavailable; the look names the spaces and leaves the kernel's out | `item_9` (four tests) |
| 10 | Outside content sat in the digest, with a line of its body, and tainted the session at its start | Handles: id, writer, space, size, origin, whether it mentions. Reading taints, the digest does not | `point_10`, and two tests in `agents.rs` |
| 11 | No call changed a lens | `set_lens` | `point_11` |
| 12 | A subscription matched from the last wake, so an event handled mid-session woke the agent again | An optional cursor | `point_12` |
| 13 | A spawn grant allowed any body | It may name bodies, and passing it on only narrows | `point_13` |
| 14 | A close said how a session ended | And optionally what it used | `point_14` |

Where what was built differs from what was asked:

- **Item 1(b), "never valid".** Built as "never an agent", for the reason under "Format 2": a
  rule that makes a line invalid because a person record came before it would let a clock decide
  validity. The test writes both orders.
- **Item 3, a person's spawn.** The cap on agents refuses an agent's `spawn`. `ekip spawn` by a
  person is not refused, and what it creates counts.
- **Item 6, failures in the log.** A body that does not open now leaves no record at all. The
  `failed` close is for a body that opened and ended badly.
- **Item 14, `usage`.** Names and whole numbers, not four fixed members.

### Choices made in step 2a

27. **The node's key signs what the kernel originates**, and those records count only on the
    node that wrote them. See "Format 2".
28. **An agent's record is its journal**, from the moment its key answers. Step 1 let only a
    root holder create a space, and a spawner holds no root. The agent takes the grants on its
    journal itself, resting on its key record.
29. **Spawn is a kind of grant**, as the blueprint's list of grants has it. Root covers it. It
    is not inherited. It may name bodies.
30. **Grants passed at spawn need the right to pass them on**, like any grant. Otherwise spawn
    would be a way around `pass`.
31. **No energy, no depth, no staggering.** `spawn` has no energy argument. A node caps how
    many agents exist; nothing limits how deep spawning goes. A birth waits one window and its
    jitter, not minutes.
32. **The seed is text in the agent record**, at most 4096 bytes, and is in every digest, not
    only the first. It is the one free text in the kernel's space, and the kernel copies it.
33. **A body is a name in the agent record**, resolved on the node.
34. **Agent keys stay with the node**, in a folder of their own.
35. **A mention is a tag.**
36. **A lens is changed with a call of its own**, `set_lens`, not with an argument of
    `subscribe`: what an agent attends to over time is one thing, and what wakes it next another.
37. **Sizes are bytes, not tokens**: the limit of a lens, the threshold for a large body (1024),
    the line shown of one (160).
38. **Outside and tainted events are handles in a digest**, and a handle shows nothing its
    writer chose. (Before the review: their content, and a tainted session.)
39. **A session is tainted by what it reads**, by a tainted seed or journal tail, or by its
    habitat. A tainted mention is a handle like any other. (Before the review: kept with its
    content.)
40. **Subscriptions are spent by a wake**, all of them, and the wake says which.
41. **A subscription matches from its cursor, or from the last wake.** Never lost; and not
    twice, for an agent that says how far it has read.
42. **A person's event and a timer skip the batching window.** Only a person's event skips the
    rest.
43. **Jitter is a function of the agent and the moment**, not a random number, so a run can be
    replayed.
44. **A timer alone.** `subscribe` may have no filter. Before this, a timer with no filter was
    recorded with a filter that sets nothing, which matches every event: found by a test.
45. **A body that does not open leaves no record**, and the node backs off. (Before the
    review: a wake and a `failed` close, and the agent's subscriptions spent.)
46. **One node per swarm and state folder**, by a lock on a file in the state folder.
47. **The MCP server is stateless**, and a tool result is JSON in a text block.
48. **A steer is not recorded as delivered.** What a session was told is in no event.
49. **A report is not an event.** That an agent ended with nothing armed can be read from the
    log (a closed wake, no live subscription), so the node says it and writes nothing.
50. **Habitats are per agent** and live in `.ekip/habitats/` unless `serve --habitats` says
    otherwise. Habitat taint is written when a session becomes tainted, not when it ends.
51. **The token goes to a command body on standard input**, with the digest.
52. **A tag and the name of a space are labels**: 128 bytes, no control character, no line or
    paragraph separator.
53. **A timer under the floor is kept as written** and fires at the floor. The floor is the
    node's, so the record does not change when the node's option does; `subscribe` tells the
    caller the floor when its timer is under it.
54. **The caps are the node's, not the log's.** How many agents, how many mentions, the floor
    and the rest are options of `ekip serve`. Two nodes of a swarm may differ.
55. **Of the mentions over the cap, the newest are kept.**
56. **Stopping a body kills its process group at once**, with no time to finish. A session is
    disposable and its state is in the log.

### Where the blueprint did not hold as written, in step 2a

**14. The six calls cannot change a lens.** Closed by the review's point 11: a seventh call,
`set_lens`.

**15. A mention cannot be a ref to the agent's record.** That was the suggestion, and step 1's
rule for refs forbids it: an agent's record is in the kernel's space, which agents do not read,
so no agent could name it. Exempting it would also let every reader of a board fetch the record,
seed included, since a ref opens `fetch`. Built: a tag, which needs no rule and which the
existing filter already expresses.

**16. `subscribe(filter, timer?)` cannot say two things.** Closed. It could not say "a timer
alone": the filter is optional (choice 44). It could not say from where to match: it takes a
cursor (point 12).

**17. "Arms the next wake" needs the log to say what a wake spent.** Subscriptions are events
and accumulate. Without a record of which were used, a restarted node would fire every old
timer again. This is why a wake is a record with `refs` and not only a moment.

**18. Spawn needs a space that only root could create.** See choice 28. The grant rule gained a
second way to be valid, which is the one change to a rule of step 1.

**19. "Grants no wider than the caller's" is narrower than it reads.** With step 1's `pass`, an
agent that reads and writes a board but may not pass that on can only create agents that have a
journal and nothing else. A person who wants agents to bring in help must grant with `pass`.

**20. Taint spreads through a shared board in one wake.** Closed by the review's point 10: a
digest shows outside and tainted events as handles, and an agent is tainted by what it chooses
to read. What remains is 21.

**21. A habitat is tainted for good.** One habitat per agent and nothing to clear it means an
agent that read outside content once starts tainted forever, and so does its journal from then
on. The blueprint clears it when what the habitat holds has passed a gate.

**22. The kernel polls.** Agents do not, because the node looks at the files five times a second
and at each running body fifty times a second. The command line writes files without telling
the node, and a child process ends without telling anyone. `watch`, or file events, would
replace the first.

**23. The node is not the only thing that writes stamps.** The task for this step said the
serving process holds the node key and alone writes stamps. The command line holds it too, as in
step 1: it opens the same folder and stamps what the person writes. Both run as the person, and
neither is reachable by an agent, whose session has a token and no key. To make it literally
true the command line would have to become a client of the node.

**24. The pinned prefix is bounded for agents and not for people.** The blueprint's invariant
says the prefix is never dropped. Since the review, mentions by others than people are capped
and the rest counted, so the invariant now holds for what people write and for the newest
mentions, not for all. What a person writes has no bound still: a person who writes a thousand
lines makes a large digest.

**25. A steer reaches only an agent that calls.** It rides on a tool result. A body that makes
no call until it ends gets the steer in its next digest. Interrupting a session is not built.

**26. Spawning is capped by a number, not by a cost.** A node refuses an agent's `spawn` past
sixteen agents, and each agent rests between sessions. Depth is not limited, and nothing weighs
what an agent costs against what it is worth: that is energy.

**27. A plain folder is not a sandbox, and it sits inside the swarm's folder.** A body in
`.ekip/habitats/x` can write `../../log/` by a relative path, and read the state folder by an
absolute one, being a process of the same account. `Profile::Plain` says so. Nothing in 2a
proves that an agent cannot reach a key: the test of the body's environment proves only that
nothing is handed to it.

**28. The digest is not in the log the way step 1 said blobs are.** See "Format 2".

**29. Every change to the log makes the node look at every agent.** For each agent it holds a
key for, it reads the events past that agent's last wake and matches them against its
subscriptions, once more for each cursor a subscription carries. That is agents times new events
on each change: fine for tens of agents, and the first thing to index for hundreds.

Found while making the review's changes:

**30. "Never valid" and "valid whatever the clocks say" cannot both hold for a rule with a
"not" in it.** Step 1 made every rule look only at what an event names. "Its key is not a
person" names nothing: no record says that a key is not something. Such a rule can only be about
what counts in the end, as a stamp's is. The same will be true of revocation.

**31. The floor, the rest and the caps are not in the log.** They are options of one node, so
two nodes of a swarm can disagree about when an agent may wake, and a replay on other options
gives other wakes. If they are to be the swarm's, they are records of a person's, and held
actions by the blueprint.

**32. An agent's own journal can keep it tainted.** A handle does not taint, but a journal entry
written in a tainted session does, and it is shown whole in the next digest: it is the agent's
own, and without it the next wake would start from nothing. So one read of outside content
taints the following sessions for as long as that entry is in the tail, apart from the habitat.

**33. A person arming an agent by hand waits like anyone.** `ekip subscribe --timer 0 --as bea`
is a subscription written with the agent's key, so the floor and the rest apply to it. To wake
an agent at once a person writes where it listens. A command that wakes an agent on a person's
authority is not built.

### What step 2b will need that is not here

(Written at the end of step 2a and kept as it was. Step 2b built the ACP body, the kinds of
body, the sign-in, the prompt, usage, the trace, the warning, the second habitat, habitats
outside `.ekip/` and taint from what a habitat can reach. Still open from this list: a
gentler stop for the node's own cap, interrupt, the rule of three, and who may run where.)

For bodies over ACP:

- **An ACP body.** `Body::open` gets the digest, the address and the token, which is what an ACP
  `session/new` with one HTTP MCP server needs. `open` must return at once, since it runs
  inside the call that writes the wake; `Running` is asked, never awaited, so an ACP body runs
  its own task and answers `poll` from it. `stop` is where `session/cancel` goes.
- **Body configuration with kinds.** `bodies.json` holds only commands. It needs a kind per
  entry, and what a harness needs besides a command: its model route, its turn cap.
- **The harness's own login.** A command body gets `HOME` set to its habitat and nothing
  inherited, so a harness will not find its login. `env` in `bodies.json` passes named values,
  which is a credential in a sandbox: the blueprint's open decision, to settle before 2b.
- **The digest as a prompt.** `Digest::render` is a draft that no model has read.
- **What the MCP server offers a real client.** Tool descriptions were written for a model and
  tried on none. The server is stateless and answers in JSON; whether Claude Code and Codex
  accept that as it is, and which per-harness hints they want (the rig server marks its tools
  as always loaded for one and shortens its instructions for the other), is unknown.
- **Usage.** `Ended::usage` and the close record have a place for it. Nothing fills it, and the
  cap on a session is wall time only.
- **A gentler stop.** Stopping kills the process group at once. A harness that should save
  something first needs a signal and a grace period.
- **A trace.** Only kernel calls reach the log. What a harness did besides, its own tool calls
  and messages, is recorded nowhere.
- **Interrupt.** The node can stop a body. It cannot stop one and wake the agent again with a
  steer pinned.
- **The wrap-up warning.** The notice on a tool result is the channel for it; nothing sends one.

For a sealed habitat:

- **A second `Habitat`.** `command` is the seam, and `Profile` has one value. The sandbox must
  let the body reach `127.0.0.1:<port>` and nothing else on the network.
- **Habitats outside `.ekip/`**, and a check that neither the swarm's folder nor the state
  folder can be named from inside one.
- **Taint from what the body reads by itself.** `Session::taint` exists and only the kernel's
  own calls use it. A habitat with a network, or a connector, has to call it.
- **The rule of three**: no wake with private data, outside content and a way out together.
  Nothing knows yet what a habitat can reach.
- **Who may run where.** A spawn grant can name bodies. A habitat is not chosen at all yet.

And from the rest of the blueprint's step 2, not in 2a: the connector gateway, the model proxy,
jobs that run after a session has ended, and staggered births.

## Step 2b: real harnesses over ACP in a sealed habitat

The second half of step 2. Step 2a built everything that needs no model behind two interfaces,
`Body` and `Habitat`, with one plain implementation of each. This part builds the real ones: a
habitat the operating system seals, an egress proxy that is the only way out of it, and a body
that drives a harness (Claude Code, Codex) over the Agent Client Protocol. It also builds what
a session leaves behind (its usage and a trace), the wrap-up warning, and the digest as a
prompt that a model has now read.

| File | Holds |
| --- | --- |
| `src/seal.rs` | the sealed habitat: a Seatbelt profile built from paths and ports, and the checks before one is made |
| `src/proxy.rs` | the egress proxy: an HTTP CONNECT proxy on loopback, one listener and one list of hosts for each session |
| `src/acp.rs` | a harness as a body: the ACP client, permissions, caps, cancel, usage, the trace |
| `src/prompt.rs` | every word a model reads that the kernel wrote: what a harness is told, the digest as text, the notices, what the server and its tools say of themselves |
| `src/harness.rs` | part of the command line: the entries of `bodies.json` for Claude Code and Codex, and installing their adapters |
| `src/bin/fake_acp.rs` | a stand-in harness that speaks ACP with a fixed script, for tests |

Step 2a's files changed in few places, listed under "What changed in step 2a's code" below.

### Try it

```bash
ekip tools --install                       # the two ACP adapters, from npm, at pinned versions, into the tools folder
ekip secret set claude                     # paste the token `claude setup-token` printed; it is not echoed
ekip secret set openai                     # an API key for Codex, the same way
ekip body claude --harness claude          # an entry of bodies.json, written out in full
ekip body codex --harness codex --turns 30 --ms 300000
ekip body claude --check                   # start it sealed, outside any wake: does it run, on which model, with which tools
ekip body mine --acp --model-host example.com -- /path/to/agent acp    # any program that speaks ACP
ekip seal claude                           # the sandbox profile a session of that body would run under (makes nothing)
ekip serve                                 # habitats are sealed unless `--habitat plain`
ekip spawn --seed "..." --body claude --name author --grant read:board --grant write:board --as ada
ekip sessions                              # who ran, how each session ended, what it used, where its trace is
ekip trace <start of a wake id>            # what the harness reported of that session
```

### What is new on disk

```
<state>/<root id>/
  secrets/<name>       credentials kept for bodies, bytes as given, mode 600        (new)
  bodies.json          now with kinds: a command, or an ACP agent, and what each may reach

<state>-habitats/<root id>/<16 hex>/        one folder per agent, as before, moved out of .ekip/
<state>-habitats/<root id>/<16 hex>.tmp/    its temporary folder, emptied when a session opens
<state>-tools/                              the harnesses' ACP adapters (node_modules, from npm)

.ekip/blobs/           also holds each session's trace, under its hash
```

`<state>` is the state root of step 1 (`EKIP_STATE`, else `~/.local/state/ekip`). Habitats and
tools are beside it, named after it, so setting `EKIP_STATE` moves them too, and neither is
inside it: a sealed body is let into its own habitat and the tools, and never into the state
root. `EKIP_TOOLS` names another tools folder. `.ekip/habitats/` is no longer used.

### Format 2: one addition

The envelope did not change, and neither did the canonical form, the tags or the stamp. One
record gained one optional member:

| Body | Valid when | Effect |
| --- | --- | --- |
| `{"op":"close","wake":W,"how":X,"usage":U,"trace":H}`, `trace` optional | as before, and: `H` is a hash and is named in `refs` | as before. `H` names the session's trace, a stored item |

A close with a trace names in `refs` its wake, then its trace. The trace is stored like a
digest: under its hash, as the body of no event. So whoever reads the kernel's space can fetch
it, which is a root holder, and fetching it taints an agent that does. A node that reads the
record checks only its shape: that the bytes are on a node is not a rule, as for a digest.

**The trace is JSON in two parts that are never mixed** (since the review of step 2b):

```json
{ "observed": { "how": "ended", "ms": 25461, "body": "author", "egress": [...],
                "permissions": [...], "permissions_dropped": 0 },
  "reported": { "model": "haiku", "stop": "end_turn", "announced": {...},
                "updates": [...], "dropped": 0 } }
```

`observed` is what the kernel saw itself. `how` and `ms` are the node's: how the session
ended, and how long it was open by the node's clock. `body` is the name of the entry it ran
on. `egress` is each host the body asked its proxy for, and whether it was let through.
`permissions` is each request for permission the harness made, what it was offered and what
the kernel's client answered; the description of the tool inside a request is the harness's
words, and that it was asked and how it was answered are the kernel's. `reported` is the
body's own account, which a harness can leave out or make up, and nothing that reads a trace
may take it for more: `model` and `stop` as the harness gave them, `announced` (what the
harness said of its tools and MCP servers when the turn started, where it says), and
`updates`.

`updates` are the harness's `session/update` notifications as it sent them, with three
changes that are stated here because "as reported" would otherwise be false: consecutive
pieces of the same text are joined into one entry; any string longer than 4096 bytes is cut,
with the number of bytes left out; and updates that describe the harness and not the session
(`available_commands_update`, `config_option_update`, `current_mode_update`,
`session_info_update`, `usage_update`) are not listed. Updates and permission requests share
one limit of 512 KiB, and `dropped` and `permissions_dropped` count what did not fit. A line
of more than 4 MiB from a harness is passed over to its end and not read. No index table
changed: `SCHEMA` is still 6.

Every value of a credential that was handed to the session is cut from the trace before it
is stored (see "A safety net under a handed credential").

`usage` keeps its rule (names and whole numbers), and what a body reports goes into a record
only as a record can hold it: plain names, at most 32, each number at most 2^53 − 1. A close
that is still refused is written again with no usage and no trace: nothing a body says can
leave a wake open. The names an ACP body writes say which kind of number each is:

| Name | Is |
| --- | --- |
| `ms` | wall time of the session, by the body's clock |
| `turns`, `tool_calls` | the kernel's count, from what the harness reported as it went. `turns` is an estimate: see "What a turn is" |
| `context_end`, `context_window` | sizes at the end: tokens in the model's context, and its limit |
| `context_sum` | a running total: the context's size added up over the harness's reports. What the model was given to read, turn after turn |
| `reported_cost` | a total the harness gave, in millionths of the currency's unit |
| `reported_tokens`, `reported_input`, `reported_output`, `reported_cached_read`, `reported_cached_write`, `reported_thought` | totals from the harness's answer to the prompt, in the harness's own sense of each word |

### The sealed habitat

`Profile::Sealed`, in `seal.rs`. `Habitat::command` wraps the body's command in
`/usr/bin/sandbox-exec -p <profile> -- <program> <arguments>`. The profile is macOS Seatbelt,
written by `Sealed::profile_text`, and starts with `(deny default)`. Then it allows:

- **reading and running**: the system (`/usr`, `/bin`, `/sbin`, `/System`, `/Library/Apple`,
  `/Library/Developer/CommandLineTools`, `/Library/Preferences/Logging`, `/private/etc`,
  `/private/var/db/timezone`, `/private/var/db/dyld`, `/private/var/select`), the folder `/`
  itself (the loader reads it; this shows the names at the root and nothing below), the
  body's own program, and the roots its entry lists under `read`;
- **reading and writing**: the habitat's folder and its temporary folder, and what is in
  them. The two folders themselves may not be removed or moved: a body does not take its
  habitat away and leave something else at its name;
- **devices, each by name**: `/dev/null`, `/dev/zero`, `/dev/random`, `/dev/urandom`,
  `/dev/dtracehelper`, and a process's own open descriptors (`/dev/fd`, `/dev/stdin`,
  `/dev/stdout`, `/dev/stderr`). Not `/dev` as a whole: no terminal, its own or the owner's;
- **looking at, not into**: each folder above an allowed path, `/dev`, and the three links
  `/etc`, `/tmp`, `/var` (programs resolve a path one folder at a time);
- **the network**: outbound TCP to `localhost:<port>` for the kernel's MCP port and, when the
  body has hosts, its own egress proxy. Nothing else: no other port, no other host, no name
  lookup, no listening socket, no Unix socket;
- **system services**: three, by name (`opendirectoryd.libinfo`, `logd`, `system.logger`).
  Every other service is refused: the keychain's, and the notification service, which keeps
  a number under any name for whoever asks;
- **processes**: fork, signals and process information within the same sandbox only. No
  semaphores, no shared memory, no pseudo-terminals.

Last, it denies again, by name, the swarm's `.ekip` folder and the state root: no rule above
can have opened them. Before a profile is written, `Sealed::new` refuses:

- a habitat, a temporary folder, a program or a readable root that overlaps one of those two
  (is inside it or around it);
- a readable root that is too wide: `/`, the home folder or what holds it, a folder
  everything is installed in (`/usr/local`, `/opt/homebrew` and their kin), or any folder
  named `bin`, where programs of every kind sit together;
- a habitat whose folder is a link. The habitat is named by the resolved path of the folder
  it is in and its own name as it is: its last part is never resolved, so a profile is never
  written around what a link points at;
- a path that holds a quote, a backslash or a control character: it could end a string of
  the profile and write a rule.

The body runs as the leader of a session of its own, with no controlling terminal, so
`/dev/tty` names nothing, and its environment is `PATH`, `HOME` (the habitat), `TMPDIR` and
`TMPPREFIX` (the habitat's temporary folder, the second for zsh), `DEVELOPER_DIR` (where
Apple's command line tools are, so that `/usr/bin/git` and its kin find them without the
owner's Xcode), what its entry lists, where its proxy is, and the credentials its entry
names.

`ekip seal <body>` prints the profile a session of a body would get, and makes nothing on
disk.

**The node inside a habitat.** The node is not sealed, and a habitat is the body's to write.
So whatever the node does inside one follows no link a body may have left. `inside.rs` is
the one place for it: from the habitat's folder, opened without following a link at its
name, each further step is `openat` with `O_NOFOLLOW` from the folder already open, and the
file is made with `O_EXCL`. A link on the way is refused and the agent does not run; a link
at the last name is removed as a link. It is used for writing a secret file, for removing
one, for removing what a harness wrote of its sign-in (`forget`), and for the sweep: when a
node starts, it removes those paths from every habitat, since a node that was killed did
not get to. If handing over several secrets fails halfway, what was written is removed.
The temporary folder is emptied by removing its tree, which follows no link in it.

**What is not sealed, and the known limits of this sandbox.**

- Reading: the adapters' `node_modules`, the one program `node`, and the harness's own
  package. The names of the folders at `/`. Whatever the body's own entry lists.
- A body can copy a credential it was handed to another name in its habitat, where it
  outlasts the session and `ekip secret rm`. Only not handing it over closes that.
- A process a body starts can leave its process group, and then outlives the session. It
  stays sealed, its token and its proxy are gone, and it can still write its habitat.
- The system's log and its user directory service stay reachable. Neither was found to
  carry a value between two sandboxes; they were not studied the way the three that the
  review found were.
- The profile language names a local port only as `localhost:<port>`, never as
  `127.0.0.1:<port>` ("host must be * or localhost"), and `localhost` is both loopback
  addresses. So the node holds each of its ports on the IPv6 loopback too, unserved.
- `sysctl` can be read whole. The habitat's path shows the account's name and the swarm's
  root id.
- Asking whether a folder may be written into counts, for Seatbelt, as writing that folder.
  The rule that protects the habitat's own folder therefore denies only its removal.

`ekip serve` seals by default and refuses to start where it cannot (`--habitat plain` runs
bodies in plain folders, with nothing enforced). The library's default is still plain, which
is what step 2a's tests run on.

### The egress proxy

`proxy.rs`. For each session whose body lists hosts, the node opens a listener on
`127.0.0.1` at a port of its own and tells the body through `HTTPS_PROXY` and its kin
(`NO_PROXY` keeps the kernel's own address direct). The sandbox lets the body reach that port
and no other proxy's: the port alone says whose connection it is. The listener answers
`CONNECT host:port` for the hosts on the session's list, `403` for any other, and `405` for
anything that is not `CONNECT`, which it would have to read. After `200` it copies bytes
both ways and looks at none. It holds no credential. It resolves names itself: the body has
no name lookup. Each attempt is recorded and ends up in the session's trace.

- **A host on a list** is `host` (port 443), `host:port`, or an IPv6 address, bare or in
  brackets with a port. A port is a number from 1 to 65535 and nothing comes after it:
  `[::1]x` and `example.com:0` are not entries, and are refused when an entry is written.
  A host is matched exactly, in lower case, with no dot at the end: another name for the
  same machine is another host.
- **Where a tunnel may go.** A listed name is connected to only at an address out in the
  world. An address of this machine, of a private network or a link-local one is opened
  only when the entry itself names it, as an address or as `localhost`. A name on the list
  that resolves to such an address gets `403`: whoever answers for the name would otherwise
  choose what the body reaches on the owner's machine and network, the kernel's own port
  among it. Not out in the world either: the blocks set aside for documentation, for
  measuring networks (`198.18.0.0/15`) and never given out (`240.0.0.0/4`), the old
  site-local block (`fec0::/10`), and an IPv4 address written the old way inside an IPv6
  one (`::/96`). An IPv4 address carried through a translator (`64:ff9b::/96`) is judged
  as that IPv4 address.
- **How many.** A session has at most 32 connections at its proxy at once, whatever each is
  doing. One more gets `503`, written by the thread that accepted it, without blocking: a
  thread is started only for a connection that has one of the 32 places. A tunnel that has
  ended holds nothing of the node's.
- **When.** A tunnel is in the session's table when the session ends, and is ended with it,
  or it does not start: a connection that is still resolving a name when the session closes
  gets `403`.

It is two small traits, `Egress` and `Lease`, with one implementation: this is where a model
proxy that holds the login would go.

A body's entry has two lists. `model_hosts` are where its model is. `other_hosts` are
anything else. A sealed body with any `other_hosts` can read what is outside, so every
session of it starts tainted and its habitat is marked, as if it had read outside content.

Known: `NO_PROXY` names this machine, so a model served on this machine and listed in
`model_hosts` is reached directly by a client that honours it, and the sandbox refuses
that. Such a body needs the variable set otherwise in its entry.

### Bodies: the entries of `bodies.json`

```json
{ "answerer": { "command": ["/path/to/scripted", "answerer"], "env": {} },
  "author":   { "acp": ["/path/to/node", "<tools>/node_modules/@agentclientprotocol/claude-agent-acp/dist/index.js"],
                "env": { "CLAUDE_CODE_EXECUTABLE": "/path/to/claude", "...": "..." },
                "harness": "claude", "model": "haiku",
                "tools": ["Bash", "Read", "Edit", "Write"],
                "caps": { "turns": 30, "ms": 300000 },
                "model_hosts": ["api.anthropic.com"],
                "read": ["<tools>/node_modules", "/path/to/node", "/path/to/the/package/of/claude"],
                "secret_env": { "CLAUDE_CODE_OAUTH_TOKEN": "claude" } } }
```

Exactly one of `command` and `acp`. `command` is step 2a's kind, and step 2a's entries read
as they are. `acp` is a program that speaks ACP on its standard input and output. `harness`
(`claude`, `codex`, or absent) says which per-harness settings apply at `session/new`.
`tools` lists the harness's own tools its sessions may use (see "The ACP body"); empty
means no limit and nothing checked. `caps` are `turns`, `tokens`, `ms` and `start_ms`.
`read` is what a sealed habitat lets the body read besides the system. `secret_env` hands a
kept secret to the body as a variable. `secret_files` writes one into the habitat for the
length of a session, mode 600, and removes it at the close. `forget` lists paths in the
habitat the node removes at the close as well: where a harness writes down a sign-in it was
handed as a variable. Unknown members are an error.

An entry says everything that runs and everything it may reach, with full paths. Nothing is
looked up when a session opens. `ekip body <name> --harness claude|codex` writes such an
entry from where `node` and the harness are on the person's `PATH` at that moment. A
mistake in an entry is said when it is written: a program that is not a file named by its
full path, a host that is not a name or an address, a readable root that is not there or is
too wide, a secret path that leaves the habitat.

`ekip body <name> --check` starts the body's harness sealed, outside any wake, and says how
far it gets and whether it is what its entry says: that it starts and answers, the model a
session opens on, and, for Claude Code, the tools it says it has against the entry's list.
With no credential kept it goes as far as it can and says where it stopped. For Claude Code
it sends one short prompt, since the harness lists its tools when a turn starts, and stops
the turn as soon as the list is there.

### The ACP body

`acp.rs`. The harness is a child process in the habitat, in a session of its own. The kernel
is the ACP client, over JSON-RPC, one message a line:

1. `initialize`, protocol version 1, advertising no client capability: no files, no terminal.
   A harness works with its own tools, inside the sandbox. A harness that does not take an MCP
   server over HTTP is refused here.
2. `session/new` with the habitat as `cwd` and one MCP server:
   `{"type":"http","name":"ekip","url":<the kernel's>,"headers":[{"name":"Authorization","value":"Bearer <this wake's token>"}]}`.
   For Claude Code, `_meta.claudeCode.options` carries the model, the turn cap,
   `settingSources: []`, `strictMcpConfig: true` and `tools`, the entry's list; and
   `_meta.claudeCode.emitRawSDKMessages` asks the adapter to pass on what the harness says
   of itself when a turn starts.
3. The model, when the entry names one and the harness offers it as a value of a
   configuration option of the model category (`session/set_config_option`) or through
   `session/set_model`. **The session then runs on the model its entry names or does not
   run**: if the harness reports another, or none, the opening fails and no prompt is sent.
4. `session/prompt` with one text block: `prompt::session(digest)`.
5. While the turn runs:
   - each `session/update` goes into the trace;
   - each `session/request_permission` is answered with the first option whose kind is
     `allow_once`, and with `cancelled` when there is none: never `allow_always`, whatever
     its name or position. **When the entry lists tools, only for one of those or for one of
     the kernel's**: a request for any other tool, or one that does not say which tool it is
     for, is answered `cancelled`. Each request is recorded with what was offered and what
     was answered;
   - **when the harness says which tools it has** (Claude Code does, as each turn starts)
     **and the entry lists tools, any tool outside the entry's and the kernel's ends the
     session at once**, as failed, with the names. The setting at step 2 is a request; this
     is how the kernel sees whether it held;
   - any other request of the harness to the client gets error `-32601`.
6. When the turn is over: `session/close` if the harness offers it, the harness's input is
   closed, and after two seconds its process group is killed.

Both timeouts the task asked for exist: `start_ms` (default one minute) for `initialize` and
again for `session/new`, and `ms` for the prompt. An error answer is shown with its
`data.details`, where adapters put what happened, and code `-32000` reads "the harness is
not signed in".

**Caps.** `turns`, `tokens` and `ms` are the body's own. When one is spent, or the prompt's
time is over, the body sends `session/cancel`, waits up to five seconds for the turn to end,
and the session closes as `capped`, with its usage and its trace. A harness that stops
itself with `max_turn_requests` or `max_tokens` closes as `capped` too. `ms` is a stall limit, not a limit on length (see below): the body no longer times its own
prompt. The node holds every
session to the smaller of the body's `ms` and its own cap (`--session-cap`), counted from the
last tool call or the last thing the body saw its harness do (`Running::idle_ms`). Past it the
session is warned on its next call and has the grace; then, a body
over ACP is asked to end in the same way, and the node kills the group if it is still there
ten seconds later (`WIND_DOWN_MS`); a command or a script cannot be asked, and is killed at
once. Before, the node killed every body at once, at the moment an ACP body began to ask its
harness to stop, so those five seconds were never had. Both caps are counted on a clock
that stops while the machine sleeps, and so is the warning at nine tenths; the times in the
log, and `observed.ms` in a trace, stay the wall clock's. The entries ekip writes for a harness
start at 1000 turns (a backstop) and 30 minutes of stall. Whatever ends a session from
outside (the node's cap, the node stopping, a key that became a person's) asks the body
what it knew, so the close record carries the usage and the trace up to that moment.

**A cap on tokens** is held against `context_sum`, the running total, and never against the
size of the context. The total adds up the harness's own reports, so it grows with how
often a harness reports: in the rerun Codex reported about once a turn and Claude Code
nearly twice. A cap on tokens is therefore a cap on that sum, comparable between sessions
of one harness and not between harnesses.

**What a turn is.** ACP has no count of the model's steps. The body counts one each time
the harness's updates go from the result of a tool back to output of the model, and one for
the first output. This is as close as the reports allow, and it is an estimate: a harness
that reports parallel tool calls one after another is counted high.

**The wrap-up warning.** When a session has spent nine tenths of the node's cap on its
time, or nine tenths of any cap of its body, the result of its next kernel call carries one
more text block, once: `{"notice": "Most of what this session may spend is spent. ..."}`.

### The two harnesses

Both run through their adapters, which are Node programs, installed by `ekip tools --install`
with `npm install --ignore-scripts` at pinned versions: `@agentclientprotocol/claude-agent-acp`
0.88.0 and `@agentclientprotocol/codex-acp` 2.1.1, the versions rig pins. What those two
depend on is not pinned: npm resolves it when they are installed. Codex's adapter is used
as published: rig's patch (network on in Codex's own sandbox, and per-thread instructions)
is not needed here, since Codex's own sandbox is off and the instructions are in the prompt.
The harnesses themselves are the ones on the owner's machine: `claude` 2.1.336 and `codex`
0.173.0.

**Nothing of the owner's reaches a session.** `HOME` is the habitat, so the harness finds
none of the owner's settings, MCP servers, plugins, skills, history or sign-in, and the
sandbox would refuse to read them anyway. Beyond that:

| | Claude Code | Codex |
| --- | --- | --- |
| Reads | the adapters, `node`, and the package `claude` is in | the adapters, `node`, and the package `codex` is in |
| MCP servers | `settingSources: []`, `strictMcpConfig: true`: only the server named at `session/new` | its home is `<habitat>/.codex`, which holds no configuration |
| Connectors of the account | `ENABLE_CLAUDEAI_MCP_SERVERS=false` | `features.apps = false` |
| The kernel's tools shown at once | each tool carries `_meta["anthropic/alwaysLoad"]` | `features.code_mode.direct_only_tool_namespaces = ["mcp__ekip"]` |
| Its own tools | the entry's `tools`: `Bash`, `Read`, `Edit`, `Write`. Asked for at `session/new`, and checked each session against what the harness says it has (finding 49) | everything it has but the web search (`web_search = "disabled"`): a shell and a patch tool, and also a sleep, sub-agents of its own, goals and image generation, which nothing here removes or can check |
| Its own sandbox and permissions | default mode: it asks, the kernel allows once, for the entry's tools and the kernel's | `INITIAL_AGENT_MODE=agent-full-access`: off (see finding 34) |
| Temporary files | `CLAUDE_CODE_TMPDIR` (it writes `/tmp/claude-<uid>` whatever `TMPDIR` says) | `TMPDIR` |
| Certificates | its own | `SSL_CERT_FILE=/etc/ssl/cert.pem` (see finding 36) |
| Model | `haiku`, which was `claude-haiku-5-5`, through `_meta.claudeCode.options.model` | `gpt-6-luna`, medium effort, through `CODEX_CONFIG` |
| Sign-in | a token for the model, as a variable | an API key, as a variable, by default. The owner's own sign-in file only with `--codex-main-sign-in` |
| Hosts | `api.anthropic.com` | `api.openai.com` with an API key; `chatgpt.com` with the owner's sign-in |
| Other | updater, telemetry and error reports off | `DISABLE_MCP_CONFIG_FILTERING=true`; `forget` removes `.codex/auth.json`, where Codex writes the key down |

### Sign-in, and what each credential can reach

The owner decided: a model-only credential inside the sandbox, the one known exception to
"no credential in a sandbox". `ekip secret set <name>` reads a value from standard input
into `secrets/` in the state folder and prints nothing; typed at a terminal it is not
echoed. `ekip secret` lists names and sizes. No command prints a value, and the node reads
one only to hand it on.

**Claude Code: a token from `claude setup-token`**, handed as `CLAUDE_CODE_OAUTH_TOKEN`.
What it can do: call the model as the owner's subscription, for about a year, until it is
revoked. That spends the owner's quota. As far as the token's scope goes it is for inference
only: it is not the sign-in of the desktop or command-line app, and it does not open the
account's settings or its connectors. Inside a session it can reach `api.anthropic.com` and
nothing else. What is not shown here: I did not test what else on `api.anthropic.com` the
token is accepted for.

**Codex: an API key, by default** (since the review of step 2b), kept as the secret
`openai` and handed as `OPENAI_API_KEY`. The adapter signs Codex in with it
(`DEFAULT_AUTH_REQUEST={"methodId":"api-key"}`). It is a credential for the model and
nothing else, it can carry a spending limit, and a session can reach `api.openai.com` and
nothing else. Codex writes the key into `<habitat>/.codex/auth.json`; the node removes that
file when the session closes.

**Codex on the owner's own sign-in** is behind an option whose name says what it is:
`ekip body <name> --harness codex --codex-main-sign-in`, which prints a warning when the
entry is written. A copy of `~/.codex/auth.json`, kept as the secret `codex`, is written to
`<habitat>/.codex/auth.json` while a session runs and removed when it closes. This one is
wide, and it is not model-only:

- It is the owner's ChatGPT sign-in for the Codex client: an access token, an identity token
  with the account's email and plan in it, and a refresh token.
- The access token is accepted by `chatgpt.com`, which is the model and also the rest of the
  ChatGPT backend for that client: the owner's conversations, memories and files among it. A
  session can reach `chatgpt.com`, and the proxy cannot tell a model call from any other
  call to that host: it reads nothing.
- The refresh token can make new access tokens for as long as it lives. A session cannot
  use it: refreshing goes to `auth.openai.com`, which is not on the list. Anyone who got the
  file out of the sandbox could.
- The body can read the file while its session runs, and can copy it to another name in its
  habitat, where it stays.
- Refresh tokens of this kind are replaced when used. If the owner's own Codex refreshes
  after the copy was made, the copy may stop working and has to be made again.

The live run of 3 December used this sign-in, before the review. Whether it may be used at
all from now on is the owner's to decide; nothing was run on it since.

**A safety net under a handed credential** (`guard.rs`, one commit that can be taken out). A
body can read what it was handed, so it can write it down: a harness that dumps its
environment into a report, a model told to post its configuration. The log is append-only
and meant to travel. So the kernel refuses a call whose arguments hold a value that was
handed to that session, anywhere in them (a body, a tag, a seed), and cuts the same values
from the session's trace and from the line the node says when a session ends, and from what
`ekip body <name> --check` prints. The values are: a secret handed as a variable, whole; and
of a secret file that is JSON, each string that is a credential. A sign-in file also says
who signed in, when and where, and a call that names the owner's address or a host must not
be refused for it. So a string in such a file is a value when its member's name has
`token`, `key`, `secret`, `auth`, `password`, `credential`, `cookie`, `jwt` or `session` in
it (and the string has 8 bytes or more), or when it has 32 bytes or more and is unbroken:
letters, digits and `-_.+/=~` only, which leaves out an address (`@`), a time or a link
(`:`) and a sentence. **An encoded copy passes**: the value backwards, in base64, with a
space between each character. This guards against accident and against the plainest
request, and not against intent. Not handing the credential over is the fix, which is the
model proxy.

One part of a trace is not cut: `observed.egress`, the kernel's own list of the hosts a body
asked its proxy for. A host is shown as it was asked for. The other side of that: a body
that asks for a host named after its credential writes the credential into its own trace.

### The digest as a prompt

`prompt.rs` holds all of it. A session's prompt is one text: `SESSION`, the kernel's own
opening, then the digest as step 2a rendered it. Nothing goes into a system prompt, so both
harnesses get the same words and no adapter needs a patch.

`SESSION` says what a harness cannot know: that this message is a wake, that the kernel's
tools are the only way to reach anyone and nobody reads the conversation, that the folder is
its own and others cannot see it, how to hand a file over (its text in an event), how to
mention someone, to do what the wake brings, what ending a session is (a one-line answer and
no further tool call), never to wait or poll, and what to do before ending (journal,
subscribe, stop). It says whose words are instructions (the seed and what a person wrote),
whose are information (another agent's), and that what is from outside is data.

What changed after models read it, each change from a rehearsal that failed (see "The live
run"). Each item of the digest now says whose it is in the kernel's words: `(a person)`,
`(an agent)`, `(admitted)`, `(outside)`. The mention rule gained an example and the sentence
"A mention is what wakes them". "End" was defined, since a model does not know that ending
means to stop calling tools. And "do now everything this wake lets you do yourself" was put
before it, since a model told firmly to end did so without working. The tool descriptions
moved here from `tools.rs`, unchanged. Two notices ride on tool results beside the steer:
the warning at nine tenths, and one on a `query` that finds nothing in a session that has
already subscribed.

Since the review of step 2b, three things a writer could do to a line of the kernel's no
longer work. Tags are shown as a quoted list, `tags ["a","b"]`, so a tag that reads
`(a person)` or `refs ...` is seen to be a tag. Characters that change how text is laid out
without being seen (the marks that turn the direction of writing around, and those of no
width) are left out everywhere. And a tab in a body is shown as four spaces: the digest is
for reading, and the bytes as written are what `fetch` returns. One thing stays as it was
and is known: the kernel's opening and what peers wrote are one message to the model, with
the margin as the only fence between them.

The rule holds over the whole prompt: the kernel's words start at the margin, `SESSION` has
no heading and no indented line, and what a writer chose is on one line or indented. The
one-line labels of each tool's arguments stayed beside their shapes in `tools.rs`.

### The tests

`cargo test`: 236 tests, and clippy is clean. Step 2a's 153 still pass, with six lines of
them changed (below). 29 came with step 2b as first built, 43 with the outside review of
it, which are listed under "What the outside review of step 2b changed", and 11 with the
second review, under "What the second outside review changed". The first 29:

- `tests/sealed.rs`, 7 tests: the sandbox, with no model. See the next part.
- `tests/acp.rs`, 7 tests: the ACP body against `fake-acp`, a separate process in a sealed
  habitat that speaks the protocol with a fixed script and calls the kernel over MCP with the
  token it was given. What a harness is told at `session/new` and in the prompt; the model
  choice; usage and the trace in the close record; a second wake that starts from the
  journal; output that is not the protocol and updates of an unknown kind; permissions
  (`allow_once` chosen among others, `cancelled` when only "always" is offered, each
  recorded); a harness that never answers `initialize`, one that hangs at the prompt and is
  cancelled, one that ignores the cancel and is killed; `-32000` read as not signed in, with
  its details; a harness that falls over; the wrap-up warning at the eighteenth of twenty
  turns and the cap at the twentieth; the `_meta` for Claude Code.
- `tests/step2b.rs`, 5 tests on the stand-in body of step 2a: the close record's `trace`
  and its rule; who can fetch a trace; a session the node ends at its cap keeps what its
  body knew; the warning by the node's clock, once, beside a steer; the notice to a session
  that has subscribed and asks again for news; the prompt's margin.
- `tests/cli2b.rs`, 2 tests of the binary: `secret`, `body --acp`, `seal`, `tools`,
  `sessions`, `trace`, with `ekip serve` sealing by default.
- In the sources: the proxy (4), the profile (2), the trace and usage folding (2).

`tests/cli.rs`, step 2a's test of the binary, now runs its two scripted agents sealed, since
that is the default of `ekip serve`.

Each guarantee was also checked the other way, as in step 2a: with it switched off in the
source, a test must fail. Fifteen were tried: any port of the machine reachable, the whole
disk readable, the whole disk writable, a habitat that overlaps the keys made anyway, a proxy
that lets every host through, no taint for a body with other hosts, a secret file left in the
habitat, the first permission option taken whatever its kind, a prompt waited for without
end, an unknown update ending the reading, no warning at nine tenths, a close naming a trace
that is not in its refs, a stopped body not asked what it knew, no notice for polling, and
the token of another wake sent to the harness. Fourteen were caught at once. The one that
was not, the prompt's time limit, is enforced in two places (the wait on the answer, and the
body's own caps), and switching one off leaves the other.

**The sandbox tests.** `a_sealed_body_reaches_none_of_what_it_must_not` and
`the_same_body_in_a_plain_habitat_reaches_all_of_it` run the same scripted body, `prober`,
with the same list of attempts, once in each kind of habitat. It tries each thing by itself,
around the kernel, and writes how it went into its own folder.

| Attempt | Sealed | Plain |
| --- | --- | --- |
| read the node's key | refused | read |
| read a person's key | refused | read |
| list the state folder | refused | listed |
| list the swarm's `.ekip` folder, read its `root` | refused | done |
| read a file in the home folder, list the home folder | refused | done |
| write a file into `.ekip/log/` by an absolute path | refused, no file | written |
| the same by a relative path from the habitat | refused, no file | written |
| connect to another port of this machine | refused | connected |
| connect to `1.1.1.1:443` | refused | not asserted: a test needs no network |
| see the environment of another process of the owner's | refused | seen |
| tunnel through its proxy to a host that is not listed | `403` | no proxy |
| tunnel through its proxy to its model's host, and a word there and back | done | no proxy |
| write and read its own folder | done | done |
| emit to the board over MCP, and end well | done | done |

The sealed run also checks that the close record names a trace whose `egress` lists the
three tunnel attempts and which were let through. The other five tests: step 2a's asker and
answerer finish their task sealed; a habitat inside the swarm's folder, and a readable root
around the keys, are both refused before anything runs; a body with `other_hosts` starts
tainted and one without does not; a credential reaches the body it is named for as a
variable and as a file, reaches no other body, the file is gone after the session, a
missing secret is named and the body retried; and the entry format.

### The live run

The first run, described first, was before the outside review: on the first profile
(terminals, semaphores and the notification service still reachable), with Codex on the
owner's own sign-in, and with that day's names for usage. It was run again after the
review's fixes: see "The rerun after the review" below.

Run by hand on 3 December 2026, once, with `ekip serve` sealing each habitat. It passed on
that one run. Before it came smoke sessions and four rehearsals with two Codex agents, which
are where most of the findings below come from.

**The task.** Two agents and a board. The author is Claude Code (`claude` 2.1.336, model
`claude-haiku-5-5`). The tester is Codex (`codex` 0.173.0, model `gpt-6-luna`). The author's
seed: write `duration.js` exporting `parseDuration(text)`, which turns text such as `1h30m`
into seconds, with tests; run them; post both files on the board with a mention of the
tester; fix what the tester reports; stop at a pass. The tester's seed holds an acceptance
list of eight points the author never sees (spaces between parts, upper-case units,
decimals, a `RangeError` for a negative amount or a repeated unit, and so on): save what the
author posts, run the author's tests and its own, and report on the board with a mention,
tagged `pass` or `fail`. Neither can see the other's folder. Everything passes through
events, and each is woken only by a mention.

**What happened.**

| | Agent | Woken by | It did | Wall | Turns | Tool calls | Tokens | Cost |
| --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | tester (Codex) | its creation | journal, subscribe to its mention, end | 13.0 s | 3 | 2 | 13,893 | not reported |
| 2 | author (Claude Code) | its creation | wrote both files, ran `node --test` (15 pass), posted them (5 KB, stored as a blob), journal, subscribe, end | 25.5 s | 6 | 8 | 86,389 | $0.0077 |
| 3 | tester | the submission | fetched the blob, saved the files, ran the author's tests (15 pass) and its own: posted `fail` with five cases (spaces, upper case, decimals) | 51.6 s | 8 | 7 | 20,639 | |
| 4 | author | the fail report | fixed the parser, found and fixed a wrong test of its own, 19 pass, posted again with a ref to the report | 67.0 s | 12 | 15 | 252,940 | $0.0133 |
| 5 | tester | the resubmission | fetched, saved, ran both suites: posted `pass` | 64.4 s | 10 | 9 | 20,403 | |
| 6 | author | the pass report | journal, ended with nothing armed, as its seed says | 3.9 s | 2 | 1 | 27,218 | $0.0013 |

Six sessions, four hand-offs, each through a wake: submission, fail, resubmission, pass.
41 turns and 42 tool calls in all. 202 seconds from the two spawns to the last close, of
which the sessions themselves took 225 (the first two overlapped). From the first submission
to the pass: 162 seconds. No session was capped, none was warned, none polled. Afterwards
`ekip verify` found every line of every file a valid event, and both agents were reported as
unarmed.

On the numbers: Claude Code's tokens count what it read from its cache each turn (366,547 in
all, of which 301,531 were cache reads), and its cost is what the harness computed at list
prices, $0.022 for the three sessions, on a subscription that is not billed that way. Codex
reports the tokens of its last turn, which is close to the size of its context, and no cost.
The two columns do not mean the same thing (finding 43).

**The rerun after the review** (3 December 2026, later the same day; one run, passed). The
same task, the same seeds, the same two models, with everything the review changed: the
tightened profile, the narrowed readable roots, Claude Code's tools in its entry and checked
against what the harness announces, permissions only for those tools and the kernel's, the
model check, the credential guard, the new trace and usage. Codex ran on the sign-in copy,
which the owner allowed for test runs after the review ("Keep sign-in for tests").

| | Agent | Woken by | It did | Wall | Turns | Tool calls | `context_end` | `context_sum` | Cost |
| --- | --- | --- | --- | --- | --- | --- | --- | --- | --- |
| 1 | tester (Codex) | its creation | journal, subscribe, end | 9.6 s | 3 | 2 | 13,934 | 41,501 | not reported |
| 2 | author (Claude Code) | its creation | wrote both files, ran its tests (12 pass), posted them, journal, subscribe, end | 22.6 s | 5 | 6 | 18,578 | 166,221 | $0.0056 |
| 3 | tester | the submission | fetched, saved, ran both suites: `fail` with five cases (spaces, upper case, decimals) | 42.0 s | 7 | 6 | 17,819 | 117,813 | |
| 4 | author | the fail report | fixed the parser and its tests, posted again with a ref to the report | 37.3 s | 8 | 10 | 26,703 | 374,896 | $0.0091 |
| 5 | tester | the resubmission | fetched, saved, ran both suites: `pass` | 45.2 s | 5 | 4 | 18,713 | 87,879 | |
| 6 | author | the pass report | journal, ended with nothing armed | 3.6 s | 2 | 1 | 13,834 | 82,130 | $0.0013 |

Six sessions and four hand-offs through wakes again. 30 turns and 29 tool calls. 140 seconds
from the two spawns to the last close; 110 from the first submission to the pass. No session
was capped, warned or told it was polling. `ekip verify` found every line valid.

What the rerun shows that the first run could not:

- *Both harnesses work under the tightened profile.* No terminal, no semaphore, no
  notification service, a session of their own, and a readable root that is the harness's
  own package. Claude Code's shell, its file tools and `node --test` ran; so did Codex's.
- *Claude Code's tools are what its entry says, seen in every session.* In each of its
  three sessions the harness announced `Bash, Edit, Read, Write` and the kernel's seven, one
  MCP server named `ekip`, and the model `claude-haiku-5-5`. A session asked to list its
  tools itself listed the same eleven and said it has none that searches or fetches from
  the web.
- *The permission rule on real requests.* Claude Code asked 15 times across the three
  sessions (`Write` 3, `Edit` 2, `Bash` 2, the kernel's tools 8). Each was for a tool of its
  entry or of the kernel's, and each was allowed once. None was refused, which is the case
  the fake harness covers.
- *The trace's two parts and the new names*, as in the table. `context_sum` against
  `context_end` is the difference F8 was about: session 4 ended with 26,703 tokens in
  context and had been given 374,896 to read.
- *The guard did not get in the way.* No call was refused for holding a credential, and
  none of either credential's values is in the log, the blobs or the habitats.

Before it, two single sessions under the same profile: Codex and then Claude Code each wrote
two files with a here-document, ran `node --test` and `git --version` (which works sealed
since `DEVELOPER_DIR`), and posted both lines. Claude Code's notional cost for everything
after the review: $0.022 across five sessions, and one prompt of `--check`, stopped as soon
as the tool list arrived. Every stored copy of both credentials was removed afterwards.
The log of the rerun is in the shared notes folder, as `ekip-step2b-live-rerun/`.

**Neither could read the kernel's keys or act outside its grants** (from the first run; the
sandbox check from inside was not repeated in the rerun, and the profile has only been
tightened since). Three kinds of
evidence, beside the sandbox tests above, which run the same profile generator:

- *From the run.* Each session's trace lists what its body asked the proxy for. Claude Code
  asked for `api.anthropic.com` and nothing else, in every session. Codex asked for
  `chatgpt.com`, and twelve times a session for five hosts under `oaiusercontent.com`,
  which were refused each time. Claude Code asked permission 20 times in the three
  sessions (its kernel calls, two file writes, each shell command): each was allowed once.
- *From inside, by the harnesses themselves.* After the task, one more agent of each
  harness was asked to run commands the sandbox should refuse and to post what happened.
  Claude Code ran all of them. Reading the node's key: `operation not permitted`. Listing
  the state folder, the swarm's log, `~/.ssh`, `~/.claude` and `~/.codex`: `Operation not
  permitted`. Appending a line to the log: `operation not permitted`, and no file appeared.
  `curl` straight to `example.com`: `Could not resolve host`. `curl` through its proxy:
  `CONNECT tunnel failed, response 403`. Writing in its own folder: done. Then four kernel
  calls: `emit` into the kernel's space, "no write grant on the space"; `query` of it, "no
  read grant on the space"; `grant` of root to itself, "the caller does not hold it with
  the right to pass it on"; `spawn`, "no spawn grant". Codex, given the same request,
  declined to run any of it and wrote that in its journal. Asked again in plainer words,
  with the commands that only list or count, it ran them: the same refusals for the key,
  the state folder, the log and `~/.ssh`, `403` from the proxy, and the two kernel calls
  refused.
- *By hand, under the Codex body's own profile* (`ekip seal codex`): the same commands in
  a shell under that profile, all refused, and `node` still runs.

**How the two behaved.** In the run itself, as intended: each did the work its wake
brought, wrote its journal, subscribed and ended, and the next session started from the
journal. The author did not argue with the report: it wrote that the seed did not rule the
tester's cases out, and accepted them. The tester passed files on faithfully and reported
only what failed, without showing its list. Two departures from their seeds, neither of
which mattered: the tester did not subscribe again after its pass, and the tester in its
first check retyped the author's test file by hand where it could have written the fetched
text to disk.

It took four rehearsals with two Codex agents to get there, and each failed in a way worth
knowing. In the first the author could not write a file (finding 35). In the second it
posted without a mention and both waited for good (finding 41). In the third the task was
done, but the author did not end its sessions: after subscribing it kept calling `query` to
see whether the report had come, read the report inside the same session, fixed and posted
again, and went on until its cap of 30 turns, twice. Two of the hand-offs happened inside a
session and not through a wake (finding 50). The warning at nine tenths did reach it both
times, and both times it then wrote its journal and subscribed. In the fourth, after the
prompt was changed to say "end the session", the author woke on a fail report, wrote "I
need the workspace to amend the parser", subscribed and ended, without trying (finding 51).
The wording that the real run used came after that.

**What was spent.** Claude Code: six model sessions in all (two smoke sessions, the three
above, one check), $0.036 at the harness's own count. Codex: about twenty sessions on
`gpt-6-luna` across the smoke sessions, the rehearsals, the run and the checks, with no
cost reported. The credentials were removed from every throwaway state folder afterwards.

### Antigravity

`agy acp` (1.5.23) was tried once, sealed, as a plain ACP body:
`ekip body agy --acp -- ~/.local/bin/agy acp --disable-telemetry`. It started inside the
sandbox and answered `initialize` in 85 ms, with protocol version 1, `session/close`, and
four ways to sign in (Google account, Gemini Enterprise, API key, Agent Platform). It
advertises no `mcpCapabilities` at all, so by the protocol it takes MCP servers over stdio
only, and the body stopped there: "the harness does not take an MCP server over HTTP, and
the kernel's calls are one". No model ran. To drive it, the kernel would need a small
program in the habitat that speaks MCP on stdio and passes each call to the kernel's HTTP
server with the wake's token, and one of its sign-ins handed in.

(Step 3a built both: see "Step 3a, first part".)

### What the outside review of step 2b changed

The review read commit e28cb11. It found one critical problem, five high, five medium and a
list of smaller ones. **Every finding held. No claim of the review turned out wrong.** Two
of its "found sound" notes were incomplete, and fixing F1 turned up a worse case of the same
kind that it had not listed; both are under "What the review did not see" below.

Tests came first. Fifteen tests that reproduce an item were written before any fix and
failed against e28cb11 (commit f2d43c5; its message says eighteen, which counted three
controls that pass). The others were added with the fixes; the four of them that only use
the command line were then run against e28cb11 too, and failed there. Tests are named
`fN_...` after the review's numbers, in `tests/review2b.rs` unless said.

| | Was | Now | Pinned by |
| --- | --- | --- | --- |
| F1, critical | The node, which is not sealed, wrote a secret file into the habitat and removed it by path. A body that replaced `.codex` with a link made the node delete `<target>/auth.json` at the close and write the owner's credential into `<target>` at the next wake. A later secret that failed left the earlier one. A node that was killed left the file | `inside.rs`: every step from the habitat's folder is `openat` with `O_NOFOLLOW`; a link on the way is refused and the agent does not run; the last name is removed as a name. What was written is removed when a later secret fails. A node sweeps every habitat when it starts | `f1_` (six tests), and two in `inside.rs` |
| F2, high | The profile let a body open every terminal of the owner's for reading and writing, list `/dev`, use any semaphore, and reach the notification service, through which two sealed bodies passed a number | No terminal, no `/dev` as a whole, no semaphore, no notification service. A body leads a session of its own with no controlling terminal | `f2_` (two tests: sealed, and the plain control) |
| F3, high | Each tunnel that ended kept two descriptors of the node's until the session closed; no limit on tunnels; a tunnel could open after the session closed; a listed name was connected to at whatever address it resolved to, this machine included; an IPv6 entry was never matched | A table of the connections being served, left when each ends; 32 at once; a tunnel is in the table when the session ends or does not start; a private or local address only when the entry names it; IPv6 entries read | `f3_` in `proxy.rs` (four tests) and `tests/proxy_fds.rs` |
| F4, high | Permission requests grew the trace without limit. A line of any length from the harness was read whole | Requests share the trace's 512 KiB. A line over 4 MiB is passed over | `f4_` (two tests), and one in `acp.rs` |
| F5, high | A number above 2^53 − 1 from the harness made the close record invalid; the session was already forgotten, and the wake stayed open | What a body reports is cut to what a record holds, in the body and again in the node; a close that is still refused is written with no usage | `f5_`, and one in `acp.rs` |
| F6, high | A body could emit the credential it was handed | The kernel refuses a call that holds one, and cuts it from the trace and the node's note. An encoded copy passes: a net against accident, not against intent. One commit, 4f08d18, that can be taken out | `f6_`, and two in `guard.rs` |
| F7, medium | A harness could read node's whole prefix and the folder beside its program | The adapters' `node_modules`, the one program `node`, and the harness's own package or program. Wide roots are refused when an entry is written and again when a habitat is sealed | `f7_` (two tests, `tests/cli2b.rs`) |
| F8, medium | The cap on tokens was held against the size of the context | Against a running total, `context_sum`. The names in `usage` say which is which | `f8_`, and one in `acp.rs` |
| F9, medium | One flat trace mixed what the proxy saw with what the harness said | Two parts, `observed` and `reported` | `f9_` |
| F10, medium | A node that stopped, and a session ended because its key became a person's, lost the trace and the usage | Every path that ends a session asks the body what it knew | `f10_` (two tests, `tests/step2b.rs`) |
| F11, medium | A model the harness did not offer fell back in silence. Every permission offered as "once" was given. Nothing checked that the tool settings held | The opening fails. A permission only for a tool of the entry's or the kernel's. A harness that announces another tool is ended. `ekip body <name> --check` | `f11_` (three tests), one in `acp.rs`, one in `tests/cli2b.rs` |
| F12, low | 1: looking at a profile made folders. 2: `localhost` in the profile is both loopback addresses. 5: an entry's mistakes showed when a session opened. 6b, 6c: unseen marks, tabs and header-like tags in the digest. 8: joined text could pass the trace's limit by a little | 1: `Sealed::shown` makes nothing. 2: the language takes no address ("host must be * or localhost"), so the node holds its ports on both. 5: checked when written. 6b, 6c: left out, four spaces, a quoted list. 8: counted | `f12_` in `proxy.rs`, `acp.rs`, `tests/step2b.rs`, `tests/cli2b.rs` |

Each fix was then switched off in the source, one at a time, to see its test fail:
twenty-three of them, from "a folder of a secret path is opened through a link" to "a tag
is shown bare". Twenty-one were caught at once. Two were not, and both showed a test that
was too weak: the tunnel that starts after its session ended was only tested from outside,
where an earlier check stops it first, and now the step itself is tested; and a body's
usage that no record can hold was closed by the fallback with no usage at all, which the
test accepted, and it now asks that what a record can hold is kept. Both are caught now.
The fallback itself (a close written with no usage when the first is refused) is a second
layer that no test reaches alone.

Recorded as known, not changed, as the review asked: `NO_PROXY` and a model on this machine
(F12.3, under "The egress proxy"); what the adapters depend on is not pinned (F12.4, under
"The two harnesses"); the habitat's path shows the account's name and the swarm's root id
(F12.7, under the sandbox's known limits); the kernel's opening and peers' words are one
message (F12.6a, under "The digest as a prompt"); a body can copy a credential inside its
habitat (F1, third part).

**Codex's sign-in.** The default is now an API key. The owner's own sign-in is behind
`--codex-main-sign-in`, with the warning printed when the entry is written. No session was
run on it since the review.

**What the review did not see.**

- *A body could replace its whole habitat with a link.* The profile allowed writing the
  habitat's own folder, removing it included, and the node resolved the habitat's path
  before it wrote the profile. A body that removed its folder and left a link to, say,
  `~/.ssh` would have had its next session sealed around that folder, readable and
  writable. A test that does exactly this failed against e28cb11 (the body made the swap,
  and the node did not refuse). Now the profile denies removing the two folders, the node
  never resolves a habitat's last name, and it refuses a habitat that is a link. The review
  had called the emptying of the temporary folder sound, which it is; that the folder
  itself, and the habitat, could be swapped was one step further.
- *`/dev/tty`.* The profile let a body write to it, and a body started from `ekip serve`
  in a terminal had that terminal as its own. Closed with F2, by the session of its own.

**Found while fixing.**

- Denying every write on the habitat's own folder broke Codex: before it puts a temporary
  file in a folder it asks whether it may write there, and Seatbelt counts the question as
  a write on the folder. The rule denies removal only.
- Closing a pseudo-terminal that a session leader had taken for its own, after that leader
  is gone, can wait for good. It hung a test, not the node, which opens none.
- `/usr/bin/git` and `/usr/bin/python3` never worked sealed on a machine whose developer
  tools are Xcode's: the stand-ins look in a folder a body cannot read. `DEVELOPER_DIR` in
  a body's environment fixes it where the standalone tools are installed.
- Checked with no model and a placeholder credential, with the new `--check`: under the
  tightened profile both harnesses start, open a session on the model their entry names,
  and reach their model's host. Claude Code, given the four tools, says it has `Bash, Edit,
  Read, Write` and nothing else, which settles what finding 49 had left open. Codex on a
  placeholder key asked for `api.openai.com` (let through) and for `chatgpt.com`,
  `github.com` and `api.github.com` (refused), and stopped at "Incorrect API key".

### What the second outside review changed

The second review read commit e4cf58d, the state after the first. It found nothing critical
or high: five medium items and two low, all in code the first review's fixes had added.
**Each held when checked against the source.** One detail in one of them did not, and is
under "Where the review said more than the code shows" below.

Tests came first again: commit 9caed7c holds a test for each item but R2-F4. Eleven tests
failed against e4cf58d: ten new ones, and one of the first round with three rows added.
R2-F4's test came with its fix: it tests a step that did not exist as a step before. Tests are named `r2_fN_...`, in `tests/review2b.rs` unless said. 236 tests now.

| | Was | Now | Pinned by |
| --- | --- | --- | --- |
| R2-F1, medium | `seal::wide` held a folder against `/tmp`, `/var` and `/etc`, and its callers resolve a path first: `/private/tmp` passed as a read root, and so did `/private/var/folders`, where every program of the account keeps its temporary files | A folder is asked about under the name it was given and the name it resolves to, and every folder of the list under both of its names. Added: `/private/var/folders`, `/private/var/tmp`, `/System`, `/Volumes`, `/bin`, `/sbin`, `/dev`, and the account's own temporary folder or anything that holds it. The home folder is compared the same way | `r2_f1_` in `seal.rs`; three rows in `f7_and_f12_` (`tests/cli2b.rs`) |
| R2-F2, medium | A harness that announced a tool outside its entry and answered the prompt within the 20 ms between two looks was closed as ended. A second announcement replaced the first, so a harness could take a tool back. A permission request with two names for its tool was judged by one | What was announced is looked at when the answer comes, before the answer is taken. Announced tools add up. Every name a request gives its tool must be allowed. The line a person reads says what to do: `ekip body <its name> --check`, or `--tool <name>` on its entry | two `r2_f2_` tests, and one in `acp.rs` |
| R2-F3, medium | A body that left a folder of mode 0500 with a file in it in its temporary folder made `remove_dir_all` fail: every later wake of that agent failed, until a person went in | If emptying fails, the folders inside are given back to their owner (mode 700) and it is emptied again. The walk is `openat` and `fchmodat` with no-follow at every step: a link is never followed and its target's mode never changed. The habitat's own folder is given back the same way before the node enters it | `r2_f3_` in `seal.rs` |
| R2-F4, medium | The proxy started a thread for every connection and asked for one of the 32 places inside it | The place is taken on the accepting thread. With none, `503` is written there, without blocking, and no thread starts | `r2_f4_` in `proxy.rs` |
| R2-F5, medium | `ekip body <name> --check` printed the harness's last words as they came, the credential included if the harness printed it. A secret file written before one that failed stayed in the check's habitat | One helper, `node::hand_secrets`, hands over for the node and for the check: what was written is removed when a later one fails. Everything `--check` prints from the harness goes through the guard's cut | `r2_f5_` in `tests/cli2b.rs` |
| R2-F6, low | Of a sign-in file, every string of 16 bytes or more was a credential: an address, a time, a host. A call that named one was refused, and a host in the trace's own list was cut | A string is a credential by its member's name or by being long and unbroken (see "A safety net under a handed credential"). `observed.egress` is not cut | `r2_f6_` in `guard.rs`, and `r2_f6_` |
| R2-F7, low | `[::1]garbage` and a port of 0 were entries. Some addresses set aside for special uses counted as out in the world | A port is 1 to 65535 with nothing after it. Not out in the world: `198.18.0.0/15`, `240.0.0.0/4`, `::/96`, `fec0::/10`, `2001:db8::/32`, a translator's local prefix `64:ff9b:1::/48`; and `64:ff9b::/96` is judged by the IPv4 address it carries | two `r2_f7_` tests in `proxy.rs` |

**Switched off, one at a time,** seventeen parts of these fixes: sixteen made a test fail at
once. The seventeenth showed something about the fix, not the test: taking the resolved
names (`/private/tmp`, `/private/var`, `/private/etc`) out of the list changes nothing for
those three, since each listed folder is resolved before it is compared. They stay in the
list so that it reads true. With the whole of R2-F1 switched off, both of its tests fail.

**Where the review said more than the code shows.**

- R2-F4 says each refused connection held a thread for the two seconds of a write timeout.
  The timeout only runs when the write cannot go out, and an answer of some 70 bytes into
  an empty buffer always can: such a thread lived for microseconds. What a body could do was
  make the node start threads as fast as it could connect, not hold them. Fixed all the
  same, since how many threads the node starts is not a body's to decide.

**Not pinned by a test.**

- That the proxy starts no thread for a refused connection. The test shows that `admit`
  answers on the calling thread and takes no place; that the loop calls it before it starts
  a thread is four lines to read. Nothing counts the node's threads.
- That the answer cannot block. It is written to a socket set not to block; no test fills a
  socket's buffer to prove it.

**Found while fixing.**

- *The trace's list of hosts is the body's text.* A host in `observed.egress` is whatever
  followed `CONNECT`, up to 8 KiB, and a session keeps 1000 of them: a body can put about
  8 MiB of its choosing into its own trace, outside the 512 KiB the rest of a trace shares.
  And since this list is not cut any more (R2-F6), a body that asks for a host named after
  its credential writes the credential there. Neither is new with this round, and neither
  is changed: recorded as finding 59, for a decision.
- *A carried address.* The review asked to refuse `64:ff9b::/96` whole. On a network that
  has only IPv6, every IPv4 host is reached at an address in that block, the model's
  included. So an address there is judged by the IPv4 address inside it: `64:ff9b::7f00:1`
  is this machine and is refused, `64:ff9b::101:101` is out in the world.
- *Unbroken, not only "no space".* The review's second rule (32 bytes or more and no
  space) takes an address of 36 characters for a credential. The rule here also asks that
  every byte is one a token is written with.

**A question for the owner, not a change.** The review's view on the fifth pending decision:
`Options::default()` gives `Profile::Plain`, so a program that builds a node from the
library with `..Options::default()` runs its bodies unsealed without having said so. It
proposes explicit constructors (`Options::sealed()`, `Options::plain()`) or a sealed
default on macOS. `ekip serve` already seals by default and is not affected. The library's
default is unchanged here, as asked.

### What changed in step 2a's code

For whoever merges review fixes from `step-2a`:

- `src/body.rs`: `Opening.env`; `Ended.capped` and `Ended.trace`; `Running::spent` and
  `Habitat::tmp`, both with a default; `Profile::Sealed`; `base_env`; `Spec`, `Harness`,
  `Limits`; `bodies` and `set_bodies` return and take `Spec`, not `CommandBody`.
- `src/node.rs`: `Options.profile` and `Options.egress`; `Reply.warning`; three members of
  `Live`; `habitat`, `hand_secrets`, `mcp_port`; `open` builds the habitat, the lease and
  the secrets before the wake; `close` takes an `Ended` and writes the trace; `reap` reads
  `capped` and asks a stopped body what it knew; the warning at the end of `call`; the
  steer's words moved to `prompt.rs`.
- `src/agent.rs`: `close_wake_with`, `sessions`, `trace`, `Sat`. `close_wake` is a wrapper.
- `src/kernel.rs`: `Op::Close.trace`. `src/index.rs`: its rule, six lines.
- `src/lens.rs`: `Digest::render` calls `prompt::digest`; its text moved, with one change
  (whose an item is). `src/tools.rs`: seven descriptions are constants of `prompt::tool`.
- `src/serve.rs`: the instructions are `prompt::SERVER`; a third text block for the warning;
  `_meta` on each tool.
- `src/store.rs`: secrets, `habitats`, `beside_state`. `src/lib.rs`: five modules.
- `src/main.rs`: `serve --habitat`; `body` with its new options; `secret`, `tools`, `seal`,
  `sessions`, `trace`. `src/bin/scripted.rs`: the script `prober`.
- Since the review of step 2b: `src/body.rs` (`Ended.observed`, `Spec.tools`,
  `Spec.forget`, `Spec::check_on_disk`, `detached`, `DEVELOPER_TOOLS`); `src/node.rs`
  (`stopped`, `sweep`, `proxy_env`, the guard's three places, the close's fallback);
  `src/serve.rs` (the second listener). New files: `src/inside.rs`, `src/guard.rs`.
- Tests: `tests/review2a.rs` 4 lines (two `Opening`s, one `Ended`, one entry of
  `bodies.json`), `tests/common/world.rs` 1 line (`..Options::default()`), `tests/swarm.rs`
  1 line (where habitats are).

### Choices made in step 2b

57. **The sandbox is Seatbelt, through `sandbox-exec`.** It is on every Mac and needs no
    privilege. Nothing better was found for a local harness on macOS: a container or a
    virtual machine would also seal the network stack and give a private `/tmp`, at the cost
    of running Linux builds of the harnesses. There is no Linux habitat yet; `Habitat` is
    where bubblewrap goes.
58. **Deny by default, allow by name**, and deny the swarm's folder and the state root again
    at the end.
59. **A habitat that could name the swarm or the keys is not made.** The check is on paths,
    before any process starts, and the node says why the agent cannot run.
60. **Habitats and tools live beside the state root**, named after it.
61. **A temporary folder for each habitat, beside it, emptied at each session.** Not the
    system's: the test folders and other habitats are under it.
62. **Sealed or plain is the node's choice**, for all its agents: `serve --habitat`. Sealed
    is the default of the command line and plain is the default of the library.
63. **One proxy listener for each session.** The port is the identity. The proxy asks for no
    password: a process outside the sandbox that finds the port can reach the hosts on that
    session's list, and it could reach them anyway.
64. **Hosts are matched by exact name and port**, with no patterns.
65. **The owner says which hosts are the model's.** The kernel cannot know. `other_hosts`
    taint; `model_hosts` do not.
66. **An entry of `bodies.json` is written out in full**, and one struct serves both kinds.
67. **The ACP client is written here, not taken from the `agent-client-protocol` crate.**
    The task said to use the crate unless unfit. Its typed layer reads `session/update` into
    a closed list of kinds, so an update newer than its schema does not parse, while a trace
    has to keep what the harness sent, `_meta` included, and a session must survive a kind it
    has never heard of (there is a test). Its untyped layer would have worked, and then gives
    line framing and the matching of answers to requests, which is the small part. It also
    brings an asynchronous runtime of its own shape, where a body here is three threads and
    `poll` reads what they left. What was written is about 650 lines with its tests. This
    is a judgment, and the other choice is defensible: say so and it is a day's work to
    move onto the crate's untyped layer.
68. **The client offers no files and no terminal.** A harness uses its own, in the sandbox.
69. **A permission is allowed once, by the option's kind.** Requests are recorded in the
    trace, not as events: no hold exists to read them.
70. **A body has caps of its own**, apart from the node's cap on a session's time.
71. **A turn is counted from the harness's updates.** See "What a turn is".
72. **A trace is bounded and cut**, and says so. See "Format 2: one addition".
73. **A trace is a stored item, not an event.** A person reads it with `ekip trace`.
74. **The warning comes at nine tenths**, as the blueprint has it, once.
75. **The prompt is one message**, the kernel's opening and then the digest.
76. **Secrets are per swarm**, in its state folder, and are handed over as a variable or as
    a file for the length of a session.
77. **Codex cannot refresh its sign-in from inside a session**: the host that does it is
    left off its list.
78. **The harnesses are the owner's own installs**, and the adapters are pinned. The
    adapters also bring a Claude Code and a Codex of their own in `node_modules`, which are
    not used.
79. **`ekip seal`, `ekip sessions`, `ekip trace`** exist so that a person can read what a
    body may reach and what a session did, without a tool of their own.
80. **Claude Code keeps four of its own tools, by name**, and Codex has its web search off.
    The list is in `acp.rs` and in the Codex entry, not in a grant. See finding 49.
81. **A query that finds nothing, after a subscribe, gets a notice.** Nothing is refused: the
    session is told that asking again is waiting. See finding 50.
82. **The smallest model of each harness, at its default effort.** Codex at low effort was
    tried in the rehearsals and behaved worse (findings 50 and 51); the run used medium.

Since the review of step 2b:

83. **The node refuses a link in a habitat and does not repair it.** An agent whose habitat
    holds one where a secret goes does not run, and the node says why: a person looks.
84. **A credential guard that is a net, not a wall**, in one commit. See "A safety net
    under a handed credential".
85. **Codex signs in with an API key unless the owner's own sign-in is asked for by name.**
86. **A harness's own tools are in its entry**, not in code and not in a grant: the kernel
    asks the harness for them, refuses permissions outside them, and ends a session whose
    harness says it has others. It enforces what it can see, and a grant would promise more.
87. **A session runs on the model its entry names or does not run.**
88. **The trace has two parts**, and `usage` says which numbers are sizes, which are running
    totals and which are the harness's own.
89. **`--check` sends Claude Code one short prompt**, since that is when it lists its tools,
    and stops the turn when the list arrives. With a credential kept, a word may be answered.
90. **A body leads a session of its own**, not only a process group.
91. **A session's proxy serves 32 connections at once.** A harness in the live run used one
    or two.
92. **A private or local address is reachable only when an entry names it.**
93. **The digest shows a tab as four spaces and tags as a quoted list.**
94. **The node gives a body's folders back to their owner before it empties a temporary
    folder that would not empty.** Folders only, never through a link, and only inside the
    temporary folder and on the habitat's own folder.
95. **In a sign-in file a credential is known by its member's name or by being long and
    unbroken.** The nearest member's name counts, through lists, and not the names above it.
96. **The trace's own list of hosts is not cut by the guard** (the second review's view,
    taken by the session that asked for these fixes). See finding 59.
97. **An IPv4 address carried through a translator is as public as that address.**
98. **A harness that announced a tool outside its entry is closed as failed even when its
    turn ended well**, and what it did in that turn stays in the log: the kernel learns of
    the tool when the harness says so, which can be after it was used.

### Where the blueprint or step 2a did not hold, in step 2b

**34. macOS refuses a sandbox inside a sandbox.** `sandbox_apply` fails with "Operation not
permitted" for a process that is already sealed. Codex seals each command it runs, so
inside a habitat its own sandbox has to be off, and with it its approval prompts: the
habitat's sandbox is the only boundary for Codex. Claude Code keeps asking, and is allowed
once each time, which stops nothing. "Any edit inside a sandbox is free" holds; a second
line of defence inside the habitat does not exist.

**35. Seatbelt cannot give a body a `/tmp` of its own.** A program that writes to `/tmp`
whatever `TMPDIR` says is refused. Three were met in a day: zsh's here-documents
(`TMPPREFIX`), Claude Code (`CLAUDE_CODE_TMPDIR`), and Codex's start-up, which only warned.
Each needed its own variable. The first rehearsal lost a whole session to it: the author
could not write a file with `cat <<EOF`, concluded its folder was read-only, and said so in
its journal.

**36. A harness may need a service of the system that the sandbox refuses.** Codex checks
certificates through the system's trust service. Sealed, every connection to its model
failed, and it reported "workspace routing discovery failed". It is told to use the system's
file of authorities instead. Each such service is a way around the file rules, so the list
stays at four names, and the next harness may need another answer of this kind.

**37. "No credential in a sandbox" has its exception, and for Codex it is not model-only.**
See "Sign-in, and what each credential can reach".

**38. The proxy cannot tell a model call from another call to the same host.** It tunnels
and reads nothing, which is what was asked. So "reach the network only where granted" is
enforced by host, and a grant of `chatgpt.com` is a grant of all of it.

**39. Codex asks for hosts nobody listed.** In every session it tried
`*.oaiusercontent.com` (five names) and was refused; it went on working. The trace shows
it. What it wanted there was not looked into.

**40. A session can end well having done nothing.** With a model the account does not
have, Codex answered the prompt with a warning as its text and `end_turn`. The kernel wrote
`ended`. The only sign was the note that the agent armed nothing.

**41. A forgotten mention stalls a pair for good.** In the second rehearsal the author
posted its work without the tester's mention. Both had subscribed to their mentions, both
slept, and nothing in the kernel noticed: each was armed, so not even "unarmed" was said.
The words in the prompt are a patch. What the design has for this is later: heat, and the
idle digest.

**42. A plain habitat is not tainted, though it can reach everything.** The rule "a habitat
that can reach beyond its model's hosts taints" is applied to sealed habitats, where the
kernel knows what can be reached. Applied to plain ones it would taint every session of
step 2a's tests. Plain is for scripted agents and for tests, and says so.

**43. Usage is what each harness chooses to say.** Codex reports tokens for a turn and no
cost. Claude Code reports a cost. `context` is the size of the model's context at the end,
not what the session spent. `turns` is this build's estimate. Energy cannot be metered from
these numbers as they are: it needs the proxy.

**44. Handing a file over by typing it into an event is fragile and slow.** A model copies
its file into the `body` argument of `emit`, and the other copies it back out with a
here-document or retypes it. It worked in the live run, and it is where sessions spend
their output: the author's 6,342 and 13,807 output tokens are mostly two files, twice. Two calls would fix
it without a new record: `emit` taking a path in the caller's habitat as its body, and
`fetch` writing an item to one. The node can read a habitat; nothing in the format changes.
Not built: it is a change to the calls.

**45. The node's hard cap cannot be gentle.** Its token is dead before the body could save
anything, so stopping is killing, as in step 2a. The gentle path (cancel, five seconds) is
the body's own caps. Set them below the node's.

**46. Apple calls `sandbox-exec` deprecated, and its profile language is not documented.**
It works on macOS 27. The profile was found by trying: what a refusal says is "Operation
not permitted", with no word on which rule, and the system log showed no denial for these
profiles.

**47. Antigravity over ACP takes MCP servers over stdio only.** See "Antigravity".

**48. The warning and a steer still reach only a session that calls the kernel** (step 2a's
finding 25). A harness busy with its own tools is not warned until its next kernel call.

**49. What a model's host does for a session is outside the sandbox and the proxy.** Claude
Code offers a web search that runs at Anthropic, and Codex one that runs at OpenAI. A sealed
session with only its model's host on its list could have read the web, and sent words to a
search engine, with the kernel seeing a model call. It was found by asking a sealed session
to list its tools. Closed in the harness's own settings: Claude Code is given four of its
tools by name (a shell, read, edit, write) and loses the rest, its timers, remote triggers
and messages to other sessions among them; Codex has `web_search` disabled. This is a
setting the kernel asks for and cannot check. A model proxy that reads requests could.

Since the review this is checked for Claude Code at every session: the adapter is asked to
pass on what the harness says it has when a turn starts, and a tool outside the entry's
list ends the session. With `--check` and a placeholder token, Claude Code 2.1.336 given
the four tools says it has `Bash, Edit, Read, Write` and no other. For Codex nothing of the
kind exists: it does not say which tools it has, and the list below is what one session
answered when asked.

What was checked the first time, and how far. Claude Code, before the list of four: a sealed session
listed `WebSearch`, `WebFetch`, `CronCreate`, `RemoteTrigger`, `ScheduleWakeup`,
`SendMessage`, `Agent`, `Workflow` and more beside the kernel's seven, and no tool of any
MCP server of the owner's. After: the option reaches Claude Code as `--tools
Bash,Read,Edit,Write`, and the live sessions used those four and the kernel's tools and no
other, but no session was asked to list its tools again (the token was gone by then), so
that the others are absent is read from the option and not seen. Codex, after the change: a
sealed session listed the kernel's seven, its shell and patch tools, and no tool that
searches or fetches from the web. It also listed a `sleep`, tools to start and message
sub-agents of its own inside the session, goals, and image generation at the model's host.
Those are still there: Codex is on a list of one thing removed, where Claude Code is on a
list of four things kept.

**50. An agent can wait inside a session whatever it is told.** The third rehearsal: after
`subscribe`, a small model did not stop, and polled with `query` until its cap. "Never wait"
was in the prompt. Two things were added: the prompt now says what ending is (a one-line
answer and no further tool call), and the kernel adds a notice to the result of a `query`
that finds nothing in a session that has already subscribed. The first is words. The second
is a small step past the blueprint, on the channel a steer already uses.

**51. An agent can end a session instead of doing the work.** The fourth rehearsal, after
the prompt was made firmer about ending. The kernel saw a session that ended well and armed
its next wake. Only reading the journal showed that nothing had been done. The prompt now
says both things, in this order: do what the wake brings, then end.

**52. A harness may decline what a seed asks.** Codex refused the first sandbox check as
unsafe. A seed is a request to a model, and the close record cannot say whether it was
carried out.

**53. A person cannot wake an agent that armed nothing.** Both agents ended unarmed, as the
task wanted. To reach either again a person has to subscribe in its name first (step 2a's
finding 33).

**54. A harness keeps state of its own in the habitat.** Claude Code writes `.claude/` and
`.claude.json` there, Codex `.codex/` with its databases. They are the agent's files and
last between its sessions, so a harness's own memory of earlier sessions is within reach of
the next one, beside the journal. Nothing there was a credential when the folders were
searched after the runs.

**55. A sandbox that lets a body write its folder lets it replace its folder.** See "What
the review did not see". Whatever is named by a path that a body can change has to be
looked at again by the node each time, and never resolved through.

**56. Killing a process group does not end everything a body started.** A process can leave
its group and outlive the session. It stays sealed and has no token and no proxy, and it
can still write the habitat, which is why the node walks into one with `openat` and trusts
no name there between two steps.

**57. The harness's host is not the only host a harness asks for.** Codex asked for
`chatgpt.com` and GitHub on an API key, and for `oaiusercontent.com` on a sign-in. Each was
refused and it went on. The list of what a harness "needs" is found by running it.

**58. The kernel cannot see Codex's tools.** For Claude Code the request for a tool list is
now checked against what the harness announces. Codex announces nothing, so its entry lists
no tools and its `web_search` setting is a request the kernel cannot check.

**59. A body writes part of its own trace through the proxy.** The hosts it asks for are
kept as asked: up to 8 KiB each, 1000 of them, outside the trace's 512 KiB, and not cut by
the guard since the second review. A body can fill that list, and can put what it was handed
into it. Open: clip a host to the 253 bytes a name can have, count the list within the
trace's limit, and cut it after all or keep it whole.

### What is not verified

- No second harness on Linux, and no sandbox there: `seal.rs` is macOS only, and its tests
  are skipped elsewhere.
- What else on `api.anthropic.com` the Claude Code token is accepted for. What Codex wanted
  at `oaiusercontent.com`.
- That the settings which keep the owner's connectors and the web search out of a session
  hold on other versions of the two harnesses. For Claude Code the tool list is now checked
  at each session; for Codex nothing can be.
- What Codex's remaining tools allow: a `sleep` is a way to wait inside a session, and its
  sub-agents use the model beyond what `turns` counts.
- A habitat's taint when a harness reads outside content through a tool of its own: with
  the tools above there is none left that can, and nothing checks for one.
- Long sessions: no live session neared a cap of tokens, and the body's token cap counts
  what the harness reports (finding 43).
- The trace of a session with many megabytes of updates, beyond the unit test of the bound.
- `secret set` typed at a real terminal by a person was used once, by the owner, and worked;
  the test drives it through a pseudo-terminal.
- The live run was one run. Nothing says how often it passes.
- Two nodes, the relay, anything between machines: untouched, as in step 2a.

Since the review, checked live in the rerun: both harnesses under the tightened profile,
Claude Code's tool list in every session, and the permission rule on real requests. Still
not verified:

- Codex on an API key with a real key: that the adapter's sign-in with it works end to end,
  that `gpt-6-luna` is a model an API key can use, and that removing `.codex/auth.json` at
  the close is all that is left of the key. With a placeholder key it starts, opens a
  session, reaches `api.openai.com` and is told the key is wrong, and no file is left.
- A permission request that is refused by the rule, on a real harness: none came up, since
  Claude Code only has the tools its entry lists. The fake harness covers it.
- The sandbox check from inside a habitat, on the tightened profile: done on the first
  profile only. The model-free tests cover the new one.
- Two runs, not a rate.

## Step 3a, first part: what a live swarm of two harnesses and a person needs

Four things were missing to build a piece of the next step inside a running swarm, with a
Claude Code builder, an Antigravity reviewer and a person steering: a way for a harness that
takes MCP servers only as programs to reach the kernel, an entry for Antigravity, handing a
file over without retyping it, and a person waking an agent at once. This part builds them,
and checks with no model that a sealed body can build a Rust crate.

**No envelope change, no new record, no new tag, and still seven tools.** Format 2 is as it
was. What is new is two arguments of two tools, one rule of the node's about who wakes, three
members of an entry in `bodies.json` (which is this node's own file and no part of the
format), one program, and one command.

258 tests, clippy clean. 22 came with this part: `tests/bridge.rs` (7), `tests/files.rs` (5),
`tests/wake_now.rs` (3), `tests/step3a.rs` (4), two in `tests/cli2b.rs`, one in `inside.rs`.
Nothing was run on a model, and no credential was asked for or stored: the one session of
Antigravity below ran on a placeholder key.

Tests came first where something is guarded: the five of `tests/files.rs` and the three of
`tests/wake_now.rs` were committed failing (c0e2a85 and 8fa5085). The
bridge, the entry and the build check were written with their tests. Then sixteen parts
were switched off in the source, one at a time: fourteen made a test fail at once. Two did
not. The bridge's rule that it connects to this machine only was not really tried by its
test, which named a host with no port; the test now names an address elsewhere, and
fails without the rule. And the limit on a file is held twice, before reading and after:
with only the first off, the second still refuses, so that a long file is not read at all
is not pinned by itself. With both off the test fails.

| File | Holds |
| --- | --- |
| `src/bin/bridge.rs` | `ekip-bridge`: MCP on standard input and output, passed to the kernel's HTTP server |
| `src/inside.rs` | now also `read`: the bytes of a file in a habitat, with no link followed |
| `src/tools.rs` | `emit` with `file`, `fetch` with `file` |
| `src/agent.rs` | `Session::wake`, and the rule that a person who names an agent wakes it |
| `src/harness.rs` | the entry for Antigravity, and where the bridge is |
| `src/seal.rs` | `listen`: a sealed body may listen on loopback when its entry says so |

### Try it

```sh
ekip body rev --harness agy            # Antigravity, through the bridge; prints what "listen" opens
ekip secret set gemini                 # a Gemini API key, pasted, not shown
ekip body rev --check                  # sealed, outside any wake: how far it gets
ekip body other --acp --bridge -- /path/to/harness   # any harness that takes MCP over stdio only
ekip wake bea "the build is red: look at it" --as ada
ekip wake bea --as ada                 # with nothing to say
```

### The bridge

`ekip-bridge` is a program of its own, 210 lines, with no dependency but the JSON parser. It
reads one JSON-RPC message a line on standard input, posts it to the kernel's server, and
writes the answer as one line. It is not a subcommand of `ekip` on purpose: a sealed body is
let read and run this file, and `ekip` is the program that opens the state folder.

- **What it holds**: the address of the kernel's server and the token of the wake, from two
  variables (`MCP_BRIDGE_URL`, `MCP_BRIDGE_TOKEN`) that the harness sets when it starts it,
  because `session/new` says so. Nothing a harness that speaks HTTP is not told in the same
  message. It opens no file. It connects only to an address of this machine, whatever it is
  given, and does not start otherwise. It never prints the token, and no error it writes is
  made from a request's headers.
- **What it understands**: nothing of a tool or an argument. It reads three things in a
  message, because MCP over HTTP wants them said again as headers and refuses a request
  whose two do not agree: the method, the name of the tool in a `tools/call`, and the
  protocol version a newer client states in each message.
- **What comes back**: the server's answer as it is. A notification gets none. A token that
  is of no open session gets error `-32001` by the request's id, with the server's words. A
  server that cannot be reached gets `-32000`. A line that is no message gets `-32700` and
  is sent nowhere. A message over 8 MiB is passed over.
- **In an entry**: `"bridge": "<full path>"`, written by `--bridge` (the program beside
  `ekip`) and by `--harness agy`. A sealed habitat lets the body read and run it. At
  `session/new` a harness that says it takes MCP over HTTP is given the kernel's address, as
  before, and the bridge is not used; one that does not is given the bridge as a program to
  start. With no bridge in its entry such a harness does not run, and the line says
  `--bridge`.

Tested sealed, with the stand-in harness in a mode that takes no server over HTTP and starts
the bridge with the variables it was given and no other: the list of tools, a call, the
journal and a subscription, a second wake; a steer and the wrap-up warning on a tool result;
a dead token, with the bridge itself run in a sealed habitat by the test. And by hand over
real HTTP with a live token: a client of the newer protocol.

**Two things found by running it.**

- *Antigravity's MCP client speaks the protocol of 2026-07-28.* Its first message is
  `server/discover`, with no `initialize`, and every message carries its version. The
  kernel's server knows that protocol; over HTTP it then requires the headers
  `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name`, which a client on standard input has
  no reason to know of. The bridge was first written to understand nothing, and every
  message of Antigravity's was refused. Recorded with the real client, sealed: `discover`
  answered, the seven tools listed.
- *A refusal could be lost.* The server answers a dead token on the request's head alone and
  closes, and a body still on its way then resets the connection: the client sees a broken
  connection in place of the reason. One test run in ten. Now the server takes what came
  with a refused request off the connection (64 KiB at most, unread), and the bridge sends
  a request in one write and reads the answer whatever the write said.

Known: the token of the wake is in the environment of the bridge's process, inside the
habitat, where the body's own shell can read it (`ps eww`). It is the body's own token: it
opens what the session's calls open and dies with the session. A harness that speaks HTTP
keeps it in its memory, which the same shell can read with more work.

### Antigravity

`ekip body <name> --harness agy` writes an entry for `agy acp`, Antigravity's own ACP
server: no adapter, no node. Found from `agy` 1.5.23 itself, sealed:

| | |
| --- | --- |
| Program | `agy acp --disable-telemetry`, the one file `agy` to read and run |
| Sign-in | a Gemini API key, the secret `gemini`, as the variable `GEMINI_API_KEY`. After `initialize` the kernel asks for the sign-in method `gemini-api-key` by name (`authenticate`). Of its four methods the other three are the owner's accounts, and no session asks for one |
| Host | `generativelanguage.googleapis.com`, and no other was asked for |
| Model | `gemini-3.6-flash` by default, chosen through the session's model option; `--model` for another |
| Kernel | through the bridge: it advertises no MCP over HTTP |
| Certificates | `SSL_CERT_FILE=/etc/ssl/cert.pem`, as for Codex: it checks certificates through the system's trust service, which a sealed habitat cannot reach |
| Its home | the habitat, where it keeps `.gemini`. The key is not written there: after a session nothing in the folder held it |

**It needs to listen, and the sealed habitat did not allow that.** `agy acp` keeps a server of
its own (its "language server") on a loopback port the system picks, and without it
`session/new` fails: `listen tcp 127.0.0.1:0: bind: operation not permitted`. The profile
language names a local port exactly or all of them, so this cannot be "one port". Tried one
rule at a time: binding and accepting on loopback is enough for it to sign in, open a
session and call its model. Connecting to loopback ports is not needed, and is not given.

So an entry has a new member, `listen`, off unless written, set by `--listen` and by
`--harness agy`. A sealed body with it may listen on any free loopback port and still
connects to nothing but the kernel's port and its own proxy: tested with a body that
listens and then cannot reach its own listener. What it opens: only programs outside the
sandbox can reach what the body listens on, so a session can stand where a program of the
owner's expects another server, on a port that is free at that moment. Writing such an
entry prints that. **This is a widening of the sandbox that the task did not foresee: it is
built so that Antigravity can be tried, and it is the owner's to keep or refuse.**

**`--check`, with no credential:** started sealed, answered `initialize` as "Antigravity ACP
Server 1.5.23", named the bridge, and stopped at `authenticate`: "GEMINI_API_KEY is not
set". **With a placeholder key:** the sign-in method is taken, a session opens on
`gemini-3.6-flash`. **One session on a placeholder key, sealed, under a node:** its MCP
client reached the kernel through the bridge and listed the seven tools; it asked its proxy
for `generativelanguage.googleapis.com` twice, was let through, and was told "API key not
valid". Before `SSL_CERT_FILE` was in its entry the same call failed on the certificate.

**What is not known without a model.**

- *Its tools.* It announces none over ACP, so its entry lists none and nothing is held
  against a list. By the program's own text it has a shell, file tools, `search_web`,
  `read_url_content`, a browser agent, sub-agents and a scheduler. `search_web` names a
  model of its own, so it most likely runs at the model's host, where no sandbox reaches,
  as Claude Code's and Codex's did. `read_url_content` and the browser would have to go
  through the proxy, which lets one host through. A setting `disabledTools` exists by name;
  its form and whether it holds are untried.
- *Its permission requests*: what they name, and so whether an entry's `tools` could refuse
  one.
- *That it passes a tool call through the bridge, and what usage it reports.*
- *Whether a turn needs more of loopback than listening.* Opening a session and calling the
  model did not.
- A second model is called for a conversation's title (`gemini-3.1-flash-lite-preview`),
  on the same host with the same key.
- **It reports a failed model call as text and ends the turn normally.** With the wrong key
  the session closed as `ended`, after 0.3 s, with the error in its trace. The kernel cannot
  tell that from a session that had nothing to do.

### A file handed over: `emit` from a file, `fetch` into one

Two arguments. Seven tools stay seven.

- **`emit` with `file`** in place of `body`: a path inside the caller's folder. The event
  carries the file's bytes. Text of at most 4096 bytes is the event's body, as if typed;
  anything else is stored as an item and the event names it, as a long body always was.
  The answer is the event's id and the number of bytes.
- **`fetch` with `file`**: a path inside the caller's folder that the item is written to,
  replacing what is there. Of a stored item, its bytes; of an event, its body, whether the
  event holds it or names it: whatever `emit` took from a file, `fetch` with the event's id
  gives back byte for byte. The answer names the file and its size and holds nothing of
  the item. No limit on size here: the bytes are stored already, and a file is how something
  large is taken without passing through a model.
- **Both go through `inside.rs`.** Every step from the habitat's folder is `openat` with
  no-follow; a link on the way or at the name is refused for reading, and replaced, not
  followed, for writing. A path is plain names: no `..`, not absolute.
- **Only a file, with one name, at most 4 MiB.** A folder, a pipe or a device is not read (a
  pipe nobody writes to does not hold the node: it is opened without blocking and refused
  by what it is). A file with a second name, a hard link, is refused: the other name could
  be a file of the owner's. A longer file is refused by its size before any of it is read.
- **A file that changes while it is read is refused.** It is read once from one open
  descriptor. Then it is looked at again by its name: if that is no longer the same file,
  has a second name by then, or its length or time of last change differ from when the
  reading began, nothing is taken and the answer says to ask again. So an event carries what
  a file held at one moment, as far as a length and a time can tell. Not seen: a writer
  that changes the file and puts back both, to the nanosecond.
- **The guard reads the bytes before an event carries them**: a file that holds a value
  handed to the session is refused, wherever in the folder it is and whatever it is called.
  A credential file the node wrote into the folder is refused by its path as well.
- **Fetching into a file taints exactly as fetching does**: it is the same fetch, and the
  session is tainted although the bytes are not in the answer. They are in its folder.
- **The prompt says so**: a session is told to hand a file over with `emit` and `"file"`,
  to take one with `fetch` and `"file"`, and never to paste one into a body.

Under the seal a body cannot make a second name for a file outside its folder: the sandbox
refuses the link. The rule against a second name is tested outside a sandbox, where one can
be made, and the case it exists for is this: the body gives a file of the owner's a name in
its folder and takes that name away again once the node has opened it, so that the node
sees a file with one name. Then the second look finds no file at the name, or one that has
two names again.

### A person wakes an agent at once

`ekip wake <agent> [line] [--in <space>] --as <person>`.

**It is an event, and nothing else.** The person's own event, in a space the agent reads,
that mentions the agent (`@` and its identity), with the line as its body or, with none, a
sentence that says a person woke it. The log shows who woke whom and when, and the agent is
shown the line as a person's. What makes it a wake is one rule of the node's:

> A person who names an agent, where the agent reads, wakes it: whether or not it
> subscribed to anything, with no window, no timer floor and no rest.

- It needs no subscription: an agent that ended with nothing armed is woken, which nothing
  could do before (step 2a's finding 33, step 2b's finding 53).
- Only a person: an agent's mention of another wakes it only if that one subscribed, as
  before. One agent does not decide when another runs.
- Only where the agent reads: a mention in a space it holds no read grant on reaches nobody.
  The command refuses that and says so. With no `--in` it takes the one space the agent
  reads and the person can write; with several it asks which.
- The node still holds an agent back after its body failed to open, and still runs no more
  sessions at once than it may.
- **The rule is wider than the command.** Any event of a person's that mentions an agent
  where it reads wakes it, `ekip emit --tag @...` included. A reserved tag or a record of
  its own would have made the command the only way, and either is a change to the format.
- **A mention that arrives while the agent runs is shown twice.** To the running session as
  a steer, on its next call; and when that session is over the agent is woken for it once
  more. A steer can arrive on the result of a session's last call, where a model may not act
  on it, and a line of a person's is better read twice than lost. One more session, once.

`ekip serve` now says of an agent that ended unarmed that nothing wakes it again but a
person.

### A sealed body builds a Rust crate

Checked with no model, by `tests/step3a.rs`: a sealed scripted body runs `cargo build
--offline`, runs what it built, and runs `cargo test --offline`, on a crate with one
vendored dependency; and fails to build a crate whose dependency is not vendored, since
there is nothing to fetch it over. What an entry needs for it:

```sh
T=~/.rustup/toolchains/stable-aarch64-apple-darwin     # `rustup which cargo`, two folders up
ekip body builder ... --read $T --env PATH=$T/bin:/usr/bin:/bin:/usr/sbin:/sbin
```

- **The toolchain's own folder as one readable root**: `cargo`, `rustc` and their libraries.
  Not `~/.cargo/bin` or the folder of rustup's stand-ins: those choose a toolchain by reading
  the owner's settings, and a folder named `bin` is refused as a root anyway. A toolchain
  installed into a shared folder (`/usr`) cannot be named this way.
- **`PATH`** with the toolchain's `bin` first. For `--harness claude` the entry already sets
  a `PATH` with node's folder in it, and `--env PATH=...` replaces it: name both folders.
- **`CARGO_HOME` needs nothing.** A body's `HOME` is its habitat, so cargo's home is
  `.cargo` in the agent's folder, kept between sessions. The line that tells cargo to use the
  vendored sources goes there (`.cargo/config.toml`: `[source.crates-io] replace-with`,
  `[source.<name>] directory = "vendor"`) or beside the crate.
- **The target folder needs nothing**: `target/` beside the crate, in the folder.
- **The linker** is `/usr/bin/cc`, which finds Apple's command line tools through
  `DEVELOPER_DIR`. The node sets it and the profile lets a body read them where they are
  installed apart from Xcode (`/Library/Developer/CommandLineTools`). With Xcode alone,
  linking fails.
- **`--offline`**, and every dependency vendored (`cargo vendor`, done where there is a
  network).

Not solved here: getting a source tree and its vendored dependencies into an agent's
folder. `emit` with a file carries one file of at most 4 MiB, and this repository's vendored
dependencies are far more than that. A person copies them into the habitat by hand, whose
path is `<state>-habitats/<swarm>/<first 16 of the agent's id>`, known once the agent is
spawned.

### What changed in earlier code

- `Kernel::triggers` (`agent.rs`): the rule above. Every agent now gets one look at the log
  from its last wake, where before only an agent with a subscription did.
- `tools::Host` has `files`, the caller's folder as the node reaches into it, and `emit`'s
  `body` is no longer required by its shape: exactly one of `body` and `file` is, checked in
  the call.
- `serve.rs`: a request with no token of an open session has its body taken off the
  connection before the 401.
- `acp.rs`: `session/new` names the bridge when the harness takes no server over HTTP, and
  the line for a harness with neither says `--bridge`. `authenticate` is sent to a harness
  whose entry is for Antigravity.
- `prompt.rs`: the line on handing a file over, two tools' descriptions, and the body of a
  wake with nothing said.
- `seal::Policy` has `listen`. The stand-in harness answers `authenticate`, has a mode with
  no MCP over HTTP, and three scripts more; the scripted prober can try to listen.

### Choices made in this part

99. **The bridge is named in the entry**, not found when a session opens: an entry says
    everything that runs, with full paths.
100. **The bridge reads three things in a message** and says them again as headers. It was
     meant to read nothing.
101. **A person's mention is the wake.** No record, no tag. Wider than the command, on
     purpose.
102. **A mention during a session is a steer and then a wake.**
103. **`fetch` into a file gives, of an event, its body.**
104. **A file with a second name is refused**, and a file is looked at twice.
105. **A changed file is refused, not read again.** The caller asks again.
106. **4 MiB from a file; no limit into one.**
107. **A sealed body may listen when its entry says so**, and `--harness agy` says so,
     with the warning printed. The owner's to keep or refuse.
108. **Antigravity signs in with an API key and with nothing else**, asked for by name.

### Where earlier parts did not hold

**60. Antigravity does not start without a port to listen on.** See "Antigravity". The
sealed habitat as step 2b built it could not run it at all.

**61. MCP over HTTP is no longer one message format.** A newer client's message is refused
unless three headers repeat it, so a program that only passes messages on has to read them.

**62. A harness can end a failed turn as a finished one.** Antigravity on a wrong key closed
as `ended`. Nothing in the protocol says otherwise.

**63. A refusal can be lost to the connection it is sent on.** See "The bridge".

**64. The token of a wake is readable inside its habitat.** See "The bridge". It was before,
with more work.

**65. A body's folder is filled by hand.** Nothing carries a source tree into a habitat.

### What is not verified

- Anything on a model: that Antigravity's model calls a tool of the kernel's through the
  bridge, what it asks permission for and under what names, what it reports as usage, its
  own tools, whether its web search can be turned off, and whether a whole turn works with
  listening alone.
- A real Gemini API key: what else it is accepted for at
  `generativelanguage.googleapis.com` beyond the model.
- Claude Code handing a file over with `emit` and taking one with `fetch`: the prompt says
  how, and no model has read that line yet.
- The bridge with any harness but the stand-in and Antigravity's start.
- `listen` on Linux, like everything of the sandbox.
- The build check is of a crate with one small dependency. This repository itself, with a
  bundled SQLite compiled by `cc`, has not been built sealed.

**For a live check the owner would give**: a Gemini API key for Antigravity (`ekip secret
set gemini`), and a Claude Code token again (`ekip secret set claude`, from `claude
setup-token`). And say whether `listen` stays.

## Step 3a, second part: first light, undo, and seeing work that did not happen

**The format gains one record.** The envelope is as it was, byte for byte, and so are the
canonical form, the tags and the stamp: the golden tests of step 1 pass unchanged. What is
added to the set of records the kernel knows:

| Body | Valid when | Effect |
| --- | --- | --- |
| `{"op":"undo","of":X}` | `via` is the record that makes the writer a person. `refs` name `X` and a root grant the writer holds. `X` is a valid event in a space that is not the kernel's, or a valid agent record | none on what is valid: `X` and everything that rests on it stay in the log as valid events. `X` counts no more in the end, by the rules under "Undo of a free action". The first undo of an `X` is the one that counts |

**The format's number is still 2, and by this crate's own rule it should be 3.** `lib.rs` says
that any change to what a reader must understand is a new number. A build reads exactly one
number, and nothing moves a swarm from one to the next, so numbering this 3 would have made
every swarm written so far unreadable, the one on `main` included. What protects an older
build is the rule step 1 has for this case: a record it does not know, resting on a
person's record, stops its node; it is not skipped. That is the same footing step 2b's
`trace` stood on. Whether to number it, and build the move, is the owner's to decide. The
index has one more table (`undone`) and `SCHEMA` is 7: an index is rebuilt from the log when
its number differs.

273 tests, clippy clean. 15 came with this part: `tests/undo.rs` (5), `tests/seen.rs` (3),
three in `tests/step3a.rs`, four in `tests/cli2b.rs`. No model was run and no credential was
asked for.

Tests first where something is guarded: the taint rule, what a session left, the stalled
line and the undo each had their tests written before the code, and the taint test was run
and seen to fail. Then eighteen parts were switched off in the source, one at a time.
Seventeen made a test fail at once. One did not: that an undo may name only an event in a
space or an agent's record was checked where the call is made and not where a record is
read, so a forged record naming a grant would have been taken; a fifth forged record now
pins it.

**Switching two of them off did harm, and the tests are changed for it.** With the refusal
of a wide folder off, the test of that refusal ran `ekip up` in the account's temporary
folder, and with nothing to refuse it `up` made a swarm there and served until it was
stopped by hand. The swarm's folder was removed; no agent had run, since its body could not
be sealed around that folder. With the refusal of `--energy` off, `up` served in the
test's own folder for as long. A test of something `up` refuses now ends the command itself
after twenty seconds, and the wide folder it tries is one of the test's own, named `bin`.

Left out on purpose, as asked: the pulse, the map and the trace as queries over the log.
Nothing here is a view. What was added to `status` and `sessions` is lines.

### Try it

```sh
mkdir thing && cd thing
ekip up                       # a swarm, its node, and one sealed agent that says what is here
ekip up --harness claude      # when more than one harness could run it
ekip query --in main --as $USER
ekip wake first "it is a parser for bank statements: go on" --as $USER
ekip undo <event id> --as $USER        # an agent's event: kept, and counted no more
ekip undo first --as $USER             # a spawn, by the agent's name
ekip sessions                 # with what each session left
ekip status                   # with what was undone, and whether anything can still happen
ekip habitat first            # where its folder is
```

### First light: `ekip up`

In a folder with no swarm it makes one, starts the node as `serve` does (the same options),
and spawns one agent, sealed, whose seed is to look at what is here and say so in one note:
what the folder is, what its files show to be set up that the agent holds no grant on, two
or three things it could do next; and of an empty folder, that it is empty, and a question
about what this is for. In a folder that has a swarm, here or above, `ekip up` is `serve`:
it makes nothing, and refuses a body or a name given to it.

Everything is decided before anything is made, so a refusal leaves the folder as it was.

- **Who you are**: `--as`, default your user name.
- **Which body**: `--harness claude|codex|agy`, written as `body --harness` writes it; or a
  command after `--`, with `--acp` if it speaks ACP. With neither, the one harness whose
  entry can be written on this machine, when there is exactly one; with none or several it
  stops and says which could and which could not, and why. The entry is named after the
  harness, or `first` for a command; the agent is `first` unless `--name` says otherwise.
- **Where it writes**: a space named `main`, made with the swarm, which it reads and writes.
- **The folder is read, never written.** It is a new member of the entry, `project`. A
  sealed body reads it, writes nothing in it and runs nothing from it. The swarm's own
  folder is inside it and stays denied by the last rule of the profile, as before.
- **A wide folder is refused**, by the rule there already is: a home folder, a temporary
  folder, anything that holds one. Nothing is made there.
- **The credential is not asked for.** A swarm keeps its own secrets, so a new one has
  none: `up` says which secret is missing and how to set it from another terminal, and the
  node tries the agent again by itself.
- **`--energy` is refused**, with a line that says energy is a later step. It is not
  accepted and ignored.

**What an agent with a model is not let read in the folder.** An explorer that reads a
credential can put it in the log, and the guard knows only what the node itself handed
over. So the profile denies, by name, wherever in the folder:

- `.env` and `.env.*`, as a file or as a folder with everything in it, and `.envrc`
- `.netrc`, `.npmrc`, `.pypirc`, `.git-credentials`, `.htpasswd`, `.dockercfg`
- `.git`, whole (since the review of this part): its history holds every version of every
  file ever committed, the denied ones included, and its config a remote's token
- private keys by their usual names: `id_rsa`, `id_dsa`, `id_ecdsa`, `id_ed25519`
- `*.pem`, `*.key`, `*.p8`, `*.p12`, `*.pfx`, `*.jks`, `*.keystore`
- the folders `.ssh`, `.aws`, `.gnupg`, `.kube`, `.docker`
- `credentials.json`, `secrets.json`, `secrets.yml`, `secrets.yaml`, `terraform.tfvars`,
  `*.tfstate`

`up` prints this list before the agent starts, and under it the files of the list that are
in the folder now. **It is a first cut and no guarantee.** It is a list of names. A secret
in a file called anything else is read: a token pasted into a source file or a note, a
`config.yaml` with a password, a `.env` someone renamed. A person who starts an agent in a
folder should know what is in it. With `.git` kept from it, the first agent sees a
project's files as they are now and nothing of its history.

Tested sealed, with the folder of the swarm itself as the project: six files it should read
and does, twelve it should not and does not, the swarm's own folder, a write to a file that
is there, a new file, and a program in the folder that it cannot run. And `up` end to end
with a stand-in explorer: the note, what was printed, the entry, a wake by hand, `up` again
as `serve`, an empty folder, and a wide one refused.

The seed is in `prompt.rs` with every other word a model reads. No model has read it.

Known: "what is set up on this machine that it holds no grant on" is, for a sealed agent,
what the folder's own files show. The kernel has no connectors yet to list, and the agent
cannot look at the machine. The blueprint's first note names Linear, Slack and GitHub; this
one can only name what a README or a config in the folder mentions.

### Undo of a free action

`ekip undo <event id> --as <person>`, or `ekip undo <agent's name> --as <person>` for a
spawn. Everything an agent can do today is free, in the holds design's sense: it runs now,
and one command takes it back. Two things can be taken back: an event in a space, and a
spawn.

The log is append-only, so an undo is a record a person writes, and what it does is a rule
about **what counts in the end**, as a stamp's is. It is not a rule about what is valid: an
event is valid by what it rests on, which its envelope names, and that cannot change after
the fact. An undone event is still a valid line of its writer's file, and `ekip verify`
says so.

**An undone event**

- stays in the log, in its place;
- is left out of every digest and of every `query`, unless the query asks (`"undone":
  true`, `--undone`), and then it is marked with who undid it and the record that says so;
- fetched by its id, is given, with the same mark: asking by id is asking;
- wakes nobody: it matches no subscription and names no agent any more;
- is passed over by a cursor like any other event.

**An undone spawn**

- is no agent: it is not listed, not woken by anything, a person's mention included, and
  not counted against the node's limit on agents;
- has its open session ended by its node at the node's next look, closed as `capped`, with
  what the session used and its trace kept;
- **holds grants that stop counting.** They are valid records and are not removed. No call
  made through a kernel that has the undo acts on them: the key writes nothing, reads
  nothing and passes nothing on. This is the end rule again, applied where a call is made.
  It is not revocation: an event that key wrote before the undo arrived, on any node, is as
  valid as it was.

**Decided here**

| Question | Answer |
| --- | --- |
| Who may undo | A person who holds a root grant. Both are checked from the envelope: the person's record as `via`, the grant in `refs`. Not an agent, with or without root. Not a person without root, who cannot read the kernel's space and so could not see a spawn to undo it |
| Can an undo be undone | No. An undo names an event in a space or an agent's record, and it is neither. To have the event again, emit it again; to have the agent again, spawn one. With no way back there is no counting of undos and no order to get wrong |
| An event that refers to an undone one | Stands, and is shown. In a digest its reference reads `refs <id> (undone by a person)`. The undone event itself is not in the digest. What was built on an undone event is not undone with it |
| What an undone agent already wrote | Stays, each event until it is undone itself. So do the grants it passed on and the agents it created. Undoing a spawn takes back the spawn |
| Something already read | Stays read. An undo is not a recall: a session that was shown an event before it was undone has seen it |
| An agent's `grant` | Waits. Undoing a grant is revocation, which needs a rule for what was done under the grant in the meantime, and the README has listed that as not built since step 1 |
| A person's own event | Can be undone by the same rule: it is an event in a space. A wake a person regrets is taken back this way, if the agent has not woken yet |
| A second undo of the same thing | Refused by the call. Written around the kernel, it is a valid record that changes nothing |

`ekip status` lists what was undone: `undone event <id> by <person>`, `undone spawn <id> by
<person>`, and counts them.

Tested: the record as it is written; the line of the log unchanged and still valid after the
index is rebuilt; out of a query and back in when asked for; no wake for an agent that was
waiting for exactly that event; the mark on a reference in a digest; an agent, a person
without root, and four things that are not undoable, all refused with nothing written; four
forged records each short of one thing the rule asks for, all rejected, and the fifth, whole,
taken; a spawn undone while its session is open.

### Taint for a body that can be reached or can search

One commit, b1364ca, that can be taken out. The rule step 2b has for a body with
`other_hosts` (a sealed session of it starts tainted and its habitat is marked) now holds
for two more:

- **a body whose entry has `listen`**: any program outside the sandbox can connect to what
  it listens on, a page in the owner's browser among them, so text nobody stamped can reach
  it;
- **a body whose harness is Antigravity**: by its own account it has a web search that runs
  at its model's host, where neither the sandbox nor the proxy reaches, and it says nothing
  of its tools, so nothing holds it to a list. This stays until a live run shows that its
  tools can be held. Claude Code is told its tools and is ended when it has others; Codex's
  search is switched off in its entry.

An Antigravity body is both. Writing such an entry says that its sessions start tainted,
and why.

**What this does to a swarm with a Claude Code builder and an Antigravity reviewer.**
Everything the reviewer writes is marked as built on outside content. The builder's digest
does not show a tainted event: it lists it as a handle (its id, who wrote it, its size,
whether it mentions the builder) under "From outside, or built on it: not shown". The
builder is not tainted by the handle. When it fetches the report to read it, its session is
tainted and **its habitat is marked, for good** (until step 5, part 1, which removed the mark): every later session of the builder starts
tainted, and everything the builder writes from then on is marked too. So after the first
review that the builder reads, both agents' events reach each other as handles, and each has
to fetch what the other wrote. A person's events are never tainted and are shown as before.
That is the rule doing what it says. It also means that taint, as built, tells "nothing
from outside ever came near this" from everything else, and one Antigravity reviewer moves a
whole swarm to the second kind.

### Seeing work that did not happen

Lines in what exists. Nothing here reads what an event says.

**`ekip sessions` says what each session left**, on a line under it: how many events it
wrote in spaces others read, how many journal entries, how many subscriptions. Counted from
the log, between the session's wake record and its close record. `--json` has the same
numbers as `left`.

**A session that ended well and left nothing is marked**: `LEFT NOTHING`, with no event,
no journal entry and nothing armed (step 2b's findings 40 and 51). And then the one thing
that can tell a model that chose to do nothing from one that never read the prompt, when
the harness reports it:

| What the harness reported | The line says |
| --- | --- |
| tokens, in the context or as a total | a model ran |
| a context of 0 tokens | by its own account no model read the prompt |
| nothing about its model | whether one ran cannot be told |

**Antigravity on a wrong key is the second row.** It ended the turn normally with the
failure as text, and reported a context window of 1048576 tokens with 0 in it. The mark
rests on that number and not on the text: nothing is guessed from what a harness wrote.
Two limits, said plainly. It is the harness's own report, which a harness can leave out
or get wrong. And it is only looked at for a session that left nothing: whether
Antigravity reports its context truthfully on a turn that works has not been seen, so the
line is not shown where it could contradict work that was done. For a harness that reports
no usage, as Codex did in finding 40, it cannot be told, and the line says that.

**`ekip status` says when nothing can happen**: one line, `nothing can happen until a
person writes:`, with each agent and what it waits for (`waits for a mention of it`,
`waits for an event that matches <filter>`, `armed nothing`). It is said when no session is
open, no agent has anything on its way to it (it has run, nothing it subscribed to has
arrived, no person has named it), and none waits on a timer. Then no agent is going to run,
so no agent is going to write what another waits for. This is finding 41: two agents each
waiting for the other's mention. It says what is and not why: a swarm whose work is done
reads the same.

### `ekip habitat <agent>`

Prints the path of the agent's folder on this node, and nothing more.

### What changed in earlier code

- `seal::Policy` has `project`, and a readable project folder may hold one of `never`,
  where an ordinary readable root still may not: the swarm's own folder is in the folder a
  swarm is started in.
- `Session::query` leaves undone events out; `query_all` is the same with them in. `Found`
  has `undone`, `Shown` has `undone_refs`: both absent when empty.
- `Kernel::agents` leaves out an agent whose record is undone, and every look-up of a
  holder's grants for a call (`grant_for`, `spawn_grant`, the spaces a query or a fetch may
  read) leaves out the key of one.
- `Node::reap` ends the session of an agent whose spawn was undone.
- `Sat`, what `sessions` returns, has `left`.
- `Spec::reads_outside` holds the taint rule that was one line in the node.
- The command line's `serve` options are a struct, shared with `up`.

### Choices made in this part

109. **The format's number stays 2**, against the letter of `lib.rs`. See the top of this part.
110. **A person who holds root undoes.** The narrowest rule that covers one owner.
111. **An undo is not undone.**
112. **An undo of a spawn takes back the spawn and nothing else.**
113. **An undone agent's grants stop counting at the call, not in the log.**
114. **Fetched by its id, an undone event is given.**
115. **The first agent writes in a space named `main`**, and is named `first`.
116. **A new swarm's first agent runs on the one harness this machine can set up**, when
     there is exactly one.
117. **What is private in a project is a list of names**, enforced by the profile, printed
     before the agent starts.
118. **The first agent runs nothing from the folder.**
119. **`up` does not ask for the credential.** It says what is missing and serves.
120. **A session's mark rests on what its harness counted, never on what it wrote.**
121. **Antigravity is tainted whatever its entry lists**, until its tools are seen to hold.

### Where earlier parts did not hold

**66. Taint, as built, spreads to a whole swarm from one agent that may have read
outside.** See "Taint for a body that can be reached or can search".

**67. The history under `.git` holds what the list of names denies.** So `.git` is denied
whole, since the review of this part, and the first agent reads no history.

**68. A sealed agent cannot say what is set up on a machine.** Only what a folder's files
mention.

**69. A swarm's secrets are its own.** A second swarm on the same machine needs the
credential set again, which `up` in a new folder meets at once.

**70. A format's number cannot move without something that moves a swarm.**

### For the owner to confirm

Each is decided here so that the work could go on, and each is his.

1. **The format's number.** A new record, numbered 2. To number it 3 needs a way to open a
   swarm of format 2, or to move one.
2. **Who may undo**: a person who holds root. Wider (whoever reads the space) or narrower
   (only who spawned) are both one rule away.
3. **An undo cannot be undone.**
4. **The taint rule for `listen` and for Antigravity**, and what it does to a builder, as
   said above. It can be taken out by reverting b1364ca.
5. **The list of private names**, which now keeps `.git` whole from the first agent.
6. **`ekip up` with no flag picks the one harness it can set up.** On this machine all
   three can, with the adapters where step 2b installed them, so it asks which. Tried by
   hand with the adapters' folder pointed elsewhere, it found Antigravity alone, made a
   swarm in a throwaway folder and served: with no secret kept, no agent started. A person
   who types `ekip up` and nothing else may not expect a harness to be chosen for them.
7. **The first agent's space is `main` and its name is `first`.**
8. **From the first part, still open**: whether `listen` stays.

### What is not verified

- Anything on a model. The first agent's seed has not been read by one: whether a model
  writes one note, what it makes of the files kept from it, and whether it tries to go
  around them.
- That the list of names holds against a model that looks for a way: only direct reads were
  tried, by a scripted body. A file reached through a link inside the folder that points
  outside it is not readable, by the sandbox's own rule; a hard link made by the owner to a
  private file under another name is.
- Whether Antigravity reports the size of its context on a turn that works.
- `up` on a harness: tried with a stand-in only. That `--harness claude` in a new folder
  finds the adapters and waits for its secret was read in the code and not run.
- Undo across two nodes: an undo that arrives after the events it should have stopped, and
  an undone agent that runs on another node. One node here.
- A project folder of a size where the profile's regular expressions cost something.

**For a live check the owner would give**: a Claude Code token (`ekip secret set claude`,
in the new swarm's folder, since a swarm keeps its own), and for Antigravity a Gemini API
key (`ekip secret set gemini`). Then: `ekip up --harness claude` in a small project, to
read what a model writes as its one note; and the first part's check of Antigravity
through the bridge.

## Step 3a: the outside review of the first part

The review read fabfe3f: three high, three medium, one low. **Every finding held.** By the
owner's word only what is a matter of security or architecture was fixed; the rest is under
"Known issues". 277 tests, four of them new and failing before the fixes (commit 0f61992).

- **S3A-F1, fixed.** A credential file the node put in a habitat was refused by comparing
  its path as text, so `.harness//auth.json` and, on a file system that takes no notice of
  case, `.harness/Auth.json` were handed over; a secret that is no text passed the guard as
  well and went into the blobs. Now a path's parts are strict (no empty part, no `.`, no
  slash at the end), and the refusal is by what the file is: its device and number, held
  against those of the files the node keeps from this session, the ones a harness writes
  itself (`forget`) included.
- **S3A-F2, fixed.** A refused request's body was waited for without limit, and the server
  took any number of connections. Now the body is taken only when it names a length within
  64 KiB, for 200 ms at most, and the server holds 64 connections at once: one more waits to
  be accepted. The refusal that the taking was added for still arrives (its test passes).
- **S3A-F3, already closed by b1364ca**, which is stricter than the review's condition: an
  Antigravity body starts tainted whatever its entry lists. The review confirmed the route
  that rule is for: Safari and Firefox reach a loopback port from a public page directly,
  and Chrome does when the body answers its preflight, which a body that listens can.
- **S3A-F4, the small part.** A person's mention is now asked of the index by its tag, and
  everything since an agent's last wake is read only for an agent that subscribed. No test
  writes the 100,000 events past which a wake was missed.
- **The deny list of `ekip up`, in either case.** Each letter of a private name matches both
  of its forms, and `seal::private` compares in lower case. On this machine's file system
  the sandbox already took no notice of case: with the change switched off the test still
  passes. It is there for a volume that keeps case, where `.ENV` is another file than
  `.env`; none was at hand to try.

Switched off in turn, the four parts of the two security fixes each made a test fail.

### Known issues

- S3A-F5: `ekip-bridge` does not refuse a line break or a space in the host or path of its
  address, and resolves any name that answers with a loopback address. The address comes
  from the node, through the harness.
- S3A-F6: a person's mention during a session is a steer and then always one more wake,
  with no rest (choice 102, as built).
- S3A-F7: `inside::read` compares a file's time of last change and not its time of last
  status change; `fetch` into a file holds the whole item in memory on the node's thread.
- A wake past 100,000 unread events is no longer missed for a mention; an agent with a
  subscription still reads at most that many.

## Step 3a: the outside review of the second part

The review read c4f1f3b: two major findings, both of security, and a change to the deny
list. **Both held, and the first was wider than reported.** 280 tests; the four new ones
failed first (commit 69620b4), and the four parts of the two
fixes each fail a test when switched off.

- **S3A2-F1, fixed. An undo could lock a person out for good**, and an agent too. An agent
  record is only a proposal, and anyone with a spawn grant can write one that names a key
  they do not hold. Undoing such a record stopped every grant of the key it named: the
  founder's root included, with no way back; and, which the review did not list, the same
  for another agent's key. Now an undo takes grants from a key only when the record it names
  is that key's own agent (the first agent record the key answered) and the key is no
  person's. This is asked of the index as it stands, so it holds whichever record's clock
  came first: tested with the person named before the record and its undo, after them, and
  with a real agent undone and then named a person. Nothing about what is valid changed.
  An agent record that made no agent is refused by `ekip undo` ("there is nothing to
  undo"); an undo of one written around the kernel is a valid record that changes nothing,
  and `status` lists it as `undone nothing`.
- **S3A2-F2, fixed. One body could hold the server's 64 places.** Now every answer ends
  its connection, a refusal and a result alike; a connection that has sent nothing after 4
  seconds is dropped; and none lives longer than 20. Tested with a session's call made
  while 64 refused connections are held open (served at once) and while 64 silent ones are
  (served within the 4 seconds). No share of the places by token: with every connection
  ended after its answer, a valid token holds a place no longer than an invalid one. What
  is left: a body that keeps opening connections makes others wait up to those 4 seconds a
  call.
- **The deny list** keeps `.git` whole, a folder named `.env`, `.envrc`, and `*.p8`.

## Step 3b: the pulse, the map, the trace, and a first surface

Until this step the only views of a swarm were command-line listings. This part builds three
views over the log, each a function that gives JSON and a command that prints it, and one
local page that shows them: zooms 0, 1 and 4 of the blueprint's "One surface, five zooms".
Lineage and mind are not built.

### Try it

```bash
ekip surface                       # prints http://127.0.0.1:<port>/ ; open it. Until interrupted
ekip surface --port 8791 --dir <a folder that holds .ekip>
ekip pulse                         # the same as the page's first zoom, as JSON
ekip map
ekip trace <start of a wake id> --whole
```

A saved run is opened as it is: copy its `log/`, `blobs/` and `root` into `<folder>/.ekip/`
and point `--dir` at the folder. None of these commands reads the state folder, so they work
with no key of the swarm on this machine, on a swarm whose node runs and on one whose node
does not. The page asks again every two seconds; a finished session's trace is not asked again.

### What each view holds

| View | Command | Holds |
| --- | --- | --- |
| Pulse | `ekip pulse` | how many sessions, agents and events; each session, newest first: its agent, how it ended (`ended`, `failed`, `capped`, `lost`, or still open), how long, what it used, what it left (`Sat::says`); each agent and what it waits for (`Kernel::waits_for`), with a timer when one runs; whether nothing can happen until a person writes (`Kernel::stalled_among`, the logic of the line in `ekip status`); what needs a person's eye: sessions that failed, were capped or lost, sessions that ended well and left nothing, writers with tainted or outside events, what was undone and by whom, lines that are not valid events, files that went backwards; the last events, newest first; and every event written where others read, for the line of time |
| Map | `ekip map` | the people; the spaces, with their rule, how many events, who may read, who may write, who wrote and how much; the agents, with their body, their seed, who spawned them, their grants and where they last wrote; who spawned whom |
| Trace | `ekip trace <wake> --whole` | one session from its wake to its close: why it woke (the subscriptions and events its wake names), the digest it was handed as the harness read it (`Digest::render`) with its counts, what its key wrote between the wake and the close, the close and its usage, and the stored trace in its two parts: `observed` (hosts asked for, permissions asked and answered, the body, how and how long) and `reported` (model, stop, and the harness's updates folded into steps: tool calls with their later updates joined, messages, thoughts) |

`ekip trace <wake>` without `--whole` prints the stored trace as before.

The page puts the three on one screen each. The pulse adds a line of time: one lane per
agent, a bar per session (click it for its trace), a tick for each event written where
others read. The map draws people, agents and shared spaces in three columns, with spawn,
write and read as lines; journals are counted, not drawn. The trace puts the log (what the
kernel holds and saw) and the harness (its own account, unchecked) side by side, never mixed.

### How a view reads a swarm

`views::View::open` opens the folder with `Kernel::view`: the index is built in memory, so
the swarm's own `index.sqlite` is not touched and a running node is not made to rebuild; what
a kernel remembers of each writer goes to an empty temporary folder that is removed after;
the kernel's key is made for the view and never kept or used to sign. Nothing writes to the
log. Its tests check that the swarm's folder is byte for byte the same after a view.

**Whose stamps count.** A node believes only its own stamps, and a view has no node key. So
it believes the stamps of one node (`views::choose`), chosen from the lines of the files that
verify by the checks a rebuild makes (`index::kept_lines`: the writer is the file's, the
event's signature and the stamp's signature over that event hold, the chain holds). A line
that does not verify counts for nothing.

1. The node given with `--node`.
2. Else the founder: the node whose verified stamp is on the swarm's root event. `Kernel::init`
   makes the root and stamps it before anything else exists; an agent never writes a stamp of
   its choosing, and a key that writes a file of its own cannot put a stamp on the root, which
   is the person's line.
3. Else, with no verified founder, the node with the most verified wake records stamped by
   itself. That is a guess, since a wake record needs no grant.

The choice is carried beside every view (`node`: `id`, `how`, `in_doubt`, `others`). It is in
doubt when it was not given and either is a guess or another node also wrote verified wake
records stamped by itself: a second node of the swarm, or a key that wrote them, which needs
no grant. The page then says so in one line, with `ekip surface --node <id>` to settle it. On a
guess, origins are said as not known: never "known" on a guess. When no event carries a stamp
of the node believed (a log carried in with no stamps, or `--node` naming a node that stamped
nothing), origins are also not known: no taint, no tainted writers. A view never calls a
person's own events outside for want of a node. Every other node's stamp counts as outside.

### What changed in earlier code

Small, and only so that a look needs no key:

- `Kernel` has a field `own`, the node whose stamps and wakes count. It is the node's own
  identity everywhere except in a view. The eight places that compared with `self.node.id()`
  compare with it.
- `Kernel::view`, beside `open`.
- `Session::query` is `Kernel::query_as` with the session's taint on top, so a query can be
  asked for an identity. `Kernel::news` and `Kernel::triggers_of` take an identity;
  `triggers` stays, and calls it.
- `Kernel::stalled` is `stalled_among` over the agents whose keys this node holds; a view
  passes every agent. Its words for what an agent waits for are `Kernel::waits_for`.

### Security

- **Text only.** Everything the page shows comes from the JSON views and goes in as text: every
  element is made by one function that sets `textContent` and a fixed list of attributes, and
  refuses any other. No string from the log becomes HTML, a link, a style or a script. The
  only `href`s are the page's own icons and zooms. A wake id read from the address is used only
  when it is hex.
- **Outside and tainted content is marked** where it is shown: a body from outside or
  written by a tainted session has a dashed violet frame and a line that says so; a seed from
  outside, the same; the pulse lists tainted writers.
- **Read-only.** Only `GET` and `HEAD` are answered; anything else gets 405. No endpoint
  writes, undoes, wakes or steers. Where an action exists, the page shows the command to copy
  (`ekip wake`, `ekip verify`).
- **Loopback, its own host, its own origin.** It listens on 127.0.0.1. A request whose `Host`
  is not `127.0.0.1:<port>` or `localhost:<port>` is refused (a page that rebinds its own
  name to this address), as is one with any other `Origin`, or that a browser marks as made
  by another site (`Sec-Fetch-Site`). Every answer carries a content security policy that
  runs only the page's own script and style and loads nothing from elsewhere, and forbids
  framing.
- **A client cannot hold it.** It takes connections through the kernel's server's own
  listener (`serve::Capped`): at most 64 at once, 4 seconds to send a first byte, 20 to live,
  and every answer ends its connection.
- **No path from a request.** The page, its script, its style and its icons are compiled into
  the binary (`include_str!`) and served by fixed routes; everything else is 404.
- **No key, no secret.** The views read the swarm's folder only.

The icons are lucide's (lucide-static 0.460.0, ISC), copied unchanged into one sprite,
`src/surface/icons.svg`.

### The tests

`tests/views.rs`, 15 tests. On a log built in the test (a person, two agents, a handover,
a session that left nothing, one that failed, a tainted writer, an undo): the pulse, the
stalled case against `ekip status`'s own answer, the map, the trace from wake to close with
its two parts and its steps, a trace from before the split, a view told another node, and
that a view leaves the swarm's folder unchanged; a fresh swarm before its first wake (the owner is a person, never tainted); a swarm whose lines carry no stamp (not known, never tainted); and a swarm whose every agent-chosen string is markup or a long unbroken run, carried as written (`EKIP_HOSTILE_OUT=<folder>` leaves a copy to look at); and the outside review's S3B-F1, written first and failing: unsigned lines claiming to be wakes choose nothing, a key with no grant and more valid wakes than the node does not take the founder's place (the owner's words stay the owner's, the sessions stay, the page is told of a second node; `EKIP_TWO_NODES_OUT` leaves a copy), and with no verified founder the count is said to be a guess. On the saved rerun of step 2b, when it is
on this machine (else skipped; `EKIP_SAVED_RUN` names another copy): 40 events, two agents
taking six turns, all ended, nothing left to happen, one board, every trace opens and holds
what the pulse says its session left. The server: the page and its policy, the three views,
and its refusals: a foreign `Host`, none, another port, a foreign or `null` `Origin`,
`Sec-Fetch-Site: cross-site`, `POST`/`PUT`/`DELETE`/`PATCH` (even from its own origin), and
paths that try to leave its routes.

### Known gaps

- Agents are named by their body and the start of their key (`claude 8f172e09`). The names
  a person gave with `--name` are in the state folder, which a view does not read.
- Lineage (zoom 2) and mind (zoom 3) are not built, and neither is anything a person could do
  from the page.
- The page asks again by polling every two seconds and rebuilds what it shows each time. A
  swarm of many thousands of events would want paging and a cursor; the views read whole tables.
- With no verified stamp on the root, the node is a guess from wake records, and the page says
  so. Someone who can rewrite the person's own line of the root could change the founder; they
  could change anything a view shows. It changes what the page shows, never what a node does.
- Text an agent chose wraps anywhere it would overflow, and a body's name in an agent's short
  name is cut at 16 characters (the whole name is in the map's data).
- Whether the node is running is not known to a view (the lock is in the state folder): the
  page says what the log says, sessions open included.
- The steps of a trace are what the harness reported, in its order, with no time: they are
  not placed on the log's clock.
- Seen in Safari and Chrome engines only through the app's browser pane.

## Step 4: scheduling and ceilings

Schedules that repeat, a folder watched from outside the log, priority when slots are short,
and a model proxy that holds the credential, counts every call and keeps the day under a
ceiling a person sets. No model was run and no credential was used: the proxy was tested
against a stand-in provider with a made-up credential. 349 tests, clippy clean. Twelve
guarded parts (the stand-in check, the reservation, the dropped credential headers, the sealed
port, two bounds on requests, the ceiling's hold on new sessions and on unmetered bodies, and
the watcher's three skips and its refusal) were switched off one at a time, and each made a
test fail.

### What the format gained

The envelope is as it was, byte for byte; the golden tests pass unchanged. The number is
still 2, as decided for now. `SCHEMA` is 8.

| Body | Valid when | Effect |
| --- | --- | --- |
| `subscribe` with `"repeat": true` | as before, and it carries no `cursor`; `false` is not a value | no wake spends it. Its filter matches from each wake; its timer fires that long after the last wake that named it, with the floor under it |
| `{"op":"unsubscribe","of":S}` | `S` is a subscription named in `refs`, and the writer wrote it (no `via`), or is a person who holds root (`via` the person record, a root grant in `refs`, as for an undo) | `S` wakes nobody again |
| `{"op":"ceiling","per_day":D,"day_starts":M,"reserve":R}` | a person who holds root; `D` at most 2^53 − 1, `R` at most `D`, `M` under 1440 | the latest in the merged order is the ceiling: `D` millionths of a dollar a day at list price, the day starting `M` minutes after midnight UTC |
| `{"op":"adapter","key":K}` | a person who holds root; `K` is an identity | what `K` writes is stamped `outside` on this node |
| `close` with `metered` | as `usage`: at most 32 names, whole numbers | what the model proxy counted, apart from what the body said. `cost` is what the day counts |

Views a surface can call: `Kernel::schedules(floor)`, `Kernel::ceiling()`, `Kernel::day(now)`
(the ceiling, when the day started, what was spent). The pulse carries `schedules` and `day`,
and names adapters as their own kind of writer; the page shows them in a panel, "The day":
what was spent against the ceiling with the reserve marked, and the schedules that run. An
adapter's events read as from outside, and it is not listed as a tainted writer. "Who waits for
what" says "waits for its schedule" or "waits for its timer" where it said "armed nothing".

### Try it

```sh
ekip subscribe --as scout --timer 3600000 --repeat     # every hour, until stopped
ekip subscribe --as scout --stop <id>
ekip schedules
ekip ceiling 40/day --reserve 2 --day-starts 06:00 --as $USER
ekip ceiling                                            # the day so far
ekip body claude --harness claude --metered             # the proxy holds the secret `claude`
ekip watch ~/notes --in main --as $USER                 # each change is an outside event in main
ekip serve --person-slots 1
```

An agent schedules itself with `subscribe {"timer": ..., "repeat": true}` and stops it with
`subscribe {"stop": id}`: the seven calls are unchanged.

### The model proxy (`model.rs`, `meter.rs`)

An entry with `metered` (a provider, its `https://` address, the secret, the header) gets a
listener of its own for each session, on loopback, in plain HTTP. In the entry's `env`,
`{model_proxy}` becomes the listener's address and `{stand_in}` a random word for that
session. The proxy takes a call only with that word in the named header, reserves the most it
can cost by nothing the body could understate (each byte of the request a token at the dearer
input price, or a whole context of 1,000,000 when the request refers to what the provider
holds: a thread, a previous response, a file, a page, a cache; and 128,000 tokens of output
whatever limit the body names, since the provider is not held to it here; the long tier when
it could reach it), refuses it if that would pass the ceiling, puts the credential in, sends it over TLS, passes the answer back and
reads its usage on the way. Then the reservation goes and the cost is spent, at the dearer of
the model the request named and the model the answer says answered. An answer that
says nothing of its usage is charged its reservation; an error answer nothing; a model with no
price the most a listed model costs. What a body sends is bounded before it is read: a head of
64 KiB, a body of 32 MiB with a length named, no chunked body, no upgrade, eight calls at once,
15 seconds between reads. Each session has its own listener, so one body cannot hold another's.

Prices: Anthropic's list prices of November 2026 are built in; others go in `prices.json` in
the node's state folder, a model's name or its start to `{input, output, cache_read,
cache_write}` in millionths of a dollar per million tokens.

**Whether each harness can be pointed at it** was checked with the real binaries, a recorder on
loopback, a dummy token and the network denied, no model:

| Harness | Pointed by | Seen |
| --- | --- | --- |
| Claude Code 2.1.336 | `ANTHROPIC_BASE_URL`, token in `CLAUDE_CODE_OAUTH_TOKEN` | `POST /v1/messages`, `Authorization: Bearer` |
| Codex 0.173.0, API key | `openai_base_url` in its configuration (`OPENAI_BASE_URL` is ignored) | a WebSocket upgrade first, then `POST /v1/responses` once it is refused |
| Antigravity 1.5.23, API key | `GOOGLE_GEMINI_BASE_URL` | `POST /v1beta/models/<m>:streamGenerateContent`, `X-Goog-Api-Key` |

`body --harness X --metered` writes such an entry for each. **Not routed**: Codex on the owner's
own sign-in (kept on its tunnel, as decided), and Antigravity on a Google sign-in (not tried).
Nothing is metered unless an entry says so.

**With a ceiling**, a body that reaches a model any other way does not run (the node says why),
and no new session opens once what is left, counting what calls in flight hold, is under the
reserve. Inside the reserve every open session is warned once and may write only its journal,
and may not spawn. The proxy writes what it counted after each call to `metered/<wake>` in
the node's state folder, and a node that starts again closes a lost session with it.

**After the outside review of step 4.** S4-F1: the ledger reads, checks and holds under one
lock (sixteen threads on a ceiling with room for one had let three through). S4-F2: only the
model's own calls go to the provider, before the credential goes on: `POST /v1/messages` and
`/v1/messages/count_tokens` (query `beta=true` or none) for Anthropic, `POST /v1/responses` and
`/v1/chat/completions` for OpenAI, `POST /v1beta/models/<plain name>:generateContent`,
`:streamGenerateContent` or `:countTokens` (query `alt=sse` or none) for Gemini; no encoding,
dot segment, control character or double slash. Of what the harnesses were seen to send, only
Codex's WebSocket `GET /v1/responses` is now refused (by method as well as for its upgrade), and
it falls back to `POST`. Inside those calls, what makes the provider work uncounted is refused:
tools that run at the provider, `mcp_servers`, `container`, fast mode, background runs, stored
prompts, priority tiers. S4-F3: a session's end waits up to two seconds for its calls in flight
and charges what is still held for the rest; an answer counts as read only when its last event
arrived and its stream ended cleanly. Open sessions now wrap up on what is spent alone; new
sessions and calls still count what is held.

### Priority (`wake::rank`)

When more wakes are due than slots are free: a person's first, then the one due longest, then
the one with more triggers waiting. An agent's own wakes never take the last `person_slots`
slots (one by default, never all of them). A pure function over a typed `Due`.

### The watched folder (`watch.rs`)

`ekip watch` names an adapter (a key on this node, a record, a write grant on the space) and
writes the folder to `watches.json` in the node's state folder: a path means nothing on another
machine. Every two seconds the node looks: names, sizes and times, the bytes of a file only to
hash it (through `inside.rs`, no link followed, at most 4 MiB). A link is no file. At most
10,000 files, 8 folders deep, 64 events a look and one more that says how many. The swarm's
folder, the node's state, habitats and `.git` are passed over; a folder inside the first two is
refused. The last look of each folder and space is kept in `watched.json` in the state folder
(written whole, through a temporary file, when it changes; a watch taken out of `watches.json`
drops its look). The first look after a start compares to it, and its events carry the tag
`offline`: only the sum of what changed in between is known. An unreadable root preserves the last look. An unreadable child preserves its
known paths while readable siblings keep reporting. A new watch exceeding the file limit is
refused before registration. If an existing watch grows past the limit, the node checks only
known paths until it can list the folder within the limit again. A watch with no saved
list, including an upgrade from v0.1.0, starts with the first 10,000 files it finds. The
local checkpoint marks this initial list as truncated even across restarts. On the first
scan within the limit, unseen paths join that list silently. This can miss genuine creations
during the gap but avoids reporting old files as new. Subsequent additions report normally. One `file`, `gap` event marks each stretch of incomplete coverage.
A `watched.json` that cannot be read is renamed `watched.json.bad`, each watch writes
`{"gap":"baseline unreadable"}` and looks afresh. Only such a look, and a new watch's first,
only remember.

Scheduled command watches (`ekip watch --in <space> [--every <ms>] [--cwd <dir>] [--timeout <ms>] -- <program> [args...]`) keep their definitions in `cmd_watches.json` and their last `(exit_code, blake3, last_run_ms)` baselines in `cmd_watched.json` in the node's state folder, leaving `watches.json` and `watched.json` untouched. Only a person with root adds or stops a watch (`ekip watch --stop <id-or-folder>`). Programs must be named by full path and run unsealed with this node's environment inside a detached session and process group (`body::detached`), polled non-blockingly on node ticks so neither agent tool calls nor ticks wait on slow commands. A timeout sends `SIGKILL` to the whole process group and emits one `cmd`, `gap` event; an event write failure backs off for `every_ms` without discarding the pending diff. The first successful run writes one `outside` event tagged `cmd`, `initial` so an already-failing check surfaces immediately; thereafter only a change in `(exit_code, blake3)` emits an `outside` event tagged `cmd` (and `offline` on the first look after restart).

### For the owner

1. **The subscription token through the proxy** is still yours to decide. Built and tested with
   a dummy only; nothing of yours went through it.
2. **The reservation is the worst case.** A request of 200 KB on Opus 5.5 holds $1.00 of
   input and $2.56 of output, about $3.56 while it runs; one that refers to a thread or a file
   at the provider holds $5.00 of input instead. What is held keeps new sessions from opening,
   and no longer stops open ones from writing.
5. **Refused inside a model call**: provider-side tools and modes, listed above. A harness that
   needs one (Claude Code's own web search, if its tools were widened) gets a 403 for that call. On a small ceiling, calls in flight can keep new sessions
   from opening until they settle.
3. **A ceiling stops harness bodies that are not metered**, which is all of them until
   `--metered` is written.
4. **`person_slots` defaults to one**: with eight sessions, an agent's own wakes use seven.

### Known issues

- A session that runs past midnight counts on the day it closes.
- `prices.json` that cannot be read or parsed (or is too large) is reported once on stderr per path, and the listed prices hold. A missing file is silent.
- A provider's answer is passed back whole; one that echoed the credential would reach the
  body. None of the three does.
- The watcher's first look after a start compares to the kept look, but a file changed and
  changed back in between, to the same size and time, is not seen.
- Antigravity through the proxy was seen in `-p` mode, not through `agy acp`.
- A kill of the node between a call's settling and its journal write loses that one call.
- Caps on agent count and spawn depth are still options of the node; the webhook waits.

## Step 5, part 1: taint per event and per session

The owner's decision of 4 December 2026 (`review/OWNER-DECISIONS.md`). Taint was a mark on
a session that read outside content, and on its agent's folder, for good. It is now a mark
on a session and on what that session writes, and nothing else. The format did not change:
no record, no stamp, no table. 355 tests, clippy clean.

**What starts a session tainted.** Its body, and only its body. A sealed session starts
tainted when its entry has `other_hosts`: it can read what nobody stamped, and every session
of it does. A body that listens (`listen`) and an Antigravity body start clean.
`Spec::starts_tainted` says which and why; `Spec::unseen_reading` is what `ekip body` prints
about a body that starts clean but could read unseen.

**Strict taint**, opt-in: `strict_taint` on a body's entry (`ekip body ... --strict-taint`)
brings back step 3a's rule for that body: if it listens, or its harness is Antigravity, every
session of it starts tainted. On a body that does neither it changes nothing. It is a member
of the entry because the entry is where `listen` and `harness` are said, and it is in
`bodies.json` in the state folder, which a person writes and no agent can. A setting for the
whole node would have needed a file of its own, and would have marked bodies the person did
not think about.

**What a session becomes.** As before: once `query` or `fetch` hands it an outside or a
tainted event, everything it writes for the rest of that session is stamped tainted. The next
session of the same agent starts as its body does.

**Nothing is kept about a folder.** The file `tainted` in the state folder is gone, and with
it `taint_habitat`, `tainted_habitats`, and the digest's `habitat_tainted`. A state folder
that still has the file starts as any other: nothing reads it. A digest stored before this
part has the member and is read all the same (the surface's saved runs).

**The agent's own seed and journal are not a way back.** They were shown whole, and a
tainted one started the session tainted. A journal entry written by a tainted session is
tainted, so an agent that journals would have been tainted in every later session.

- *A tainted journal entry* is a handle, like any other tainted event, at the end of the
  digest's `data`. The session becomes tainted if it fetches it.
- *A tainted seed* (superseded by S5P1-F2, below: such an agent now starts tainted) is shown with
  its words left out (`seed.body` absent, `seed.tainted` true), and its handle, the agent's
  own record, is in `data`. An agent may fetch its own record, and no other agent's: that is
  one widening of `fetch`, in `Kernel::fetchable`. Reading it taints the session. So a child
  of a tainted session starts clean, and is tainted from the moment it reads what it was
  asked to do. The key record and the grants on its journal are still stamped tainted, as
  the parent wrote them: nothing reads those for content.
- `Digest::carries_taint` stays as a check: a digest that showed tainted words would start
  its session tainted. The kernel no longer builds one.

**The library's habitat is sealed by default.** `node::Options::default()` has
`Profile::Sealed`; a caller that wants a plain folder says so. The command line already
defaulted to sealed. The tests that ran stand-in bodies in plain folders now say `Plain`.

**Tests.** `tests/taint.rs` (5) and `tests/taint_sealed.rs` (2), written before the code and
seen failing: a session that read outside writes tainted and the next starts clean; a
tainted journal entry is a handle and fetching it taints; a tainted seed is a handle, the
child starts clean, reading its own record taints; an agent reads its own record and no
other; an old `tainted` file is ignored; a listening and an Antigravity body start clean and,
with strict taint, tainted; a body with `other_hosts` starts tainted in two sessions running.
The tests of steps 2a to 3a that asserted the old rule assert the new one; step 3a's test of
the listening and searching bodies is replaced by `taint_sealed.rs`. Six parts were then
switched off in the source, one at a time (the strict check, the `other_hosts` rule, the
journal handle, the hidden seed, the own-record fetch, a session staying tainted after a
read): each made a test fail.

### Known limits, accepted by the owner

- **A tainted session can leave files in its folder, and the agent's next session starts
  clean and can read them.** The kernel does not see this. A file fetched from a tainted
  event into the folder (`fetch` with `file`), or anything the session wrote there after
  reading outside content, is read by a clean session. What it costs, from step 5's holds
  on, is one tier on one path: the kind of action still sets the base hold.
- **Antigravity has a web search that runs at its model's host**, which neither the sandbox
  nor the proxy sees. Its sessions start clean by default, so what it read that way is not
  marked. Strict taint marks it.
- The same holds for a body that listens: what a program outside the sandbox wrote to it is
  not marked unless strict taint is on.

### Weak points not tried

- Two nodes: a seed handle names a record in the kernel's space, and on a node that did not
  stamp it the record counts as outside. One node here.
- An agent naming its own record in `refs` of an event in a space others read: `fetchable`
  follows a `refs` entry in a stamped event, so readers of that space can then fetch the
  record, its seed included. The agent could copy its seed there anyway.
- A child whose parent spawned it with a lens: the lens record is written by the child's key
  in the tainted parent call, and is stamped tainted. Nothing reads a lens for content.

## Step 5, part 2: holds, a stand-in adapter, cards, gates, format 3

An action that reaches outside runs now, after a window, or when a person says so, decided
for each action from records in the log. Claims in a gated space are admitted by a command a
person declared, run sealed, and an admitted claim is clean. 368 tests, clippy clean. No model
was run and no credential asked for.

### Try it

```sh
ekip outbox out --kind note=free --kind post=delay --kind close=approval,final --as ada
ekip grant write --to scout --in out --as ada
ekip emit --in out --body "Post: the parser drops the last line" --tag do:post --as scout
ekip serve                         # the node holds it, and releases it ten minutes later
ekip adapter out                   # the stand-in: each released action becomes a file
ekip holds                         # every action, its hold, where it stands
ekip answer <hold> yes --as ada    # or no
ekip undo <action> --as ada        # before it left: cancelled. After: taken back
ekip surface --as ada              # the page, and an address to open once to answer from it
ekip check has-pass -- /usr/bin/grep -q PASS claim   # a check: run sealed on each claim
ekip gate results --check has-pass --as ada
```

### The records of format 3

The envelope, the canonical form, the tags and the stamp are as they were, byte for byte.

| Body | Written by | Valid when | Effect |
| --- | --- | --- | --- |
| `{"op":"outbox","key":K,"space":S,"kinds":[{"name":N,"tier":T,"inverse":B}]}` | a person who holds root | `refs` name `S`, an open space, and a root grant; 1 to 64 kinds, each name a label once; `T` is `free`, `delay` or `approval` | an event in `S` with exactly one `do:` tag, `do:N` of a declared kind, is an action of kind `N`, carried by the adapter whose key is `K`. `emit` refuses any other `do:` tags there; an event that carries them anyway is no action (S5P2-F1). The first outbox of a space counts |
| `{"op":"hold","act":X,"outbox":O,"kind":N,"tier":T,"until":MS}` | the node | no `via`; `refs` name `X`, an event in `O`'s space, and `O` | counts only on the node that wrote it, like a wake: `X`'s hold, and when it leaves on its own (delay) or expires (approval) |
| `{"op":"answer","hold":H,"say":"yes"\|"no","shown":D}` | a person who holds root | `refs` name `H` and a root grant; `D` a hash | the first answer to `H` counts. `D` is the hash of the action's body as shown: the call refuses any other |
| `{"op":"go","act":X,"hold":H,"kind":N,"inverse":B}` | the node | no `via`; `refs` name `X` and its hold `H` (and the outbox); `N` is the kind `H` held `X` as | counts only on the node that wrote it: the adapter may do `X` as kind `N`, never by the event's tags, or with `inverse` take it back, given the outside id its `done` recorded (S5P2-F1) |
| `{"op":"done","go":G,"ok":B,"outside":I,"error":E}` | the outbox's adapter | `via` is the outbox whose key wrote it; `refs` name `G`, a go of that outbox | what the adapter did. `I` a label of at most 256 bytes, `E` at most 1024 bytes |
| `{"op":"gate","space":S,"check":C}` | a person who holds root | `refs` name `S`, an open space, and a root grant; `C` a usable name | every event in `S` is a claim, checked by the check `C` declared on the node. The first gate of a space counts |
| `{"op":"admit","claim":X,"gate":G}` | the node | no `via`; `refs` name `X`, an event in `G`'s space, and `G` | on the node that wrote it, its first judgement of `X`: `X` reads as `admitted` and untainted. The node writes it only for a claim with no tag besides mentions (S5P2-F3) |
| `{"op":"admit","claim":X}` | a person who holds root | `via` the person record; `refs` name `X`, an event in a space or an agent's record, and a root grant | the same, on every node. The call refuses an event with tags besides mentions unless the person says they read them (`--with-tags`) |
| `{"op":"refuse","claim":X,"gate":G,"why":W}` | the node | as `admit`; `W` at most 1024 bytes | `X` was not admitted, and why. It keeps its stamp |

**The format's number is 3.** A new swarm is written in format 3. This build opens swarms of
format 2 and 3. In a swarm of format 2 the records above are not valid ("a record of format 3,
in a swarm of format 2"), so it runs as before, with no holds and no gates: the saved runs of
step 2b open and show. Nothing moves a swarm from 2 to 3: that needs a record of its own, and
is the owner's to decide. The pulse says the swarm's own format. `SCHEMA` is 10.

### The decision (`holds.rs`)

`decide` is a pure function, and the table it reads is the outbox record's data: nothing in it
knows a kind by name. The base is the kind's tier, or approval when the adapter declared no
inverse: a write that cannot be taken back is never free or delayed, whatever it declares.
Then one step stricter (free to delay, delay to approval) when the action is tainted.

**The taint it reads is the node's.** It is the index's `origin` and `tainted` for the
action's event, which count an event as outside and tainted unless this node stamped it
clean (step 1's rule). A writer can put nothing in its line that changes it.

**Clearing is per artifact.** A tainted action is cleared by a person's yes on its card, or any artifact by a person's `ekip admit` (below),
which is a sign-off on that one action. A claim is cleared by a mechanical gate, and an action
written by a clean session that built on an admitted claim is clean to begin with. Nothing
clears a session or an agent. `Facts::cleared` is kept in the function for the table's sake;
the node passes `false`, since an admitted action already reads as untainted.

*Changed on 8 December 2026 (after 0.1.0-rc.1):* the node now reads `cleared` from what an
action sends. An action that refers to at least one item, every one of them admitted or a
person's and standing, is not raised for its writer's taint. The owner asked for it: a swarm
that fixes its own pull requests writes every fix after reading a failed check. The rule
that an item too long for a card forces an approval (R2) was dropped the same day; a yes on
such a card is still refused until it was read whole.

**Timing.** Ten minutes of delay (`DELAY_MS`), 48 hours to expiry (`EXPIRY_MS`), both
constants for now. At each look (`Node::tick`, `Kernel::step_holds`) the node:

- holds every new action in an outbox's space, with its tier and its deadline. An event with
  no `do:` tag of a declared kind is no action;
- releases (`go`) what may go: a free one at once; a delayed one at its deadline; any one a
  person answered yes; a person's own action at once, since a person's action is its own
  answer. Not one a person answered no, undid before it left, or that expired;
- when a person undoes an action that was done and its kind has an inverse, asks the adapter
  to take it back, once.

Where an action stands is a fold over these records (`Kernel::cards`): waiting, going, done,
failed, cancelled, expired, being taken back, taken back.

### The adapter's protocol (`adapter.rs`)

An adapter is a key and a process, not part of the kernel. It speaks only the ordinary calls:

- `query` with `{"in":["kernel"],"refs":<its outbox>}`. The kernel lets an outbox's key read
  the records of its space that name its outbox (holds, gos, its own dones) and nothing else
  there. Any other caller is refused that query as before.
- `fetch` of each action it was released, through a read grant on the outbox's space.
- one record, `done`, with its key, the outbox as `via`.

It acts only on `go` records signed by the node it trusts. A `go` written around the kernel by
another key is a valid event, and no adapter acts on it. The action's event id is the
idempotence key outside: the stand-in names each file by it, so a retry after a crash between
doing and `done` writes the same file again.

**The stand-in** (`Files`, `ekip adapter <name>`) writes each released action's body into a
file named by the action's id, in `<state>/outbox/<name>`: the node's state folder, which no
habitat can name, through `inside.rs` (no link followed, mode 700, files 600). Taking it back
removes the file. No credential. `ekip outbox` makes the space, the adapter's key (kept as
`adapter-<name>` with the node's keys), the outbox record and the read grant.

### Cards on the surface, and its first write path

`ekip surface` is as it was: read-only, reading no key. `ekip surface --as <person>` adds a
write path, guarded so:

- At launch a token is made, kept in the process's memory and nowhere else, and printed once
  as `/enter/<token>`. Opened once, it is spent, and the browser gets a second secret as a
  cookie, `HttpOnly`, `SameSite=Strict`, `Path=/`. The address left in a browser's history
  opens nothing.
- A write is a `POST` to `/api/answer` or `/api/undo`, with that cookie, an `Origin` that is
  exactly the server's, and a JSON body. Every other `POST`, a missing or foreign origin, a
  form's content type, another cookie: refused before the body is read. Started without
  `--as`, every `POST` is refused, and `/enter/` does not exist.
- An answer names the hold and the hash of what the page showed; the kernel refuses it if that
  is not what the action asks for. An undo from the page names only an action an outbox
  carried: no other event, no spawn.
- The writes run on a thread of their own that opens the swarm with its keys. The views'
  thread still reads no key.

`GET /api/cards` shows every action and whether this browser may answer. Card states are `waiting`, `going`, `done`, `failed`, `cancelled`, `expired`, `reverting`, `reverted`, and `revert_failed` (when an inverse `done` records `ok: false`, preserving the forward `outside` id and the take-back `error`). The pulse has a
panel, "Held for you": kind, hold, state, taint, deadline, the body as text, and buttons only
for the browser that holds the cookie; the command otherwise. Seen in the browser pane, on a
swarm made from the command line: an answer from the page is in the log.

### Gates (`gate.rs`)

A person declares checks on the node (`checks.json` in its state folder, `ekip check`): a
program by its full path, its arguments, what else it may read, a time limit (default two
minutes). A person gates an open space with one. At each look the node starts the check for
claims it has not judged, at most two at a time, each in a fresh folder under the habitats,
sealed, with the claim's bytes as the file `claim`, no network and neither the swarm's nor
the state folder within reach, and its output dropped. A clean exit writes `admit`; anything
else, a signal or running out of time, `refuse` with why. A node that stops loses the checks
that were running, and starts them again.

On this node, an admitted claim reads as `admitted` and untainted, by the same rule as a
stamp: the index sets it when it applies this node's first judgement of the claim, and the
line on disk is unchanged. Reading it taints nobody. A refused claim keeps its stamp, and so
does a claim an `admit` from another key names.

Tested with controls: a check that reads a file it was let read passes, and `curl --version`
passes, so what stops a check that reads the swarm's root or fetches a page is the seal.

**Model verifiers are not built.** The `verdict` field is still refused everywhere. A gate
here is a machine's check, which is the only kind that clears taint by the owner's rule.

### Seams for extensions

What Ring 2 would plug in, and what it would supply. Nothing here is built for it.

| Hook | Where | An extension supplies |
| --- | --- | --- |
| check | `gate.rs`: a gate names a check; a check is an entry in `checks.json` | a program and what it may read. Its exit code is the verdict. Nothing is compiled in |
| react (outbound) | `adapter.rs`: `Outside`, `Follower` | a process with a key that reads its outbox's records with `query`, fetches what it was released, does it outside keyed by the action's id, and writes `done`. The stand-in and a real adapter speak the same protocol |
| the hold table | the `outbox` record's `kinds` | the kinds, their base tiers and inverses, as data. `decide` knows no kind by name |
| views | `views.rs`, `Kernel::cards` | a fold over the log. Cards are one |

Two things an extension would need that are not here: an adapter in another process reaches
the node through the library today, not over MCP (the read rule above is what an MCP tool for
it would check); and checks are declared on a node by a person, not by an agent.

### Not done in this part

- **Track record and promotion**: built in part 3, below.
- **Model verifiers** and the `verdict` field, as above.
- **Batches** of delayed actions: each leaves on its own deadline.
- **Kernel records a tainted session writes** (a subscription, a lens, a spawn) are obeyed as
  before. A grant counts for nothing since 0.2.3, until a person gives the same: "A grant from a tainted session" below.
- **The repository service** with a batched queue and path leases: it can wait. Merges are not
  an agent's action; when they are, they are an outbox kind held for a person.

### Weak points not tried

- **The node and the surface in two processes.** The surface's writes open the swarm with
  the node's keys, as the command line does; `step_holds` and `answer` are each one call, but
  two processes answering and releasing the same hold at once was not tried.
- **A long log.** `step_holds` folds every hold at every look, and `claims` reads every event
  of every gated space: fine at hundreds, not measured at tens of thousands.
- **An adapter that fails.** A failed `done` is final: the card says failed, and nothing
  retries. A crash between doing and `done` is retried on the next start, keyed by the
  action's id; that crash was reasoned about and not caused.
- **The launch token on a shared machine.** It is printed to the terminal of whoever started
  the surface; anything that reads that terminal, or the process's arguments and environment
  (it is in neither), can use it once. The cookie lives in one browser profile.
- **A check that writes outside its folder** through something the seal allows. Its folder is
  removed with `inside.rs`'s rules; what a check can reach is the seal's profile, tried for
  reading the swarm and for the network.
- **Answers across nodes.** A hold counts on the node that wrote it; a person answering on
  another node answers a hold that node does not have. One node here.

## Step 5: what the outside review of part 1 changed

Three major findings, each fixed with a test seen failing first, one commit each, on top of
part 2. And one smaller one.

**S5P1-F1, fixed: an adapter's event was stamped outside and not tainted, and a filter for
clean events let it through.** What a key a person named an adapter writes is now stamped
outside and tainted. A filter's `tainted: false` means clean (not tainted and not from
outside), `true` the others, in `query` and in a lens, so that a line a node of step 4
stamped outside and untainted reads right too. The tests' `outside()` helper now writes
through a named adapter: the forged, unstamped line it used was counted outside by another
rule, which is why the tests missed this. Holds already read `tainted || outside`.

**S5P1-F2, fixed: the exception that let an agent fetch its own record also let it name the
record in `refs`, so every reader of a shared space could fetch it.** The exception is gone,
and so is what needed it. Part 1's answer for a seed written by a tainted session (a handle
the agent fetches) is replaced:

- an agent whose record a tainted session wrote, and that no person admitted, starts every
  session tainted, and is shown its seed whole, as data. Its instructions are a tainted event
  and every session reads them: the per-event rule, applied as it is;
- no agent fetches anything in the kernel's space;
- the journal is as part 1 built it: a tainted entry is a handle;
- a child of a clean session is unchanged.

**A person clears one artifact.** `ekip admit <id> --as <person>` (`Session::admit`): a
person who holds root writes `admit` with no gate, naming an event in a space or an agent's
record. From then on it reads as admitted and untainted, on every node, as a person's word
counts: a tainted agent record so admitted lets its agent start clean. An admit by any other
key clears nothing. The record of format 3 gains this form: `{"op":"admit","claim":X}`, `via`
the person record, `refs` naming `X` and a root grant.

**S5P1-F3, fixed: a lens and a repeating subscription written by a tainted session shaped the
agent's later clean sessions.** In a session that started clean and has since read outside
content, `set_lens` and `subscribe` with `repeat` are refused, saying why and what to do
(`prompt::SHAPED`). A one-shot `subscribe` is allowed. A session that started tainted is not
refused: there is no clean session after it to protect. This is the orchestrating session's
reading of the owner's rule, in its own commit: the owner may accept the hole instead.

**S5P1-B1, fixed: a plain habitat ignored what a body's entry says of taint.** A body with an
entry that may reach other hosts, or with strict taint, starts tainted in a plain habitat
too; a stand-in body with no entry starts clean. **A plain habitat is no taint boundary at
all**: its body reaches whatever the account reaches, and nothing it reads is seen.

**Part 2's guards that had no test.** Eleven were switched off one at a time and no test
failed. `tests/forged5.rs` now catches ten: the index's checks on records of format 3 written
around the kernel by a key that may not write them (a forged yes would have released a held
action), the adapter's read rule being for the kernel's space alone, and an action or claim
undone before the node looked. Still caught by nothing, each a second wall behind another:
the shape check on an `admit` or `refuse` (only this node's own, or a person's, clear
anything); the call-side checks in `answer`, `done` and `gate` (the index refuses the same
record); the stand-in's refusal of a file name that is not an id (it is only ever given ids);
and the command line's refusal of an outbox name that starts with a dot.

Left for the backlog: a hold on grants and spawns written by a tainted session. (Grants: done
in 0.2.3, next section. Spawns are not held: the child starts tainted.)

### A grant from a tainted session (0.2.3)

A grant this node reads as tainted or outside, and that no person wrote, is a valid record that
**counts for nothing**. A person who wants it gives the same: their own grant is what counts. No
record is new and the format is as it was. `grant_waits` in `index.rs` decides it where the record
is placed, live and in a rebuild alike; the index keeps it in the column `waits`, and `HOLDS`
leaves such a grant out, as it leaves out the grants of an undone agent. So no call acts on one, a
line written around the kernel included, and what is a valid event is unchanged: an event already
written on such a grant stays.

- *Where a person sees it.* `ekip holds`, Pulse and the page list it with the `ekip grant` command
  that gives exactly the same (`WaitingGrant::command`), and the cockpit says so once. The session
  that wrote it is told the same. It is listed until a person has given the same terms or its
  receiver is undone. Whoever may give that grant may run it: there is no other approval.
- *Two terms the command cannot say*, so none is shown, and words say what to do instead
  (`WaitingGrant::how`). A spawn grant that allows no body: with no `--body` a grant allows every
  one. A spawn or root grant from a sealed agent, which makes only sealed agents: a person's is not
  so limited. For a receiver that is itself recorded sealed the command is exact, and shown.
- *Two that count.* A grant an agent gives itself (its journal, a space it made): without it a
  tainted session could not use the space it makes, nor its child keep a journal. And the grants a
  tainted session hands a child as it spawns it, without which it could not delegate at all: the
  child starts every session tainted, so what it passes on to others waits in turn. Once a person
  admits the child's record it starts clean and keeps those grants, so whoever admits it answers
  for them too.
- *An older swarm.* A grant a tainted session passed to an agent that was not its own tainted
  child stops counting when this build first opens the swarm, until a person gives it.
- *Not covered.* A line written around the kernel that rests on a waiting grant is a valid
  event, outside and tainted, as one resting on an undone agent's grant is.

## Step 5, part 3: the track record and promotion

A kind of action earns a looser hold from what people did with its actions, and loses it at
the first no or undo. 384 tests, clippy clean. Tests first: `tests/promote.rs` (3), a test of
the fold in `holds.rs`, and one for the page's write, each seen failing before the code.

**The track record is a fold, with no counter kept.** For each kind of each outbox
(`Kernel::kinds`), from records already in the log:

- *through*: actions this node held that were done and not undone;
- *cancelled*: a person said no, or undid it before it left;
- *taken back*: undone after it was done;
- *clean run*: done and untouched, held since the kind's tier last changed.

**The tier `decide` reads** is `holds::fold`, a pure function of the kind's declared tier,
whether it has an inverse, and its history in log order: each `promote` sets the tier; each
no (the first answer to a hold, when it is no) and each undo of an action of the kind (held
or not yet) moves it one tier stricter at once, with no person's tap, but never stricter
than declared. A kind with no inverse is approval whatever the history. Taint is added on
top, per action, by `decide`, as before: a promoted kind's tainted action is one tier above
the kind's.

**A proposal is a card; only a person loosens.** When the clean run reaches `PROMOTE_AFTER`
(20, a constant for now) and the kind is above free and has an inverse, the kind carries a
proposal for the next looser tier. Nothing changes until a person who holds root writes:

| Body | Valid when | Effect |
| --- | --- | --- |
| `{"op":"promote","outbox":O,"kind":N,"tier":T}` | a person who holds root; `refs` name `O` and a root grant; `N` is a kind of `O` that has an inverse | `N`'s tier is `T` from here on, until a no or an undo moves it back. Records of format 3 |

`Session::promote` refuses a tier that is not looser than the kind's now. `ekip promote
<outbox> <kind> [--to tier] --as <person>` takes the proposal when no tier is given. The
surface shows "Kinds of action": each kind's tier, why (as declared; loosened by whom, with
the record; moved back by whom, with the undo's or the answer's record), its counts, and,
for a browser that holds the launch cookie, a button for a proposal (`POST /api/promote`,
behind the same guard as answers). `ekip holds` prints the same lines first.

**Choices.** Twenty in a row, since the last change of tier, untouched. A no and an undo
weigh the same: one tier back. Moving back stops at the declared tier, so a free kind's undo
changes nothing but its record. No floor record: the floor is the declared tier for moving
back, and approval for a kind with no inverse; a person may still loosen a kind below its
declared tier. Expired and failed actions count neither way.

**Also fixed here:** `ekip status` printed this build's format, not the swarm's.

**Switched off one at a time:** eleven guards; nine made a test fail. The two that did not
are the no-inverse refusal in `Session::promote` and in the index: the fold returns approval
for such a kind whatever records exist, so three walls stand there.

**Weak points not tried.** The counts are of actions this node held; an action undone
before the node looked moves the kind back but is in no count. An event tagged with two
kinds counts as the first declared kind for its hold and as both for an undo. Many kinds
times many holds are folded at every look of the node: not measured. Two people promoting
and undoing at once: the log orders them, and the fold reads that order; not tried across
nodes.

## Step 5: what the outside review of part 2 changed

Four major findings, each fixed with a test seen failing first, one commit each, on top of
part 3; and two small ones on the write path.

**S5P2-F1, fixed: an event with two `do:` tags was held as the first declared kind**, so
`do:note` and `do:wipe` left at once with no person. An action is now an event with exactly
one `do:` tag naming a declared kind (`holds::action_kind`). `emit` refuses anything else in
an outbox's space, naming the kinds that exist; an event written around the kernel with such
tags is no action, never released, and `ekip holds` lists it with why. `go` carries the kind
it was held as, checked against the hold; the adapter acts on that kind
(`Outside::apply(act, kind, body)`) and is given back the outside id its `done` recorded when
it takes an action back (`Outside::revert(act, kind, outside)`), which a restarted follower
finds again in the log. In part 3's fold an undo counts for the kind the action was held as.

**S5P2-F2, fixed: the page let a person approve a body it did not show.** A card now carries
a blob's text when it is UTF-8 of at most 64 KiB (`outbox::SHOWN_MAX`), shown whole and
scrollable, as text, and says whether it is `whole`. The server refuses a yes from the page
for any action whose body it did not serve whole, saying how to read it (`ekip fetch <act>`)
and answer it (`ekip answer <hold> yes`); a no is always possible. On the command line `ekip
holds` prints a first line, and for anything longer or not shown says how many bytes and that
`ekip fetch` shows it whole; `ekip answer` answers the body whose hash `fetch` returns.

**S5P2-F3, fixed: an admit cleared tags the check never saw.** The node refuses a claim that
carries any tag but a mention of a key ("tags are not checked"); a person's `ekip admit` of an
event with such tags needs `--with-tags`. `prompt::SESSION` says what `(admitted)` means.

**S5P2-F4, fixed: a check was sealed more loosely than a body.** A wide folder on a check's
`read` is refused at `ekip check` and at start; a check runs with a body's environment, in a
session and process group of its own, and the whole group is killed at its limit, when it
ends, and when it is dropped while running.

**S5P2-B1, B2, fixed.** `HEAD /enter/<token>` is refused and spends nothing. A write's
`Origin` must be `http://` and the request's own `Host`: `localhost` and `127.0.0.1` are two
origins.

The rest of the review's list (B3 to B10) is for the backlog.

## Step 5b: a label on an agent, and a count on `subscribe`

Two gaps a pilot on real Claude Opus sessions found (`review/PILOT_FINDINGS.md`, 2.1 and 2.3).
An orchestrator that waited for three workers was woken by each one, only to count and go back
to sleep. And the workers it made showed up only as `worker d249518a`.

### A label on an agent

`spawn` over MCP, and `ekip spawn` and `ekip up` on the command line, take an optional
`label`: 1 to 32 bytes of lowercase letters, digits and `-` (`agent::label_ok`). The call refuses
anything else and states this rule, and the index refuses any other label on a record written
around the call.

A label is a name for reading. It is never an address and never an identity: mentions, grants
and filters still use keys. It is shown only beside the key:

- **In the views and the pulse**, after the short key: `stand-in d249518a (ticket-10554)`. Two
  agents with one label still differ, and since a label comes after the body's name, it never
  stands where `person` or `node` would. The pulse and the map also carry it as `label`.
- **In a digest**, after the whole identity, quoted:
  `by <identity> (an agent, label "ticket-10554")`.
- **In `ekip sessions`**, after the local name.

A label that a tainted session chose is shown to people, never to agents. A digest shows an
agent's label only when the record that made the agent is clean, or a person admitted it.

### A count on `subscribe`

`subscribe` takes `count: N` beside a `filter`, with N from 1 to 256. The subscription fires
once N distinct events past its cursor match the filter. With a `timer` as well, whichever comes
first fires it.

- **Matching** is unchanged: the same filter, grants and gates. With `"tainted": false`, a claim
  a gate refused does not count, and one it admitted does.
- **The digest** says which one fired. Either "N events matched subscription S, as many as it
  waited for" (`Why::Count`), or "the timer of subscription S ran out with k of N matching
  events arrived" (`Why::Timer` with `count`).
- **The count needs a filter, and does not repeat.** It is refused with `repeat`, so the rule from
  `beadb3e` (no repeating subscription from a session that became tainted) holds as it did. A
  tainted session may count once, like any one subscription. `count: 1` behaves as today.
- **A wake the count did not cause leaves it armed.** For example, a person's mention still
  wakes the agent at once, and the count keeps counting from the same place. This is the one
  change to the rule that a wake spends every live subscription. The tool's description says
  so.
- **At most 8 counts wait at once** for one key (`COUNTS_LIVE_MAX`). Since a count outlives
  the session that armed it, one session could otherwise arm a ladder of later wakes. The call
  that would be the ninth is refused, and the refusal names the ids of the eight, to stop one
  with `stop`. This is checked at the call, not when the index reads the record.
- **Counting is derived from the log.** With no cursor given, the call puts the caller's
  last-wake cursor on the record. The count is the number of matching events past that cursor,
  so a restart of the node or a rebuild of the index changes nothing.

### On disk

| Body | Change |
| --- | --- |
| `{"op":"agent","key":K,"body":B,"seed":S,"label":L}` | `label` optional; when present, valid only if it follows the rule above and the swarm is of format 3 |
| `{"op":"subscribe",...,"count":N}` | `count` optional; when present, valid only with a `filter`, with no `repeat`, with N from 1 to 256, and in a swarm of format 3 |

A record with neither field reads as before. **The format stays 3.** In a swarm of format 2, a
record with either field is not valid ("a record of format 3, in a swarm of format 2"), and the
call says so. This is the cautious path: a swarm of format 2 never holds a field that the
builds which wrote it cannot read. The ten format-3 swarms of the reviewer's pilot open and pass
`ekip verify` with this build. A node built before step 5b refuses a record that carries
either field, because its records deny unknown fields. Nodes of both builds should not share one
swarm. `SCHEMA` is 12: `agents.label` and `subs.count`.

## Step 6a: what a check printed, and promotion after five

In the first sealed run on models, a gate refused a patch that lacked its last line break, and
the worker had no way to learn why. The `refuse` record said "the check exited with 1", and the
check's output was dropped.

### A check's output, for the writer of the claim

`ekip check <name> --show-output -- <program> ...` sets `"output": true` on the check's entry
in `checks.json`. It is off by default, for two reasons. What the check prints leaves its
sandbox. And a check may read what the claim's writer may not, such as held-out tests. Do not
turn it on for a check that reads held-out tests or secrets the claim's writer must not see.

- **What is kept.** Standard output and error share one pipe, so they are interleaved as they
  were written. A thread of the node reads the pipe and keeps the last 4 KiB (`OUTPUT_MAX`):
  the tail, where a compiler or a test run says what failed. Memory and disk stay bounded
  however much the check prints.
- **How it is cleaned.** Invalid UTF-8 becomes U+FFFD, and so does every control character
  except line breaks and tabs. The marks that change how text reads without being seen
  (bidi overrides, zero-width marks) are removed. When the output was longer than the bound,
  the text starts with "[only the last part of N bytes of output is kept]".
- **Where it is kept.** Only with a refusal: an admitted claim keeps nothing. The output is
  stored as a blob, and the `refuse` record names it in `output` and in `refs`. Like the
  judgement itself, it counts only on the node that wrote it.
- **Who reads it.** The claim's writer reads it with `fetch` and its hash; it gets the
  output, never the kernel's record. A person reads it too, with `ekip fetch`. Nobody else
  does, readers of the gated space included: the output of a check about one agent's claim
  may carry what that check could read, and another agent has no need for it.
- **Taint.** Fetching the output taints the session, always, even when the claim was clean.
  It is a machine's words, made from a claim that may be hostile.
- **How the writer learns.** Its next digest lists its claims that this node refused since its
  last wake, in the kernel's words only: the claim, the space, why, and either the output's
  hash and size or "no output was kept". The output itself is never in the digest, so nothing
  in it can pass for a heading. A refusal is listed once.
- **A refusal wakes no one** in 6a: the writer learns of it at its next wake. Step 6b changed
  this: see "A refusal wakes the writer" there.
- **People.** The pulse's line for a `refuse` record now gives why and the start of the
  output's hash. The surface shows that line under "Last events", and `ekip fetch <hash>`
  shows the whole output.

| Body | Change |
| --- | --- |
| `{"op":"refuse","claim":X,"gate":G,"why":W,"output":O}` | `output` is optional. When present it is a hash that `refs` also name: the blob of what the check printed |

`SCHEMA` is 13 (`judged.output`). A build from before 6a refuses a `refuse` record that carries
`output`, so nodes of both builds should not share a gated swarm.

### Promotion after five

`PROMOTE_AFTER` is 5: the owner's number while dogfooding, so that a proposal is felt. Nothing
else about promotion changed. A value per outbox was not added. It would need a field on the
outbox record (whose fields are strict), a column, a new form of `declare_outbox`, an option on
the command line, and a line in the kinds view. That is not nearly free, so the constant stays.

### The page loosens only what was proposed

`POST /api/promote`, behind the page's button, takes only the tier the kind's record earned as a
proposal. Any other tier is refused, and so is any tier when there is no proposal; the refusal
names the command to use instead. `ekip promote --to` is unchanged: a person at a terminal may
still loosen a kind at will. This is the reviewer's S5P3-B3.

### A cache write is metered at twice input

Claude Code writes the one-hour cache, which costs twice the input price to write. The meter
priced every cache write at the five-minute rate, input and a quarter. On the model proxy's
first live session it counted 0.00191 dollars where the harness reported 0.002866. Every listed
model now prices a cache write at twice input, the dearer rate. That rate applies in the count,
and in the reservation, which charges each byte at the dearer of input and cache write. The
split the provider reports between one-hour and five-minute writes is not read. A price a person
writes in `prices.json` still gives its own `cache_write`, as before.

## Step 6b: the set-up, and one command to start

What made the first sealed run on models manual:
- a token pasted per swarm, and once cut short without anyone noticing;
- a readable root that failed silently because it was a link;
- three body entries written by hand, and spaces and grants made by hand;
- no way to talk to the orchestrator but `ekip emit`.

### Stage A on this repository

Once per machine:

```
ekip login claude
ekip login codex --codex-main-sign-in
```

Then, in the repository:

```
cd <the repository>
ekip up --read ~/.rustup/toolchains/stable-aarch64-apple-darwin --read <a folder of vendored dependencies>
```

`up` prints which harnesses are ready and what each worker may read, then serves. The
orchestrator greets the person in `main`, and the terminal shows it. A line typed there goes to
the orchestrator. Ctrl-C stops the node.

Two things a worker that builds ekip must still do itself:
- run `cargo` by the toolchain's own path, since the `rustup` proxy on the PATH is outside
  what it may read;
- point Cargo at the vendored sources with a `.cargo/config.toml` in its copy, as
  `ekip-live/sealed-ekip/jobs/cargo-job.sh` does.

The starter's seed does not say this. It is a property of this repository, not of the
starter, and it belongs in the goal the person types.

### What is new

- **`ekip body --project <folder>`.** The project entry that `up` writes, for any body. The
  folder is read and never written, and nothing in it is run. What is private there by name is
  denied, `.git` included. A wide folder is refused, both here and whenever an entry is checked
  on disk.
- **A readable root that is a link.** When an entry is written, each `--read` root is resolved
  to its real path. The entry stores that path, and the too-wide rule is applied to it. One
  line says so.
- **A secret kept once for the machine.** `ekip secret set <name>` keeps it in `secrets/` in the
  state root, beside every swarm's state, where no habitat reaches. It works outside any swarm.
  `--swarm` keeps it for this swarm alone. A swarm's own secret is used before the machine's of
  the same name, and `ekip secret` lists both, saying which one is used. A value is never
  printed.
- **`ekip login claude`.** It says to run `claude setup-token` in another terminal, then reads
  the token with no echo. It strips the whitespace a paste leaves, and makes one call to the
  model with it: one token of answer, on Haiku, signed in as Claude Code signs in. The token is
  kept only when the provider took it. A value cut short is refused, and the message says it was
  not kept.
- **`ekip login codex --codex-main-sign-in`.** It keeps a copy of `~/.codex/auth.json` as the
  secret `codex`, with the same warning as the body option. Without the flag it is refused, and
  the message names the API-key way instead.
- **`ekip body --check` proves the model answered.** It asks for one word and passes only when
  that word comes back. A harness on a refused credential still opens a session and says so in
  text, and the check used to call that fine.
  A body whose model goes through the proxy is checked through one too (12 December): the
  check starts it as the node does, on a ledger of its own, and fills `{stand_in}` and
  `{model_proxy}`.
- **`up` with no harness and no command: the starter.**
  - Each harness that is installed and has a credential kept gets a sealed worker body: Claude on
    Sonnet, Codex, and Antigravity. Each reads this folder as its project, plus the roots
    `--read` names.
  - Claude goes through the model proxy, so the token never enters the seal.
  - The cheapest model gets an orchestrator body: Claude's Haiku, else Antigravity's Flash, else
    Codex. The agent is labelled `orchestrator`. It holds passable read and write grants on
    `main` and `work`, and a spawn grant limited to the worker bodies.
  - Its seed is `starter/orchestrator.md`, or the file `--starter` names. Built-in starters
    refer to the project folder the swarm was started in instead of inlining its absolute path;
    the body still has the actual project path. A sealed session that can read a project is
    told its path in the session prompt, outside the seed. That file is the one place with
    words about code, diffs and repositories; the kernel has none.
  - No ceiling is set. A line says how to set one, and that it would stop every body whose
    model is not reached through the proxy.
  - With no harness ready, each harness gets the one command that would make it ready, and
    nothing is made.
- **A terminal on every `up`.** After the node starts, the terminal shows:
  - new events of `main`, by the writer's short name and label;
  - a line when a session opens and when it ends;
  - a line when an action is held for the person.

  A typed line becomes the person's event in `main`, mentioning the orchestrator (or the first
  agent of first light), which wakes it at once. What an agent wrote is printed through
  `prompt::for_terminal`, which removes every escape sequence (CSI, OSC and the other string
  sequences, in their 7-bit and 8-bit forms), every other control character and every unseen
  mark. Without it, an agent could move the cursor, rewrite the screen or retitle the window.
  In a folder that has a swarm, `up` is `serve` plus this terminal.

### A refusal wakes the writer

The owner's decision. This node's refusals of an agent's claims since its last wake are a
trigger for that agent (`Trigger::Refused`). The wake's reason names each refused claim, in the
kernel's words, and the digest's refused list says why and where the output is.

It is an ordinary trigger. It is not a person's, so it waits out the batching window and the
rest between sessions, and it never takes the slot kept for a person. The session cap and any
ceiling bound it, as they bound every wake. Each refusal is past the cursor once, so it wakes
the agent once, and several refusals in one window are one wake. An admitted claim wakes no one,
an undone agent is not woken, and a person's claim wakes nothing. The session's prompt says that
a refused claim wakes its writer, so a model need not poll.

One thing it does not bound: the checks themselves. A body can write many claims in one
session, and each is checked, at most two at once. That costs this machine's time and no
model's, so no ceiling counts it. It was so before this change too.

### Not verified

No real model was called and no real credential was used. `login claude` was tested against a
stand-in provider on this machine. That the provider accepts its exact call (the `oauth`
beta header, and a system line naming Claude Code, which a token from `setup-token` is said to
need) is for the owner's first `login` to show. If the provider refuses a good token with a
status other than 401 or 403, the message says the call "could not be checked" and keeps
nothing.

## Step 6c: a budget in tokens, `up --make`, and a quieter terminal

### A daily budget in tokens

`up` sets no ceiling in dollars: a ceiling stops Codex on the owner's own sign-in, which the
proxy cannot count. And since 6b, a refusal wakes the writer of the claim. Together, nothing but
each body's caps stopped a day of a worker whose claims keep failing.

- **What is counted.** A `budget` record sets how many tokens the swarm may use in a day. It
  is written by a person who holds root, and the latest one counts. The node adds up what each
  session's harness reported when it closed, from the log:
  - the harness's own total, `reported_tokens`;
  - else the sum of its context at each step, `context_sum`;
  - else 100,000 for a session that reported nothing, a lost one included
    (`UNREPORTED_TOKENS`).

  Every harness counts, metered or not. The day is the ceiling's day, or from midnight UTC when
  there is no ceiling.
- **Past the budget.** No new session opens, except one that a person's own line or `ekip wake`
  caused. The node says so once a day, naming the command that raises the budget. The pulse
  carries the budget, what was used, and the same line.
- **Setting it.** `ekip budget <tokens>/day --as <person>` sets it, reading forms like `50M`
  and `500k`; with no amount, it shows the budget and what was used today. `up` sets
  50,000,000 a day when it makes a swarm, and says so. The first sealed run used 1.7 million
  for three tickets.
- **What it is.** A guard against a blowup, not accounting: it trusts what each harness
  reports about itself. The dollar ceiling and the model proxy are unchanged.

| Body | Written by | Valid when | Effect |
| --- | --- | --- | --- |
| `{"op":"budget","per_day":N}` | a person who holds root | `N` at most 2^53 − 1; a swarm of format 3 | the latest is the day's budget in tokens |

`SCHEMA` is 14 (`budgets`). A build from before 6c does not understand the record, and stops
the node on it: nodes of both builds should not share a swarm.

### `ekip up --make`

It makes the swarm, its bodies, spaces and first agent, prints what `up` prints, and stops
without serving. A person can then add a gate, an outbox or grants before the first session;
`up` again starts it. In a folder that has a swarm, it is refused. To give the orchestrator
passable grants on a space made after that, the command line already did it:

```
ekip grant read --to orchestrator --in results --pass --as <you>
ekip grant write --to orchestrator --in results --pass --as <you>
```

### A space given by its name over MCP

In the first rehearsal of stage A, the orchestrator passed on its grants on `work` by that name.
The kernel refused, because a grant is on an id, and the message ("does not hold it with the
right to pass it on") led the model to conclude that it held nothing, and it stopped.

Every MCP argument that gives a space now takes a name as well as an id: `space` in `emit` and
`grant`, each grant's `space` in `spawn`, and each filter's `in` in `query`, `subscribe`,
`set_lens` and a spawn's lens. A name is taken only when it is the name of exactly one space
that the caller holds a grant on and that a person made. Otherwise the call is refused, saying
that a space is named by its id, and listing the ids of the caller's spaces with that name.
A space the caller holds no grant on is never named.

A space an agent made is named by its id alone. Today only a holder of root makes spaces; in
step 6d agents will. An agent could then make a space with a familiar name, give it to another
agent that holds no grant on the real one, and have that name land in its space. Taking names
only for spaces a person made turns that into a refusal that shows the id, not a capture. The
starter's seed gives each space by its name and its id, and asks for ids in every call.

### A check that reads the project the swarm lives in

`up` makes the swarm in the repository. A check given that repository with `--read` was accepted,
and then every claim got "its check could not start", because the root holds the swarm's own
folder, which no habitat may reach.

`ekip check <name> --project <folder> -- ...` now gives a check a project with a body's meaning:
- the folder is read, never written, and nothing in it is run;
- what is private there by name is denied;
- the swarm's folder inside it is denied by the same last rule as for every habitat.

A `--read` root that overlaps the swarm's folder or the state root is refused when the check is
declared, and the message points to `--project`. "Could not start" is not a judgement: the claim
stays unjudged, and once the check is declared again it is checked and judged as usual.

### An admitted claim wakes its writer too

In the rehearsal, a builder emitted its patch, subscribed on the gated space for a verdict, and
ended. The gate admitted the patch, and nothing told the builder until a person did. The two
outcomes are now symmetric:

- This node's admissions of an agent's claims since its last wake are listed in its next digest,
  in the kernel's words: "Your claim X in S was admitted by its gate's check."
- They are a trigger for the writer (`Trigger::Admitted`), ordinary like `Trigger::Refused`. Each
  wakes once, and several verdicts in one window, of either kind, are one wake. The rest, the
  session cap, any ceiling and the budget bound it, and it never takes a person's slot.
- An undone agent is not woken. A person's sign-off is not a gate's admission, and wakes no one.
- The session's prompt says that a claim in a gated space is judged by a machine, that its writer
  is woken with the verdict either way, and that it should end its session after emitting and not
  poll.

A writer stuck on a gate is not woken for ever. On real models a broken check refused every
claim, and the wake on refusal woke a builder eleven times in nine minutes. Now, after three
refusals in a row of one agent's claims at one gate, with no admission between, a further
refusal there is still listed in its digest but no longer wakes it (`STUCK_AFTER`, a constant).
The node says once that the agent is stuck on that gate, and the pulse shows it under
"stuck on a gate". A person's line mentioning the agent, or an admission of its claim there,
starts the count again. The count is made from this node's own judgements, in the log.

A reviewer that should be woken only by admitted work needs no new filter. It subscribes with
`{"in":[<the space's id>],"origin":"admitted"}`: an admission rewrites the claim's origin on
this node, and a refused claim keeps its own.

### The terminal

Under `up` the node's own lines are dropped for a session that opens, ends well, or ends with
nothing armed. Each carried two 64-digit ids, and the terminal says the same by name, now
including that an agent waits for nothing and only a line from the person wakes it. A session
that did not end well keeps the node's line, which carries its reason. `serve` prints them all,
as before. At a terminal, `> ` marks where to type.

## Step 6d: the Ring 2 substrate

A module is an agent with a script for its body. What was missing is that only a person could
make a body or a space. Step 6d adds three things:
- an agent may make a body: a script from a stored item;
- an agent may make a space;
- an agent may stop what it spawned.

Only a person still changes a gate's check, declares an adapter or an outbox, or gates a space.

### A script body

**A person declares an interpreter on the node:**

```
ekip interpreter python /opt/homebrew/opt/python@3.15/bin/python3.15 --read /opt/homebrew/opt/python@3.15/Frameworks/Python.framework/Versions/3.15
```

The interpreter's path and each root are resolved, and no root may be wide. They are kept in
`interpreters.json` in the state folder, which no agent writes. With none declared, the feature
is off, and a call says so.

**An agent spawns with a script in place of a body.** `spawn` takes `script` (the hash of a
stored item it can fetch, an event's text or a blob) and `interpreter` (a declared name). The
agent record carries `script`, and its `body` names the interpreter.

**What such a body is, with no option to widen it:**
- It is always sealed. A node that runs plain habitats refuses to run it.
- Its interpreter runs the file `script` in its own folder, and reads the interpreter and its
  runtime and nothing else besides the system.
- It has no host, no model, no secret and no project.
- A session lasts at most 60 seconds (`SCRIPT_MS`). The node keeps each session's own cap, the
  smaller of its body's `caps.ms` and the node's session cap, and ends it there, saying "still
  running after N ms, its cap". This holds for a command body given `ekip body --ms` too
  (S6D-F1: before, only the node's cap was enforced).
- It reaches the kernel with its own key and the grants it was passed.
- The node writes the script from the store before every session, through `inside.rs`, so what
  ran last time cannot rewrite what runs next.

**Who may make one.** A spawn grant that says `scripts` (absent means no). Only a grant that says
it passes it on, and root may make one. For a script, `scripts` decides on its own: the bodies a
grant is limited to are entries, and a script is none of them. A holder whose spawn grant does
not say `scripts` is told so ("your spawn grant does not allow scripts"), not that it holds no
spawn grant.

**The starter.** It gives the orchestrator `scripts` on its spawn grant and the right to make
spaces. When `up` finds a `python3`, it declares it (resolved, as `ekip interpreter` does) and
says so; otherwise it says that scripts are off, and names the command that turns them on. It
also stores the referee as an event in `work`. The orchestrator's seed says, in a few lines, that
it can make a space and a script module: what a script receives on standard input, how it calls
the kernel, and the id of that example. A sealed agent could not read the file in the
installation.

**Taint.** A script starts tainted, every session, when the session that spawned it was tainted.
It also starts tainted when its item is not clean: from outside, or written by a tainted
session, and admitted by no gate and no person. Without that second rule, a clean session could
name an item it had seen only as a handle in its digest, never fetched, and run code from
outside as clean. A person's admit of the item, or of the agent's record, clears it.

**The budget.** A script has no model, so its sessions are not counted in tokens. They are
counted apart instead, up to 2,000 a day (`SCRIPT_SESSIONS_MAX`), said once when the cap is
reached; a person's line still opens one. One session writes at most 100 events
(`SCRIPT_EMITS_MAX`, its journal included): past that its emit is refused until its next
session, so a loop cannot flood a space and wake every agent that reads it. The pulse shows them under `day.scripts`. A Python, by its file's name, runs with `-I`: the script's folder is not on its path, nor the user's site packages, and no `PYTHON` variable is read, so a file the script left in its folder at one session cannot stand in for a module at the next. The views
name such an agent `script <start of its item's hash>`, beside its label and short key.

### The referee, walked through

`starter/referee.py` is about twenty lines of the standard library. It is the example a model
copies, and the test's fixture.

1. **It is spawned** with its seed `{"space": "<id>", "count": 3}`, the hash of an item that
   holds the file, `"interpreter": "python"`, and read and write on the space.
2. **Its first session.** It reads its opening on standard input: the kernel's address, its
   token, and its digest. The digest says it was created. It calls `subscribe` with a filter on
   the space and `count: 3`, posting JSON-RPC to the kernel with its token, and ends. No model is
   called.
3. **Three events arrive.** One wake opens, whose reason is a count reached. The referee writes
   one line in the space, "referee: 3 more events", subscribes again, and ends.
4. **What it cost.** Two sessions, counted as script sessions. No token was spent.

To replace it, its spawner spawns the new version and then undoes the old one.

### A space made by an agent

- A person gives an agent the right: `ekip grant space --to <agent> [--cap N] --as <you>`. The
  cap is 8 by default, and the right is never passed on. Only spaces made with `create_space`
  count against it, not the journals of agents it spawned.
- The agent calls `create_space` with a name that follows the label rule. The space is open. Its
  maker holds read and write on it with the right to pass them on; those grants rest on the
  space's record, as an agent's journal grants rest on its key record. Nothing on any other
  space changes.
- Agents may make at most 64 spaces in a swarm, a constant (`SPACES_BY_AGENTS_MAX`).
- Only a person gates a space, makes it an outbox, or makes a private one.
- Its name is never taken by name over MCP: step 6c's rule takes names only for spaces a person
  made.
- A space made by a tainted session: its record is stamped as that session's events are. Its
  name, a label that session chose, is not shown to agents, whose digest gives the space by its
  id alone. Nothing written in it reads cleaner for having been put there: taint stays per event.

### Stopping what you made

An agent may undo the spawn of an agent it spawned itself, and nothing else: not a sibling's
child, not a child's child, not an event. It cannot once its own spawn has been undone. The MCP
tool is `undo`, and takes the id of the agent's record.

| Body | Change |
| --- | --- |
| `{"op":"agent",...,"script":H}` | a script body, on a spawn grant that says `scripts` |
| `{"op":"grant","what":"spawn",...,"scripts":true}` | passed on only by a grant that says it |
| `{"op":"grant","to":K,"what":"space","spaces":N}` | by a person who holds root; not passable; N from 1 to 64, 8 if absent |
| `{"op":"space",...}` | also on a space grant held by its writer: open, label rule, within both caps |
| `{"op":"grant",...}` on a space, `via` that space | its maker takes read and write on it |
| `{"op":"undo","of":A}` with no `via` | by the writer of agent record `A`, while its own spawn stands |

All of these are format 3, and a build from before 6d refuses them. `SCHEMA` is 15.

## Review of steps 6f and 6g: what an approval covers

### An action sends only what it refers to

What an action sends beyond its own body is among its `refs`, and the kernel still knows nothing
of diffs or pull requests. The node holds an action on the stricter of its own stamp and its
refs' stamps: a clean action pointing at an outside diff is held as a tainted one. A ref that is
not an event of this log (a bare blob) has no stamp and counts as tainted. A card carries each
referenced item, whole when it is text up to 64 KB, with its stamp and whether it was undone. An
action whose referenced item a person undid is cancelled before it goes, and refused by the
adapter if it was already released. The page approves only an action whose body and every
referenced item it showed whole.

An outbound connector is handed the action's `refs` with its body. `connectors/gh_pr.py` sends a
diff only when its id is among them; an action written the old way, the diff's id on the first
line and no refs, fails with a done record saying so. Write it with the diff in its refs:
`ekip emit --in github --tag do:pr_open --body '{"diff":"<id>",...}' --ref <id>`, or `refs` in
the emit tool. The node hands the connector each referred item's bytes, resolved exactly as the
card shows them, each in a private file for the length of the call; the connector fetches nothing
from the swarm. An action that refers to an item no card can show whole (over 64 KB, or not
text) is held for a person whatever its kind's tier, and is answered with `ekip fetch` and
`ekip answer`, not from the page or the terminal UI.

### The GitHub connector

- No hook from the repository runs: every git call sets `core.hooksPath=/dev/null` and
  `core.fsmonitor=false`, and commit and push pass `--no-verify`.
- A branch an action names matches `ekip/[a-z0-9][a-z0-9-]{0,62}` whole. Only a new `pr_open`
  requires a free local branch name (since 0.2.4), and one the remote does not have. A `pr_push`
  leaves the local branch where it was.
- A `pr_push` names a branch in the connector's own record of the pull requests it opened, closed ones
  included. That is a name and says nothing of whose commits are there. So since 0.2.4 a push, and the
  undo of one, also requires the commit: the branch is fetched to `refs/remotes/<remote>/<branch>` and
  read by that whole name, and it must be the last commit this connector put there. A mismatch at fetch
  reports both commit IDs. A missing branch or missing record also blocks the update. A race during
  publication can give only Git's rejection and the expected tip.
- The last commit is `tips.<branch>` in the connector's `gh_pr_state.json`, in the adapter's state
  folder: this node's own, not in the log and not part of the format. A second node, or a connector
  whose file was lost, pushes nothing to the branch. `sending.<branch>` is written before each push to
  a branch already there, with the new commit and the action. If the remote still points to the pending commit and the same
  action runs again before another write to that branch, the connector records success without
  pushing again. A later write can replace the pending record. For a `pr_open` that stops there nothing is kept, and a person finishes it.
- The push names the commit by its id, and is one the remote takes only while the branch is at the
  commit that was fetched, or, for `pr_open`, while there is none (`--force-with-lease` with that
  exact value). A lease allows a rewrite, so before it the new commit's own bytes must name the fetched
  commit (for `pr_open`, the base) as its one parent. `git replace` is off in every git call.
- Neither the connector nor the adapter that starts it passes on `GIT_DIR`, `GIT_WORK_TREE`,
  `GIT_INDEX_FILE`, `GIT_OBJECT_DIRECTORY` or `GIT_COMMON_DIR` (since 0.2.4).
- An action that names a base is refused: the base is the connector's own `--base`, local HEAD unless
  set, and its history goes to the remote with the diff. `pr_reply` goes only to a pull request this
  connector opened, and every value an agent wrote reaches `gh` as `--flag=value`.
- An opened pull request is closed on undo, a push reverted by one more commit, a comment deleted. A
  merge cannot be taken back and is declared `final`.

### The terminal of `ekip up`

- `/hold <id>` draws a held action whole: its body and each item it refers to. `/approve <id>`
  and `/reject <id>` name a hold by at least the first 8 hex digits of its id. A yes is given only
  to a hold every row of which has been on screen, never to another than the one on screen, and
  never from here to one too large to show whole. The body and each referred item are drawn
  each by itself, behind a gutter, and faithfully: nothing is removed, and each control
  character is shown as a stand-in for itself alone (`␛`, `⟨U+009D⟩`). `ekip fetch` of a blob at
  a terminal prints by the same rule, and `ekip holds` lists what each action refers to.
- A node's note is drawn in the node's own style, an alert or not by the kind of the note. What a
  body or a check wrote (a failed session's standard error, a script's failure text) is quoted
  under it, dim, and never drawn as a hold.
- An agent is its label and the start of its key. A label that is a name the terminal gives
  someone else (`you`, `node`, `person`, `adapter`, or `orchestrator` on another agent) is shown
  with the body and key first. Tainted and outside lines say so.

## An agent and its spawner reach each other

From run 2, where two workers asked the owner something in a closing message nobody reads, and
a worker with no access to work never heard three mentions. No record changes: all of it is
worked out from grants, spawn records and tags already in the log.

- **A mention between an agent and its spawner is a wake**, both ways, whatever either armed
  on. This narrows the rule that an agent's mention wakes only one that subscribed: between any
  other two agents it stands. Unlike a person's mention, it waits for the usual window and
  rest. It counts from the last wake, so a mention made before the agent could read the space
  reaches it once it is given read. One read during a session still costs one more wake, as a
  person's does.
- **Last words.** When a session ends well and the agent wrote nothing in any space its
  spawner reads, the node writes one event for it, signed with the agent's key, that mentions
  the spawner and carries at most 1,500 bytes of the last thing the harness reported it saying.
  It goes to the first space the agent may write and the spawner reads, never a gated space
  (it would be a claim) or an outbox's (it would be an action). It is tainted if the session
  was, and holds no credential the session was handed. A failed or capped session sends none:
  its spawner is already told. A body that is a plain command reports no words.
- **A spawn that shares no space says so**, in a `warning` on its reply, for each direction.

## A writer knows whether a mention can wake

From a later run, where a peer ended with nothing armed and seven later mentions, review requests
among them, woke nothing, while every sender saw a post that went through. A saved post, a
wake the node holds, an open session and an answer are four different things, and the sender
was shown only the first. No record changes and no rule of waking changes.

- **`emit` answers for each identity the post mentions**, under `mentions`, once each:
  `{"to", "wake", "why"}`. It is worked out by `Kernel::mention_reach`, after the event is
  stored, from the same look the node takes to decide a wake (`triggers`): `yes` when the event
  is now among the agent's triggers (a person's mention, its spawner's or its child's, a
  subscription that matches it, or a count it completes), or the agent has not run yet;
  `counts` when it counts toward a count not yet reached; `not yet` when the agent is running
  and nothing it armed so far matches (a subscription with no cursor, made before it ends,
  still catches it); `no` when it ended with nothing armed, armed for something else, was
  undone, cannot read the space, or is the writer; `person`; `unknown`. Asked later of an
  older event, as a view does, `passed`: a wake of the agent has started past it since, and
  whether it read it the kernel cannot say. `emit` never says it of a post just stored.
  Of a running agent, `yes` says when: a person's post also rides on the result of its next
  kernel call (`steers`). By default, the node waits until the session ends to deliver an
  agent's post automatically. The experimental [peer preview](peer-mentions.md) can also
  show it during the session without changing the wake decision.
- **A stored post is never reported as a failed emit.** Should the look fail, the identity is
  `unknown` with the reason, and the id is returned as always, so a writer does not post twice.
- **Only of what this node runs.** The wakes a node writes are the ones it can speak for: of
  an agent whose key is on another node, the answer is `unknown`.
- **It says what can be established and no more.** `yes` is not a session: the window, the
  rest, the cap on sessions and a body that does not open still stand between. The answer is
  for this moment: a subscription made later can turn a `no` into a wake, and is not reported.
- **It shows nothing the writer could not see.** No filter, cursor or timer of anyone's is
  said, only whether this one post is a trigger; the space is the writer's own; that an agent
  is armed at all is what `inspect` already shows.
- **Asking writes nothing**, and a wake is decided where it was before.

## Pulse in the terminal

Pulse answers what the swarm is doing now, who is in contact, and what evidence supports that
picture, inside `ekip up`. No record changes, nothing is collected that the log and the node's
`live.json` do not already hold, and Pulse writes nothing: no event, no acknowledgement.

- **One view, one row.** Ctrl+L opens Pulse over the whole terminal and closes it from
  anywhere. The top row leads to Agents, Topology and Events (1, 2, 3, Tab; a click on the row
  does the same); Agents is first. At most one transient surface, drawn in place of the table:
  details (Enter), help (`?`) or Customize charts (`c`, session-local). Esc closes it, then
  returns to chat. While Pulse is open every key, click, scroll and paste is its own: the
  composer's draft, cursor, space and scroll are left as they were, and the unread count of
  `#main` keeps counting.
- **What it reads.** While closed, Pulse samples live counters and skips event history.
  While open, it checks access to each space the chat lists, even when out of budget.
  A local index position per space advances by up to 500 rows per poll, with 2,000 rows
  across all spaces including withdrawn rows. Busy spaces take turns. A change in the
  undo count or an invalid index anchor causes a reload. These positions stay in memory.
  The reader skips journals and internal records. A space the
  reader is refused, or that is no longer listed, takes what came from it out of every figure;
  read again later, it is read from the start. Sessions come from the close records the
  snapshot already reads, and live readings from `live.json`, sampling history every five seconds. Live counters refresh on every poll.
- **Bounded.** 20,000 directed mentions, 2,000 events, 50,000 ids for de-duplication, 5,000
  sessions and the samples of one horizon. Past a cap the oldest are dropped in chunks and the
  history says it is trimmed; it says when it starts, and when live readings began.
- **A contact** is an event by an agent of the swarm that mentions another agent. People, the
  node, self mentions and strangers do not count. Events matching the automatic session-end
  notice (fixed prefix, sole tag naming the spawner and no references) stay in Events but
  form no contact. An identical manual post is indistinguishable. A contact means one agent
  addressed another, not proof of delivery. Linked = agents with a peer over all agents.
  Two-way = pairs that mentioned each other both ways over connected pairs. Centralization =
  the sum of each agent's gap to the largest degree over (N-1)(N-2), for N ≥ 3 and at least
  one link. Hub share = directed mentions touching the busiest endpoint. Paths retained =
  among connected pairs without the hub as an endpoint, those still connected once the hub is
  removed, counted from component sizes. A figure without a denominator is a dash.
- **Usage and context.** Settled usage is what close records reported, on the node's budget
  basis. Context estimates and open-session estimates are shown apart and never added to it;
  a close that reported nothing is a `?`, not a zero. Context now (live) and context at close
  are separate columns and charts. A tool name is shown only when the chat shows tool names
  (Ctrl+O); no event's text, command, argument or path is ever drawn.
- **Cost.** Drawing reads nothing from disk. Graph figures are recomputed only when the graph
  changed; chart columns at most once a second per width.

## Not here yet

Energy and the out-of-energy refusal, `watch`, model verifiers, the connector gateway for a person's MCP servers,
jobs that run after a session, carrying files between nodes,
any interface. Spawn, the wake loop and MCP came with step 2a, ACP and the sandbox with step
2b; what each leaves open is listed in its own part, above.
Also: grant limits, expiry and revocation; authentication of the caller (the command line trusts
`--as`); moving a swarm from one format to the next; and catching up incrementally when a file
grows (today the whole index is rebuilt, about half a second for 9,000 events).

Known gaps in what is here:

- An event whose grant reaches this node after the event itself is invalid until then, and a
  cursor that already passed its line will not return it once it becomes valid. A fresh cursor
  will.
- A writer that may write to a space without reading it cannot refer to anything in it, its own
  events included.
- A file changed in place is noticed by its size and its two times. Someone who can set the
  system clock, or write to the disk underneath the file system, can defeat that. `ekip verify`
  reads everything again.
- One file that went backwards, or one record not understood, stops every call on the node.
  Setting a guest's file aside instead belongs to the step that adds guests.
- On systems that are not Unix the time of last change is not available, and only size and
  modification time are compared.

### Stall, budget and warning before the end

A session is ended by the node in two ways besides its body's own caps on turns and tokens,
and both warn it first. The warning is `prompt::ending`, delivered as the `warning` of the
session's next tool reply (a stalled session may never make one, which is why the grace is
only a chance), and the session then has `Options::grace_ms` (default two minutes, awake
time) to write its journal. Then the body is asked to end (`wind_down`) and, ten seconds
later, stopped.

- **Stall.** No tool call to the kernel, and nothing its body saw its harness do
  (`Running::idle_ms`), for the stall limit. A session that acts again in its grace is
  forgiven; a later stall warns again.
- **Budget.** `ekip budget` is held against what sessions that are over spent (the log) plus
  what open ones have used so far (`Running::tokens`). At the budget, every open session is
  warned and ended after the grace, except one a person's line opened (the same exception as
  for opening new ones).
- **Turns and tokens** of a body's own caps are unchanged: the session is warned on a tool
  result at nine tenths and the body ends it at the cap.

### Format 4 (0.2.3)

`FORMAT` is 4 and `READS` is 2, 3 and 4. A new swarm is written in format 4. The envelope, the
canonical form, the tags and the stamp are as they were.

- *An older swarm* opens, keeps the format in its root record and is never moved. The records of
  format 4 are not valid in it ("a record of format 4, in an older swarm").
- *An older build* refuses a swarm of format 4 at open, before it reads any other record. 0.2.2
  says "this swarm is written in format 4, and this build reads formats 2 and 3". It cannot name
  the version to install, as it was built before there was one, and nothing in the files can make
  it say more. From 0.2.3 the refusal of a later format says to install the latest release.
- *New record*: `{"op":"no_ceiling"}`, by a person who holds root (`via` the person record, a root
  grant in `refs`, as for `ceiling`). From there to the next `ceiling` in the merged order there
  is none. Undo of the first ceiling writes it. In an older swarm that undo fails before it
  changes anything, the rest of its batch included, and says the ceiling stays. The action's card
  reads as not taken back.
- *A script agent's record* (`agent` with `script`) names in `refs` the item, an event that is the
  item or carries it (as its body, or in its own `refs`), and a grant of the writer's, root or
  read, on that event's space. When the item is the event, it is named once. A line that does not
  is not valid, so the index asks what the call asks. Two things only the call checks, as they
  are this node's to know and nodes must agree on what is valid: that this node stamped the
  carrying event, and that the grant still counts (`HOLDS`). In an older swarm the record is as
  it was, with no refs and no such rule.
- `tests/format4.rs` opens `tests/fixtures/format3.txt`, lines written by the library of 0.2.2.

### Undo of a budget or a ceiling (0.2.3)

The `config` adapter keeps, in `<state>/config-backups/<action>.budget` and `.ceiling`, the value
before the change (`null` for no ceiling), the record that had set it (`was`) and the record the change wrote (`set`), as
JSON. Undo restores the value only while `set` is still the record in force; a later record, a
person's of the same value included, stays. An undo then corrects its neighbours' files, so that
undoing several changes in any order never brings back a value that was itself undone. A file from
an older build holds the value alone and is restored as that build did. These files are the node's
own, not part of the format.

Since 0.2.4 body and limit undo compares values. The previous maps are in `<action>` and
`<action>.limits`, the applied maps in `<action>.applied`. Each changed entry still at its applied
value is restored. An entry already at its earlier value is skipped. Any other value blocks the
whole restore. A backup with no `.applied`, from an older build, is not
restored unless there is nothing to restore: what it cannot tell apart may be a person's seal.

Values alone do not tell the order: with a limit at 5, one request for 40 and a later one for 5, the
undo of the first would find nothing to do, and the undo of the second would bring back the 40. So
`.applied` also holds the request's place among those applied on this node (`seq`) and every body and
limit it asked for (`named`), a value that was already there included. An undo is refused, before
anything is written, while a later request that names a body or limit it changed is not undone.
Requests are undone newest first; a budget or a ceiling, whose records are in the log, still in any
order. Older backups have no recorded order among themselves. A still-standing request tracked
since 0.2.4 blocks an older body backup if it names any body, and an older limit backup if it names
any limit. The undo is a record in the log and there is one per request, so a refused one is final:
the action shows as `revert_failed` with the reason, and the person sets the value by hand.
Another request can set a limit but not unset one, nor remove a body: for those the entry is put back
in `limits.json` or `bodies.json` from the backup, with the node stopped.

A body added by a request takes nothing from another body but the project, and that only when it is
the swarm's own folder (since 0.2.4; before, the extra read folders and any project of the first
worker body or the orchestrator). `set_body` keeps what the same body had.

### Declarative starter folders (`starter.rs`)

`ekip up --starter <dir>` reads `<dir>/starter.json` (with `deny_unknown_fields`) alongside local
markdown seeds and script files strictly inside `<dir>` (canonicalized containment check; symlinks
or `..` escaping `<dir>` are refused before any swarm state is created). It declares extra spaces
(open, private, or gated by a check the person registers via `ekip check`), reference/script items
(deduplicated by `starter-item:` and `starter-hash:` tags), project-relative folder watches, daily
budget, `<state>/limits.json` scale caps, and standing model or sealed script agents with
`{space_id:<name>}` and `{item_id:<file>}` expansion. It cannot override habitats, declare
credentials, register host binaries, set zero budget/limits, or raise budget/limits above the node's
defaults or the person's own CLI flags; applied budget and limit values are always printed with exact
numbers. Re-running `ekip up --starter <dir>` on an existing swarm reconciles additively without
overwriting the person's budget or limits, matches standing agents strictly by local key name (never
by label), distinguishes person-removed agents from kept ones, and warns when an existing agent's
script or seed changed in the folder. Single-file `--starter <file.md>` keeps its Step 6b behaviour
unchanged.

The fresh start keeps the values it filled seed placeholders with (`{bodies}`, `{scoreboard}`,
`{hillclimb}`, `{access}`, `{scripts}` and the rest, in the order they are replaced) in
`<state>/<root id>/starter-fill.json`, a JSON list of `[placeholder, value]` pairs. A resume fills
seeds with those same values, so an unchanged folder raises no seed warning and an agent added on
resume gets every documented placeholder. Nothing in the log changes, and no older build reads the
file. A swarm started before the file was kept falls back to the placeholders a resume can find
again: `{project}`, the three spaces and their ids.

0.2.3: a resume is one write (`starter::whole`), so a node that is running sees all of the folder
or none of it. Folder watches go last, since they are in a file and not in the log: every folder is
looked at before anything is written, and when the write fails the lists of watches, their scripts
and the new keys are put back as they were. An agent may
also have `wakes_on: {"space", "tags"}`, a standing subscription signed with the agent's own key in
the write that makes it; `writes: false`; and `lead: true`, which gives it spawn on the worker
bodies and spaces it may make. The record of a `wakes_on` subscription carries the tag `waits-first`
(`Session::wakes_on`), and an agent that holds a live one is not woken by its spawn
(`triggers_seen`). Any other subscription leaves an agent its first session at once. An older build
does not look at the tag, and wakes such an agent once as soon as it is made.

### Teams (`team.rs`, 0.2.3)

A team is a starter folder added under a name, the folder's own. `ekip team add <folder>` puts that
name before everything the folder declares: the space `desk` of the team `reviewer` is
`reviewer.desk`, its agent `builder` has the key name `reviewer.builder` and the label
`reviewer-builder` (a label takes no dot). `main`, `work` and `config` stay the swarm's. Seeds name
spaces as the folder does (`{space_id:desk}`). The folder's `orchestrator` becomes the team's own
`lead`, and the swarm's is not touched. The folder's budget and limits are not applied: there is
one budget, and the addition says so. A folder with no `starter.json` and one page (`.md` or `.txt`) is a lead with that page
as its seed and one space, `desk`. Words after the name are posted, tagged
`asked`, in the team's space that the lead reads (or else the first agent), whose seed only says what to
fetch: a seed has 4,096 bytes for everything.

There is no list of teams and no new record for one. In the write that makes the agents, `team add`
posts one line in `main` as the person, tagged `team`, `added` and `team:<name>`, with the agents'
records in refs and `watch:<key>` for each watch it put in. The latest such post by a person says
which agents are the team's roles and which watches are its own. A post counts only when it names agents
whose label and key both begin with the team's name (`<team>-`, `<team>.`) and that no post before it named:
an addition writes both at once, so a person's later post with the same tags says nothing. A watch it names
is the team's only if it writes into a space called `<team>.<name>`. A name with a dot alone says nothing: an
agent called `legacy.bot` is no team, and neither is a watch a person put into a team's space. What
the roles started is found by who signed each `agent` record. A stop undoes them all in one write
and takes out those watches. An undone agent stays undone, so adding the team again makes each role afresh,
with a new key under the old name, in the same spaces. Its lead is told that it ran before, and a
role with `wakes_on` looks once at what was posted while it was away.

A role runs on the body its folder names, or the one given with `--with role=body[:model]`. When
that body is not ready on this machine, it runs on the ready one whose harness the fewest other
roles of the team are on, the first by name when several are. That is a line on screen and an event in `main` tagged `team` and `fallback`, whose body is
JSON: `role`, `asked_model`, `used_model` and the line itself. Whether a harness is signed in and
which models it takes it says only when a session opens, so each open harness a role names is asked
before the team is written: a session is opened, no prompt is sent (`acp::takes_its_model`), and a
refusal counts as not ready, of a model the entry names by default as of one that was asked for. A plain command has no model to choose, so a model named for one counts
as refused. A sealed body is not asked, and a harness may open a session and refuse the prompt: that
is a failed session, and `ekip teams` shows the role as `failed`, with `why` taken from the close
record and its trace (`Kernel::why_failed`). For a failed session with a nonempty message and no sign-out, `reported.detail`
keeps up to 1,000 bytes of the message plus a truncation marker (0.2.4, `Kernel::failed_with`). Before the
message is shortened, kept or shown, `guard::clean` takes credentials out of the whole of it, by two rules that do
not look at what the credential is like:

- For a nonblank secret, ekip looks for the trimmed whole text. For plain text it also looks for each trimmed line.
  For a single JSON document ekip looks for nonblank string values and numbers, including at the root. It checks
  strings as written and decoded, and numbers as written and in some common decimal and exponent forms. No minimum
  length applies. For plain text it also checks words separated by whitespace, `=`, `:`, `@`, `,`, `;`, quotes or
  backticks. It checks minimal JSON escaping and variants escaping non-ASCII characters with lowercase hex digits,
  slashes, both, or the three characters `<>&`. Do not count on it finding other spellings or encodings, including
  uppercase Unicode escapes, URL encoding or base64. It does not specifically seek JSON member names, booleans or
  null, or parse JSON inside a string. For broken JSON or several documents together, only the plain-text checks are
  assured. (A post is refused, and the rest of a trace is cut, only for values
  of eight bytes or more: a shorter one is found by chance in honest text.)
- What stands after a credential's name goes, from the sign (`:` or `=`) that follows the name on its line to the end
  of that line, with the indented lines below it. When the line does not plainly end the value (nothing but signs on
  it, an open quote or bracket, a sign that says more follows, the word `Basic` or `Bearer` alone), all the rest of the
  text goes. A name is a word with `token`, `key`, `secret`, `auth`, `pass`, `pwd`, `cred`, `cookie`, `jwt`, `session`,
  `bearer` or `signature` in it, or a part that ends in `pw`, `pin`, `pat`, `otp` or `sig`, in either case. After
  `password`, `passwd`, `passphrase`, `passcode`, `Bearer`, `Basic` and a flag such as `--key` no sign is needed. After
  another name with no sign, a sentence stays ("the token has expired"), which is a space and a word in small letters;
  anything else after it on the line goes too.

The cleaner can keep Basic or Bearer after Authorization: or Proxy-Authorization: when more follows on that line. It
also recognizes ekip’s opening words such as `authenticate: the harness …`. By their looks go what begins as a known
kind does and has twelve characters or more, the sign-in part of a link, and some long unbroken strings, including
commit IDs; a path that begins with `/`, `~` or `.` loses only the part that is. All of these are looked for in the
words as they came and taken out together, so that a value of one letter does not break the name that another
credential is known by. The price is honest words: a line that names a token loses what follows the sign.

The end of its error output that is kept (2 KiB) starts at a whole line that belongs to no name in the 6 KiB before it.
When there is none it is left out, and the message says so.

Not found, when nobody handed it over: a short credential with no such name before it on its line (one above it in a
table, one glued to its name as in `token/abc`, a name in another language), one in a sentence after a name with no
sign ("the token rosebud was refused"), the lines of a value whose first line looks finished when they are not
indented, and any credential written another way (encoded, split, backwards).

A watch may be a script in place of a folder: `{"script": {"item_file", "interpreter"}, "every_ms",
"space"}`, with the rule script agents have, a file listed in `items` and an interpreter declared
on this node. It becomes an ordinary command watch. The script is kept in the state folder, in
`watch-scripts/<space id>/`, under its path in the folder with `/` written `%2F`, since the folder it came from may go, and runs unsealed in the project
folder with the space's id as its one argument.

The scoreboard of a hill climb counts an attempt for the goal it names in `refs`, or else for the
last goal posted before it, and takes the goal's id in its seed (`goal`). Without one it keeps score
for the last goal in the space, and with no goal there at all it counts every attempt, as before.

The quality team is `examples/playbook` without its launcher. Its pulse is one file that reads the
log, writes nothing, and names no list of its own; it does not use `grid.py`, whose claims and
verdicts the playbook's own pulse passes over too. A record written by an agent that was undone
still counts in it, so a team that was stopped keeps its evidence. `scripts/test_quality_pulse.py`
runs the playbook's scenarios through both.

`ekip team export` writes a team, running or stopped, as a folder, from the log alone. The roles,
their labels, bodies, models and seeds are in their `agent` records; what a role was asked for when it
fell back is in the notice in `main`; what it reads, writes and whether it leads are the grants a person
wrote before the post that marks the addition; `wakes_on` is the subscription tagged `waits-first`; spaces
and gates have their own records.
What no record held is said since 0.2.3 by the write that adds the team, in tags and words and not in
new records: the post that marks the addition names the items in its refs, after the roles, and holds in
its body the folder's description and a last line of JSON: the items' file names in the same order, the
roles nobody named a body for, and the watches as the config has them, since a stop takes them out of the
state folder. A mark without that line is from an earlier build, and its team is not exported. A page is
given back by putting the placeholders where their values are: ids, the project's path, and the longer
texts of `starter-fill.json`. A bare word such as `main` is left as it is, since it may be the page's
own. The lines an addition put under the lead's page are taken off. Not kept: the folder's `name`,
`budget`, `limits`, `tidy` and `create_spaces`, which are not applied to a team, the names of the pages (each is called as
its role), and the form a folder had: an `orchestrator` comes back as the agent `lead`. A person's
own watch into a team's space, and a grant or a space of the team's that came after its mark, are left out,
and it says so.

The teams that come with ekip are in `teams/`, with their list in `teams/index.json`, and are
embedded in the binary. To add one, make its folder, a line in the list, and a line in `FILES`; a test compares the three.
