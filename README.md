# cairn

> **Note:** This is a security-testing project and may contain deliberate
> memory-safety bugs. Do not use it in production.

`cairn` is a small embedded key/value store for Rust, plus a rolling
time-window aggregator that rides on the same append stream. It is a single
crate with **no external dependencies** — the CRC, the hash, the skip list, the
bloom filter and the LRU cache are all hand-rolled and live in `src/`.

The store is log-structured: writes go to a write-ahead log and an in-memory
sorted buffer (the *memtable*); when the memtable fills it is sealed and flushed
to an immutable on-format **segment** of packed data blocks. Reads merge the
memtable with the live segments, newest sequence number winning. A background
`compact()` folds overlapping segments together and drops shadowed writes.

Alongside the store there is a `WindowRing`: a fixed-capacity ring of samples
that maintains rolling `count / sum / min / max / mean`, a bucketed histogram
and a coarse down-sampled view over the most recent span of a telemetry stream.
It shares the store's framing and checksum code but is otherwise independent —
you can use either half on its own.

## Layout

```
src/
  key, internalkey, value, record   the record model and its comparator
  codec, varint, checksum, hashx    the shared wire + hashing primitives
  wal, segment, block, footer       durable on-format storage
  arena, skiplist, memtable         the in-memory write buffer
  blockcache, cursor                cached decoded blocks and positioned reads
  manifest, version, recover        the live-segment set and open-time replay
  compact, mergeiter, checkpoint    merge, k-way iteration, durability barrier
  scan, snapshot, batch, keyrange   the read/write surface of the store
  store                             the top-level engine
  ring, window, aggregate           the telemetry ring and its rollups
  histogram, downsample, stats      window analytics and engine counters
  pretty, hexdump                   human-readable dumps for the CLI
```

## CLI

Because a store is an in-process value, the `kv` command runs a *script* of
operations against a fresh store in one invocation rather than persisting a
directory across runs:

```
cargo run -- version
cargo run -- kv script.txt          # put/get/del/scan/flush/compact/stats lines
cargo run -- window 100 0:12 10:40 20:8 ...   # feed (ts,value) samples, print rollups
cargo run -- hexdump some.bin       # hex + ASCII dump of a file
cargo run -- demo                   # a self-contained demonstration
```

A `kv` script is one command per line, e.g.:

```
put user:1 alice
put user:2 bob
flush
get user:1
scan user:
stats
```

## Status

`cairn` is a learning-grade engine: it is crash-consistent within a single
process via its write-ahead log, but it is not tuned for concurrency. It exists
to be small enough to read end to end.

## License

MIT. See [LICENSE](LICENSE).
