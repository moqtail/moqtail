---
'client': minor
'moqtail-rs': patch
---

The test client has two subcommands. `client run <command>` runs the commands `--command` used to pick, with the same flags (`client run publish --interval 10`); `--command`/`-c` is gone. `client perf` load tests a relay: it publishes timestamped tracks and forks worker processes that hold the subscriber sessions and report through shared memory. Set `--subscribers`, `--ramp`, `--bitrate`, `--publishers`, `--interval` and `--workers`; in a terminal a live view shows errors, throughput against the expected rate and latency, plots subscribers and throughput over time, and keys change subscribers, ramp and bitrate while it runs. `--no-tui` runs it static, and `--report` writes the summary as JSON. A session counts as errored when it logs a warning or an error, fails to connect, receives nothing for 5 seconds (or three object intervals, if longer) or ends early. It replaces the subscribe load options (`--sessions`, `--ramp`, `--report`) and the `scripts/perf-*` scripts. Publish also takes `--keyframe-size` and paces objects from when each was due, so the rate holds. A FETCH answer lists only the groups its range can hold. Subscribe no longer rejects datagrams whose group or object ID is 10000 or more.

`RecvDataStream`'s read task logs a closed stream at debug instead of as an error, logs other errors once, and keeps the span of the task that read the stream.
