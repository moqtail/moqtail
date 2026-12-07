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
 * `SstsSource`: one switching set under SSTS. One child media source per track, of the
 * definition the probe picked for the set (`child`), subscribed into the set through request
 * hooks; the relay picks which track streams, and this source forwards whichever arrives.
 * Nothing here is specific to a packaging.
 */

import type { MOQtailClient } from '@/client/client'
import type { SubscribeOptions } from '@/client/types'
import type { SwitchingSetAssignment } from '@/model/parameters'
import { SourceElement, type BaseElement } from '@/player/element/base'
import type { ElementContext } from '@/player/element/context'
import { CapabilityCode, defineElement } from '@/player/element/define'
import {
  ABR,
  MEDIA_SOURCE,
  type CatalogTrack,
  type MediaSourceElement,
  type Rendition,
  type RequestHooks,
  type SwitchingSetOptions,
} from '@/player/element/interfaces'
import type { Pad, PadItem } from '@/player/element/pad'
import { PlayerError } from '@/player/error'
import { bitrateOf, rendition, renditionId, trackKey } from '@/player/util/track'
import { sstsAlgorithms } from './algorithms'
import { Forwarder, type Child } from './forward'

/** The next switching set ID per client: players can share one, and equal IDs would merge their sets. */
const nextSetId = new WeakMap<MOQtailClient, bigint>()

/** @public The optional extension fields `ssts()` sends with every switching set assignment. */
export interface SstsAssignmentOptions {
  /** The subscriber's reorder buffer in ms; omitted leaves the extension off the wire. */
  readonly subscriberBufferMs?: bigint
  /** Algorithm-specific knobs, in wire order. */
  readonly algorithmParams?: readonly bigint[]
}

/** @public The switching set source of the `ssts()` plugin. */
export class SstsSource extends SourceElement implements MediaSourceElement {
  readonly options: SwitchingSetOptions
  readonly pad: Pad
  /** The negotiated algorithms (`sstsAlgorithms`), most preferred first, read at init. */
  readonly algorithms: readonly bigint[]
  readonly #subscriberBufferMs: bigint | undefined
  readonly #algorithmParams: readonly bigint[] | undefined
  #algorithm: bigint
  readonly #children = new Map<string, Child>()
  #tracks: readonly CatalogTrack[]
  #selected: Set<string>
  /** The rendition a manual switch pins the relay to: every track stays in the set. */
  #pinned: string | undefined
  /** Automatic switching paused: `activate` is 0. */
  #paused = false
  readonly #forward: Forwarder
  #setId: { client: MOQtailClient; id: bigint } | undefined
  #algorithmCalls = 0
  #algorithmLock = Promise.resolve()

  /** `preferred` is the plugin's list, most preferred first; the source starts on the first negotiated one. */
  constructor(
    context: ElementContext,
    options: SwitchingSetOptions,
    preferred: readonly bigint[],
    assignment: SstsAssignmentOptions = {},
  ) {
    super(context)
    this.options = options
    this.#subscriberBufferMs = assignment.subscriberBufferMs
    this.#algorithmParams = assignment.algorithmParams
    const first = context.tracks[0]!
    this.#tracks = context.tracks
    this.#selected = new Set(context.tracks.map((t) => this.#id(t)))

    // The draft has no selection rule (SSTS 3): our preference order decides
    this.algorithms = sstsAlgorithms(context.client.serverSetup, preferred)
    this.#algorithm = this.algorithms[0] ?? 0n

    // What the child emits, which isn't always the catalog's packaging: a LOCMAF child emits CMAF
    const packaging = options.child.capabilities
      .flat()
      .find((c) => c.direction === 'out' && c.code === CapabilityCode.PACKAGING)?.value
    this.pad = this.createPad('src', [
      { direction: 'out', code: CapabilityCode.PACKAGING, value: packaging ?? first.packaging },
      { direction: 'out', code: CapabilityCode.ROLE, value: first.role ?? 'video' },
    ])

    this.#forward = new Forwarder({
      context,
      pad: this.pad,
      child: options.child,
      selected: () => this.#selectedChildren(),
      childOf: (element) => [...this.#children.values()].find((c) => c.element === element),
      sinkPadOf: (child) => this.pads.find((p) => p.direction === 'sink' && p.peers[0]?.element === child.element),
      renditionChanged: (track) => this.context.player.emit('renditionchange', this, this.#rendition(track)),
    })

    this.pad.onSignal((signal) => {
      if (signal.type !== 'seek') return false
      void this.#forward.seek(signal.mediaTime)
      return true
    })

    this.on('padadded', (sink) => {
      if (sink.direction !== 'sink') return
      sink.onEvent((event) => this.#forward.onChildEvent(sink.peers[0]?.element, event))
      // Children's signals stop here, as their events do
      sink.onSignal(() => true)
    })
    this.on('padremoved', (sink) => {
      if (sink.direction === 'sink') this.#onChildRemoved(sink)
    })

    this.emit('nomorepads')
  }

  get algorithm(): bigint {
    return this.#algorithm
  }

  /**
   * @internal Loads a child per track, in parallel: the publisher activates once all are assigned
   * (SSTS 6.3). The set plays on the children that loaded; it fails only when none did.
   */
  async start(): Promise<void> {
    const results = await Promise.allSettled(this.#tracks.map((t) => this.#load(t)))
    const errors = results.flatMap((r) => (r.status === 'rejected' ? [r.reason] : []))
    if (errors.length < results.length) return

    const code = errors[0] instanceof PlayerError ? errors[0].code : 'UNSUPPORTED_SOURCE'
    throw new PlayerError(code, 'Every track of the switching set failed to load', {
      element: 'ssts',
      cause: new AggregateError(errors),
    })
  }

  /** The chain only offers pads of elements this one loaded: take them all. */
  override negotiate(): boolean {
    return true
  }

  override receive(pad: Pad, item: PadItem): Promise<void> {
    return this.#forward.receive(pad.peers[0]?.element, item)
  }

  getRenditions(): Rendition[] {
    return this.#tracks.map((t) => this.#rendition(t))
  }

  /** Pins the relay to one track: the same as selecting only it. */
  async switch(renditionId: string): Promise<void> {
    if (!this.#tracks.some((t) => this.#id(t) === renditionId)) {
      throw new PlayerError('UNSUPPORTED_SOURCE', `No rendition ${renditionId}`, { element: 'ssts' })
    }
    await this.selectRenditions([renditionId])
  }

  /**
   * Changes the switching set (SSTS 6.2): a deselected track is unsubscribed, a selected one
   * subscribed again. A single selection keeps every track in the set and pins it by threshold.
   */
  async selectRenditions(renditionIds: string[]): Promise<void> {
    const children = [...this.#children.values()]
    const before = children.map((c) => this.#isMember(c))
    const wasPinned = this.#pinned !== undefined

    this.#selected = new Set(renditionIds)
    this.#pinned = renditionIds.length === 1 && this.#tracks.length > 1 ? renditionIds[0] : undefined
    this.context.player.emit('selectionchange', this)

    await Promise.all(
      children.map((child, i) => {
        const member = this.#isMember(child)
        if (before[i] === member) return

        if (!member) delete child.subscription

        return child.element?.selectRenditions(member ? [this.#id(child.track)] : [])
      }),
    )

    // A pin changes every threshold; subscriptions made above already carry the new ones
    if (wasPinned || this.#pinned !== undefined) {
      await Promise.all(this.#subscribed().map((c) => this.#update(c)))
    }
  }

  /** New tracks get a child, selected unless a track is pinned; removed ones are released. */
  setTracks(tracks: readonly CatalogTrack[]): void {
    const keepSelection = this.#pinned !== undefined
    const next = new Set(tracks.map(trackKey))

    for (const [key, child] of this.#children) {
      if (next.has(key)) continue
      this.#children.delete(key)
      if (child.element) void this.context.release(child.element)
    }

    for (const track of tracks) {
      if (this.#children.has(trackKey(track))) continue
      if (!keepSelection) this.#selected.add(this.#id(track))
      void this.#load(track).catch(() => {})
    }

    this.#tracks = tracks
  }

  /** Pauses automatic switching: `activate` 0 on the set (SSTS 6.2). */
  pauseSwitching(): Promise<void> {
    this.#paused = true
    return this.#updateOne()
  }

  /** Resumes automatic switching: `activate` back to the set size. */
  resumeSwitching(): Promise<void> {
    this.#paused = false
    return this.#updateOne()
  }

  /**
   * Moves the whole set to another negotiated algorithm with a REQUEST_UPDATE per subscription;
   * a rejected update rolls the others back, so the set never carries two algorithms.
   * With concurrent calls the latest wins and earlier ones reject with `ABORTED`.
   */
  async setAlgorithm(id: bigint): Promise<void> {
    if (!this.algorithms.includes(id)) {
      throw new PlayerError('UNSUPPORTED_SOURCE', `SSTS algorithm ${id} wasn't negotiated`, { element: 'ssts' })
    }

    const call = ++this.#algorithmCalls
    const previous = this.#algorithmLock
    const done = Promise.withResolvers<void>()
    this.#algorithmLock = done.promise

    try {
      await previous
      if (call !== this.#algorithmCalls) throw new PlayerError('ABORTED', 'A later setAlgorithm superseded this one')
      if (id !== this.#algorithm) await this.#moveSetTo(id)
    } finally {
      done.resolve()
    }
  }

  async #load(track: CatalogTrack): Promise<void> {
    const child: Child = { track, properties: {}, eos: false }
    this.#children.set(trackKey(track), child)

    const { switchFrom, ranges } = this.options

    let element: BaseElement
    try {
      element = await this.context.load(this.options.child, {
        tracks: [track],
        options: {
          ...(switchFrom !== undefined && { switchFrom }),
          ...(ranges && { ranges }),
          requests: this.#hooks(child),
        },
      })
    } catch (error) {
      // A child that never loaded can't count toward `activate`, or the relay would wait for it
      this.#children.delete(trackKey(track))
      throw error
    }

    child.element = element as unknown as BaseElement & MediaSourceElement
    // shortcut: an unselected new track subscribes once before it's taken out; a load option could skip that
    if (!this.#isMember(child)) await child.element.selectRenditions([])
  }

  /** Every SUBSCRIBE of the set carries its assignment, and no FORWARD: the publisher owns it (SSTS 6.3). */
  #hooks(child: Child): RequestHooks {
    return {
      subscribe: (track, { forward: _, ...options }) => ({
        ...options,
        parameters: { ...options.parameters, switchingSetAssignment: this.#assignment(track) },
      }),
      subscribed: (_, result) => {
        const replaced = child.subscription !== undefined
        child.subscription = { result }

        // The publisher dropped the old one from its count (SSTS 6.3): re-send the set size
        if (replaced) void this.#update(child).catch(() => {})
      },
    }
  }

  #assignment(track: CatalogTrack): SwitchingSetAssignment {
    const activate = this.#paused ? 0n : BigInt(this.#selectedChildren().length)

    // A pinned track has 1 and the others 0, so the relay picks it at any throughput
    const pinned = this.#pinned !== undefined
    const kbps = pinned ? BigInt(this.#pinned === this.#id(track)) : BigInt(Math.round(bitrateOf(track) / 1000))

    return {
      switchingSetId: this.#setIdFor(this.context.client),
      algorithmId: this.#algorithm,
      throughputThresholdKbps: kbps,
      setThroughputWeight: 1n,
      activateSwitching: activate,
      setRank: 0,
      ...(this.#subscriberBufferMs !== undefined && { subscriberBufferMs: this.#subscriberBufferMs }),
      ...(this.#algorithmParams !== undefined && { algorithmParams: this.#algorithmParams }),
    }
  }

  /** Unique per client, and taken again on the client after a reconnect. */
  #setIdFor(client: MOQtailClient): bigint {
    if (this.#setId?.client !== client) {
      const id = nextSetId.get(client) ?? 0n
      nextSetId.set(client, id + 1n)
      this.#setId = { client, id }
    }

    return this.#setId.id
  }

  /** Updates every subscription to algorithm `id`; one rejected update rolls the others back. */
  async #moveSetTo(id: bigint): Promise<void> {
    const before = this.#algorithm
    this.#algorithm = id
    const children = this.#subscribed()

    const results = await Promise.allSettled(children.map((c) => this.#update(c)))
    const failed = results.find((r): r is PromiseRejectedResult => r.status === 'rejected')
    if (!failed) return

    this.#algorithm = before
    await Promise.allSettled(children.filter((_, i) => results[i]!.status === 'fulfilled').map((c) => this.#update(c)))

    throw failed.reason
  }

  /** A REQUEST_UPDATE with only the assignment (no priority, no forward). */
  #update(child: Child): Promise<void> {
    const subscription = child.subscription
    if (!subscription) return Promise.resolve()

    return this.context.client.subscribeUpdate({
      subscriptionRequestId: subscription.result.requestId,
      parameters: { switchingSetAssignment: this.#assignment(child.track) },
    })
  }

  /** `activate` changes for the whole set through one of its subscriptions. */
  async #updateOne(): Promise<void> {
    const [child] = this.#subscribed()
    if (child) await this.#update(child)
  }

  #subscribed(): Child[] {
    return [...this.#children.values()].filter((c) => c.subscription && this.#isMember(c))
  }

  #selectedChildren(): Child[] {
    return [...this.#children.values()].filter((c) => this.#isMember(c))
  }

  #isMember(child: Child): boolean {
    return this.#pinned !== undefined || this.#selected.has(this.#id(child.track))
  }

  /** A child that removes its pad is dropped; with none left, so is the source pad. */
  #onChildRemoved(sink: Pad): void {
    const from = sink.peers[0]?.element
    if (this.#forward.seekChildRemoved(from)) return

    for (const [key, child] of this.#children) if (child.element === from) this.#children.delete(key)

    if (this.#children.size === 0 && this.pads.includes(this.pad)) this.removePad(this.pad)
    else this.#forward.endIfDone()
  }

  #rendition(track: CatalogTrack): Rendition {
    return rendition(track, this.context.catalog, {
      active: this.#forward.arriving?.track === track,
      selected: this.#selected.has(this.#id(track)),
    })
  }

  #id(track: CatalogTrack): string {
    return renditionId(track, this.context.catalog)
  }
}

/**
 * The switch source of `ssts()`, for the plugin's `algorithms`. The catalog element loads it
 * for a set with `{ child }`, the definition the probe picked. Any media track is fine, since
 * nothing here is specific to a packaging. Pads carry their own capabilities, so it lists none.
 */
export function sstsSource(algorithms: readonly bigint[], assignment: SstsAssignmentOptions = {}) {
  return defineElement({
    type: 'source',
    name: 'ssts',
    capabilities: [],
    // The relay picks the track among the selected ones
    provides: [MEDIA_SOURCE, ABR],
    // SSTS switches subscriptions: a VOD FETCH has no switching set, and every child would play
    probe: (ids) => ids.isLive === true && (ids.role === 'video' || ids.role === 'audio'),
    init: async (context, options?: SwitchingSetOptions) => {
      if (!options?.child.provides?.includes(MEDIA_SOURCE)) {
        throw new PlayerError('UNSUPPORTED_SOURCE', 'An SSTS child must be a media source', { element: 'ssts' })
      }
      if (context.tracks.length === 0) {
        throw new PlayerError('UNSUPPORTED_SOURCE', 'The SSTS source needs at least one track', { element: 'ssts' })
      }
      // Whoever loads it, SSTS is never used on a session that didn't negotiate it (SSTS 3)
      if (sstsAlgorithms(context.client.serverSetup, algorithms).length === 0) {
        throw new PlayerError('UNSUPPORTED_SOURCE', 'The session did not negotiate SSTS', { element: 'ssts' })
      }

      const source = new SstsSource(context, options, algorithms, assignment)
      await source.start()
      return source
    },
  })
}

if (import.meta.vitest) {
  const { test, expect, vi, afterEach } = import.meta.vitest
  const { PublishDoneStatusCode } = await import('@/model/constants')
  type MessageParameters = import('@/model/parameters').MessageParameters
  const { Cmaf } = await import('@/player/elements/cmaf')
  const { packetOf } = await import('@/player/element/pad')
  const { SSTS_ALGORITHMS } = await import('./algorithms')
  const { cmafTrack, fakeCatalog, requested, twoSecondTimeline } = await import('@/player/testing/cmaf')
  const { FakeClient, mediaObject } = await import('@/player/testing/client')
  const { collectingSink, flush, packet, testChain, testSource } = await import('@/player/testing/elements')
  type Sink = import('@/player/testing/elements').CollectingSink
  type UpdateOptions = import('@/client/types').SubscribeUpdateOptions
  afterEach(() => void vi.useRealTimers())

  /** SSTS sources over `child` (CMAF by default), one per set, on one `FakeClient`. */
  async function sstsChain(
    sets: CatalogTrack[][],
    options: {
      /** The server's; ours are `preferred`, default `SSTS_ALGORITHMS`. */
      algorithms?: bigint[]
      preferred?: bigint[]
      child?: typeof Cmaf
      catalog?: ReturnType<typeof fakeCatalog>
      subscriberBufferMs?: bigint
      algorithmParams?: readonly bigint[]
    } = {},
  ) {
    const client = new FakeClient()
    client.serverSetup = { kind: 'setup', options: { sstsAlgorithms: options.algorithms ?? [0n, 0xff01n] } }

    const { chain, failures } = testChain(
      () => [],
      () => client,
    )

    const ssts = sstsSource(options.preferred ?? SSTS_ALGORITHMS, {
      ...(options.subscriberBufferMs !== undefined && { subscriberBufferMs: options.subscriberBufferMs }),
      ...(options.algorithmParams !== undefined && { algorithmParams: options.algorithmParams }),
    })
    const sources: SstsSource[] = []
    let sink!: Sink

    chain.addSource(
      testSource({
        script: async (parent) => {
          for (const tracks of sets) {
            const request = { tracks, options: { child: options.child ?? Cmaf } }
            sources.push(
              await parent.ctx.load(ssts, { ...request, ...(options.catalog && { catalog: options.catalog }) }),
            )
          }

          parent.emit('nomorepads')
        },
      }),
      {},
    )
    chain.addSink(collectingSink({ setup: (k) => ((sink = k), (k.accept = () => true)) }))

    await chain.init(new AbortController().signal)

    const renditions: string[] = []
    chain.host.player.on('renditionchange', (_, rendition) => renditions.push(rendition.id))
    await flush()

    return {
      client,
      sources,
      source: sources[0]!,
      sink,
      failures,
      renditions,
      /** A track's latest subscription. */
      request: (name: string) =>
        client.requests.filter((r) => r.kind === 'subscribe' && requested(r.options) === name).at(-1)!,
      trace: () =>
        sink.items().map((item) => {
          if (item.type === 'packet') return `${item.packet.location.group}.${item.packet.location.object}`
          if (item.type === 'properties') return `props ${item.properties.track ?? ''}`.trim()
          if (item.type === 'frame') return 'frame'
          return item.event.type === 'discontinuity' ? item.event.reason : item.event.type
        }),
    }
  }

  /** The assignment a SUBSCRIBE or REQUEST_UPDATE carries, in short. */
  function assigned(options: { parameters?: MessageParameters | undefined }): string {
    const a = options.parameters?.switchingSetAssignment

    return a
      ? `set ${a.switchingSetId} alg ${a.algorithmId} kbps ${a.throughputThresholdKbps} activate ${a.activateSwitching}`
      : 'none'
  }
  const v = (name: string, bitrate = 1_000_000) => cmafTrack(name, { bitrate })

  test('only live media tracks are probed: a VOD set has nothing to switch', () => {
    const { probe } = sstsSource(SSTS_ALGORITHMS)
    expect([
      probe({ role: 'video', isLive: true }),
      probe({ role: 'audio', isLive: true }),
      probe({ role: 'video', isLive: false }),
      probe({ role: 'video' }),
      probe({ role: 'subtitle', isLive: true }),
    ]).toEqual([true, true, false, false, false])
  })

  test('the configured budget and algorithm params reach every assignment', async () => {
    const c = await sstsChain([[v('v1')]], {
      algorithms: [0xff04n],
      preferred: [0xff04n],
      subscriberBufferMs: 400n,
      algorithmParams: [25n, 2n, 0n],
    })

    expect(c.request('v1').options.parameters?.switchingSetAssignment).toMatchObject({
      algorithmId: 0xff04n,
      subscriberBufferMs: 400n,
      algorithmParams: [25n, 2n, 0n],
    })
  })

  test('every track subscribes into its set: negotiated algorithm, activate = set size, no FORWARD, IDs per client', async () => {
    const audio = cmafTrack('a1', { role: 'audio', bitrate: 128_000 })
    const c = await sstsChain([[v('v1', 800_000), v('v2', 2_000_000)], [audio]], { algorithms: [7n, 0xff01n] })

    const subscribes = c.client.sent<SubscribeOptions>('subscribe')
    expect(subscribes.map((s) => [requested(s), s.forward, assigned(s)])).toEqual([
      ['v1', undefined, 'set 0 alg 65281 kbps 800 activate 2'],
      ['v2', undefined, 'set 0 alg 65281 kbps 2000 activate 2'],
      ['a1', undefined, 'set 1 alg 65281 kbps 128 activate 1'],
    ])

    expect(c.sources.map((s) => [s.algorithms, s.algorithm])).toEqual([
      [[0xff01n], 0xff01n],
      [[0xff01n], 0xff01n],
    ])
    expect(c.sources[1]!.pad.capabilities.map((cap) => cap.value)).toEqual(['cmaf', 'audio'])

    // The first of ours that the peer accepts
    expect((await sstsChain([[v('v1')]])).source.algorithm).toBe(0n)
    expect((await sstsChain([[v('v1')]], { preferred: [0xff01n, 0n] })).source.algorithm).toBe(0xff01n)
  })

  test('the arriving track writes its properties first and is the active one; one eos after every child', async () => {
    const c = await sstsChain([[v('v1'), v('v2')]])

    c.request('v1').push(mediaObject(1, 0))
    await flush()
    c.request('v2').push(mediaObject(2, 0, null, 'v2'))
    await flush()
    c.request('v1').end(PublishDoneStatusCode.TrackEnded)
    await flush()

    expect(c.trace()).toEqual(['props v1', '1.0', 'props v2', '2.0'])
    c.request('v2').end(PublishDoneStatusCode.TrackEnded)
    await flush()
    expect(c.trace().slice(-1)).toEqual(['eos'])

    expect(c.renditions).toEqual(['v1', 'v2'])
    expect(c.source.getRenditions().map((r) => [r.id, r.active])).toEqual([
      ['v1', false],
      ['v2', true],
    ])
  })

  test('selectRenditions unsubscribes and re-adds; a retry re-sends activate', async () => {
    const c = await sstsChain([[v('v1'), v('v2'), v('v3')]])
    vi.useFakeTimers()

    await c.source.selectRenditions(['v1', 'v2'])
    await vi.advanceTimersByTimeAsync(0)
    expect(c.client.sent('unsubscribe')).toEqual([2n])

    c.request('v1').reset()
    await vi.advanceTimersByTimeAsync(6000)

    // The retry carries the current set size, then the count is sent again for the replacement
    const retry = c.client.sent<SubscribeOptions>('subscribe').at(-1)!
    expect([requested(retry), assigned(retry)]).toEqual(['v1', 'set 0 alg 0 kbps 1000 activate 2'])

    const [update] = c.client.sent<UpdateOptions>('subscribeUpdate')
    expect(update).toEqual({ subscriptionRequestId: 3n, parameters: { switchingSetAssignment: expect.any(Object) } })
    expect(assigned(update!)).toBe('set 0 alg 0 kbps 1000 activate 2')

    await c.source.selectRenditions(['v1', 'v2', 'v3'])
    await vi.advanceTimersByTimeAsync(0)

    const added = c.client.sent<SubscribeOptions>('subscribe').at(-1)!
    expect([requested(added), assigned(added)]).toEqual(['v3', 'set 0 alg 0 kbps 1000 activate 3'])

    expect(c.failures).toEqual([])
  })

  test('switch pins one track by threshold, keeping the set; selecting all restores the bitrates', async () => {
    const c = await sstsChain([[v('v1', 800_000), v('v2', 2_000_000), v('v3', 4_000_000)]])
    await c.source.selectRenditions(['v1', 'v2'])
    await flush()

    c.client.calls.length = 0
    await expect(c.source.switch('nope')).rejects.toMatchObject({ code: 'UNSUPPORTED_SOURCE' })

    await c.source.switch('v2')
    await flush()

    const updates = () => c.client.sent<UpdateOptions>('subscribeUpdate').map((u) => assigned(u))
    const v3 = c.client.sent<SubscribeOptions>('subscribe')
    expect(v3.map((s) => [requested(s), assigned(s)])).toEqual([['v3', 'set 0 alg 0 kbps 0 activate 3']])
    expect(updates()).toEqual(['set 0 alg 0 kbps 0 activate 3', 'set 0 alg 0 kbps 1 activate 3'])
    expect(c.client.sent('unsubscribe')).toEqual([])

    expect(c.source.getRenditions().map((r) => [r.id, r.selected])).toEqual([
      ['v1', false],
      ['v2', true],
      ['v3', false],
    ])

    c.client.calls.length = 0
    await c.source.selectRenditions(['v1', 'v2', 'v3'])

    expect(updates()).toEqual([
      'set 0 alg 0 kbps 800 activate 3',
      'set 0 alg 0 kbps 2000 activate 3',
      'set 0 alg 0 kbps 4000 activate 3',
    ])
  })

  test('pausing and resuming switching sends only the assignment', async () => {
    const c = await sstsChain([[v('v1'), v('v2')]])
    await c.source.pauseSwitching()
    await c.source.resumeSwitching()

    const updates = c.client.sent<UpdateOptions>('subscribeUpdate')
    expect(updates.map((u) => [Object.keys(u).sort(), assigned(u)])).toEqual([
      [['parameters', 'subscriptionRequestId'], 'set 0 alg 0 kbps 1000 activate 0'],
      [['parameters', 'subscriptionRequestId'], 'set 0 alg 0 kbps 1000 activate 2'],
    ])
  })

  test('setAlgorithm moves the whole set, later subscriptions follow, and a rejected update rolls back', async () => {
    const c = await sstsChain([[v('v1'), v('v2')]])

    await expect(c.source.setAlgorithm(7n)).rejects.toMatchObject({ code: 'UNSUPPORTED_SOURCE' })
    await c.source.setAlgorithm(0xff01n)

    const updates = () =>
      c.client.sent<UpdateOptions>('subscribeUpdate').map((u) => `${u.subscriptionRequestId} ${assigned(u)}`)
    expect(updates()).toEqual(['0 set 0 alg 65281 kbps 1000 activate 2', '1 set 0 alg 65281 kbps 1000 activate 2'])

    await c.source.selectRenditions([])
    await c.source.selectRenditions(['v1', 'v2'])
    await flush()
    expect(assigned(c.client.sent<SubscribeOptions>('subscribe').at(-1)!)).toContain('alg 65281')

    c.client.calls.length = 0
    c.client.update = (args) => {
      if (args.subscriptionRequestId === 2n) throw new Error('rejected')
    }

    await expect(c.source.setAlgorithm(0n)).rejects.toThrow('rejected')
    expect(c.source.algorithm).toBe(0xff01n)
    expect(updates()).toEqual([
      '2 set 0 alg 0 kbps 1000 activate 2',
      '3 set 0 alg 0 kbps 1000 activate 2',
      '3 set 0 alg 65281 kbps 1000 activate 2',
    ])

    c.client.update = () => {}
    const first = c.source.setAlgorithm(0n)
    const latest = c.source.setAlgorithm(0xff01n)

    await expect(first).rejects.toMatchObject({ code: 'ABORTED' })
    await latest
    expect(c.source.algorithm).toBe(0xff01n)
  })

  test('a seek is answered once: routed at the live edge, a separate child behind it', async () => {
    const c = await sstsChain([[v('v1'), v('v2')]], { catalog: fakeCatalog([], twoSecondTimeline()) })
    c.request('v1').push(mediaObject(5), mediaObject(6))
    await flush()

    c.sink.pads[0]!.signal({ type: 'seek', mediaTime: 60 }) // group 31, past the edge
    await flush()
    c.request('v1').push(mediaObject(40))
    await flush()

    expect(c.trace().slice(-2)).toEqual(['seek', '40.0'])

    c.sink.pads[0]!.signal({ type: 'seek', mediaTime: 5 }) // group 3, behind it
    await flush()
    const history = c.client.requests.at(-1)!
    expect(history.kind).toBe('fetch')
    expect(assigned(history.options)).toBe('none') // a fetch is outside the set

    c.request('v1').push(mediaObject(41)) // the set waits behind the history
    history.push(mediaObject(3), mediaObject(40))
    history.end()
    await flush()

    c.request('v1').push(mediaObject(42))
    await flush()

    expect(c.trace().slice(5)).toEqual(['props v1', 'seek', '3.0', '40.0', 'props v1', 'gap', '42.0'])
  })

  test('a seek child that fails to load answers its seek as failed', async () => {
    const child = testSource({
      media: true,
      script: (s, options) => {
        if (options?.['ranges']) throw new PlayerError('UNSUPPORTED_SOURCE', 'no history')

        const pad = s.addPad()
        s.emit('nomorepads')

        const object = mediaObject(5)
        void pad.write({ type: 'packet', packet: packetOf('v1', object, object.payload!) })
      },
    })
    const c = await sstsChain([[v('v1')]], {
      child: child as unknown as typeof Cmaf,
      catalog: fakeCatalog([], twoSecondTimeline()),
    })

    c.sink.pads[0]!.signal({ type: 'seek', mediaTime: 5 }) // group 3, behind group 5
    await flush()

    expect(c.sink.items().at(-1)).toEqual({
      type: 'event',
      event: { type: 'discontinuity', reason: 'seek', failed: true },
    })
  })

  test('setTracks loads new tracks into the set and releases removed ones', async () => {
    const c = await sstsChain([[v('v1'), v('v2')]])
    c.source.setTracks([v('v1'), v('v3')])
    await flush()

    expect(c.client.sent('unsubscribe')).toEqual([1n])

    const added = c.client.sent<SubscribeOptions>('subscribe').at(-1)!
    expect([requested(added), assigned(added)]).toEqual(['v3', 'set 0 alg 0 kbps 1000 activate 2'])
  })

  test('any media source can be the child, with the set’s packaging; others are rejected', async () => {
    const loc = testSource({
      media: true,
      script: (s) => {
        const pad = s.addPad([{ direction: 'out', code: CapabilityCode.PACKAGING, value: 'loc' }])
        s.emit('nomorepads')
        void pad.write(packet(1))
      },
    })

    const c = await sstsChain([[cmafTrack('l1', { packaging: 'loc' })]], { child: loc as unknown as typeof Cmaf })
    expect(c.source.pad.capabilities.map((cap) => cap.value)).toEqual(['loc', 'video'])
    expect(c.sink.items().filter((i) => i.type === 'packet')).toHaveLength(1)

    // The pad carries what the child emits: LOCMAF tracks rebuilt into CMAF
    const { Locmaf } = await import('@/player/elements/locmaf')
    const locmaf = cmafTrack('m1', { packaging: 'locmaf', packagingMetadata: { version: '0.4' } })
    const rebuilt = await sstsChain([[locmaf]], { child: Locmaf as unknown as typeof Cmaf })
    expect(rebuilt.source.pad.capabilities.map((cap) => cap.value)).toEqual(['cmaf', 'video'])

    await expect(sstsChain([[v('v1')]], { child: testSource() as unknown as typeof Cmaf })).rejects.toMatchObject({
      code: 'UNSUPPORTED_SOURCE',
    })
  })

  test('a session without SSTS is refused before anything is sent', async () => {
    await expect(sstsChain([[v('v1')]], { algorithms: [7n] })).rejects.toMatchObject({ code: 'UNSUPPORTED_SOURCE' })
  })

  test('start fails only when every child fails; otherwise the set plays on the others', async () => {
    const failing = (bad: string[]) =>
      testSource({
        media: true,
        script: (s) => {
          const name = s.ctx.tracks[0]!.name
          if (bad.includes(name)) throw new PlayerError('MEDIA_FAILURE', `no ${name}`)

          const pad = s.addPad([{ direction: 'out', code: CapabilityCode.PACKAGING, value: 'cmaf' }])
          s.emit('nomorepads')
          void pad.write(packet(1))
        },
      }) as unknown as typeof Cmaf

    await expect(sstsChain([[v('v1'), v('v2')]], { child: failing(['v1', 'v2']) })).rejects.toMatchObject({
      code: 'MEDIA_FAILURE',
      cause: { errors: [expect.any(PlayerError), expect.any(PlayerError)] },
    })

    const c = await sstsChain([[v('v1'), v('v2')]], { child: failing(['v1']) })
    expect(c.sink.items().filter((i) => i.type === 'packet')).toHaveLength(1)
    expect(c.failures).toEqual([])
  })
}
