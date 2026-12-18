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
 * Rendition switching: which track to switch to in a fast switching set (draft-ugur-moq-fast-switching › Selection Policy), and the default,
 * `SWITCH_FROM`, and VOD request sequences, which share the switch point (`alignment.ts`), the
 * `properties` written for the new track, and dropping the old track past its end.
 */

import type { SubscribeResult, SwitchOptions } from '@/client/types'
import { Location } from '@/model/common/location'
import { LocationFilterType, SwitchMode } from '@/model/constants'
import { locationFilter } from '@/model/parameters'
import type { ElementContext } from '@/player/element/context'
import type { CatalogTrack, MediaSourceOptions } from '@/player/element/interfaces'
import { PlayerError } from '@/player/error'
import { sleep } from '@/player/util/async'
import { bitrateOf, trackKey } from '@/player/util/track'
import { alignmentUnit, misaligned, switchDistance, switchPoint } from './alignment'
import { sendSwitch, trackOf, type Delivery } from './delivery'
import type { End } from './ranges'
import type { Recovery } from './recovery'
import { isRequestError } from '@/model/messages'

/** How many alignment units before a longer GoP's switch point the climb asks for it. */
const CLIMB_LEAD_UNITS = 2n
/** How often a climb waiting for its switch point looks again. */
const CLIMB_POLL_MS = 100

/**
 * `track`'s GoP ladder in a fast switching set: the tracks that differ from it only in
 * `keyframeSpacing` (draft › Conventions). Their measured bitrates differ with the GoP, so
 * resolution and codec identify the quality, and bitrate only without a resolution.
 * Just `track` outside a fast switching set.
 */
export function ladderOf(track: CatalogTrack, set: readonly CatalogTrack[]): CatalogTrack[] {
  if (!alignmentUnit(set)) return [track]
  const quality = (t: CatalogTrack) =>
    t.width || t.height ? `${t.width}x${t.height} ${t.codec}` : `${bitrateOf(t)} ${t.codec}`
  return set.filter((t) => quality(t) === quality(track))
}

/** The track of `candidates` whose switch point comes first after `last`, ties to the larger spacing. */
function nearest(
  candidates: readonly CatalogTrack[],
  last: Location,
  set: readonly CatalogTrack[],
): CatalogTrack | undefined {
  let best: { track: CatalogTrack; distance: bigint } | undefined

  for (const track of candidates) {
    const distance = switchDistance(track, last, set)
    const better =
      !best ||
      distance < best.distance ||
      (distance === best.distance && track.keyframeSpacing! > best.track.keyframeSpacing!)
    if (better) best = { track, distance }
  }

  return best?.track
}

/** What a switch needs from its source. */
export interface SwitchHost {
  readonly context: ElementContext
  readonly options: MediaSourceOptions
  readonly delivery: Delivery
  readonly recovery: Recovery
  /** The switching set. */
  tracks(): readonly CatalogTrack[]
  /** The source's element name, for errors. */
  element(): string
}

interface Waiter {
  track: string
  from: string
  resolve: () => void
  reject: (error: unknown) => void
}

/** A user's switch, or a step up the active track's GoP ladder. */
type SwitchKind = 'switch' | 'climb'

/** Runs one switch at a time; with concurrent calls the latest wins and earlier ones reject. */
export class Switcher {
  readonly #host: SwitchHost
  readonly #waiters = new Set<Waiter>()
  #latest = 0
  /** The switch token a ladder climb runs for, while one runs. */
  #climbingFor: number | undefined
  /** A climb whose requests are out, waiting for its switch point; `interrupt` lets a switch go first. */
  #pendingClimb: { track: CatalogTrack; interrupt: () => void } | undefined
  #warned = false
  #lock = Promise.resolve()

  constructor(host: SwitchHost) {
    this.#host = host
    host.context.signal.addEventListener('abort', () => {
      for (const waiter of this.#waiters) waiter.reject(aborted('The source was destroyed', host.element()))
    })
  }

  /**
   * Resolves after the `properties` item and the first packet of `track`'s GoP ladder are
   * written. Into another ladder, it enters at the ladder track whose switch point comes
   * first, then moves up the ladder to its longest GoP (the draft's simpler selection policy).
   */
  async switch(track: CatalogTrack): Promise<void> {
    const token = ++this.#latest

    // A climb waiting for its switch point doesn't hold up a switch that can happen no later
    const climb = this.#pendingClimb
    const last = this.#host.delivery.last

    if (climb && last) {
      const set = this.#host.tracks()
      const distance = (t: CatalogTrack) => switchDistance(t, last.location, set)
      if (distance(this.#entry(track)) <= distance(climb.track)) climb.interrupt()
    }

    // The entry is picked again once the lock is held: the previous switch may change the active track
    await this.#locked(token, () => this.#switchTo(this.#entry(track), 'switch'))
    this.upgrade()
  }

  /**
   * Moves up the active track's GoP ladder to its longest GoP, one switch at a time: a short
   * GoP only gets into a quality fast, a long one costs less bandwidth. Called after every
   * switch and track start, including the join on the shortest GoP; a later `switch()` stops it.
   */
  upgrade(): void {
    const token = this.#latest
    if (this.#climbingFor === token) return

    this.#climbingFor = token

    void this.#climb(token)
      .catch(() => {})
      .finally(() => {
        if (this.#climbingFor === token) this.#climbingFor = undefined
      })
  }

  /** Runs `run` once the previous switch is done, unless a later `switch()` came meanwhile. */
  async #locked(token: number, run: () => Promise<void>): Promise<void> {
    const previous = this.#lock
    const done = Promise.withResolvers<void>()
    this.#lock = done.promise

    try {
      await previous
      if (token !== this.#latest) throw aborted('A later switch superseded this one', this.#host.element())
      await run()
    } finally {
      done.resolve()
    }
  }

  /**
   * Switches to `track`; resolves once its first packet is written. A climb resolves early
   * when a switch interrupts it: that switch's handover replaces the climb's, its request
   * cancelled, and stops the old track earlier.
   */
  async #switchTo(track: CatalogTrack, kind: SwitchKind): Promise<void> {
    const from = this.#host.recovery.active
    if (trackKey(track) === trackKey(from)) return

    const started = this.#awaitStart(track, from)

    try {
      await this.#start(track, kind)
    } catch (error) {
      started.cancel()
      throw error
    }

    if (kind === 'switch') return started.promise

    // Only now: the climb's REQUEST_UPDATE is out, so the interrupting one comes after it
    const interrupted = Promise.withResolvers<void>()
    const interrupt = () => {
      started.cancel()
      interrupted.resolve()
    }

    this.#pendingClimb = { track, interrupt }

    try {
      await Promise.race([started.promise, interrupted.promise])
    } finally {
      this.#pendingClimb = undefined
    }
  }

  /** Where a switch to `track` starts: `track` itself, unless it's in another ladder, which is entered at its earliest switch point. */
  #entry(track: CatalogTrack): CatalogTrack {
    const { recovery, delivery } = this.#host
    const set = this.#host.tracks()
    const ladder = ladderOf(track, set)
    const last = delivery.last

    if (!last || ladder.some((t) => trackKey(t) === trackKey(recovery.active))) return track
    return nearest(ladder, last.location, set) ?? track
  }

  /** Climbs the active track's ladder while a longer GoP is left and no later switch came. */
  async #climb(token: number): Promise<void> {
    const { recovery, delivery } = this.#host
    while (token === this.#latest) {
      const active = recovery.active
      const last = delivery.last
      // Only from data of the active track: nothing to hand over from otherwise
      if (!last || last.track !== trackKey(active)) return

      const set = this.#host.tracks()
      const above = ladderOf(active, set).filter((t) => t.keyframeSpacing! > active.keyframeSpacing!)
      const next = nearest(above, last.location, set)

      if (!next) return

      // Asked for only shortly before its switch point: a switch meanwhile isn't held up behind it
      if (switchDistance(next, last.location, set) > CLIMB_LEAD_UNITS * alignmentUnit(set)!) {
        await sleep(CLIMB_POLL_MS, this.#host.context.signal)
        continue
      }

      await this.#locked(token, () => this.#switchTo(next, 'climb'))
    }
  }

  /** Called by the source after the first packet of `track` was written. */
  started(track: CatalogTrack): void {
    const key = trackKey(track)
    const handingOverTo = this.#host.recovery.handingOverTo
    const handoverKey = handingOverTo && trackKey(handingOverTo)

    for (const waiter of this.#waiters) {
      if (waiter.track === key) {
        waiter.resolve()
      } else if (waiter.from !== key || handoverKey !== waiter.track) {
        // The old track may play on only until the handover; anything else means the target failed
        waiter.reject(
          new PlayerError('UNSUPPORTED_SOURCE', 'The switch target failed', { element: this.#host.element() }),
        )
      }
    }
  }

  /** Resolves once `started()` reports `track`, rejects when another track starts instead. */
  #awaitStart(track: CatalogTrack, from: CatalogTrack): { promise: Promise<void>; cancel: () => void } {
    const { promise, resolve, reject } = Promise.withResolvers<void>()

    const waiter: Waiter = {
      track: trackKey(track),
      from: trackKey(from),
      resolve: () => {
        this.#waiters.delete(waiter)
        resolve()
      },
      reject: (error) => {
        this.#waiters.delete(waiter)
        reject(error)
      },
    }

    this.#waiters.add(waiter)
    return { promise, cancel: () => this.#waiters.delete(waiter) }
  }

  /**
   * A `climb` never uses `SWITCH_FROM`: a switch interrupting it has to take it back by ending
   * the old track earlier, and once a `SWITCH_FROM` replaced that subscription the relay rejects
   * another switch from it. A REQUEST_UPDATE can narrow it again.
   *
   * TODO: let a climb use `SWITCH_FROM` once a pending switch can be cancelled and a new one
   * issued from the same subscription.
   */
  async #start(track: CatalogTrack, kind: SwitchKind): Promise<void> {
    const { recovery, delivery, context } = this.#host
    const from = recovery.active
    const last = delivery.last
    const current = delivery.current

    // VOD flushes whenever something was delivered: after the `eos` no request is read, and
    // a restart would wait for a seek that never comes.
    const fetch = current ? 'fetchOk' in current : !from.isLive
    if (fetch && last && this.#vod(track)) return

    // Nothing of the old track to hand over from, or a seek resumes on the new track anyway
    if (recovery.seeking || !current || last?.track !== trackKey(from)) return recovery.restartOn(track)

    const set = this.#host.tracks()
    this.#warnIfMisaligned(set)
    // Up waits out the next group if it's arriving; down leaves a track arriving too slowly at once
    const reached = bitrateOf(track) > bitrateOf(from) ? delivery.received : undefined
    const point = switchPoint(from, track, reached ?? last.location, set)

    if (this.#host.options.switchFrom && kind === 'switch' && 'subscribeOk' in current) {
      return this.#soft(track, from, current, point)
    }

    const start = new Location(point.group, 0n)
    const end = recovery.rangeEnd(track)
    delivery.stopAfter(point.end)

    const request = delivery.request(track, { fetch, start, ...(fetch && end && { end }) })
    recovery.handOver(track, request, start, false)

    const accepted = await request

    if (isRequestError(accepted)) return this.#rejected(track, from)
    if (fetch) return

    // The old subscription ends with its End Group; reading stops at the switch point inside it
    const filter = locationFilter(LocationFilterType.AbsoluteStartGroupEnd, last.location.group, 0n, point.end.group)

    // Without the update, reading still stops at the switch point
    await context.client
      .subscribeUpdate({ subscriptionRequestId: current.requestId, locationFilter: filter })
      .catch(() => {})
  }

  #warnIfMisaligned(set: readonly CatalogTrack[]): void {
    if (this.#warned || !misaligned(set)) return

    this.#warned = true
    const message = 'keyframeSpacing values are not multiples of the smallest: switching at the next group'
    this.#host.context.player.emit(
      'warning',
      new PlayerError('INVALID_CATALOG_UPDATE', message, { element: this.#host.element() }),
    )
  }

  /**
   * VOD: the buffer holds the old rendition, often far ahead of the playhead and behind it, so
   * a `flush` asks the sink to replace it. The sink seeks upstream to the playhead, and the new
   * track is fetched from the group holding it; no seek shows the old one. False when nothing
   * downstream handles a `flush`.
   */
  #vod(track: CatalogTrack): boolean {
    const { recovery, delivery } = this.#host
    const from = recovery.active

    // Set first: the sink's seek arrives while the flush is signalled
    recovery.active = track
    if (delivery.pad.signal({ type: 'flush' })) return true
    recovery.active = from

    return false
  }

  /** `SWITCH_FROM` in soft mode: objects of both tracks arrive on the stream being read. */
  async #soft(track: CatalogTrack, from: CatalogTrack, current: SubscribeResult, point: { group: bigint; end: End }) {
    const { recovery, delivery, context, options } = this.#host
    const start = new Location(point.group, 0n)
    const fromKey = trackKey(from)

    // An interrupted climb's stop point is past this switch's: the old track drains to `point.end`
    delivery.stopAfter(recovery.rangeEnd(from))

    const newSubscribeOptions = {
      ...delivery.subscribeOptions(track, { fetch: false, start }),
      // Already-published objects from the switch group on
      parameters: { fillParameters: {} },
    }

    const request = sendSwitch(context.client, options.requests, track, {
      switchFromRequestId: current.requestId,
      switchMode: SwitchMode.Soft,
      newSubscribeOptions,
      // Only the track switched from drains, and only until it's read through the switch point
      onDrainDecision: (request) => delivery.draining && trackOf(request) === fromKey,
    })

    delivery.expectSwitch({ track, end: point.end, accepted: request })
    recovery.handOver(track, request, start, true)

    if (isRequestError(await request)) {
      delivery.expectSwitch(undefined)
      return this.#rejected(track, from)
    }
  }

  #rejected(track: CatalogTrack, from: CatalogTrack): never {
    this.#host.recovery.dropHandover(track)
    this.#host.delivery.stopAfter(this.#host.recovery.rangeEnd(from))

    throw new PlayerError('UNSUPPORTED_SOURCE', `The switch to ${track.name} was rejected`, {
      element: this.#host.element(),
    })
  }
}

function aborted(message: string, element: string): PlayerError {
  return new PlayerError('ABORTED', message, { element })
}

if (import.meta.vitest) {
  const { test, expect, vi, afterEach } = import.meta.vitest
  const { cmafTrack } = await import('@/player/testing/cmaf')
  afterEach(() => void vi.useRealTimers())
  const { cmafChain } = await import('@/player/testing/cmaf')
  const { mediaObject } = await import('@/player/testing/client')
  const { flush } = await import('@/player/testing/elements')
  const v2 = (group: number, object = 0) => mediaObject(group, object, null, 'v2')

  /** A chain on `set` that delivered group 1, objects 0 and 1; `renditions` hears renditionchange. */
  async function playing(set: CatalogTrack[], cmaf: MediaSourceOptions = {}) {
    const c = await cmafChain(set, { cmaf })
    const renditions: string[] = []

    c.chain.host.player.on('renditionchange', (_, rendition) => renditions.push(rendition.id))
    await flush()

    c.client.last.push(mediaObject(1, 0), mediaObject(1, 1))
    await flush()

    return Object.assign(c, { renditions })
  }

  test('live default: SUBSCRIBE the target from the next group, end the old one at its group end', async () => {
    const c = await playing([cmafTrack('v1'), cmafTrack('v2')])
    let resolved = false
    const switched = c.source.switch('v2').then(() => (resolved = true))
    await flush()
    expect(c.requests()).toEqual(['subscribe v1 next', 'subscribe v2 2.0-', 'update 0 1.0-1'])

    const [old, next] = c.client.requests
    old!.push(mediaObject(1, 2), mediaObject(2, 0)) // the old track's group 2 is past the switch point
    await flush()
    expect(c.requests().at(-1)).toBe('unsubscribe 0')

    expect(resolved).toBe(false) // until the new track's first packet

    next!.push(v2(2, 0))
    await switched

    expect(c.trace()).toEqual(['props live,mimeType,track', '1.0', '1.1', '1.2', 'props track', '2.0'])
    expect(c.renditions).toEqual(['v2'])
    expect(c.source.getRenditions().find((r) => r.active)?.id).toBe('v2')
  })

  test('live default: a switch up plays out the next group if it is arriving, and no later one', async () => {
    const header = { direction: 'in', streamId: 1, at: 0, kind: 'header', stream: 'subgroup', trackAlias: 0n } as const
    const set = [cmafTrack('v1', { bitrate: 1_000_000 }), cmafTrack('v2', { bitrate: 2_000_000 })]

    // Group 2's stream opened, but none of it reached the pipeline yet
    const next = await playing(set)
    next.client.emit('dataevent', { ...header, groupId: 2n })
    void next.source.switch('v2')
    await flush()
    expect(next.requests()).toEqual(['subscribe v1 next', 'subscribe v2 3.0-', 'update 0 1.0-2'])

    // Groups up to 4 opening means a backlog: only group 2 plays out
    const backlog = await playing(set)
    backlog.client.emit('dataevent', { ...header, groupId: 4n })
    void backlog.source.switch('v2')
    await flush()
    expect(backlog.requests()).toEqual(['subscribe v1 next', 'subscribe v2 3.0-', 'update 0 1.0-2'])
  })

  test('live default: a switch down leaves at the next group even when that one is arriving', async () => {
    const c = await playing([cmafTrack('v1', { bitrate: 1_000_000 }), cmafTrack('v2', { bitrate: 2_000_000 })])
    const switched = c.source.switch('v2')
    await flush()
    const [old, up] = c.client.requests
    old!.push(mediaObject(1, 2), mediaObject(2, 0))
    up!.push(v2(2, 0))
    await switched

    // v2's group 3 is arriving, but going down doesn't wait for it
    const header = { direction: 'in', streamId: 1, at: 0, kind: 'header', stream: 'subgroup', trackAlias: 1n } as const
    c.client.emit('dataevent', { ...header, groupId: 3n })
    void c.source.switch('v1')
    await flush()

    expect(c.requests().slice(-2)).toEqual(['subscribe v1 3.0-', 'update 1 2.0-2'])
  })

  test('live fast switch: the target joins at its switch point, the old one ends with its End Group', async () => {
    // Two qualities: within one, the climb moves instead of a switch
    const c = await playing([
      cmafTrack('v1', { height: 540, keyframeSpacing: 15 }),
      cmafTrack('v2', { height: 1080, keyframeSpacing: 60 }),
    ])

    void c.source.switch('v2')
    await flush()
    // Frames 15 and 16 delivered; v2 (groups 0, 4, 8, …) starts at frame 60, in group 4. v1 plays to frame 59, its group 3
    expect(c.requests().slice(1)).toEqual(['subscribe v2 4.0-', 'update 0 1.0-3'])
  })

  test('into another GoP ladder: enter at the nearest switch point, then move up the ladder', async () => {
    // As ch07_all: a ladder shares its resolution, not its measured bitrate
    const track = (name: string, height: number, bitrate: number, keyframeSpacing: number) =>
      cmafTrack(name, { height, bitrate, keyframeSpacing })
    // a15 is alone in its ladder, so nothing climbs before the switch
    const c = await playing([track('a15', 540, 1000, 15), track('b15', 1080, 3000, 15), track('b60', 1080, 2800, 60)])

    const b = (group: number, object = 0, name = 'b15') => mediaObject(group, object, null, name)
    const switched = c.source.switch('b60')
    await flush()
    // b15 switches at frame 30, b60 only at 60
    expect(c.requests().slice(1)).toEqual(['subscribe b15 2.0-', 'update 0 1.0-1'])

    c.client.requests[0]!.push(mediaObject(2, 0))
    c.client.requests[1]!.push(b(2))
    await switched
    await flush()

    // Then up to b60 at its next switch point: b15 plays to frame 59, its group 3
    expect(c.requests().slice(3)).toEqual(['unsubscribe 0', 'subscribe b60 4.0-', 'update 1 2.0-3'])

    c.client.requests[1]!.push(b(3), b(4))
    c.client.requests[2]!.push(b(4, 0, 'b60'))
    await flush()

    // One rendition per ladder, named after its longest GoP: the climb changes none
    expect(c.renditions).toEqual(['b60'])
    expect(c.trace().slice(-4)).toEqual(['2.0', '3.0', 'props track', '4.0'])
  })

  test('after the join on the shortest GoP, the ladder climbs to its longest, asking shortly before', async () => {
    const c = await playing([cmafTrack('v15', { keyframeSpacing: 15 }), cmafTrack('v60', { keyframeSpacing: 60 })])

    const poll = () => new Promise((resolve) => setTimeout(resolve, 150))
    await poll()

    // Frame 16 delivered: v60's switch point, frame 60, is more than two units (30 frames) away
    expect(c.requests()).toEqual(['subscribe v15 next'])

    c.client.requests[0]!.push(mediaObject(2, 0)) // frame 30
    await poll()

    // v60 starts at its group 4; v15 plays to frame 59, its group 3
    expect(c.requests().slice(1)).toEqual(['subscribe v60 4.0-', 'update 0 2.0-3'])

    // v15 plays to its switch point; its next group is past it
    c.client.requests[0]!.push(mediaObject(3, 0), mediaObject(4, 0))
    c.client.requests[1]!.push(mediaObject(4, 0, null, 'v60'))
    await flush()
    expect(c.trace().slice(-2)).toEqual(['props track', '4.0'])
    expect(c.renditions).toEqual([]) // one ladder is one rendition

    // Switching to the rendition playing does nothing
    await c.source.switch('v15')
    expect(c.requests()).toHaveLength(4)
  })

  test('a switch interrupts a climb waiting for its switch point when its own comes no later', async () => {
    const c = await playing([
      cmafTrack('v15', { height: 540, keyframeSpacing: 15 }),
      cmafTrack('v60', { height: 540, keyframeSpacing: 60 }),
      cmafTrack('b15', { height: 1080, keyframeSpacing: 15 }),
    ])

    c.client.requests[0]!.push(mediaObject(2, 0)) // frame 30
    await new Promise((resolve) => setTimeout(resolve, 150))

    // The climb to v60 is out, for frame 60: v15 ends with its group 3
    expect(c.requests().slice(1)).toEqual(['subscribe v60 4.0-', 'update 0 2.0-3'])

    const switched = c.source.switch('b15')
    await flush()

    // b15 switches at frame 45, before v60: the climb is cancelled and v15 now ends with its group 2
    expect(c.requests().slice(3)).toEqual(['subscribe b15 3.0-', 'unsubscribe 1', 'update 0 2.0-2'])

    c.client.requests[0]!.push(mediaObject(3, 0))
    c.client.requests[2]!.push(mediaObject(3, 0, null, 'b15'))
    await switched
    expect(c.renditions).toEqual(['b15'])
    expect(c.trace().slice(-3)).toEqual(['2.0', 'props track', '3.0'])
  })

  test('switchFrom: one soft SWITCH_FROM; old objects past the switch point are dropped', async () => {
    const c = await playing([cmafTrack('v1'), cmafTrack('v2')], { switchFrom: true })
    const switched = c.source.switch('v2')
    await flush()
    expect(c.requests()).toEqual(['subscribe v1 next', 'switch 0 v2 2.0- fill'])

    const options = c.client.sent<SwitchOptions>('switch')[0]!
    expect(options.switchMode).toBe(SwitchMode.Soft)

    // Both tracks arrive on the original stream
    c.client.last.push(mediaObject(1, 2), mediaObject(2, 0), v2(2, 0), mediaObject(2, 1), v2(2, 1))
    await switched
    await flush()
    expect(c.trace()).toEqual(['props live,mimeType,track', '1.0', '1.1', '1.2', 'props track', '2.0', '2.1'])
  })

  test('switchFrom: a climb still uses SUBSCRIBE + REQUEST_UPDATE, so a switch can interrupt it', async () => {
    const c = await playing(
      [
        cmafTrack('v15', { height: 540, keyframeSpacing: 15 }),
        cmafTrack('v60', { height: 540, keyframeSpacing: 60 }),
        cmafTrack('b15', { height: 1080, keyframeSpacing: 15 }),
      ],
      { switchFrom: true },
    )

    c.client.last.push(mediaObject(2, 0)) // frame 30
    await new Promise((resolve) => setTimeout(resolve, 150))
    expect(c.requests().slice(1)).toEqual(['subscribe v60 4.0-', 'update 0 2.0-3'])

    const switched = c.source.switch('b15')
    await flush()
    // v15 is still a subscription of its own to switch from; the climb's request is cancelled
    expect(c.requests().slice(3)).toEqual(['switch 0 b15 3.0- fill', 'unsubscribe 1'])

    c.client.last.push(mediaObject(3, 0), mediaObject(3, 0, null, 'b15'))
    await switched
    expect(c.renditions).toEqual(['b15'])
    expect(c.trace().slice(-3)).toEqual(['2.0', 'props track', '3.0'])
  })

  test('VOD: FETCH the target from the next group, cancel the old fetch at its group end', async () => {
    const c = await playing([cmafTrack('v1', { isLive: false }), cmafTrack('v2', { isLive: false })])
    c.sink.consumeSignals = false // nothing handles the flush

    void c.source.switch('v2')
    await flush()

    const [old, next] = c.client.requests
    old!.push(mediaObject(2, 0))
    next!.push(v2(2, 0))
    await flush()

    expect(c.requests()).toEqual(['fetch v1 0.0-', 'fetch v2 2.0-', 'fetchCancel 0'])
    expect(c.trace().slice(-2)).toEqual(['props track', '2.0'])
  })

  test('VOD with a media sink: flush, then fetch from the playhead, on the new track only', async () => {
    const { twoSecondTimeline, fakeCatalog } = await import('@/player/testing/cmaf')
    const set = [cmafTrack('v1', { isLive: false }), cmafTrack('v2', { isLive: false })]
    const c = await cmafChain(set, { catalog: fakeCatalog([], twoSecondTimeline()) })
    let flushes = 0
    await flush()

    c.sink.consumeSignals = false
    // As the MSE sink: on a flush, ask the source again from the playhead, through a seek upstream
    c.sink.pads[0]!.onSignal((signal) => signal.type === 'flush' && (flushes++, c.seek(3), true))

    c.client.last.push(mediaObject(1), mediaObject(2), mediaObject(3), mediaObject(4)) // far ahead of the playhead
    await flush()

    const switched = c.source.switch('v2')
    await flush()

    // 3 s is in group 2 of the timeline: only from there, only v2
    expect(flushes).toBe(1)
    expect(c.requests().slice(1)).toEqual(['fetchCancel 0', 'fetch v2 2.0-'])

    c.client.last.push(mediaObject(2, 0, null, 'v2'))
    await switched
    expect(c.trace().slice(-3)).toEqual(['props track', 'seek', '2.0'])
  })

  test('VOD after the eos: still flushes and fetches the new track from the playhead', async () => {
    const { twoSecondTimeline, fakeCatalog, endOfTrack } = await import('@/player/testing/cmaf')
    const set = [cmafTrack('v1', { isLive: false }), cmafTrack('v2', { isLive: false })]
    const c = await cmafChain(set, { catalog: fakeCatalog([], twoSecondTimeline()) })
    await flush()

    c.sink.consumeSignals = false
    c.sink.pads[0]!.onSignal((signal) => signal.type === 'flush' && (c.seek(3), true))

    // Everything delivered: no request is read anymore, the source waits for a seek
    c.client.last.push(mediaObject(1), mediaObject(2), endOfTrack(3))
    c.client.last.end()
    await flush()
    expect(c.trace().at(-1)).toBe('eos')

    const switched = c.source.switch('v2')
    await flush()
    expect(c.requests().at(-1)).toBe('fetch v2 2.0-')

    c.client.last.push(mediaObject(2, 0, null, 'v2'))
    await switched
  })

  test('unknown, active, and concurrent switches', async () => {
    const c = await playing([cmafTrack('v1'), cmafTrack('v2'), cmafTrack('v3')])

    await expect(c.source.switch('nope')).rejects.toThrow(PlayerError)
    await c.source.switch('v1')

    const first = c.source.switch('v2')
    const latest = c.source.switch('v3')

    await expect(first).rejects.toMatchObject({ code: 'ABORTED' })
    await flush()
    expect(c.requests().slice(1)).toEqual(['subscribe v3 2.0-', 'update 0 1.0-1'])

    c.client.last.push(mediaObject(2, 0, null, 'v3'))
    c.client.requests[0]!.end()
    await latest
  })

  test('a target that fails before its first packet rejects the switch, and the next one runs', async () => {
    vi.useFakeTimers()
    const c = await cmafChain([cmafTrack('v1'), cmafTrack('v2'), cmafTrack('v3')], { reconnectAttempts: 1 })
    await vi.advanceTimersByTimeAsync(0)
    c.client.last.push(mediaObject(1, 0))
    await vi.advanceTimersByTimeAsync(0)

    const failed = c.source.switch('v2')
    failed.catch(() => {})
    await vi.advanceTimersByTimeAsync(0)

    const [old, next] = c.client.requests
    old!.end() // the old track reaches its switch point
    await vi.advanceTimersByTimeAsync(0)
    next!.reset() // and the target fails: the set falls back to v1
    await vi.advanceTimersByTimeAsync(6000)

    c.client.last.push(mediaObject(5, 0))
    await vi.advanceTimersByTimeAsync(0)

    await expect(failed).rejects.toMatchObject({ code: 'UNSUPPORTED_SOURCE' })

    void c.source.switch('v3')
    await vi.advanceTimersByTimeAsync(0)
    expect(c.requests().at(-2)).toBe('subscribe v3 6.0-')
  })

  test('a switch before any data, or during a seek, restarts on the new track', async () => {
    const c = await cmafChain([cmafTrack('v1'), cmafTrack('v2')])
    await flush()

    const switched = c.source.switch('v2')
    await flush()

    c.client.last.push(v2(4))
    await switched
    expect(c.requests()).toEqual(['subscribe v1 next', 'subscribe v2 next', 'unsubscribe 0'])
  })

  test('selectRenditions: a deselected active rendition switches; none selected stops, a new selection resumes', async () => {
    const c = await playing([
      cmafTrack('v1', { bitrate: 1000 }),
      cmafTrack('v2', { bitrate: 900 }),
      cmafTrack('v3', { bitrate: 5000 }),
    ])

    void c.source.selectRenditions(['v2', 'v3'])
    await flush()
    expect(c.requests().slice(1, 2)).toEqual(['subscribe v2 2.0-'])

    c.client.requests[1]!.push(v2(2))
    c.client.requests[0]!.end()
    await flush()

    await c.source.selectRenditions([])
    await flush()
    expect(c.requests().at(-1)).toBe('unsubscribe 1')

    await c.source.selectRenditions(['v2'])
    await flush()
    c.client.last.push(v2(9))
    await flush()
    expect(c.requests().at(-1)).toBe('subscribe v2 next')
    expect(c.trace().slice(-2)).toEqual(['gap', '9.0'])
    expect(c.failures).toEqual([])
  })

  test('setTracks: a removed active track switches to the closest bitrate, an empty set removes the pad', async () => {
    // Live starts at the lower of two middles: v1
    const c = await playing([cmafTrack('v1', { bitrate: 1000 }), cmafTrack('v2', { bitrate: 1100 })])

    c.source.setTracks([cmafTrack('v2', { bitrate: 1100 }), cmafTrack('v3', { bitrate: 5000 })])
    await flush()
    expect(c.requests().slice(1, 2)).toEqual(['subscribe v2 2.0-'])

    expect(c.source.getRenditions().map((r) => [r.id, r.selected])).toEqual([
      ['v2', true],
      ['v3', true],
    ])

    c.source.setTracks([])
    expect(c.source.pads).toEqual([])
  })
}
