---
description: Let the player switch video renditions as the bandwidth changes, pick a rendition by hand, or turn switching off.
---

# Control adaptive bitrate

Use this page to change how the player picks the video rendition of a live stream. The `abr()` plugin from `@moqtail/plugin-abr` does the picking. `<moqtail-video>` installs it by default. `MOQtailPlayer` installs no plugins, so you list it yourself:

```ts
import { abr } from '@moqtail/plugin-abr'
import { MOQtailPlayer, liveBuffer } from 'moqtail/player'

const video = document.querySelector('video')!
const player = new MOQtailPlayer({ plugins: [liveBuffer(), abr()] })
  .source('moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog')
  .sink(video)

await player.start()
```

## What it decides

`abr()` picks the rendition of the video source of a live stream. The player attaches it once the stream is live, and detaches it while:

- the stream is on demand, which plays the first rendition of each set;
- a media source switches renditions itself, as the sources of [`ssts()`](#let-the-relay-switch-with-ssts) do;
- a rendition is picked by hand.

## Pick a controller

`abr()` is the default controller: the one that performs best, which can change between releases. To keep one controller, import its plugin from its own entry point:

| Plugin            | From                             | Controller                                                        |
| ----------------- | -------------------------------- | ----------------------------------------------------------------- |
| `mlAbr()`         | `@moqtail/plugin-abr/ml`         | A small neural network, described below. `abr()` is this one now. |
| `swmaAbr()`       | `@moqtail/plugin-abr/swma`       | SWMA, a throughput rule, described below.                         |
| `throughputAbr()` | `@moqtail/plugin-abr/throughput` | dash.js's throughput rule, described below.                       |

```ts
import { mlAbr } from '@moqtail/plugin-abr/ml'
import { MOQtailPlayer, liveBuffer } from 'moqtail/player'

const player = new MOQtailPlayer({ plugins: [liveBuffer(), mlAbr()] })
```

## How `mlAbr()` decides

While attached, it does nothing while the viewer has paused, or while fewer than two renditions are selected or one has no known bitrate.

A live stream starts on its middle rendition, so ABR can move either way. Every 500 ms a small neural network chooses one of four actions, among those that rules allow on that tick:

- **Down** only on trouble: a stall, frames arriving at less than 0.8 of their frame rate, or less than 0.5 s of buffer. It goes straight to the highest rendition within 0.8 of the measured throughput.
- **Up** only when recent probes found room for the next rendition, with a 0.9 margin. It goes straight to the highest rendition that fits.
- **Probe** fetches objects it already received again, at a priority below live media, so the relay sends them only into spare capacity. That is how it measures room above the current bitrate.
- **Stay** is the only action while a switch settles, and for 1 s after.

For its first 2 s of live video it stays put unless playback stalls. [How the player works](/guide/concepts/player) explains why it probes and what the model sees.

## Options

`mlAbr()` takes these options. `abr()` takes the options of the controller it is, so for a fixed set of options, use `mlAbr()`:

| Option       | Default         | Effect                                                                                                      |
| ------------ | --------------- | ----------------------------------------------------------------------------------------------------------- |
| `tickMs`     | `500`           | Milliseconds between decisions. Above 0 and finite. The bundled model was trained at 500.                   |
| `model`      | the bundled one | A `ModelBlob` to use instead. A model trained on another feature list is rejected, and ABR then stays idle. |
| `onDecision` | none            | Called with every decision, for logging.                                                                    |

An invalid `tickMs` is a `TypeError` when the player is created.

To log each decision with the name of its action:

```ts
import { Action, mlAbr } from '@moqtail/plugin-abr/ml'
import { MOQtailPlayer, liveBuffer } from 'moqtail/player'

const names = Object.fromEntries(Object.entries(Action).map(([name, value]) => [value, name]))

const player = new MOQtailPlayer({
  plugins: [
    liveBuffer(),
    mlAbr({
      onDecision: ({ action, observation }) => {
        console.log(names[action], { buffer: observation.forwardBuffer, throughput: observation.throughput })
      },
    }),
  ],
})
```

A decision also carries `switchedTo`, the index in `observation.ladder` it switched to, and `probeResult`, on the tick a probe ended.

## How `swmaAbr()` decides

SWMA measures the link on the first object of each group, the keyframe, and moves on the average of the last two measurements:

```ts
import { swmaAbr } from '@moqtail/plugin-abr/swma'
import { MOQtailPlayer, liveBuffer } from 'moqtail/player'

const player = new MOQtailPlayer({ plugins: [liveBuffer(), swmaAbr()] })
```

- **Start.** It switches to the lowest rendition when it first attaches, and climbs from there. A later attach, as after a rendition picked by hand is released, keeps the rendition playing. It makes no other move for the first 5 s of measurements.
- **Measure.** A keyframe that arrives over more than one read is a sample: its bytes after the first read over the time they took. The estimate is the mean of the last two samples. A keyframe that arrives in one read can't be timed. When it is large enough to take more than 50 ms at `up` times the playing bitrate, it counts as a high estimate without a value: a link that slow would have spread it over reads, even behind a long task on the main thread.
- **Up** when three estimates within 5 s are above `up` times the playing bitrate. It goes to the highest rendition the estimate covers `up` times, or one rendition up when the third is a keyframe in one read. After any switch, it waits 15 s before the next up.
- **Down** when three estimates within 5 s are below `down` times the playing bitrate. It goes to the highest lower rendition the estimate covers `down` times, or to the lowest when none fits. A down doesn't wait for the 15 s after a switch.
- **Congestion.** Five groups the player stops waiting for within 5 s send it to the lowest rendition and reset the estimate.

The 5 s windows suit groups of 1 s. With longer groups, a window stretches to three and a half group intervals for the estimates, and five and a half for skipped groups.

`swmaAbr()` takes these options:

| Option       | Default | Effect                                                                                                     |
| ------------ | ------- | ---------------------------------------------------------------------------------------------------------- |
| `up`         | `1.8`   | The up band: a multiple of the playing bitrate the estimate must exceed.                                   |
| `down`       | `1.2`   | The down band: a multiple of the playing bitrate the estimate must fall below. Above 0 and less than `up`. |
| `onDecision` | none    | Called on every sample and every skipped group, with the action, the estimate and the bitrate playing.     |

Bands that break `0 < down < up` are a `TypeError` when the player is created.

To log each switch:

```ts
import { swmaAbr } from '@moqtail/plugin-abr/swma'
import { MOQtailPlayer, liveBuffer } from 'moqtail/player'

const player = new MOQtailPlayer({
  plugins: [
    liveBuffer(),
    swmaAbr({
      onDecision: ({ action, cause, estimate, playing, switchedTo }) => {
        if (action !== 'stay') console.log(action, cause, { estimate, playing, switchedTo })
      },
    }),
  ],
})
```

## How `throughputAbr()` decides

`throughputAbr()` runs the rules dash.js uses by default for low-latency live: its throughput rule, capped by its switch history rule. A group stands for a dash.js segment:

```ts
import { throughputAbr } from '@moqtail/plugin-abr/throughput'
import { MOQtailPlayer, liveBuffer } from 'moqtail/player'

const player = new MOQtailPlayer({ plugins: [liveBuffer(), throughputAbr()] })
```

- **Start.** It switches to the lowest rendition when it first attaches, and climbs from there. A later attach, as after a rendition picked by hand is released, keeps the rendition playing.
- **Measure.** When a video rendition's next group starts, the group before it gives a sample: the bytes of its objects that arrived over more than one read, after the first read, over the time those reads took. Idle time between objects is left out. A group whose objects each arrived in one read can't be timed. When its largest object would take more than 50 ms at the next rendition's bitrate, it moves one rendition up, still capped by the history rule: a link that slow would have spread it over reads. dash.js has no such step; without it, on a link much faster than the stream, the controller would stay on the rendition it starts on.
- **Estimate.** Two moving averages of the samples, with half-lives of 3 and 8 s of download time. The estimate is the lower of the two, times 0.9.
- **Switch.** On every sample it goes straight to the highest rendition within the estimate, or to the lowest when none fits, up or down. It has no bands and no wait after a switch.
- **History.** Of its last eight decisions, it counts the ones that dropped from each rendition. Walking up from the lowest, at the first rendition where drops pass 7.5 % of the decisions that held, it caps the choice: at that rendition, or one below when that rendition dropped.

`throughputAbr()` takes one option:

| Option       | Default | Effect                                                                                                                                 |
| ------------ | ------- | -------------------------------------------------------------------------------------------------------------------------------------- |
| `onDecision` | none    | Called on every sample and every group too fast to time, with the action, the cause of a switch, the estimate and the bitrate playing. |

## Follow rendition changes

The player emits `renditionchange` when a source switched rendition, and `selectionchange` when its selected renditions were set:

```ts
player.on('renditionchange', (_source, rendition) => {
  console.log(`now playing ${rendition.id}: ${rendition.width}x${rendition.height}, ${rendition.bitrate} b/s`)
})
player.on('selectionchange', (source) => {
  const selected = source.getRenditions().filter((r) => r.selected)
  console.log(`ABR picks from ${selected.map((r) => r.id).join(', ')}`)
})
```

`renditionchange` doesn't fire for the rendition a source starts with. Read `active` from `getRenditions()` for that one.

## Pick a rendition by hand

After `init()`, each source in `player.mediaSources` lists its renditions with `getRenditions()`. `selectRenditions(ids)` sets the renditions ABR may choose from:

- One id picks that rendition, and the player detaches the ABR controller.
- Several ids keep ABR, choosing among them.
- Every id gives automatic switching back.

When the playing rendition isn't selected anymore, the source switches to the selected one closest in bitrate.

```ts
import { CapabilityCode } from 'moqtail/player'

const videoSource = player.mediaSources.find((source) =>
  source.pads.some((pad) => pad.capabilities.some((c) => c.code === CapabilityCode.ROLE && c.value === 'video')),
)
if (videoSource) {
  const renditions = videoSource.getRenditions()
  const lowest = renditions.reduce((a, b) => (b.bitrate < a.bitrate ? b : a))

  // Pick one rendition: the ABR controller lets go
  await videoSource.selectRenditions([lowest.id])

  // Let ABR choose among the renditions up to 720p
  await videoSource.selectRenditions(renditions.filter((r) => (r.height ?? 0) <= 720).map((r) => r.id))

  // Back to automatic switching over every rendition
  await videoSource.selectRenditions(renditions.map((r) => r.id))
}
```

`switch(id)` changes the rendition too, but leaves the selection as it is, so ABR may switch away again. `player.isAbrAvailable(source)` says whether a source switches automatically.

On `<moqtail-video>`, the video renditions are in `videoRenditions`. Selecting one picks it. No selected rendition means automatic switching. Where nothing switches automatically, as on demand, the playing rendition shows as selected.

```ts
import type { MOQtailVideoElement } from 'moqtail/player/component'

const video = document.querySelector<MOQtailVideoElement>('moqtail-video')!

video.videoRenditions.addEventListener('change', () => {
  console.log('selected rendition', video.videoRenditions.selectedIndex)
})

// Pick the first rendition
video.videoRenditions.selectedIndex = 0
// Back to automatic switching
video.videoRenditions.selectedIndex = -1
```

## Turn ABR off

With `MOQtailPlayer`, leave `abr()` out of `plugins`. On `<moqtail-video>`, set `config.plugins` to a list without it, before `src`. Keep `liveBuffer()` in it:

```ts
import { liveBuffer } from 'moqtail/player'
import type { MOQtailVideoElement } from 'moqtail/player/component'

const video = document.querySelector<MOQtailVideoElement>('moqtail-video')!
video.config = { plugins: [liveBuffer()] }
video.src = 'moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog'
```

A live stream then stays on the middle rendition it starts with, until you pick another.

## Let the relay switch with SSTS

With sender-side track switching (SSTS), the relay picks the rendition: the player subscribes to the renditions of a switching set, and the relay decides which one it forwards. SSTS follows a provisional draft, `draft-wilaw-moq-moqt-ssts`, and works on live streams only.

Add the `ssts()` plugin:

```ts
import { abr } from '@moqtail/plugin-abr'
import { MOQtailPlayer, liveBuffer, ssts } from 'moqtail/player'

const player = new MOQtailPlayer({ plugins: [ssts(), liveBuffer(), abr()] })
```

- The plugin offers its algorithms at setup, most preferred first: `SSTS_ALGORITHMS` (`{ algorithmId: 0n }` and `{ algorithmId: 0xff04n }`) by default, or your own with `ssts({ algorithms })`.
- Each algorithm takes its own options, which go into every assignment that uses it. For example, `ssts({ algorithms: [{ algorithmId: 0xff04n, subscriberBufferMs: 400n, rhoPct: 25n }, { algorithmId: 0n }] })` prefers backpressure with a 400 ms latency budget, and falls back to the default algorithm, which takes no options.
- It is active only when the relay accepts one of them. The MOQtail relay does when `ssts_enable` is true in its [configuration file](/relay/reference/config). Otherwise the player plays as if the plugin weren't listed, and `abr()` picks the rendition.
- SSTS sources switch themselves, so the player doesn't attach the `abr()` controller to them.
- Picking one rendition by hand pins the relay to it, as above.

On `<moqtail-video>`, set `config.plugins` to the same list.

## More information

- [`@moqtail/plugin-abr`](/ts/api/plugin-abr/index/)
- [`mlAbr`](/ts/api/plugin-abr/ml/variables/mlAbr), [`MlAbrConfig`](/ts/api/plugin-abr/ml/interfaces/MlAbrConfig), [`Decision`](/ts/api/plugin-abr/ml/interfaces/Decision) and [`Observation`](/ts/api/plugin-abr/ml/interfaces/Observation)
- [`swmaAbr`](/ts/api/plugin-abr/swma/variables/swmaAbr), [`SwmaAbrConfig`](/ts/api/plugin-abr/swma/interfaces/SwmaAbrConfig) and [`SwmaDecision`](/ts/api/plugin-abr/swma/interfaces/SwmaDecision)
- [`throughputAbr`](/ts/api/plugin-abr/throughput/variables/throughputAbr), [`ThroughputAbrConfig`](/ts/api/plugin-abr/throughput/interfaces/ThroughputAbrConfig) and [`ThroughputDecision`](/ts/api/plugin-abr/throughput/interfaces/ThroughputDecision)
- [`MediaSourceElement`](/ts/api/player/interfaces/MediaSourceElement) and [`Rendition`](/ts/api/player/interfaces/Rendition)
- [`PlayerEvents`](/ts/api/player/interfaces/PlayerEvents)
- [`ssts`](/ts/api/player/variables/ssts) and [`SstsConfig`](/ts/api/player/interfaces/SstsConfig)
- [`AbrController`](/ts/api/player/interfaces/AbrController), to write your own: see [Write plugins and elements](/ts/player/plugins)
- [How the player works](/guide/concepts/player)
