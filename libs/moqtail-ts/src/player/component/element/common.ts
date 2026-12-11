/**
 * Copyright 2026 The MOQtail Authors
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 *     http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

/**
 * What `<moqtail-video>` and `<moqtail-canvas>` share: a `MOQtailPlayer` built from `source` on
 * the element in their shadow root, driven by a Video.js v10 media adapter that a framework
 * component can also attach to its own element. HTMLMediaElement forwarding comes from Video.js's
 * `CustomMediaElement`, tracks and renditions from its media-tracks. Without `HTMLElement`, as in a
 * server, the classes still load.
 */

import type {
  MediaAudioRenditionCapability,
  MediaAudioTrackCapability,
  MediaVideoRenditionCapability,
  MediaVideoTrackCapability,
  VideoRenditionLike,
} from '@videojs/media'
import { HTMLVideoAdapter, type HTMLVideoTargetLike } from '@videojs/media/dom'
import { MediaTracksMixin } from '@videojs/media/media-tracks'
import { abr } from '@moqtail/plugin-abr'
import {
  liveBuffer,
  MOQtailPlayer,
  PlayerError,
  type MOQtailPlayerOptions,
  type PlayerErrorCategory,
  type PlayerEvents,
  type StreamType,
} from '@/player'
import { Renditions } from '@/player/component/renditions'
import { deepEqual } from '@/player/util/json'

/** @public What to play, and how: the shape of `source` on Video.js v10's media adapters. */
export interface MOQtailSource {
  /** The MSF URL to play. Mirrors `src`. */
  src?: string | undefined
  /** Switches renditions with SWITCH_FROM, which moves the subscription to the new track, instead of a second subscription. */
  switchFrom?: boolean | undefined
  /** Player options, keyed by the engine that reads them. */
  engine?: MOQtailEngineConfig | undefined
}

/** @public The engines a `MOQtailSource` configures. */
export interface MOQtailEngineConfig {
  /**
   * The `MOQtailPlayer`'s options. Without plugins, `liveBuffer()` and `abr()` are the ones; a list, even an
   * empty one, is taken as written, so one without them plays without a buffer or ABR controller.
   */
  moqtail?: MOQtailPlayerOptions | undefined
}

/** @public The props a framework component syncs onto the adapter, with their defaults. */
export interface MOQtailVideoAdapterProps {
  src: string
  source: MOQtailSource | null
}

const MEDIA_ERROR_CODES: Record<PlayerErrorCategory, number> = { aborted: 1, network: 2, media: 3, source: 4 }

/** An event of the adapter's own, as opposed to one forwarded from its target. */
export class MOQtailMediaEvent extends Event {}

/** `HTMLVideoAdapter` with media-tracks' track and rendition lists, which the mixin adds to its prototype. */
class MediaTracksVideoAdapter extends HTMLVideoAdapter {}
interface MediaTracksVideoAdapter
  extends
    MediaVideoTrackCapability,
    MediaAudioTrackCapability,
    MediaVideoRenditionCapability,
    MediaAudioRenditionCapability {}
MediaTracksMixin(MediaTracksVideoAdapter)

/** HTMLMediaElement and the media-ui-extensions IDL over a `MOQtailPlayer` on its target, for Video.js v10. */
export class MOQtailMediaAdapter extends MediaTracksVideoAdapter implements MOQtailVideoAdapterProps {
  static readonly defaultProps: MOQtailVideoAdapterProps = { src: '', source: null }

  /** What `on()` added, given to each new player. */
  readonly #listeners = new Map<keyof PlayerEvents, Set<PlayerEvents[keyof PlayerEvents]>>()
  #source: MOQtailSource | null = null
  #player: MOQtailPlayer | undefined
  #renditions: Renditions | undefined
  /** The previous player's teardown; the next one waits for it, since both drive the same target. */
  #destroyed: Promise<void> = Promise.resolve()
  #streamType: StreamType = 'unknown'
  #error: MediaError | null = null
  #src = ''

  constructor() {
    super()
    // The target's own `error` is left out: the sink recovers from those, and fatal ones arrive through the player
    this.addEventListener('error', stopForwardedEvent)
  }

  /**
   * What to play (`src`) and how (`switchFrom`, `engine.moqtail`). Assigning it sets `src` and fires
   * `sourcechange`. A change to any of them reloads; an equal source, such as an inline React prop, doesn't.
   */
  get source(): MOQtailSource | null {
    return this.#source
  }

  set source(value: MOQtailSource | null) {
    const source = value ?? null
    if (source === this.#source) return

    const previous = this.#source
    const src = source?.src ?? ''
    const changed =
      src !== this.#src ||
      Boolean(source?.switchFrom) !== Boolean(previous?.switchFrom) ||
      !deepEqual(source?.engine?.moqtail, previous?.engine?.moqtail)

    this.#source = source
    this.#src = src
    this.dispatchEvent(new MOQtailMediaEvent('sourcechange'))

    if (changed) this.load()
  }

  get player(): MOQtailPlayer | undefined {
    return this.#player
  }

  /**
   * Listens to the player of the current `src` and of every later one. A replaced player's events,
   * its teardown included, don't reach `listener`.
   */
  on<K extends keyof PlayerEvents & string>(event: K, listener: PlayerEvents[K]): void {
    const listeners = this.#listeners.get(event) ?? new Set()
    listeners.add(listener)
    this.#listeners.set(event, listeners)
    this.#player?.on(event, listener)
  }

  off<K extends keyof PlayerEvents & string>(event: K, listener: PlayerEvents[K]): void {
    this.#listeners.get(event)?.delete(listener)
    this.#player?.off(event, listener)
  }

  /** `player`, as the engine Video.js expects of an adapter (its `EngineAdapter`), for its framework bindings. */
  get engine(): MOQtailPlayer | null {
    return this.#player ?? null
  }

  override get streamType(): StreamType {
    return this.#streamType
  }

  /**
   * The video rendition playing now, which `selected` doesn't tell: it marks the renditions ABR may
   * pick. `videoRenditions` fires `activechange` when it changes.
   */
  get activeVideoRendition(): VideoRenditionLike | undefined {
    return this.#renditions?.activeVideo()
  }

  /** Proposal 0007: where the live edge starts, in seconds; `NaN` on demand. */
  override get liveEdgeStart(): number {
    return (this.#player?.mediaSink?.liveEdgeStart ?? NaN) - this.offset()
  }

  /**
   * Proposal 0007: live, `Infinity` with an accessible window (DVR) and `0` without; `NaN` otherwise.
   * Players such as Video.js treat a media as live only when it has this and `liveEdgeStart`.
   */
  override get targetLiveWindow(): number {
    if (this.#streamType !== 'live') return NaN
    return this.#dvrRange ? Infinity : 0
  }

  /** Live, the accessible window, or nothing without one. */
  override get seekable(): TimeRanges {
    // Before a target is attached, Video.js has no ranges; the element keeps HTMLMediaElement's empty ones
    if (this.#streamType !== 'live') return super.seekable ?? timeRanges([])

    const range = this.#dvrRange
    return timeRanges(range ? [[0, range.end - range.start]] : [])
  }

  override get error(): MediaError | null {
    return this.#error
  }

  /**
   * The MSF URL to play. Each change destroys the player and builds a new one; `''` stops playback.
   * It replaces `source.src` and keeps the rest of `source`.
   */
  override get src(): string {
    return this.#src
  }

  override set src(value: string) {
    if (value === this.#src) return

    const { src: _, ...how } = this.#source ?? {}
    const next: MOQtailSource = { ...how, ...(value && { src: value }) }
    this.source = Object.keys(next).length > 0 ? next : null
  }

  /** A `src` set before there was a video to play on loads now. */
  override attach(target: HTMLVideoTargetLike): void {
    super.attach(target)

    if (this.#src && !this.#player) this.load()
  }

  override destroy(): void {
    this.#unload()
    this.removeEventListener('error', stopForwardedEvent)
    super.destroy()
  }

  /** Destroys the player, then builds a new one from `source`, as `preload` and `autoplay` ask. */
  override load(): void {
    this.#unload()

    const src = this.#src
    const target = this.target
    if (!src || !(target instanceof HTMLVideoElement || target instanceof HTMLCanvasElement)) return

    let player: MOQtailPlayer
    try {
      player = new MOQtailPlayer(this.#playerOptions())
        .source(src, { switchFrom: this.#source?.switchFrom ?? false })
        .sink(target)
    } catch (error) {
      queueMicrotask(() => this.#fail(asPlayerError(error)))
      return
    }

    this.#player = player
    this.#renditions = new Renditions(this, player)
    player.on('error', (error) => this.#fail(error))
    player.on('streamtypechange', (type) => this.#setStreamType(type))
    // Last, so the app's listeners read the element's state already updated
    this.#listen(player, 'on')

    if (this.autoplay) {
      // A failure is the `error` event, or a blocked autoplay
      void this.play().catch(() => {})
    } else if (this.preload !== 'none') {
      void this.#init(player).catch(() => {})
    }
  }

  override async play(): Promise<void> {
    const player = this.#player
    if (!player) return super.play()

    await this.#init(player)
    await player.play()
  }

  /** Live with an accessible window, where the adapter's times start. */
  protected offset(): number {
    return this.#dvrRange?.start ?? 0
  }

  /** `source.engine.moqtail`, with `liveBuffer()` and `abr()` as the plugins when it sets none. */
  #playerOptions(): MOQtailPlayerOptions {
    const config = this.#source?.engine?.moqtail ?? {}
    if (config.plugins) return config
    return { ...config, plugins: [liveBuffer(), abr()] }
  }

  async #init(player: MOQtailPlayer): Promise<void> {
    await this.#destroyed
    await player.init()
    this.#renditions?.sync()
  }

  #unload(): void {
    const player = this.#player
    this.#renditions?.dispose()
    this.#renditions = undefined

    this.#player = undefined
    this.#error = null
    this.#setStreamType('unknown')

    if (!player) return

    this.#listen(player, 'off')
    this.#destroyed = player.destroy().catch(() => {}) // destroy() is callable in any state
  }

  #listen(player: MOQtailPlayer, how: 'on' | 'off'): void {
    for (const [event, listeners] of this.#listeners) {
      // `on()` filed each listener under its own event
      for (const listener of listeners) player[how](event, listener as never)
    }
  }

  get #dvrRange(): { start: number; end: number } | undefined {
    return this.#streamType === 'live' ? this.#player?.mediaSink?.dvrRange : undefined
  }

  #setStreamType(type: StreamType): void {
    if (type === this.#streamType) return
    this.#streamType = type
    this.dispatchEvent(new Event('streamtypechange'))
  }

  #fail(error: PlayerError): void {
    this.#error = mediaError(error)
    this.dispatchEvent(new MOQtailMediaEvent('error'))
  }
}

/** A `source` set on the element before it was defined shadows the accessor: move it there. */
export function upgradeSource(element: { source: MOQtailSource | null }): void {
  if (!Object.hasOwn(element, 'source')) return

  const value = element.source
  Reflect.deleteProperty(element, 'source')
  element.source = value
}

function stopForwardedEvent(event: Event): void {
  if (!(event instanceof MOQtailMediaEvent)) event.stopImmediatePropagation()
}

function asPlayerError(error: unknown): PlayerError {
  if (error instanceof PlayerError) return error
  return new PlayerError('UNSUPPORTED_SOURCE', 'The player could not be created', {
    element: 'component',
    cause: error,
  })
}

/** `TimeRanges` can't be constructed either. */
export function timeRanges(pairs: readonly [number, number][]): TimeRanges {
  const at = (i: number, edge: 0 | 1) => {
    const pair = pairs[i]
    if (!pair) throw new DOMException(`No range ${i}`, 'IndexSizeError')
    return pair[edge]
  }
  return { length: pairs.length, start: (i) => at(i, 0), end: (i) => at(i, 1) }
}

/** `MediaError` can't be constructed, so this has its shape. */
function mediaError(error: PlayerError): MediaError {
  return {
    code: MEDIA_ERROR_CODES[error.category],
    message: error.message,
    MEDIA_ERR_ABORTED: 1,
    MEDIA_ERR_NETWORK: 2,
    MEDIA_ERR_DECODE: 3,
    MEDIA_ERR_SRC_NOT_SUPPORTED: 4,
  }
}
