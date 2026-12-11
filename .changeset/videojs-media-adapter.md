---
'moqtail': minor
'client-js': patch
---

`<moqtail-video>` is built on a Video.js v10 media adapter, so Video.js players for HTML and React can share the same MOQtail playback.

- `MOQtailVideoAdapter`, from `moqtail/player/component`, holds what the element did: it plays a `MOQtailPlayer` on the `<video>` it is attached to, and exposes it as `player` and as `engine`. `<moqtail-video>` wraps it, and a framework component can attach it to its own `<video>`.
- `source` replaces `config` and the `switch-from` attribute, in the shape Video.js v10's media elements share: `{ src, switchFrom, engine: { moqtail: options } }`. Setting it fires `sourcechange`, and a change to any field reloads, including the player options. Setting `src` keeps the rest of `source`.
- The optional peer dependency is `@videojs/media` 10.8 or later, in place of `custom-media-element` and `media-tracks`.
- The element forwards the members of the media element API that Video.js v10 media elements forward. Members outside playback, such as `networkState`, `mediaKeys` and `requestVideoFrameCallback()`, are no longer on it. `el.nativeEl` is gone: `getMediaElement(el)` from `@videojs/media/dom` returns the `<video>` it plays on.
- The client app uses Video.js 10.8 and sets `source`.
