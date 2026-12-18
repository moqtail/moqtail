# client-js

## 0.2.4

### Patch Changes

- [#506](https://github.com/moqtail/moqtail/pull/506) [`3a43083`](https://github.com/moqtail/moqtail/commit/3a43083a7f10063612e8374358684d785b580791) Thanks [@DenizUgur](https://github.com/DenizUgur)! - add canvas rendering option to support LOC until it is integrated in the web component

- [#513](https://github.com/moqtail/moqtail/pull/513) [`af2bc0d`](https://github.com/moqtail/moqtail/commit/af2bc0de0f76ce75fd3b0c596ec20ac98ea524cd) Thanks [@zafergurel](https://github.com/zafergurel)! - The CMAF muxer releases each sample once its segment is out. mp4box kept every encoded frame twice for the life of the publisher, so a long-running publisher ran out of memory.

- [`52a29bb`](https://github.com/moqtail/moqtail/commit/52a29bba2f1c2388d16b48f4a7249205e27c0d80) Thanks [@DenizUgur](https://github.com/DenizUgur)! - The player follows draft-ietf-moq-cmsf-02. A `cmaf` track needs the fields CMSF 3.7.2 requires: every one needs `initRef`, video also `codec`, `bitrate` and `framerate`, and audio `codec`, `bitrate`, `samplerate` and `channelConfig`. A catalog with a `cmaf` track that lacks them is rejected. The `streamMapping` key of `packagingMetadata` is now read on `cmaf` tracks, and both the `group` and `object` mappings play. A track's `emsg` catalog field is typed on `CatalogTrack`; the event message boxes in the media are not read. The publisher in the demo client sends `draft-02` catalogs.

- [`926171a`](https://github.com/moqtail/moqtail/commit/926171a2356299d0455cae34001b0703910a1742) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Control messages, message parameters and setup options are plain data, coded by one table-driven codec: `MOQtailPlayer` is about 6 kB gzip smaller.

  - Messages are objects tagged by `kind` (`{ kind: 'subscribe', requestId, fullTrackName, parameters }`) instead of classes. Test a request's result with `isRequestError(result)` instead of `instanceof RequestError`. `reasonPhrase` and `errorReason` are strings.
  - `MessageParameters` is an object keyed by parameter (`{ forward: true, fillParameters: { locationFilter } }`) instead of an array of parameter classes. `subscribe`, `fetch`, `subscribeUpdate`, `publish` and the namespace calls take it as `parameters`.
  - `SetupOptions` is an object (`{ maxFilterRanges: 8n, moqtImplementation: 'app' }`) instead of a builder. Options of other types go in `extensions`.
  - `locationFilter(type, …)` builds a `LocationFilter`; `startLocation`, `endLocation`, `absoluteStart` and `fetchRange` are functions of one.
  - `ObjectDatagramType` and `SubgroupHeaderType` are numbers; their bit helpers are unchanged.

- [#524](https://github.com/moqtail/moqtail/pull/524) [`0fd056e`](https://github.com/moqtail/moqtail/commit/0fd056ebbc0c8be3a1087b5b7bb1844d4c7deb5a) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Add `<moqtail-canvas>` to `moqtail/player/component`.

  - `<moqtail-canvas>` (`MOQtailCanvasElement`, on `MOQtailCanvasAdapter`) plays live streams, LOC included, on a `<canvas>` through the `Playout` sink. It takes the same `src`, `source` and attributes as `<moqtail-video>`, and reads its playback state and events from the sink. With a player worker, each load after the first draws on a copy of the canvas put in its place.
  - `defineMOQtailElements(prefix = 'moqtail')` registers both elements and replaces `defineMOQtailVideo()`.
  - `MediaSinkElement` has an optional `setVolume()`. The `Playout` sink implements it, and fires `play` and `ratechange`.
  - `MOQtailPlayer.sink()` also takes an element typed as a video or a canvas, and picks the sink by its type.
  - The client app's Use Canvas option is now Prefer LOC, on by default: it plays on `<moqtail-canvas>` and falls back to `<moqtail-video>` when the canvas can't play the source.

- [#520](https://github.com/moqtail/moqtail/pull/520) [`3c233e4`](https://github.com/moqtail/moqtail/commit/3c233e457c08b7a98ed4e5a7411258733d59744e) Thanks [@cjpillsbury](https://github.com/cjpillsbury)! - `<moqtail-video>` is built on a Video.js v10 media adapter, so Video.js players for HTML and React can share the same MOQtail playback.

  - `MOQtailVideoAdapter`, from `moqtail/player/component`, holds what the element did: it plays a `MOQtailPlayer` on the `<video>` it is attached to, and exposes it as `player` and as `engine`. `<moqtail-video>` wraps it, and a framework component can attach it to its own `<video>`.
  - `source` replaces `config` and the `switch-from` attribute, in the shape Video.js v10's media elements share: `{ src, switchFrom, engine: { moqtail: options } }`. Setting it fires `sourcechange`, and a change to any field reloads, including the player options. Setting `src` keeps the rest of `source`.
  - The optional peer dependency is `@videojs/media` 10.8 or later, in place of `custom-media-element` and `media-tracks`.
  - The element forwards the members of the media element API that Video.js v10 media elements forward. Members outside playback, such as `networkState`, `mediaKeys` and `requestVideoFrameCallback()`, are no longer on it. `el.nativeEl` is gone: `getMediaElement(el)` from `@videojs/media/dom` returns the `<video>` it plays on.
  - The client app uses Video.js 10.8 and sets `source`.

## 0.2.3

### Patch Changes

- [#480](https://github.com/moqtail/moqtail/pull/480) [`e278673`](https://github.com/moqtail/moqtail/commit/e2786739384d953ab2208086fccd6ad900d95787) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Implement the ABR controller: `abr()`, which `<moqtail-video>` installs by default, is now `MlAbrController` (replacing `DefaultAbrController`), a small neural network that switches live renditions and probes for room with FETCHes below live priority. Live switching sets now start at their middle bitrate. Also improve stuck playback scenarios by nudging the playback so that it lands inside a buffered region.

- [#492](https://github.com/moqtail/moqtail/pull/492) [`2623df4`](https://github.com/moqtail/moqtail/commit/2623df4271b5f7459c910cc136f50d1d35b6395d) Thanks [@DenizUgur](https://github.com/DenizUgur)! - Make `<moqtail-video>` follow the catalog's `accessibleWindowTime` (MSF 5.2.46) on live streams. With a window, its `currentTime`, `seekable`, `buffered` and `liveEdgeStart` count from the window's start, so seekbars that start at 0, such as Video.js's, cover only the accessible range, and `targetLiveWindow` is `Infinity`. Without a window there is no DVR: `seekable` is empty, `targetLiveWindow` is `0`, and setting `currentTime` is ignored. The MSE sink bounds the live seekable range by the window even without a media timeline. client-js hides the Video.js time slider while nothing is seekable, leaving a spacer in its place as the live skin does, and its skin styles move to `videojs.css`.

## 0.2.2

### Patch Changes

- [#459](https://github.com/moqtail/moqtail/pull/459) [`561588a`](https://github.com/moqtail/moqtail/commit/561588ae232fe7660bc69ee2812a98231d6481d0) Thanks [@zafergurel](https://github.com/zafergurel)! - Fix the LOC property ids: TIMESTAMP is 0x10 and VIDEO_FRAME_MARKING is 0x09, and AUDIO_CONFIG (0x0F) is added. Video frame marking now carries the RFC 9626 flag byte instead of a varint, so `addVideoFrameMarking` takes `isKey: boolean` and receivers check `independent` (`is_independent_frame()` in moqtail-rs). Timestamps are microseconds; meet and client-js publish them that way.

## 0.2.1

### Patch Changes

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

## 0.2.0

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

## 0.1.0

### Minor Changes

- [#145](https://github.com/moqtail/moqtail/pull/145) [`1b855cf`](https://github.com/moqtail/moqtail/commit/1b855cfece77cbade63f8263f485b8b5c7839134) - Make client-js browser subscriber app draft-16 compatible
