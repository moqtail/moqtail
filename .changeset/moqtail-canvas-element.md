---
'moqtail': minor
'client-js': patch
'dashboard': patch
---

Add `<moqtail-canvas>` to `moqtail/player/component`.

- `<moqtail-canvas>` (`MOQtailCanvasElement`, on `MOQtailCanvasAdapter`) plays live streams, LOC included, on a `<canvas>` through the `Playout` sink. It takes the same `src`, `source` and attributes as `<moqtail-video>`, and reads its playback state and events from the sink. With a player worker, each load after the first draws on a copy of the canvas put in its place.
- `defineMOQtailElements(prefix = 'moqtail')` registers both elements and replaces `defineMOQtailVideo()`.
- `MediaSinkElement` has an optional `setVolume()`. The `Playout` sink implements it, and fires `play` and `ratechange`.
- `MOQtailPlayer.sink()` also takes an element typed as a video or a canvas, and picks the sink by its type.
- The client app's Use Canvas option is now Prefer LOC, on by default: it plays on `<moqtail-canvas>` and falls back to `<moqtail-video>` when the canvas can't play the source.
