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
 * `<moqtail-video>`: loading, its own properties, the media-ui-extensions IDL, and HTMLMediaElement
 * forwarding. Playback itself is the player's, covered by the other browser tests.
 */

import { getMediaElement } from '@videojs/media/dom'
import type { VideoRendition } from '@videojs/media/media-tracks'
import { afterEach, beforeAll } from 'vitest'
import { userEvent } from 'vitest/browser'
import { abr, MlAbrController } from '@moqtail/plugin-abr'
import { ssts, SstsSource, type MOQtailPlayerOptions } from '@/player'
import { CatalogElement } from '@/player/elements/catalog/element'
import { LiveBufferController } from '@/player/plugins/buffer/live'
import { MOQtailCanvasElement, MOQtailVideoElement, defineMOQtailElements } from '@/player/component'
import { ch07, ch07_vod, describe, expect, test, testsrc, warmUp } from './harness/test'
import { playerOptions, preferWorker } from './harness/thread'

const TIMEOUT = 20_000
const elements: (MOQtailVideoElement | MOQtailCanvasElement)[] = []
// Created before the element is defined, with its source already set
const early = document.createElement('moqtail-video') as MOQtailVideoElement
const earlySource = { engine: { moqtail: { catalogTimeoutMs: 5000 } } }
early.source = earlySource

/** A muted `<moqtail-video>` in the page, with `attributes` set before it's connected. */
function create(attributes: Record<string, string> = {}, config?: MOQtailPlayerOptions): MOQtailVideoElement {
  const el = document.createElement('moqtail-video') as MOQtailVideoElement
  if (config) el.source = { engine: { moqtail: config } }
  el.muted = true
  for (const [name, value] of Object.entries(attributes)) el.setAttribute(name, value)
  document.body.append(el)
  elements.push(el)
  return el
}

/** A muted `<moqtail-canvas>` in the page, with the test worker, and `attributes` set before it's connected. */
function createCanvas(attributes: Record<string, string> = {}): MOQtailCanvasElement {
  const el = document.createElement('moqtail-canvas') as MOQtailCanvasElement
  el.source = { engine: { moqtail: playerOptions() } }
  el.muted = true
  for (const [name, value] of Object.entries(attributes)) el.setAttribute(name, value)
  document.body.append(el)
  elements.push(el)
  return el
}

function next(target: EventTarget, type: string): Promise<Event> {
  return new Promise((resolve, reject) => {
    const timer = setTimeout(() => reject(new Error(`Timed out waiting for ${type}`)), TIMEOUT)
    target.addEventListener(type, (event) => (clearTimeout(timer), resolve(event)), { once: true })
  })
}

async function until(condition: () => boolean, what: string): Promise<void> {
  const deadline = performance.now() + TIMEOUT
  while (!condition()) {
    if (performance.now() > deadline) throw new Error(`Timed out waiting for ${what}`)
    await new Promise((resolve) => setTimeout(resolve, 50))
  }
}

beforeAll(() => defineMOQtailElements())

afterEach(() => {
  for (const el of elements.splice(0)) {
    el.removeAttribute('src')
    el.remove()
  }
})

describe('component', () => {
  warmUp(ch07)

  test('defineMOQtailElements registers once, and upgrades an element whose source was set before', () => {
    // `customElements.define` throws for a taken name: a second call must not
    expect(() => defineMOQtailElements()).not.toThrow()
    customElements.upgrade(early)
    expect([customElements.get('moqtail-video'), customElements.get('moqtail-canvas')]).toEqual([
      MOQtailVideoElement,
      MOQtailCanvasElement,
    ])
    expect(early).toBeInstanceOf(MOQtailVideoElement)
    expect(early.source).toBe(earlySource)
  })

  test('live without an accessible window: no DVR, so targetLiveWindow 0, nothing seekable, and seeks ignored, plus tracks and renditions', async () => {
    const config = { catalogTimeoutMs: 15_000 }
    const el = create({ autoplay: '' }, config)
    const streamType = next(el, 'streamtypechange')
    el.src = ch07.uri()
    await next(el, 'playing')
    await streamType
    expect([el.player?.options.catalogTimeoutMs, el.streamType, el.duration, el.targetLiveWindow]).toEqual([
      15_000,
      'live',
      Infinity,
      0,
    ])
    expect(el.player?.bufferController).toBeInstanceOf(LiveBufferController) // the defaults, attached
    expect(el.player?.abrController).toBeInstanceOf(MlAbrController)

    await until(() => !Number.isNaN(el.liveEdgeStart), 'liveEdgeStart')
    expect(el.seekable.length).toBe(0)
    const playhead = el.currentTime
    el.currentTime = 0
    expect(el.seeking).toBe(false)
    expect(el.currentTime).toBeGreaterThanOrEqual(playhead)

    expect([el.videoTracks.length, el.audioTracks.length, el.textTracks?.length]).toEqual([1, 1, 0])
    const renditions = [...el.videoRenditions] as VideoRendition[]
    const expected = el.player!.mediaSources.flatMap((s) => s.getRenditions()).filter((r) => r.width !== undefined)
    expect(
      renditions.map((r) => [r.id, r.src, r.width, r.height, r.codec, r.frameRate, r.bitrate, r.selected]),
    ).toEqual(expected.map((r) => [r.id, r.src, r.width, r.height, r.codec, r.frameRate, r.bitrate, false]))
    expect(renditions.length).toBeGreaterThan(1)
    for (const r of renditions) expect(r.src).toMatch(/#msf:[^&]+$/) // no fragment parameters
    expect([...el.audioRenditions].length).toBe(1)
    const playing = el.player!.mediaSources.flatMap((s) => s.getRenditions()).find((r) => r.active && r.width)
    expect(playing).toBeDefined()
    expect(el.activeVideoRendition?.id).toBe(playing?.id)

    // None selected is automatic; a single selection is a manual switch, which detaches the ABR controller
    expect(el.videoRenditions.selectedIndex).toBe(-1)
    const target = renditions.findIndex((r) => r.height !== el.videoHeight)
    const changed = next(el.videoRenditions, 'change')
    el.videoRenditions.selectedIndex = target
    await changed
    expect(el.videoRenditions.selectedIndex).toBe(target)
    expect(renditions.map((r) => r.selected)).toEqual(renditions.map((_, i) => i === target))
    expect(el.player?.abrController).toBeUndefined()
    await until(() => el.videoHeight === renditions[target]!.height, `${renditions[target]!.id} on screen`)
    el.videoRenditions.selectedIndex = -1
    const sources = el.player!.mediaSources
    await until(() => sources.every((s) => s.getRenditions().every((r) => r.selected)), 'every rendition selected')
    expect(el.videoRenditions.selectedIndex).toBe(-1)
    expect(el.player?.abrController).toBeInstanceOf(MlAbrController)
    // A selection made through the player API shows in the list too
    const video = sources.find((s) => s.getRenditions().some((r) => r.width !== undefined))!
    await video.selectRenditions([renditions[0]!.id!])
    expect([el.videoRenditions.selectedIndex, el.player?.abrController]).toEqual([0, undefined])
  })

  test('HTMLMediaElement: the members Video.js media elements forward read as the inner video', async () => {
    const el = create({ preload: 'auto' })
    el.src = ch07_vod.uri()
    await el.play()
    expect(el.paused).toBe(false)
    el.pause()
    expect(el.paused).toBe(true)
    const time = el.buffered.end(0) - 1
    const seeked = next(el, 'seeked')
    el.currentTime = time
    await seeked
    // The sink may jump a gap after the seek
    expect(Math.abs(getMediaElement(el)!.currentTime - time)).toBeLessThan(1)

    const members = new Set<string>()
    for (const proto of [HTMLMediaElement.prototype, HTMLVideoElement.prototype]) {
      for (const name of Object.getOwnPropertyNames(proto)) if (name !== 'constructor') members.add(name)
    }
    // Attribute-backed members read from the element's attributes, which it forwards; `defaultMuted` reads `muted`
    const own = new Set<string>(['src', 'error', 'defaultmuted', ...MOQtailVideoElement.observedAttributes])
    for (const name of members) {
      // Video.js's media contract covers playback, not every HTMLMediaElement member (no `networkState`, `mediaKeys`, …)
      if (!(name in el)) continue
      const value = Reflect.get(getMediaElement(el)!, name)
      if (own.has(name.toLowerCase()) || typeof value === 'function' || typeof value === 'object') continue
      expect(Reflect.get(el, name), name).toBe(value)
    }
    expect(el.readyState).toBeGreaterThanOrEqual(HTMLMediaElement.HAVE_CURRENT_DATA)
    expect(el.buffered.length).toBeGreaterThan(0)
  })

  test('src, load(), preload, and source.switchFrom: each load is a new player, started as asked', async () => {
    const el = create({ preload: 'none' })
    el.source = { switchFrom: true }
    el.setAttribute('src', ch07.uri())
    const idle = el.player!
    await new Promise((resolve) => setTimeout(resolve))
    expect(idle.state).toBe('idle')
    await el.play()
    expect(el.player).toBe(idle)
    expect(idle.mediaSources.every((s) => (s as { options?: { switchFrom?: boolean } }).options?.switchFrom)).toBe(true)

    el.preload = 'metadata'
    el.load()
    const reloaded = el.player!
    expect(reloaded).not.toBe(idle)
    await until(() => reloaded.state === 'ready', 'ready without play()')
    expect(el.paused).toBe(true)

    el.src = ch07.uri('x=1')
    expect(el.player).not.toBe(reloaded)
    el.removeAttribute('src')
    expect(el.player).toBeUndefined()
    await until(() => reloaded.state === 'destroyed', 'the old player destroyed')
  })

  test('on() follows each new player and never hears a replaced one; off() stops it', () => {
    const el = create({ preload: 'none' })
    const states: string[] = []
    const listener = (state: string) => states.push(state)
    el.on('statechange', listener)

    el.src = ch07.uri()
    const first = el.player!
    first.emit('statechange', 'connecting', 'idle')
    el.src = ch07.uri('x=1')
    first.emit('statechange', 'error', 'connecting')
    el.player!.emit('statechange', 'ready', 'connecting')
    el.off('statechange', listener)
    el.player!.emit('statechange', 'playing', 'ready')

    expect(states).toEqual(['connecting', 'ready'])

    // The element updates its own state before the app's listeners run
    const seen: string[] = []
    el.on('streamtypechange', () => seen.push(el.streamType))
    el.src = ch07.uri('x=2')
    el.player!.emit('streamtypechange', 'live')
    expect(seen).toEqual(['live'])
  })

  test('source: src keeps the rest of it, an equal source keeps the player, and any change reloads', () => {
    const el = create({ preload: 'none' })
    let changes = 0
    el.addEventListener('sourcechange', () => changes++)
    const engine = (catalogTimeoutMs: number) => ({ moqtail: { catalogTimeoutMs } })

    el.source = { src: ch07.uri(), switchFrom: true, engine: engine(5000) }
    const first = el.player!
    expect([el.src, first.options.catalogTimeoutMs]).toEqual([ch07.uri(), 5000])
    el.source = { src: ch07.uri(), switchFrom: true, engine: engine(5000) }
    expect(el.player).toBe(first)

    el.src = ch07.uri('x=1')
    expect(el.source).toEqual({ src: ch07.uri('x=1'), switchFrom: true, engine: engine(5000) })
    const second = el.player!
    expect(second).not.toBe(first)

    el.source = { ...el.source, engine: engine(6000) }
    expect(el.player).not.toBe(second)
    expect(el.player?.options.catalogTimeoutMs).toBe(6000)
    expect(changes).toBe(4)
  })

  test('an empty engine.moqtail.plugins installs no plugins, not the defaults', () => {
    const el = create({ preload: 'none' }, { plugins: [] })
    el.src = ch07.uri()
    expect(el.player?.options.plugins).toEqual([])
  })

  test('SSTS through engine.moqtail.plugins: selectedIndex changes the switching set, without switch(), and -1 is automatic', async () => {
    const el = create({}, { plugins: [ssts(), abr()] })
    el.src = ch07.uri()
    await el.play()
    const source = el.player!.mediaSources.find((s) => s instanceof SstsSource)!
    expect(source).toBeDefined()
    expect(el.player!.abrController).toBeUndefined() // SSTS switches itself
    await until(() => el.videoRenditions.length > 1, 'video renditions')
    const warnings: string[] = []
    el.player!.on('warning', (w) => warnings.push(w.code))
    expect(el.videoRenditions.selectedIndex).toBe(-1)
    el.videoRenditions.selectedIndex = 0
    await next(el.videoRenditions, 'change')
    await until(() => source.getRenditions().filter((r) => r.selected).length === 1, 'one selected rendition')
    expect(source.getRenditions().find((r) => r.selected)!.id).toBe(el.videoRenditions[0]!.id)
    el.videoRenditions.selectedIndex = -1
    await until(() => source.getRenditions().every((r) => r.selected), 'every rendition selected')
    expect(el.videoRenditions.selectedIndex).toBe(-1)
    expect([el.error, warnings]).toEqual([null, []])
  })

  test('live with an accessible window: times count from its start, so seekable is [0, its length]', async () => {
    const el = create({ autoplay: '' })
    el.src = ch07.uri()
    const window = (catalog: CatalogElement) =>
      catalog.tracks.forEach((track) => Object.assign(track, { accessibleWindowTime: 20_000 }))
    el.player!.on('catalog', window)
    await next(el, 'playing')
    await until(() => el.seekable.length === 1, 'the accessible window')
    expect(el.targetLiveWindow).toBe(Infinity)
    expect(el.seekable.start(0)).toBe(0)
    expect(el.seekable.end(0)).toBeLessThanOrEqual(20)
    const range = el.player!.mediaSink!.dvrRange!
    expect(el.currentTime).toBeCloseTo(getMediaElement(el)!.currentTime - range.start, 1)
    expect(el.liveEdgeStart).toBeLessThanOrEqual(el.seekable.end(0))
    // A seek into the window lands at the same place in media time
    const seeked = next(el, 'seeked')
    el.currentTime = el.seekable.end(0) - 4
    await seeked
    expect(
      Math.abs(getMediaElement(el)!.currentTime - el.player!.mediaSink!.dvrRange!.start - el.currentTime),
    ).toBeLessThan(0.5)
  })

  test('on-demand: streamType, finite duration, NaN liveEdgeStart and targetLiveWindow, and ended', async () => {
    const el = create()
    el.src = ch07_vod.uri()
    await el.play()
    await until(() => el.streamType === 'on-demand', 'on-demand')
    expect(Number.isFinite(el.duration)).toBe(true)
    expect([el.liveEdgeStart, el.targetLiveWindow]).toEqual([NaN, NaN])
    // Nothing switches automatically on demand: the active rendition shows selected, and -1 is undone
    expect(el.player!.abrController).toBeUndefined()
    const video = el.player!.mediaSources.flatMap((s) => s.getRenditions()).filter((r) => r.width !== undefined)
    const active = video.findIndex((r) => r.active)
    expect(el.videoRenditions.selectedIndex).toBe(active)
    el.videoRenditions.selectedIndex = -1
    await until(() => el.videoRenditions.selectedIndex === active, 'the active rendition shown again')
    const ended = next(el, 'ended')
    el.currentTime = el.duration - 1
    await ended
    expect(el.ended).toBe(true)
  })

  test('error: a URI no source accepts is a MEDIA_ERR_SRC_NOT_SUPPORTED error event', async () => {
    const el = create()
    const error = next(el, 'error')
    el.src = 'moqt://relay.moqtail.dev/app#not-msf'
    await error
    expect(el.error?.code).toBe(MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED)
    expect(el.player).toBeUndefined()
  })
})

describe('canvas component', () => {
  warmUp(testsrc)
  beforeAll(async () => {
    // The page's user activation lets the AudioContext run
    const button = document.createElement('button')
    button.textContent = 'activate'
    document.body.append(button)
    await userEvent.click(button)
    button.remove()
  })

  test('<moqtail-canvas> plays live LOC, its state and events from the playout sink', async () => {
    const el = createCanvas()
    const events: string[] = []
    for (const type of ['loadstart', 'loadedmetadata', 'canplay', 'play', 'playing']) {
      el.addEventListener(type, () => events.push(type))
    }
    el.src = testsrc.uri()
    const playing = next(el, 'playing')
    await el.play()
    await playing
    expect(events).toEqual(['loadstart', 'loadedmetadata', 'canplay', 'play', 'playing'])
    expect(el.paused).toBe(false)

    await next(el, 'timeupdate')
    const time = el.currentTime
    await until(() => el.currentTime > time + 0.5, 'the clock runs')
    expect([el.readyState, el.streamType, el.duration, el.targetLiveWindow, el.seekable.length]).toEqual([
      HTMLMediaElement.HAVE_ENOUGH_DATA,
      'live',
      Infinity,
      0,
      0,
    ])
    expect(el.buffered.length).toBe(1)

    const paused = next(el, 'pause')
    el.pause()
    await paused
    expect(el.paused).toBe(true)
  })

  test('autoplay set after src, in markup order, plays', async () => {
    const el = createCanvas({ src: testsrc.uri(), autoplay: '' })
    await next(el, 'playing')
    expect(el.paused).toBe(false)
  })

  test('a canvas the playout sink cannot draw on fires error, and none of the events of one it can', async () => {
    const el = createCanvas()
    // Another context fails the playout sink, after the sink exists in a worker run
    const canvas = document.createElement('canvas')
    canvas.slot = 'media'
    canvas.getContext('bitmaprenderer')
    const slotted = next(el.shadowRoot!, 'slotchange')
    el.append(canvas)
    await slotted

    const events: string[] = []
    for (const type of ['error', 'loadedmetadata', 'canplay']) el.addEventListener(type, () => events.push(type))
    el.src = testsrc.uri()
    await next(el, 'error')
    expect(events).toEqual(['error'])
  })

  test('a load after a worker drew draws on a fresh canvas that keeps the settings; volume and muted last across players', async () => {
    const el = createCanvas({ preload: 'auto' })
    const volumechange = next(el, 'volumechange')
    el.volume = 0.5
    await volumechange
    expect(() => (el.volume = 2)).toThrow(DOMException)

    el.src = testsrc.uri()
    await next(el, 'canplay')
    const first = el.shadowRoot!.querySelector('canvas')!
    el.autoplay = true
    el.src = testsrc.uri('x=1')
    await next(el, 'playing')

    const second = el.shadowRoot!.querySelector('canvas')!
    expect([second !== first, first.isConnected]).toEqual([preferWorker, !preferWorker])
    expect(second.getAttribute('part')).toBe('canvas')
    expect([el.autoplay, el.preload, el.volume, el.muted]).toEqual([true, 'auto', 0.5, true])
  })
})
