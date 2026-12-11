---
description: Register the <moqtail-video> element, give it a source and player options, read its renditions, player and events, and play on a canvas.
---

# Use `<moqtail-video>`

Use `<moqtail-video>` to play a stream wherever a `<video>` fits. It takes an MSF URL in `src`, builds a `MOQtailPlayer` that plays on a `<video>` in its shadow root, and forwards the playback members of the media element API that Video.js v10 media elements forward. Player UIs written for a `<video>` work with it. Members outside playback, such as `networkState`, `mediaKeys` and `requestVideoFrameCallback()`, are not on the element.

It needs the optional peer dependency `@videojs/media`:

```sh
npm install moqtail @videojs/media
```

[Install the library](/ts/install) covers the bundler setting the player needs.

## Register the element

```ts
import { defineMOQtailElements } from 'moqtail/player/component'

defineMOQtailElements()
```

`defineMOQtailElements()` registers `moqtail-video` and `moqtail-canvas`. The player loads its sinks on first use, so an element the page doesn't use costs little. Pass a prefix to register them under other names: `defineMOQtailElements('live')` registers `live-video` and `live-canvas`. It skips a name that is taken, and does nothing where there is no `customElements`, as in server-side rendering, so you can call it more than once.

To add behaviour to the element, extend `MOQtailVideoElement` and register your class with `customElements.define()`. The Video.js integration in [`apps/client-js/src/lib/videojs.ts`](https://github.com/moqtail/moqtail/blob/main/apps/client-js/src/lib/videojs.ts) registers `MediaAttachMixin(MOQtailVideoElement)` and `MediaAttachMixin(MOQtailCanvasElement)` this way.

## Set the source

```html
<moqtail-video
  src="moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog"
  autoplay
  muted
  playsinline
  controls
></moqtail-video>
```

`src` is the MSF URL of a stream's catalog. Each time it changes, the element destroys its player and builds a new one. Removing it stops playback. `load()` rebuilds the player from the same `src`.

When the element loads a source:

- With `autoplay`, it plays at once. Browsers autoplay only muted media, so add `muted`.
- With `preload="none"`, it waits for `play()` before it connects.
- Otherwise it connects and reads the catalog, ready for `play()`.

The element reads these attributes itself:

| Attribute  | Effect                                 |
| ---------- | -------------------------------------- |
| `src`      | The MSF URL to play. A change reloads. |
| `autoplay` | Plays as soon as the source loads.     |
| `preload`  | `none` connects on `play()` only.      |

The element passes the other standard media attributes to its inner `<video>`: `muted`, `controls`, `playsinline`, `poster`, `loop`, `crossorigin`, `controlslist`, `autopictureinpicture`, `disablepictureinpicture` and `disableremoteplayback`.

## Pass player options

`source` says what to play and how, in the shape Video.js v10's media elements share. It takes:

- `src`, the MSF URL. It and the `src` attribute set each other.
- `switchFrom`, to switch renditions with SWITCH_FROM, which moves the subscription to the new track, instead of a second subscription. The MOQtail relay supports SWITCH_FROM.
- `engine.moqtail`, the [`MOQtailPlayerOptions`](/ts/api/player/interfaces/MOQtailPlayerOptions) of the player the element builds.

```ts
import type { MOQtailVideoElement } from 'moqtail/player/component'

const video = document.querySelector<MOQtailVideoElement>('moqtail-video')!
video.source = {
  src: 'moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog',
  switchFrom: true,
  engine: { moqtail: { catalogTimeoutMs: 5000 } },
}
```

Setting `source` fires `sourcechange`. When any of its fields differs from the last `source`, the element reloads; an equal one, such as a new object with the same fields, doesn't. Setting `src` alone keeps the rest of `source`. A `source` set on the element before `defineMOQtailElements()` runs is kept.

### Choose the plugins

When `engine.moqtail.plugins` is unset, the element installs two plugins: `liveBuffer()`, which holds the live latency, and `abr()` from `@moqtail/plugin-abr`, which switches renditions. A list replaces both, so list the ones you want to keep:

```ts
import { abr } from '@moqtail/plugin-abr'
import { liveBuffer } from 'moqtail/player'
import type { MOQtailVideoElement } from 'moqtail/player/component'

const video = document.createElement('moqtail-video') as MOQtailVideoElement
video.muted = true
video.autoplay = true
video.source = {
  src: 'moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog',
  engine: { moqtail: { plugins: [liveBuffer({ targetLatency: 2 }), abr()] } },
}
document.body.append(video)
```

To play without ABR, list `liveBuffer()` alone. An empty list plays with no plugins.

## Pick a rendition

The element lists the renditions of the playing video and audio in `videoRenditions` and `audioRenditions`, as [media-tracks](https://github.com/muxinc/media-elements/tree/main/packages/media-tracks) defines them, through Video.js's port of it. They fill once the catalog is read. Each rendition has the `id` (the track name), `codec`, `bitrate`, and for video `width`, `height` and `frameRate`.

```ts
for (const rendition of video.videoRenditions) {
  console.log(rendition.id, `${rendition.width}x${rendition.height}`, rendition.bitrate)
}

// Play only the third rendition
video.videoRenditions.selectedIndex = 2
// Back to automatic switching
video.videoRenditions.selectedIndex = -1
```

No selected rendition means automatic switching. Where nothing switches automatically, as in a VOD stream, the playing rendition shows as selected. [Control adaptive bitrate](/ts/player/abr#pick-a-rendition-by-hand) has the details.

`video.activeVideoRendition` is the video rendition playing now, or `undefined` before one plays. `videoRenditions` fires `activechange` when it changes:

```ts
video.videoRenditions.addEventListener('activechange', () => {
  console.log('Playing', video.activeVideoRendition?.id)
})
```

## Use the player behind it

`video.player` is the `MOQtailPlayer` for the current `src`. It is `undefined` without a `src`, or when the element could not build a player, which it reports with `error`.

Every new `src` gets a new player. To listen to the player whatever the `src`, use `video.on()` and `video.off()`. They take the player's events, and a listener stays on each new player. A replaced player's events don't reach it, not even while that player shuts down:

```ts
video.on('statechange', (state) => console.log(state))
video.on('renditionchange', (_source, rendition) => console.log('now playing', rendition.id))
video.src = 'moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog'
```

## Listen for events

The element fires the media events of its inner `<video>`, such as `playing`, `pause`, `waiting`, `timeupdate` and `ended`, and three of its own:

- `error`, when the player fails. `video.error` holds a `MediaError` with the player error's message. The inner `<video>`'s own errors are not fired: the player recovers from those, and reports the ones it can't.
- `sourcechange`, when `video.source` is set.
- `streamtypechange`, when `video.streamType` changes to `live`, `on-demand` or back to `unknown`.

```ts
video.addEventListener('error', () => console.error(video.error?.code, video.error?.message))
video.addEventListener('streamtypechange', () => console.log(video.streamType))
```

[Handle states and errors](/ts/player/errors#on-the-element) maps the error categories to `MediaError` codes.

For live streams the element also has `liveEdgeStart` and `targetLiveWindow`, which player UIs such as Video.js read to treat the stream as live. When a live stream has a DVR window, `currentTime`, `seekable` and `buffered` count from the start of the window. Without one, setting `currentTime` does nothing.

## Play on a canvas

`<moqtail-canvas>` takes the same `src`, `source`, attributes and player options as `<moqtail-video>`, and plays on a `<canvas>` in its shadow root through the `Playout` sink. Use it for LOC streams, which the `<video>` can't play:

```html
<moqtail-canvas src="moqt://relay.moqtail.dev#msf:moqtail-testsrc--catalog" autoplay muted></moqtail-canvas>
```

It differs from `<moqtail-video>` where the `Playout` sink does:

- It plays live streams only. An on-demand stream is an `error`.
- There is no DVR window: `seekable` is empty, `targetLiveWindow` is `0`, and setting `currentTime` does nothing.
- `volume` and `muted` set the gain of its audio output.
- With a player worker, the worker keeps the canvas it renders to. Each load after the first draws on a copy of the canvas, with the same attributes, put in its place.

It fires `play`, `playing`, `pause`, `waiting`, `seeking`, `seeked`, `timeupdate`, `ended`, `ratechange` and `volumechange`, then `loadstart` on each load and `loadedmetadata` and `canplay` once the player is ready.

## More information

- [`defineMOQtailElements`](/ts/api/player/component/functions/defineMOQtailElements), [`MOQtailVideoElement`](/ts/api/player/component/classes/MOQtailVideoElement) and [`MOQtailCanvasElement`](/ts/api/player/component/classes/MOQtailCanvasElement)
- [`MOQtailSource`](/ts/api/player/component/interfaces/MOQtailSource) and [`MOQtailPlayerOptions`](/ts/api/player/interfaces/MOQtailPlayerOptions)
- [Use `MOQtailPlayer`](/ts/player/player), for what the elements don't expose
- [Tune live latency](/ts/player/latency) and [Control adaptive bitrate](/ts/player/abr)
