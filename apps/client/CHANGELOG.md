# client

## 0.20.0

### Minor Changes

- [#522](https://github.com/moqtail/moqtail/pull/522) [`7f17155`](https://github.com/moqtail/moqtail/commit/7f17155f23d1795248093e0b8a800c0c339944ed) Thanks [@DenizUgur](https://github.com/DenizUgur)! - The test client has two subcommands. `client run <command>` runs the commands `--command` used to pick, with the same flags (`client run publish --interval 10`); `--command`/`-c` is gone. `client perf` load tests a relay: it publishes timestamped tracks and forks worker processes that hold the subscriber sessions and report through shared memory. Set `--subscribers`, `--ramp`, `--bitrate`, `--publishers`, `--interval` and `--workers`; in a terminal a live view shows errors, throughput against the expected rate and latency, plots subscribers and throughput over time, and keys change subscribers, ramp and bitrate while it runs. `--no-tui` runs it static, and `--report` writes the summary as JSON. A session counts as errored when it logs a warning or an error, fails to connect, receives nothing for 5 seconds (or three object intervals, if longer) or ends early. It replaces the subscribe load options (`--sessions`, `--ramp`, `--report`) and the `scripts/perf-*` scripts. Publish also takes `--keyframe-size` and paces objects from when each was due, so the rate holds. A FETCH answer lists only the groups its range can hold. Subscribe no longer rejects datagrams whose group or object ID is 10000 or more.

  `RecvDataStream`'s read task logs a closed stream at debug instead of as an error, logs other errors once, and keeps the span of the task that read the stream.

### Patch Changes

- [`a1a7843`](https://github.com/moqtail/moqtail/commit/a1a7843b8a281c94d6da8378ad97cf3811691710) Thanks [@DenizUgur](https://github.com/DenizUgur)! - The test client answers a REQUEST_UPDATE on its PUBLISH, or on a SUBSCRIBE it serves, with REQUEST_OK carrying the Largest Object, or with REQUEST_ERROR when the update adds Range Filters. Before, it ignored the update, so a relay that holds its subscribers until the publisher answers, such as moqx, never sent them SUBSCRIBE_OK, and `perf` received no objects. Delivery still runs through the update.

## 0.19.0

### Minor Changes

- [#476](https://github.com/moqtail/moqtail/pull/476) [`09d667c`](https://github.com/moqtail/moqtail/commit/09d667c4932000dff4ba18eb0013b07469adecb9) Thanks [@zafergurel](https://github.com/zafergurel)! - React to GOAWAY instead of waiting for the relay to close the session. The Rust test client logs the GOAWAY's new session URI and timeout, stops its command and closes the session; subscribe and publish commands then reconnect to the new session URI and run again, and leave when none is given. The player leaves the session on GOAWAY and reopens it at the new session URI (or the current one when none is given), so players see `reconnecting` and `reconnected` as for a lost session.

- [#477](https://github.com/moqtail/moqtail/pull/477) [`118c7a7`](https://github.com/moqtail/moqtail/commit/118c7a7088c4407a21abc9c68836fded1d388e5c) Thanks [@zafergurel](https://github.com/zafergurel)! - Load-generation options for performance tests: `--timestamp` on publish, and `--sessions`, `--ramp`, `--duration` and `--report` on subscribe. `scripts/perf-compare.sh` uses them to compare relay builds.

- [#473](https://github.com/moqtail/moqtail/pull/473) [`94eb2d5`](https://github.com/moqtail/moqtail/commit/94eb2d59c8b25510af430d9ef103db235f83eb2a) Thanks [@zafergurel](https://github.com/zafergurel)! - qlog traces. Set `qlog_folder` in the relay config, or pass `--qlog-folder` to the client, to write one JSON-SEQ `.sqlog` file per connection in the MoQT qlog event format; unset, nothing is recorded. A trace holds a `moqt:control_message_created`/`_parsed` event (decoded message plus raw bytes) for every control message, a `moqt:subgroup_header_*`/`moqt:fetch_header_*` event for every data stream opened or accepted (one per stream, not per object), how each data stream ended (`moqtail:stream_end_created`/`_parsed`: FIN, RESET_STREAM or STOP_SENDING, with the error code) and why the connection closed (`moqtail:connection_closed`). The relay names its files `server_conn<id>.sqlog` and never overwrites an earlier trace: an id seen again after a restart gets a `_2`, `_3`, … suffix. `qlog_max_file_bytes` stops a file at about that size with a last `moqtail:trace_truncated` event; 0, the default, means no limit, and `qlog::init` takes it as a third argument. In debug builds the relay also writes a QUIC packet-level qlog per connection (`*_quic.sqlog`: packets sent, received and lost, RTT and congestion window). `scripts/qlog-summary.py <folder>` prints each connection's peer SETUP, requests with their responses, data streams per track and parse errors.

  The per-message hex dumps at INFO level are removed, and the relay logs to stdout only; it no longer writes a rolling `relay.log` into `log_folder`. `TransportWriteError` gains `Stopped(code)` for a stream the peer stopped with STOP_SENDING.

### Patch Changes

- [#491](https://github.com/moqtail/moqtail/pull/491) [`254f577`](https://github.com/moqtail/moqtail/commit/254f577fb2aa36847bc1e6ca6d0b265ad4fd835a) Thanks [@zafergurel](https://github.com/zafergurel)! - An Object carrying a Mandatory Track Property, other than a GREASE value, now makes its track malformed instead of being forwarded. The relay ends downstream subscriptions with PUBLISH_DONE MALFORMED_TRACK and cancels the upstream request, whether it subscribed to the track or the publisher pushed it with PUBLISH, for subgroup streams and datagrams alike, withdraws a pushed track's route from cluster peers, and refuses a later PUBLISH of that track from the same session with MALFORMED_TRACK. `ParseError::MalformedTrack` marks such errors. A GREASE value in the Mandatory Track Property range is an ordinary unknown property, on a track as on an Object, so a PUBLISH, SUBSCRIBE_OK or FETCH_OK carrying one is no longer refused. The test client still sends a property in that range when `--object-property` asks for one. The test client stops delivering when its PUBLISH or a SUBSCRIBE it serves is cancelled by a stream reset, and keeps delivering through a FIN or a REQUEST_UPDATE; after a FIN it watches for STOP_SENDING, which `ControlStreamHandler::stopped` now reports.

## 0.18.0

### Patch Changes

- [#462](https://github.com/moqtail/moqtail/pull/462) [`a63df4e`](https://github.com/moqtail/moqtail/commit/a63df4e3aa1ae219bd2886bd3b888a64617d26be) Thanks [@zafergurel](https://github.com/zafergurel)! - fix a data stream reader that could miss its wakeup and wait forever

- [#462](https://github.com/moqtail/moqtail/pull/462) [`a63df4e`](https://github.com/moqtail/moqtail/commit/a63df4e3aa1ae219bd2886bd3b888a64617d26be) Thanks [@zafergurel](https://github.com/zafergurel)! - read PUBLISH_DONE on every subscription and finish once all have ended

## 0.17.0

### Minor Changes

- [#444](https://github.com/moqtail/moqtail/pull/444) [`8c71f44`](https://github.com/moqtail/moqtail/commit/8c71f447385902e7e9d35f15cddb0f276fbc7f75) Thanks [@zafergurel](https://github.com/zafergurel)! - Serve FETCH from the relay's cache whenever the cache accounts for every Object of a group, and fetch upstream only what it does not. The relay now creates a track for a FETCH of a track it does not have yet, keeps a track for its cached Objects after its upstream goes away, records which Objects are known not to exist (from End of Group and End of Track statuses, gap properties, a group's last datagram or subgroup stream, and what an upstream FETCH response passes over), and lets concurrent FETCHes of the same range share one upstream FETCH. A PUBLISH_DONE now waits for a track's datagrams to go quiet. Both libraries parse End of Timed-Out Range markers and hand End of Range markers to the application (`RecvDataStream::next_item` in moqtail-rs, an `onEndOfRange` handler in moqtail). The test client can publish groups that already exist at startup, reset streams, drop datagrams, send End of Group and End of Track objects, and cut or mark its FETCH responses.

## 0.16.0

### Minor Changes

- [#386](https://github.com/moqtail/moqtail/pull/386) [`d642d33`](https://github.com/moqtail/moqtail/commit/d642d335d1f0b0bc4d2020dc47416eaeb2b4a550) Thanks [@zafergurel](https://github.com/zafergurel)! - Switch tracks with the SWITCH_FROM parameter

  A SUBSCRIBE or REQUEST_UPDATE carrying SWITCH_FROM activates its own
  subscription and suspends the one it names, in place of the SWITCH message,
  which is gone. A hard switch stops the suspended subscription at the cutover; a
  soft switch lets it drain to the group before the new subscription's start, so
  the two are contiguous.

  The fill filter types — AbsoluteStartFill, AbsoluteRangeFill and the new
  RelativeStartFill — ask the publisher for the objects already published, which
  arrive on a fill fetch stream: a unidirectional stream beginning with a
  FETCH_HEADER that names the request which asked for the fill. FILL_PARAMETERS
  overrides the subscriber priority and group order that stream runs at.

  FETCH is a single message now. Fetch Type and Joining Fetch are gone, along with
  INVALID_JOINING_REQUEST_ID, whose codepoint INVALID_SWITCH takes over.

## 0.15.0

### Minor Changes

- [#391](https://github.com/moqtail/moqtail/pull/391) [`fbec509`](https://github.com/moqtail/moqtail/commit/fbec5094b0be8fbb1431801093d091444c331a53) - - Changes related to draft-18 compatibility
  - Added SSTS (Sender Side Track Switching) support, gated behind `--ssts-enable` since the setup option and the message parameter it uses are provisional on an unadopted draft. Also implements the default ABR algorithm and a backpressure based experimental algorithm. Algorithms live in the `moqtail-ssts` crate.
  - Rename warp to cmsf and make catalog version string
  - Refactor enums to use tryFrom for cleaner API
  - Keep a publication alive when the peer moves its Forward State, and report the move through onForwardStateChange
  - Tell onPeerPublishDone which request the PUBLISH_DONE ended
  - Fix(moqtail-ts): stop TerminationCode.tryFrom throwing on five valid enum values
  - Client: add a subscribe-namespace command, receive objects for the tracks SUBSCRIBE_TRACKS is handed, cancel a prefix subscription by resetting its request stream, and report REQUEST_ERROR with its code and reason
  - Handle malformed FETCH track on end client
  - Helper function to validate subgroup priority in FETCH
  - Check prior id gaps for malformed track
  - Relay: reset downstream FETCH on malformed upstream track
  - Relay: handle objects received before FETCH_OK
  - Relay: report stream closed for empty FETCHes

## 0.14.0

### Minor Changes

- [`0ca44e5`](https://github.com/moqtail/moqtail/commit/0ca44e59cf39ac97e73e465e80b64dba0302b2ba) Thanks [@zafergurel](https://github.com/zafergurel)! - Add raw QUIC transport support alongside WebTransport. `TransportConnection`/`TransportSendStream`/`TransportRecvStream` in moqtail-rs now wrap both wtransport and raw quinn behind one API, threaded through the relay and client stream handlers. The relay's QUIC listener demultiplexes WebTransport and raw-QUIC connections on the same UDP socket/port via ALPN, and the client connects over raw QUIC when given a `moqt://authority[/path]` server URL (carrying authority/path via CLIENT_SETUP parameters instead of HTTP CONNECT).

## 0.13.0

### Minor Changes

- [#145](https://github.com/moqtail/moqtail/pull/145) [`1b855cf`](https://github.com/moqtail/moqtail/commit/1b855cfece77cbade63f8263f485b8b5c7839134) Draft-16 compliance

## 0.11.0

### Minor Changes

- [#104](https://github.com/moqtail/moqtail/pull/104) [`a08c438`](https://github.com/moqtail/moqtail/commit/a08c4380f7a0abd25fcfa424ce3fbb5d90b4a977) Thanks [@zafergurel](https://github.com/zafergurel)! - Implements SWITCH message

## 0.9.0

### Minor Changes

- [#95](https://github.com/moqtail/moqtail/pull/95) [`5cd1a9e`](https://github.com/moqtail/moqtail/commit/5cd1a9ee3a04cb0a086c0873772d1ed8f85136d1) Thanks [@zafergurel](https://github.com/zafergurel)! - Add datagram support for publishing and subscribing to objects via QUIC datagrams

- [#92](https://github.com/moqtail/moqtail/pull/92) [`fa6c468`](https://github.com/moqtail/moqtail/commit/fa6c468ed5dc0dd8fb6a8ff2d07e063394cddeb5) Thanks [@DenizUgur](https://github.com/DenizUgur)! - update wtransport create

### Patch Changes

- [#96](https://github.com/moqtail/moqtail/pull/96) [`c94f626`](https://github.com/moqtail/moqtail/commit/c94f626cf320f18b6b042a6da971a6a2dc1108bd) Thanks [@fatih-alperen](https://github.com/fatih-alperen)! - Added support for TRACK_STATUS control messages

## 0.8.0

### Minor Changes

- [#74](https://github.com/moqtail/moqtail/pull/74) [`aa4ff01`](https://github.com/moqtail/moqtail/commit/aa4ff01d9c642de9f0d3fb5fdaaeb12d29abc8ee) Thanks [@zafergurel](https://github.com/zafergurel)! - Add auth token parameter as a setup parameter
