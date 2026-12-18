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

import type { DataObjectEvent } from 'moqtail/client'
import type { Location } from 'moqtail/model'
import {
  eachClient,
  followData,
  parseMsfUrl,
  type AbrController,
  type MOQtailPlayer,
  type Rendition,
} from 'moqtail/player'
import { seconds, videoLadder, type Ladder } from '../ladder'
import { SKIPS, SwmaRule, type Move } from './rule'

/** @public What the controller did on an estimate or a skipped group, for logging. */
export interface SwmaDecision {
  action: 'up' | 'down' | 'stay'
  /** Set on a switch: `start` for the move to the lowest rendition on attach. */
  cause?: 'start' | 'estimate' | 'fast' | 'congestion'
  /** The mean of the last two samples in bits per second, NaN until the second sample. */
  estimate: number
  playing: number
  /** Set on a switch: the bitrate asked for. */
  switchedTo?: number
}

const MIN_SAMPLE_SECONDS = 0.001
/**
 * A keyframe in one read says the link is fast only when, at the up band, it would take longer
 * than a long main-thread task to arrive: a task that delays the reader also puts it in one read.
 */
const LONG_TASK_SECONDS = 0.05

const decoder = new TextDecoder()

interface Playing extends Ladder {
  playing: Rendition
}

interface Session {
  player: MOQtailPlayer
  rule: SwmaRule
  /** The rendition last asked for, until it plays. */
  requested: string | undefined
  stop: () => void
}

/**
 * @public
 * SWMA for live playback: a throughput rule. It measures the link on the first object of each
 * group, the keyframe, and moves when three estimates within 5 s clear its bands.
 */
export class SwmaAbrController implements AbrController {
  readonly #up: number
  readonly #down: number
  readonly #onDecision: ((decision: SwmaDecision) => void) | undefined
  /** Only the first attach starts at the lowest rendition: a later one, say after a pick by hand, keeps what plays. */
  #started = false
  #session: Session | undefined

  constructor(up: number, down: number, onDecision?: (decision: SwmaDecision) => void) {
    this.#up = up
    this.#down = down
    this.#onDecision = onDecision
  }

  attach(player: MOQtailPlayer): void {
    this.detach()
    const session: Session = {
      player,
      rule: new SwmaRule(this.#up, this.#down),
      requested: undefined,
      stop: () => {},
    }

    const awaitingFirst = new Set<number>()
    const unfollow = followData(player, (event, track, header) => {
      if (header.stream !== 'subgroup') return
      if (event.kind === 'header') awaitingFirst.add(event.streamId)
      if (event.kind === 'end') awaitingFirst.delete(event.streamId)
      if (event.kind !== 'object' || !awaitingFirst.delete(event.streamId)) return

      const ladder = this.#start(session)
      if (ladder && track !== undefined && inLadder(ladder, track)) this.#sampled(session, ladder, event)
    })

    const unclient = eachClient(player, (client) => {
      // The last group counted per request: several gaps in one group count once
      const counted = new Map<bigint, bigint>()
      const onGap = (requestId: bigint, from: Location, to: Location) => {
        const alias = client.subscriptionAliasMap.get(requestId)
        const name = alias === undefined ? undefined : client.aliasFullTrackNameMap.get(alias)
        const ladder = this.#start(session)
        if (!name || !ladder || !inLadder(ladder, decoder.decode(name.name))) return

        // `to` was released, so its group counts only when the gap stays within it
        const last = to.group > from.group ? to.group - 1n : from.group
        const previous = counted.get(requestId)
        const first = previous !== undefined && previous >= from.group ? previous + 1n : from.group
        if (first > last) return

        counted.set(requestId, last)
        // More than SKIPS groups at once act no differently from SKIPS
        const groups = Math.min(Number(last - first + 1n), SKIPS)
        for (let i = 0; i < groups; i++) this.#skipped(session, ladder)
      }

      client.on('orderinggap', onGap)
      return () => client.off('orderinggap', onGap)
    })

    session.stop = () => {
      unfollow()
      unclient()
    }
    this.#session = session
    this.#start(session)
  }

  detach(): void {
    this.#session?.stop()
    this.#session = undefined
  }

  /** The keyframe's bytes after its first read, over the time they took; in one read, a fast signal. */
  #sampled(session: Session, ladder: Playing, event: DataObjectEvent): void {
    const bitrates = ladder.renditions.map((r) => r.bitrate)
    const playing = ladder.playing.bitrate
    const spread = event.spread
    if (!spread) {
      if (event.payloadLength * 8 >= LONG_TASK_SECONDS * this.#up * playing) {
        this.#act(session, ladder, session.rule.fast(seconds(), bitrates, playing))
      }
      return
    }

    const took = (event.at - spread.firstReadAt) / 1000
    if (!(took > MIN_SAMPLE_SECONDS)) return

    this.#act(session, ladder, session.rule.sample((spread.laterBytes * 8) / took, seconds(), bitrates, playing))
  }

  #skipped(session: Session, ladder: Playing): void {
    const bitrates = ladder.renditions.map((r) => r.bitrate)
    this.#act(session, ladder, session.rule.skipped(seconds(), bitrates))
  }

  /** The ladder, after the first move to its lowest rendition: SWMA climbs from there. */
  #start(session: Session): Playing | undefined {
    const found = videoLadder(session.player)
    const playing = found?.renditions.find((r) => r.active)
    if (!found || !playing) return undefined

    const ladder = { ...found, playing }
    if (session.requested === playing.id) session.requested = undefined
    if (this.#started) return ladder

    this.#started = true
    this.#switch(session, ladder, ladder.renditions[0]!, 'start')
    return ladder
  }

  #act(session: Session, ladder: Playing, move: Move | undefined): void {
    const target = move && ladder.renditions.find((r) => r.bitrate === move.target)
    if (!target || !this.#switch(session, ladder, target, move.cause)) {
      this.#onDecision?.({ action: 'stay', estimate: session.rule.estimate, playing: ladder.playing.bitrate })
      return
    }

    session.rule.switched(seconds())
  }

  /** Asks for `target`; false when it plays already or was asked for and hasn't landed yet. */
  #switch(session: Session, ladder: Playing, target: Rendition, cause: NonNullable<SwmaDecision['cause']>): boolean {
    if (target === ladder.playing || target.id === session.requested) return false

    session.requested = target.id
    this.#onDecision?.({
      action: target.bitrate > ladder.playing.bitrate ? 'up' : 'down',
      cause,
      estimate: session.rule.estimate,
      playing: ladder.playing.bitrate,
      switchedTo: target.bitrate,
    })
    // The latest switch wins: a superseded one rejects, and a failed one frees its rendition
    ladder.source.switch(target.id).catch(() => {
      if (session.requested === target.id) session.requested = undefined
    })
    return true
  }
}

function inLadder(ladder: Ladder, track: string): boolean {
  return ladder.renditions.some((r) => (r.ladder ?? [parseMsfUrl(r.src).track]).includes(track))
}

if (import.meta.vitest) {
  const { describe, test, expect, vi, afterEach } = import.meta.vitest
  const { Emitter } = await import('moqtail/util')
  const { FullTrackName } = await import('moqtail/model')

  const BITRATES = [500_000, 1_000_000, 2_000_000, 4_000_000]

  /** A player whose one video source plays `video2000000` and switches at once. */
  function fakePlayer() {
    const tracks = new Map<bigint, string>()
    const client = Object.assign(
      new Emitter<{
        dataevent: (e: unknown) => void
        orderinggap: (requestId: bigint, from: unknown, to: unknown) => void
      }>(),
      {
        trackNameOf: (header: { requestId: bigint }) => FullTrackName.tryNew('live', tracks.get(header.requestId)!),
        // Each request's track alias is the request ID
        subscriptionAliasMap: { get: (requestId: bigint) => requestId },
        aliasFullTrackNameMap: {
          get: (alias: bigint) => (tracks.has(alias) ? FullTrackName.tryNew('live', tracks.get(alias)!) : undefined),
        },
      },
    )
    const renditions = BITRATES.map((bitrate) => ({
      id: `video${bitrate}`,
      src: `moqt://example.com/relay#msf:live--video${bitrate}`,
      bitrate,
      height: bitrate / 2000,
      selected: true,
      active: bitrate === 2_000_000,
    }))
    const source = {
      getRenditions: () => renditions,
      switch: async (id: string) => {
        for (const r of renditions) r.active = r.id === id
      },
    }
    const player = Object.assign(new Emitter<{ client: () => void }>(), { client, mediaSources: [source] })
    return { player: player as unknown as MOQtailPlayer, client, tracks, renditions }
  }

  afterEach(() => {
    vi.restoreAllMocks()
  })

  /** Emits one group of `track` on its own stream: a first object that took 100 ms at `bps`, then `rest`. */
  function emitGroup(fake: ReturnType<typeof fakePlayer>, at: number, track: string, bps: number, rest: number) {
    const requestId = BigInt(track.length)
    fake.tracks.set(requestId, track)
    const base = { direction: 'in', streamId: Math.random(), at }
    fake.client.emit('dataevent', { ...base, kind: 'header', stream: 'subgroup', requestId })
    const object = (laterBytes: number) => ({
      ...base,
      kind: 'object',
      groupId: 1n,
      objectId: 0n,
      payloadLength: laterBytes,
      spread: { firstReadAt: at - 100, laterBytes },
    })
    fake.client.emit('dataevent', object((bps * 0.1) / 8))
    fake.client.emit('dataevent', object(rest))
  }

  describe('SwmaAbrController', () => {
    test('starts at the lowest rendition, then climbs on the keyframes of video groups alone', () => {
      let now = 0
      vi.spyOn(performance, 'now').mockImplementation(() => now)
      const fake = fakePlayer()
      const decisions: SwmaDecision[] = []
      new SwmaAbrController(1.8, 1.2, (d) => decisions.push(d)).attach(fake.player)

      for (let second = 0; second < 10; second++) {
        now = second * 1000
        // 5 Mbps on the keyframe; the later objects, and audio, would read far higher
        emitGroup(fake, now, 'video500000', 5_000_000, 10_000_000)
        emitGroup(fake, now, 'audio', 50_000_000, 0)
      }
      const { renditions } = fake

      const switches = decisions.filter((d) => d.action !== 'stay')
      expect(switches.map((d) => [d.action, d.cause, d.switchedTo])).toEqual([
        ['down', 'start', 500_000],
        ['up', 'estimate', 2_000_000],
      ])
      expect(renditions.find((r) => r.active)?.bitrate).toBe(2_000_000)
    })

    test('keyframes in one read climb one rendition at a time; small ones say nothing', () => {
      let now = 0
      vi.spyOn(performance, 'now').mockImplementation(() => now)
      const { player, client, tracks, renditions } = fakePlayer()
      const decisions: SwmaDecision[] = []
      new SwmaAbrController(1.8, 1.2, (d) => decisions.push(d)).attach(player)
      tracks.set(1n, 'video500000')

      for (let second = 0; second < 10; second++) {
        now = second * 1000
        for (const payloadLength of [100, 15_000]) {
          const base = { direction: 'in', streamId: second * 2 + payloadLength, at: now }
          client.emit('dataevent', { ...base, kind: 'header', stream: 'subgroup', requestId: 1n })
          client.emit('dataevent', { ...base, kind: 'object', groupId: 1n, objectId: 0n, payloadLength })
        }
      }

      const switches = decisions.filter((d) => d.action !== 'stay')
      expect(switches.map((d) => [d.action, d.cause, d.switchedTo])).toEqual([
        ['down', 'start', 500_000],
        ['up', 'fast', 1_000_000],
      ])
      expect(renditions.find((r) => r.active)?.bitrate).toBe(1_000_000)
    })

    test('a gap over five video groups drops to the lowest rendition; audio gaps and repeats count nothing', () => {
      let now = 0
      vi.spyOn(performance, 'now').mockImplementation(() => now)
      const fake = fakePlayer()
      const decisions: SwmaDecision[] = []
      new SwmaAbrController(1.8, 1.2, (d) => decisions.push(d)).attach(fake.player)

      for (let second = 0; second < 7; second++) {
        now = second * 1000
        // Back on 2 Mbps once the start's switch has landed, at an estimate that calls for no move
        if (second === 2) for (const r of fake.renditions) r.active = r.bitrate === 2_000_000
        emitGroup(fake, now, 'video2000000', 3_000_000, 0)
        emitGroup(fake, now, 'audio', 3_000_000, 0)
      }

      const video = BigInt('video2000000'.length)
      const audio = BigInt('audio'.length)
      const at = (group: bigint) => ({ group, object: 0n })
      fake.client.emit('orderinggap', audio, at(10n), at(20n))
      fake.client.emit('orderinggap', video, at(10n), at(13n))
      fake.client.emit('orderinggap', video, at(11n), at(12n))
      expect(decisions.filter((d) => d.action !== 'stay')).toHaveLength(1)

      fake.client.emit('orderinggap', video, at(13n), at(15n))
      expect(decisions.filter((d) => d.action !== 'stay').map((d) => [d.action, d.cause, d.switchedTo])).toEqual([
        ['down', 'start', 500_000],
        ['down', 'congestion', 500_000],
      ])
    })
  })
}
