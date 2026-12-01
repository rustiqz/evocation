# Trace fixtures for `web/model.test.mjs`

Real traces from the CLI, one JSON entry per line. Rebuild them with:

```
evocation run --app lock-service --variant buggy --seed 11 --trace web/fixtures/lock-service-buggy-11.jsonl
evocation run --app raft-kv --variant correct --seed 1 --trace web/fixtures/raft-kv-correct-1.jsonl
evocation run --app lock-service --variant buggy --seed 11 --swarm --trace web/fixtures/lock-service-buggy-11-swarm.jsonl
evocation run --app raft-kv --variant amnesia --seed 11 --swarm --trace web/fixtures/raft-kv-amnesia-11-swarm.jsonl
```

| File | Entries | Trace hash | Outcome |
|---|---|---|---|
| `lock-service-buggy-11.jsonl` | 1563 | `9d7181b323e073f3` | violation of no-stale-write at 4.729088 s |
| `raft-kv-correct-1.jsonl` | 6178 | `57a470604bb08ca7` | completed |
| `lock-service-buggy-11-swarm.jsonl` | 2083 | `85c13bae2982911d` | completed |
| `raft-kv-amnesia-11-swarm.jsonl` | 3057 | `37a4299f62c39b74` | completed |

The two swarm traces are there for message pairing: a drop that does not hit
the oldest message on its link, and requests from several clients to one
node. Pairing a drop with the oldest message on its link, with all clients
as one endpoint, mispaired 1 and 19 of their deliveries.

If an app's behaviour changes, the hashes change: rebuild the fixtures and
re-read the times the tests check against the new traces.
