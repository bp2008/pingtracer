# Saved data (storage format version 6)

How PingTracer 3 saves monitoring data on disk, starting with 3.0.0-a5 (3.0.0-a4 wrote version 5, which is converted;
see "Converting older data"). The code is in `app/src/storage/`: the container in `frame.rs`, the payloads in
`codec.rs` and `stats.rs`, a configuration's files in `store.rs`, saving in `writer.rs`, a graph slot in `session.rs`,
converting version 5 data in `convert.rs` and version 4 data in `migrate.rs`, and opening one day file on its own in
`day_file.rs`. Tests are in `tests.rs` (and the unit tests of each module); the size study is `study.rs`.

These are long-term archives. The rules near the end ("Changing the format") say what later versions may change.

## Goals

- **Long graphs without holding the data in memory.** Version 4 loaded every saved ping within the retention period
  into memory: about 900 MB for three traceroutes kept for 30 days. Now memory holds the last 15 minutes or less of
  each host. Graphs of older times are read from disk, at a resolution that suits the zoom.
- **Summaries kept indefinitely, with no setting.** Saving data (off until it is turned on in Settings) always saves
  summaries. They are cheap enough to keep for decades. While saving is off, the same summaries are kept in memory: see
  "Without saving".
- **Few files.** Version 4 made a file per host per run per day: over 1,200 files in a few weeks. Since version 5 there is one
  file per configuration per local day for full-resolution data, plus a few summary files per configuration. Stopping
  and starting, a new hop, or a new host does not add files.
- **Fault tolerance.** A crash, a full disk, a failed write or a damaged sector costs at most the data it touches. It
  never costs the rest of a file, and never stops PingTracer from saving.
- **Rows that stay put.** The data is kept by graph slot and row, so a configuration's graph keeps its rows when its
  host, its list or its mode changes (issue 79). See "Slots".
- **Stable formats.** Every byte is specified below. Unknown future additions are skipped, not misread.

## Tiers

| Tier | Bucket | File | One file per | Kept | Frame written |
|---|---|---|---|---|---|
| Full resolution | each ping | `raw-YYYY-MM-DD.ptday` | local day | the configuration's retention setting (default 7 days) | each flush (`dataFlushIntervalSeconds`) |
| 1 minute | 1 min | `1m-YYYY-MM.ptsum` | UTC month | 31 days | every 15 minutes (UTC) |
| 15 minutes | 15 min | `15m-YYYY.ptsum` | UTC year | 366 days | daily rollup |
| 1 hour | 1 h | `1h.ptsum` | (one file) | forever | daily rollup |

The files are in the configuration's data directory, `data/by-guid/<configuration GUID>/`, next to `running.lock`.

**`data/by-guid/`** came in with the release of 3.0.0-a5; before it, the data directories were in `data` itself. At
startup, with the data folder's instance lock held, every folder in `data` named like a GUID (or for a configuration)
moves into `by-guid` (`move_into_by_guid` in `config_data.rs`). One that cannot move then (a program has a file in it
open) moves when its configuration's data is next opened. An older version run after the move saves at the old place
again: a folder for a configuration with nothing in `by-guid` simply moves at the next start, but one beside a folder of
the same name in `by-guid` is left where it is, since combining two sets of day and summary files is not supported. It
is reported in the log, and the window lists those folders (configuration, files, size, last saved) and offers to
delete them; until then this version ignores them. Deleting a configuration deletes its folder at both places.

**`data/by-name/`** has a link to each configuration's data directory, named for the configuration, so its files can be
found without knowing its GUID (`name_links.rs`). It is brought up to date when PingTracer starts, when a
configuration is added, renamed or deleted, and when one starts (which makes its data directory on its first run). Only
configurations with a data directory are linked.

- **Windows:** directory junctions, which need no special rights and which every program follows like a folder. A
  junction holds an absolute path, so after the data folder moves (portable mode) its junctions are made again at the
  next start. Where a junction cannot be made (FAT32 and exFAT drives, network shares), a shortcut (`Name.lnk`) is made
  instead. Deleting a junction in Explorer deletes only the link.
- **Linux:** symbolic links to `../by-guid/<guid>`, which stay correct when the data folder moves.
- **Names:** the configuration's name (else its program or hosts), with what the platform does not allow in file names
  replaced by `_` (on Windows `< > : " / \ | ? *`, control characters, trailing dots and device names such as `CON`,
  which get a `_` in front; on Linux `/`, control characters and a leading dot), cut to 60 characters (and 180 bytes)
  to keep paths short. Names that would be the same, ignoring case on every platform, are numbered: `Home`,
  `Home (2)`. A link keeps its name, and its number, as long as that is still a name for its configuration.
- The folder is PingTracer's: links and shortcuts in it that are not the ones wanted are removed. Anything else put
  there is left alone, and its name is not used. Programs that walk the data folder (backups, size counts) may follow
  the links and see each file twice; PingTracer's own walks do not.

- **Retention is measured in monitoring time**, not calendar time. A day file is deleted once the newer data adds up to
  the retention period. A configuration that was stopped for a year still has its last month of full-resolution data.
  The summary tiers are measured in calendar time.
- **Old files are deleted whole.** A 1-minute file is deleted only once it is entirely older than 31 days, and only once
  its days have been rolled up. A 15-minute file is deleted once it is entirely older than 366 days. The 1-hour file is
  never deleted. So a 1-minute file can hold up to about two months, and a 15-minute file up to two years.
- **The 1-hour tier is one file**, however many years it holds (about 0.6 MB a year for 10 hop series). Pruning needs
  whole files, which is why the 1-minute and 15-minute tiers have a file per month or year; the 1-hour tier keeps
  everything, so it needs no more than one. One file is no riskier than many: every frame is checked on its own, damage
  costs only the frames it touches, appends never rewrite what is there, and a damaged file header is repaired from
  the frames (see "Fault tolerance"). It also keeps the file count bounded and makes opening a little faster.
- **File count per configuration** in steady state: one day file per day with data within retention (8 at the default
  of 7 days), 1 or 2 one-minute files, 1 or 2 fifteen-minute files, and the 1-hour file: at most 13 with the default
  retention, however long the configuration has been monitoring.

Measured on the user's data (December 2026), converting from version 4 to version 5 in 3.0.0-a4. Converting to version
6 changed the sizes by less than 1% (see "Converting older data"):

| Configuration | Pings | v4 files | v4 size | v5 files | v5 size | Conversion time |
|---|---|---|---|---|---|---|
| www.google.com ipv6 (traceroute, 28 days) | 44.9 million | 85 | 32.9 MB | 32 | 30.8 MB | 9.4 s |
| www.google.com ipv4 (traceroute, 20 days) | 27.3 million | 69 | 19.9 MB | 24 | 18.6 MB | 6.2 s |
| switches (13 hosts, 16 days) | 27.2 million | 584 | 28.4 MB | 19 | 19.5 MB | 5.9 s |
| chrome.exe (process monitoring, 2 days) | 61,044 | 475 | 0.2 MB | 6 | 0.1 MB | 0.2 s |
| All 8 configurations | | 1,229 | | 102 | | |

Every ping was counted before and after (`real_data_conversion` below).

## Slots

A configuration's graph is a stack of **slots**, numbered from 1. A slot holds **rows**: a traced route has a row per
hop (row n for TTL n), and a host pinged directly has one row, row 1. A slot's **occupant** is the host it pings: an
entry of the host list, or an address a monitored program uses. The occupant, its mode, its address, and the addresses
answering each row can all change; the slot and row numbers do not. Everything saved is kept by slot and row, so the
graph continues across those changes.

| Configuration | Slots |
|---|---|
| One host | Slot 1. With traceroute on, its rows are hops 1, 2, 3…; with it off, the host is row 1. |
| Several hosts | The nth host of the list (duplicates removed) is in slot n. |
| A monitored program | A host that the program starts to use takes the slot it had last, if no other host has had it since (after a restart), else the lowest free slot. When it is let go (unused for 60 seconds), its slot is free for the next host. With traceroute on, each slot is a traceroute of its own. |

An edit to a running configuration that changes what it pings (its hosts, the program, traceroute, IPv4 preference,
reverse DNS, or the event log file) restarts it at once (`run_identity` in `hub.rs`), and the slots are assigned again
by these rules. So:

- **Host changed:** same slot, new occupant. Its rows continue, and a mark in the graph shows the change.
- **Traceroute turned off:** row 1 of slot 1 continues with the host. Rows 2 and up end.
- **Traceroute turned on:** slot 1 grows rows as hops answer.
- **Hosts added, removed or reordered:** each slot takes the host now at its position. Slots past the end of the list
  end.
- **List to program, or back:** the same, starting from slot 1.

A slot that ends keeps its history, and the graphs draw it wherever its data is in view; it disappears when its data
leaves the view. A list's slots past its length, and a program's slots not in use, are drawn only that way. The
number of slots is bounded by the longest list the configuration has had, or for a program by the most hosts pinged
at once (`MAX_PROCESS_TARGETS`, 20).

- **The occupant change.** When a slot's occupant changes, the slot records a **host event** (route event kind 4, see
  "Shared parts"), and its route tracking and destination hop start over. The graphs draw the event as a line across
  the slot's rows, like a route change. A change made by editing the configuration is marked as such: it is drawn as
  a solid, stronger line, so the history shows when the configuration was changed. A program's host coming or going
  is drawn as a route change is.
- **In memory** a slot is a `MonitoringSession` (`session.rs`). It keeps a list of its occupants and when each
  began (at most 1,000; when loaded, those of the host events kept, 31 days), so the graphs can name the host at any
  time in view, and so the writer can split its records by occupant.

## Size

The size study (`cargo test --release storage::study -- --ignored --nocapture`) encodes a day of one hop pinged every
second through the real encoders. Bytes per hop per day:

| Case | Full resolution | 1 minute | 15 minutes | 1 hour |
|---|---|---|---|---|
| Quiet link | 89,880 | 3,222 | 195 | 72 |
| Route flapping between 2 addresses on every ping | 94,022 | 3,640 | 262 | 102 |
| A new address on every ping (worse than any real route) | 1,117,321 | 11,435 | 807 | 228 |
| 5% loss with latency spikes | 202,522 | 7,838 | 436 | 132 |
| Real: www.google.com ipv6 | 139,409 | 6,583 | 404 | 133 |
| Real: www.google.com ipv4 | 153,841 | 7,490 | 458 | 164 |
| Real: switches | 178,814 | 5,813 | 291 | 119 |

Summaries do not grow with route changes. A summary bucket keeps only the address that answered most of its pings,
plus how many replies came from other addresses. Even the address-every-ping case is bounded: each bucket names one
address. Route events (address changes) are saved apart, in event frames of the 1-minute files, and are deleted with
them after 31 days.

Summaries of 100 hop series (for example 10 traceroutes of 10 hops), pinged every second:

| | After 1 year | After 10 years |
|---|---|---|
| Real data | 33 to 46 MB | 72 to 100 MB |
| Flapping on every ping | 25 MB | 58 MB |
| New address on every ping | 73 MB | 148 MB |

The 1-minute and 15-minute tiers stop growing after their keep periods (about 20 MB and 15 MB for 100 real hop series).
After that, only the 1-hour tier grows: about 5 MB a year per 100 hop series.

## Memory

A session keeps its records in memory only from its **disk floor** on (see "Saving"). The floor moves to each
15-minute mark as the 1-minute summaries for it are written. Memory holds at most about 15 minutes plus the flush
interval, and records are freed in blocks (`hop_series.rs`).

Measured with the same three configurations running (December 2026, release build): 12 to 33 MB private memory without
a window, against 923 MB for 3.0.0-a3. With the window open the process uses about 100 MB, which is the window's own
baseline. Converting the version 4 data at the first start briefly needed about 200 MB.

The disk is read through one cache of decoded frames, shared by all configurations and limited to 24 MB. Besides
that, each configuration holds an index of its files' frames (about 50 bytes per frame), its hosts' descriptions and
its route events from the last 31 days.

- **Wide columns use totals.** When a summary frame lies within one column (a daily 1-hour frame, in columns of a day
  or more), a query needs only its buckets added up per series. The cache keeps those totals instead of the decoded
  frame: about 50 bytes per series, against about 1 KB, so 25 years of daily frames for several configurations fit.
- **Decoding in parallel.** A query about to read 64 or more summary frames that the cache lacks decodes them on up
  to 8 threads first. One store does this for one query at a time, so the queries of a configuration's other hosts
  find them cached.
- **Concurrent queries.** The hub answers up to 8 queries at once.

Measured on 25 years of artificial data for three configurations (30 hop series): opening the configurations takes
40–47 ms each. A query over all 25 years in week-wide columns takes 13–16 ms from the cache. The first view at that
zoom, all three graphs together, appeared within 233 ms. At finer zoom levels a whole window of graphs fills in
20–30 ms.

## The container

All integers are little-endian. A file is an 8-byte header followed by frames:

```text
File header:  "PTRC"  u16 version (6)  u8 kind (1 = full-resolution day file, 2 = summary file)  u8 0

Frame:
  offset size
   0     4   sync      A5 5A 46 72
   4     1   type      0x01 info, 0x02 catalog, 0x10 full resolution, 0x20 summary, 0x30 route events
   5     1   flags     bit 0: the payload is Brotli-compressed; other bits 0
   6     2   reserved  0
   8     4   length    of the stored payload (at most 16 MiB)
  12     8   from      start of the time the frame covers (Unix ms, i64)
  20     8   to        end of that time, exclusive
  28     4   CRC-32C (Castagnoli) of bytes 0..28
  32     n   payload
  32+n   4   CRC-32C of the stored payload
```

- **Frames are only appended.** No byte of a file changes once written, but for the repair of a damaged file header
  (below), which writes the 8 bytes the header had.
- **Every frame stands alone.** It names the hosts and addresses it refers to in its own tables, so any one frame can
  be read without the rest of its file.
- **Compression.** Full-resolution payloads use Brotli quality 5. Summary and event payloads use quality 9. Info
  frames are never compressed, so a file's description can be read without Brotli. A payload is stored uncompressed if
  compression would not make it smaller.
- **Decompressed payloads** are limited to 64 MiB.

### Writing and reading a file

- **Reading.** Frames are read in order. A frame whose header check fails, whose length runs past the end of the file,
  or whose payload check fails is skipped. The reader then looks for the next sync marker after the frame's first byte
  and goes on from there. So damage costs only the frames it touches.
- **Appending.** Before the first append, the writer scans the file. Anything after the last good frame is cut off: an
  incomplete frame left by a crash, or bytes that are no frame. Each frame goes out in one write and is flushed to disk
  (`sync_data`). If the write fails, the file is cut back to where the frame began.
- **New files** are written to `<name>.tmp`, flushed, then renamed into place, so a file never exists without its
  header and info frame.
- **A file of a newer version** (version above 6) is never written to, moved or deleted. Its data is not shown.
- **A file whose header cannot be read** is still read if its frames check: at least one frame's payload checksum
  must be right. Frames of this format at a name of this version mean a version 6 file, since a new version must use
  new names (see "Changing the format"). The header is written again before the next append. A header that reads as
  a newer version is treated as one. A file with no frame that checks is renamed `<name>.damaged` and left for the
  user. PingTracer reports either case in the log.

### Payloads

Every payload starts with a format byte (2; version 5 files have 1, read only to convert them). A reader that meets
another value skips the frame and treats it like a damaged one (see "Changing the format").

- **Varint:** unsigned LEB128.
- **Zigzag** maps signed numbers to unsigned ones, so that small negative values stay short.
- **String:** a u16 length, then UTF-8.
- **Address:** a u8 length (4 or 16), then the bytes.

#### Shared parts

```text
host:         varint slot (1 and up)
              string key (the host entry, trimmed and lower-cased; or the address, in process monitoring)
              u8 mode (1 traceroute, 2 direct)
              string display name
              i32 interval ms   i32 timeout ms
              u8 destination hop (0 if unknown, and in direct mode)
              varint n, n addresses: every address the name has resolved to, the current one last (at most 255)
              varint n, n bytes: the TTLs that have ever answered, ascending
hosts:        varint n, n hosts
addresses:    varint n, n of (address, string reverse DNS name or "")
address ref:  varint, 0 for none, else the address table index + 1
host ref:     varint index into the hosts table
events:       varint n, n of: host ref, varint zigzag(time - from), u8 kind, u8 ttl,
              varint value, u8 initial (1 when the event was the first answer, not a change)
```

Event kinds and their values:

| Kind | Event | ttl | value |
|---|---|---|---|
| 1 | Another address answered a hop | the hop | an address ref |
| 2 | The destination hop changed | 0 | the previous destination hop (0 if unknown) |
| 3 | The host name resolved to another address, pinged from then on | 0 | an address ref |
| 4 | Another host took the slot (or the same host in the other mode): the event's host is the new occupant | 0 | 1 if the change was made by editing the configuration, else 0 |
| 5 | The ping interval in effect changed, or a run began; always marked initial | 0 | the interval in milliseconds |

Interval events tell the graph when each ping was due, so that a longer wait after the interval was raised is not
drawn as missing pings. A session records one when a run begins (unless the interval is the one last recorded) and
when its interval changes; trimming old data from memory keeps the one still in effect.
Where none is known (data saved before version 3.0.0-a5 recorded them, or older than the route events kept), the
graph judges a wait from the spacing of the pings around it.

A host is identified by its slot, key and mode: one that was in two slots has a description in each. Event kinds a
reader does not know are skipped.

#### Info (0x01): the first frame of every file

```text
format, string configuration GUID, string configuration name, varint bucket ms (0 in a day file),
string writer ("PingTracer 3.0.0-a5")
```

The frame's `from` and `to` are the period the file is for: the local day, the UTC month, the UTC year, or for the
1-hour file all time (the smallest and largest i64).

#### Catalog (0x02)

```text
format, varint n, n of (host, i64 last seen in Unix ms)
```

Written to the current 1-minute file when a host is new to a slot or its description changes, listing only those
hosts. The
destination hop does not count as a change: it can change with every route change, and the data frames record it.
Each summary file starts with a copy of the whole catalog when it is made. The rollup adds one to the 15-minute and
1-hour files only for hosts whose description those files do not have yet, so a host that never changes is described
once per file. The newest catalog in any file wins for each host, and the targets and answering hops of all of them
are kept. Catalogs are how PingTracer knows the slots of a configuration, and their hosts, without reading its data.

The last-seen time is when the host last had data, as far as the writer knew. Catalogs are not rewritten to keep it
current. When a configuration is loaded, `ConfigStore::slots_seen` reads the newest data frames instead: newest first,
each stretch of time from its coarsest tier (one 1-hour frame a day once rolled up), until each slot is found. The
newest frame with data in a slot gives its last host, that host's last-seen time and its current description. That is
usually one frame. The slot's earlier hosts, within the event period, come from its host events.

#### Full resolution (0x10)

```text
format, hosts, addresses, events
varint n series, each:
  host ref, u8 ttl, varint pings
  varint zigzag(first time - from)
  pings × varint zigzag(second difference of the times)    (0 for steady pinging)
  pings × varint zigzag(difference of rtt code)             (rtt code: 0 lost, else rtt + 1)
  pings × address ref                                       (0 for a lost ping)
```

One series per host and row: the TTL sent in a traceroute, and 1 for a host pinged directly (the TTL actually sent is
128). Times are when each ping was sent.

#### Summary (0x20)

```text
format, varint bucket ms, hosts, addresses
varint n series, each:
  host ref, u8 ttl, varint buckets
  buckets × varint zigzag(index gap)        (bucket index = floor(time / bucket ms); gap from the previous index + 1,
                                             starting at floor(from / bucket ms))
  buckets × varint n         (pings completed: replies and losses)
  buckets × varint lost
  for buckets with replies:  varint zigzag(min - previous min)
                             varint max - min
                             varint sum - min × replies
                             address ref (the majority address)
                             varint replies - votes (0 when one address answered every reply)
```

A bucket covers `[index × bucket ms, (index + 1) × bucket ms)`, clipped to the frame's range. Only buckets with pings
are stored. The statistics merge exactly, except for the address: `stats.rs` keeps the Boyer-Moore majority candidate
and its votes. Merged buckets therefore find the address that answered more than half of the replies whenever one did,
and `votes < replies` tells that more than one address answered.

#### Route events (0x30)

```text
format, hosts, addresses, events
```

Full-resolution frames carry their own events. Event frames go into the 1-minute files, so that the event log
reaches back 31 days. Older events are not kept.

## Coverage

A data frame's `[from, to)` says that it holds **everything** the configuration recorded in that range, for the hosts
it lists. A frame is written even when it holds no pings, because its range also tells that the configuration was
monitoring then. The union of a tier's ranges is its **coverage**:

- the graphs show the time between runs as gaps, using the coverage;
- the rollup knows what is complete;
- retention counts monitoring time from it;
- the next run starts saving after its end, even if the clock was set back.

Frames of one tier are not supposed to overlap. They can when a write is retried after an error that left the first
attempt in the file, when conversion is interrupted and run again, or when the clock is set back. Readers resolve
overlaps the same way everywhere:

1. Sort the tier's frames by `from` ascending, then `to` descending, then file position descending (the later write
   first).
2. Take each frame unless it starts before the end of the last frame taken.

So a frame that contains others replaces them, and nothing is counted twice. `duplicate_and_overlapping_frames_count_once`
tests this.

## Saving

There is one `RunWriter` for each run of a configuration, holding all of its sessions (slots).

- **Flushes.** At each flush, every completed ping that can no longer change is written as one full-resolution frame
  for all slots. Frames are split at local midnight, because day files are local days.
- **Occupant changes.** A slot's records are split at each change of occupant within the flush, and each part is
  written under the host that had the slot then (`descriptor_at` and `occupant_changes_after` in `session.rs`). The
  1-minute summaries are split the same way, so a bucket in which the occupant changed has a part for each host; the
  graph query merges them.
- **What "settled" means.** A ping is settled once it is older than now minus (the longest ping timeout still pending
  + 2 seconds). This is the point where the reply listener has stopped listening. The late-replies feature in
  `docs/TODO.md` must keep this true by waiting for its longer timeout here.
- **The frame's range** runs from the end of the previous one to that point. Records from before the run's start are
  dropped (`clock_set_back` tests this).
- **1-minute summaries.** When a frame crosses a 15-minute mark (UTC), the writer makes a frame of 1-minute summaries
  for those 15 minutes from the records in memory, and writes it to the 1-minute file. The sessions' **disk floor** then
  moves to that mark: from then on the disk answers for times before the floor and memory for times after it. Memory
  before the floor is freed.
- **Route events** are queued by a listener on each session, and written with the frame that covers their time.
- **Failures.** A frame that fails to be written (full disk, permissions, a file locked by a backup program) is kept
  and retried at the next flush. Its floor does not move meanwhile, so memory keeps the data and the graphs still show
  it. Repeated failures are logged once per kind.
- **Stopping.** When monitoring stops, a final flush writes everything up to the end, including a partial 1-minute
  frame. If that succeeds, the sessions' floors move to the end, and the sessions hold no records.
- **Removed hosts.** A program's host that is let go is written to the end, and its slot freed.

### Without saving

While saving is off (the default), nothing is written to the disk, and everything else works the same. The writer runs as
described above, but the configuration's `ConfigStore` puts the frames in files in memory (`MemFile` in `frame.rs`)
instead of the data directory. So the graphs have the same summaries, and the full resolution takes one or two bytes a
ping, as on disk, instead of the 8 bytes of a record.

- **Kept:** full resolution for the time set in Settings (`memoryRetentionSeconds`, 1 day by default, for every
  configuration), discarded frame by frame rather than by whole days; summaries for as long as on disk. All of it is lost
  when PingTracer closes.
- **Not unloaded:** a configuration that is stopped and not viewed keeps its data while any of it is only in memory.
- **Files on disk** from when saving was on are neither read (unless they were loaded already), added to nor deleted.
- **Turning saving on** writes everything in memory to the files, whether the configuration is running (the run lock is
  held) or not (it is taken for this), and then loads what was on disk before. What cannot be written stays in memory, and
  is tried again every minute while running.
- **Turning saving off** sends the frames to memory from then on. What was saved stays on disk, and is still shown until
  the configuration's data is unloaded.

### Rollup

The rollup makes the 15-minute and 1-hour summaries for each complete UTC day, one hour after it ends. It is checked
after converting version 4 data, when monitoring starts, and every minute while running, together with retention. It reads the day's 1-minute frames. Where those are missing or cannot be read, it uses the
full-resolution frames instead.

For each contiguous piece of coverage in the day not yet covered by the tier, it writes one frame. The frame is
written even if empty, for coverage. After it comes a catalog of the piece's hosts that the tier's files do not
describe as they are now, if there are any (see "Catalog"). Rollup output is fully determined
by its input, so a rollup interrupted and done again produces the same frames, and the overlap rule discards the
duplicates.

### Recovery

At each run start, full-resolution data from the last 31 days that has no 1-minute coverage gets 1-minute frames made
from it. That happens after a crash between the two writes, or when a 1-minute frame was damaged.

## Reading

### Graph queries

A query asks for one slot's statistics in columns of a given width, from the time before the session's floor. Each
frame's series of every host in that slot are merged into the slot's rows.
`ConfigStore::query` tries the tiers in an order chosen by the column width:

| Column width | Order |
|---|---|
| under 1 minute | full resolution, 1 minute, 15 minutes, 1 hour |
| under 15 minutes | 1 minute, 15 minutes, 1 hour |
| under 1 hour | 15 minutes, 1 minute, 1 hour |
| 1 hour and over | 1 hour, 15 minutes, 1 minute |

Each tier answers only for time that it covers and that no earlier tier answered.

- **Narrow items.** A ping, or a summary bucket no wider than a column, goes into the column that holds its middle.
- **Wide buckets.** A bucket wider than the columns goes into every column whose middle it holds. The graph then
  shows the bucket's statistics at the resolution there is.
- **Damaged frames.** A frame that cannot be decoded answers for nothing, so the next tier answers for its time.
  Damage shows as lower resolution, not as a gap.

`saved_data_answers_like_memory` checks the results against the same data held in memory, for column widths from 1
second to 1 day.

### Opening a day file on its own

History can open one day file (`day_file.rs`). Each of its slots becomes a read-only session. Version 4 files still
open as before.

### Another instance

Two PingTracer instances never run the same configuration at once (`running.lock`). An instance that only views it
notices when its files change (`is_stale`) and re-reads its index.

## Converting older data

Older data is converted when a configuration is first loaded by a newer version, with its run lock held. Both
conversions write version 6 frames, read them back, compare the ping counts of every tier, and only then delete the
old files. A conversion that fails keeps the old files and runs again at the next load; the frames written the first
time are discarded by the overlap rule (`interrupted_conversion_resumes` tests this).

### Slots for data that had none

Versions 4 and 5 kept data by host, so the conversion works out the slots (`SlotPlan` in `convert.rs`). It finds when
each host had data, joining breaks shorter than 60 seconds. Then, in the order the hosts started:

1. A host of the configuration's current list takes its place in the list, if no other host had that slot then.
2. Any other host takes the lowest slot that no other host had then.
3. A monitored program's hosts share at most 20 slots; past that, a host shares the slot that frees soonest.

This gives a traced route slot 1 whatever its host was, the hosts of a list the slots the list gives them, and a
program's hosts the slots they would have had. A host event is written at each change of a slot's host, marked as a
configuration change in a list configuration and not in a program's. Direct pings move from TTL 0 to row 1.

### Version 5 (3.0.0-a4)

`convert.rs` reads every version 5 frame (`.ptrc` day files and `.pts` summary files) twice: once to find each
host's times, from the finest tier that covers each time, and once to convert. It writes each frame with the same time
range, converting the frames of a tier on up to 16 threads and appending each file's frames together. Measured on the
user's data (December 2026, release build, 32 threads):

| Configuration | Pings | Size before | Size after | Time |
|---|---|---|---|---|
| www.google.com ipv4 (traceroute) | 46.3 million | 32.0 MB | 31.9 MB | 3.0 s |
| switches (13 hosts) | 28.8 million | 21.0 MB | 21.0 MB | 1.9 s |
| www.google.com ipv6 (traceroute) | 28.6 million | 19.8 MB | 19.8 MB | 2.1 s |
| chrome.exe (process monitoring, 474 version 4 files, into 20 slots) | 61,044 | 0.2 MB | 0.1 MB | 0.3 s |

Of the 3.0 s, finding the hosts' times takes about 0.6 s, converting the frames (decoding, then encoding and Brotli
compression, in parallel) about 1.5 s, and reading back and counting about 0.5 s; the rest is writing. Appending each
frame with its own flush to disk had cost another 1.7 s. Configurations load in parallel, so the first start takes
about as long as the largest one.

### Version 4

`migrate.rs` converts a configuration's version 4 segment files one local day at a time:

1. Load the day's segments and merge them by host.
2. The coverage is each segment's start-to-end range. Segments of one run are joined.
3. Write the day's full-resolution and 1-minute frames in 15-minute pieces, and its event frames, with the hosts in
   the slots of the plan above (made from every segment's time range first).
4. Read the frames back and compare the ping counts.
5. Only then, delete the day's version 4 files.

At the end it writes a catalog. Version 4 files that cannot be read are left in place and reported.

## Fault tolerance

What each kind of failure costs:

| Failure | Result | Test |
|---|---|---|
| Crash or power loss while appending | The incomplete frame at the end is cut off at the next append; the data in it is in memory no longer, so up to one flush interval is lost | `crash_and_recover` |
| Crash between the full-resolution and 1-minute writes | The 1-minute frames are rebuilt from full resolution at the next start | `crash_and_recover` |
| Write error, full disk | Retried each flush; data stays in memory meanwhile | `write_failures_are_retried` |
| Damaged bytes anywhere in a file | Only the frames they touch are lost; other tiers answer for that time | `damage_only_removes_frames` |
| Truncated file | Frames before the cut are kept | `truncated_summary_files` |
| Frames duplicated or overlapping | Counted once | `duplicate_and_overlapping_frames_count_once` |
| Clock set back | Saving resumes after the end of the saved data | `clock_set_back` |
| Damaged file header | Recognized by its frames (at least one must check) and repaired in place when next appended to; nothing is lost. A header that reads as a newer version is left alone | `a_damaged_header_is_repaired_when_frames_check` |
| Not a PingTracer file at a data file's name | Renamed `.damaged`; a new file takes its place | `a_file_with_a_damaged_header_is_moved_aside` |
| Interrupted conversion | Resumes; nothing is counted twice | `interrupted_conversion_resumes` |
| Another instance ran the configuration | The index is re-read | `another_instance_makes_it_stale` |

Other tests:

- `years_of_summaries`: three years of artificial data through the rollup and retention.
- `full_resolution_retention`: deleting by monitoring time.
- `summaries_are_found_after_full_resolution_files_come_and_go`: a new day's file, or a deleted one, does not lose track of
  the summary files after it.
- `stop_and_start_reuse_files`: runs share files.
- `removed_hosts_are_let_go`.
- `memory_tests.rs`: data kept in memory while saving is off, over fifteen months (until every kind of summary has taken
  over from the one before) and at full rate for four days; switching saving on and off at random, with stops, pauses and
  a failing disk; and that data saved later is the same, frame by frame, as data saved all along.
- `load_opens_sessions_from_the_catalog` and `day_files_open_on_their_own`.
- `last_seen_comes_from_the_data`: catalogs are written once, and the data tells when hosts were last seen.
- `converts_version_4`, `converts_version_5` and `converts_version_4_hosts_into_slots`: every ping is kept, in the
  slot and row it belongs in.
- `a_changed_host_continues_the_slot`: issue 79's case, in memory and reopened from disk.
- The slot plan's unit tests in `convert.rs`: a changed host keeps the slot, a list gets slots in its order, a
  program's hosts reuse free slots and share them past the limit.
- Unit tests of every encoding, with fuzzed and truncated input: `frame.rs`, `codec.rs`, `stats.rs`.

The ignored test `real_data_conversion` converts a copy of a real data folder and checks that every ping is there
afterwards. Set `PT_DATA` to a `data` folder; the test copies it first, and takes the configurations' host lists from
the `hosts.cfg` next to it:

```text
cargo test --release storage::tests::real_data_conversion -- --ignored --nocapture
```

## Changing the format

These files are archives that later versions must read. The rules:

- **Never change the meaning of existing bytes.** Version 6 files will be read as they are, forever.
- **Or convert, once.** While PingTracer 3 is in alpha, a change that would otherwise leave two ways to read the same
  data may instead convert the files, as version 6 did with version 5 (the files' meaning changed: hosts became
  slots). That keeps one read path. A conversion must count every ping before deleting anything, and older versions
  cannot read the converted files.
- **New kinds of data get a new frame type.** Readers skip frame types they do not know. A new tier gets new file
  names; readers ignore names they do not parse.
- **Changes to an existing payload get a new format byte.** A reader skips a payload of a format it does not know, as
  if damaged. The other tiers then answer for its time, so an older version still shows lower-resolution graphs.
  A writer must keep writing the old format where an older reader needs to read the file, or accept that older
  versions lose that frame.
- **The container itself changes only with a new file version** (the u16 in the file header), and files of a new
  version must get new names (another extension). Older programs leave such files alone, but they would also stop
  saving to a file whose name they write to.
- **Keep periods and bucket widths are fixed.** The rollup and the query order assume them. Changing them means new
  tiers with new file names, alongside the old ones.
