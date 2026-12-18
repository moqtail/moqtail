# dashboard

## 0.2.1

### Patch Changes

- [#524](https://github.com/moqtail/moqtail/pull/524) [`0fd056e`](https://github.com/moqtail/moqtail/commit/0fd056ebbc0c8be3a1087b5b7bb1844d4c7deb5a) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Add `<moqtail-canvas>` to `moqtail/player/component`.

  - `<moqtail-canvas>` (`MOQtailCanvasElement`, on `MOQtailCanvasAdapter`) plays live streams, LOC included, on a `<canvas>` through the `Playout` sink. It takes the same `src`, `source` and attributes as `<moqtail-video>`, and reads its playback state and events from the sink. With a player worker, each load after the first draws on a copy of the canvas put in its place.
  - `defineMOQtailElements(prefix = 'moqtail')` registers both elements and replaces `defineMOQtailVideo()`.
  - `MediaSinkElement` has an optional `setVolume()`. The `Playout` sink implements it, and fires `play` and `ratechange`.
  - `MOQtailPlayer.sink()` also takes an element typed as a video or a canvas, and picks the sink by its type.
  - The client app's Use Canvas option is now Prefer LOC, on by default: it plays on `<moqtail-canvas>` and falls back to `<moqtail-video>` when the canvas can't play the source.

## 0.2.0

### Minor Changes

- [#477](https://github.com/moqtail/moqtail/pull/477) [`118c7a7`](https://github.com/moqtail/moqtail/commit/118c7a7088c4407a21abc9c68836fded1d388e5c) Thanks [@zafergurel](https://github.com/zafergurel)! - A web dashboard for one or more relays' `/api/v1`: overview with live charts and the relay's `api.meta` values, connections with their message timeline, tracks with fan-out and cache, latency and slowlog, upstreams, cluster peer links and the routes advertised to each peer, zones, live events, and the operator actions. `appsettings.js` next to `index.html` sets the relays per host, as in the meet app; with `relay` set, the dashboard shows that relay only. A track page plays its namespace's media when the namespace has a catalog track, loading the player only on request; the relay's MoQ address is set per relay in Settings or as `moqUrl` in `appsettings.js`. The message timeline shows data streams cut short, FINs per track, how the connection closed, and when the trace was truncated.
