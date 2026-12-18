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

import { CustomMediaElement, type HTMLVideoTargetLike } from '@videojs/media/dom'
import type { MediaSinkElement, MOQtailPlayer, PlayerState } from '@/player'
import { MOQtailMediaAdapter, MOQtailMediaEvent, timeRanges, upgradeSource } from './common'

/** The sink's events, fired as the adapter's own. */
const SINK_EVENTS = ['play', 'playing', 'pause', 'waiting', 'seeking', 'seeked', 'timeupdate', 'ended', 'ratechange']
/** What a media element fires once it can play; Video.js reads its state on them. */
const READY_EVENTS = ['loadedmetadata', 'durationchange', 'canplay', 'canplaythrough']
const CAN_PLAY = new Set<PlayerState>(['ready', 'playing', 'paused', 'ended'])

/**
 * @public HTMLMediaElement and the media-ui-extensions IDL over a `MOQtailPlayer` on a `<canvas>`, for
 * Video.js v10. The `playout` sink plays live content only, without DVR. `HTMLVideoAdapter` types the
 * target as a video; here it's a canvas.
 */
export class MOQtailCanvasAdapter extends MOQtailMediaAdapter {
  /** The current player's sink, once it has one; `#abort` removes the listeners on it. */
  #sink: MediaSinkElement | undefined
  #abort: AbortController | undefined
  /** The copy that took the attached target's place. */
  #replaced: { target: HTMLVideoTargetLike | null; canvas: HTMLVideoTargetLike } | undefined
  #volume = 1
  #muted = false

  override get paused(): boolean {
    return this.#sink?.paused ?? true
  }

  override get ended(): boolean {
    return this.#sink?.ended ?? false
  }

  override get seeking(): boolean {
    return this.#sink?.seeking ?? false
  }

  override get currentTime(): number {
    return this.#sink?.currentTime ?? 0
  }

  override set currentTime(_value: number) {
    // Playout has no DVR: the only jumps are liveBuffer's, forward to the live edge
  }

  override get duration(): number {
    return this.streamType === 'live' ? Infinity : NaN
  }

  override get buffered(): TimeRanges {
    return this.#sink?.buffered ?? timeRanges([])
  }

  override get readyState(): number {
    const state = this.player?.state
    if (state === 'stalled') return HTMLMediaElement.HAVE_CURRENT_DATA
    return state && CAN_PLAY.has(state) ? HTMLMediaElement.HAVE_ENOUGH_DATA : HTMLMediaElement.HAVE_NOTHING
  }

  override get playbackRate(): number {
    return this.#sink?.playbackRate ?? 1
  }

  // shortcut: a rate set before the sink exists is dropped, keep it in a field if a UI sets one that early
  override set playbackRate(value: number) {
    this.#sink?.setPlaybackRate(value)
  }

  override get volume(): number {
    return this.#volume
  }

  override set volume(value: number) {
    if (!(value >= 0 && value <= 1)) throw new DOMException(`The volume ${value} is outside [0, 1]`, 'IndexSizeError')
    if (value === this.#volume) return

    this.#volume = value
    this.#volumeChanged()
  }

  override get muted(): boolean {
    return this.#muted
  }

  override set muted(value: boolean) {
    if (value === this.#muted) return

    this.#muted = value
    this.#volumeChanged()
  }

  override get autoplay(): boolean {
    return super.autoplay
  }

  /** Also starts a player still loading, as a `<video>`'s native autoplay does when markup sets it after `src`. */
  override set autoplay(value: boolean) {
    super.autoplay = value

    const state = this.player?.state
    if (value && (state === 'idle' || state === 'connecting')) {
      // A failure is the `error` event, or a blocked autoplay
      void this.play().catch(() => {})
    }
  }

  override pause(): void {
    // Rejects only without a sink, before the player's init() or after its destroy()
    void this.player?.pause().catch(() => {})
  }

  override load(): void {
    const loaded = this.player !== undefined
    this.#unwatch()
    if (loaded) this.dispatchEvent(new MOQtailMediaEvent('emptied'))
    this.#replaceDrawn()

    super.load()

    const player = this.player
    if (!player) return

    player.on('statechange', () => this.#watch(player))
    this.dispatchEvent(new MOQtailMediaEvent('loadstart'))
  }

  override destroy(): void {
    this.#unwatch()
    super.destroy()
  }

  protected override get target(): HTMLVideoTargetLike | null {
    const target = super.target
    if (target && this.#replaced?.target === target) return this.#replaced.canvas
    return target
  }

  /** A worker keeps the canvas it was given, so the next player draws on a copy put in its place. */
  #replaceDrawn(): void {
    const canvas = this.target
    if (!(canvas instanceof HTMLCanvasElement) || !transferred(canvas)) return

    // The settings the adapter forwards, such as `autoplay`, are properties on the canvas
    const copy = Object.assign(canvas.cloneNode(), canvas)
    canvas.replaceWith(copy)
    this.#replaced = { target: super.target, canvas: copy }
  }

  /** Fires the sink's events as the adapter's, then what a media element fires once it can play. */
  #watch(player: MOQtailPlayer): void {
    const sink = player.mediaSink
    if (player !== this.player || !sink || sink === this.#sink) return
    // A failed init reaches `error` with its sink already created
    if (!CAN_PLAY.has(player.state)) return

    this.#unwatch()
    this.#sink = sink
    this.#abort = new AbortController()

    for (const type of SINK_EVENTS) {
      sink.addEventListener(type, () => this.dispatchEvent(new MOQtailMediaEvent(type)), { signal: this.#abort.signal })
    }
    sink.setVolume?.(this.#gain)

    for (const type of READY_EVENTS) this.dispatchEvent(new MOQtailMediaEvent(type))
  }

  #unwatch(): void {
    this.#abort?.abort()
    this.#abort = undefined
    this.#sink = undefined
  }

  get #gain(): number {
    return this.#muted ? 0 : this.#volume
  }

  #volumeChanged(): void {
    this.#sink?.setVolume?.(this.#gain)
    this.dispatchEvent(new MOQtailMediaEvent('volumechange'))
  }
}

/** Whether the canvas's control went to a worker: then a size change throws (HTML canvas, placeholder mode). */
function transferred(canvas: HTMLCanvasElement): boolean {
  try {
    // Otherwise this only clears the bitmap, which a reload does anyway
    canvas.width = canvas.width
    return false
  } catch {
    return true
  }
}

/** @public A `<canvas>`-backed element implementing HTMLMediaElement and the media-ui-extensions IDL, for live LOC streams. */
export class MOQtailCanvasElement extends CustomMediaElement('canvas', MOQtailCanvasAdapter) {
  constructor() {
    super()
    upgradeSource(this)
  }
}
