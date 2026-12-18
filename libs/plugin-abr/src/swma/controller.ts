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
import {
  eachClient,
  followData,
  parseMsfUrl,
  type AbrController,
  type MediaSourceElement,
  type MOQtailPlayer,
  type Rendition,
} from 'moqtail/player'
import { SwmaRule, type Move } from './rule'

/** @public What the controller did on an estimate or a skipped group, for logging. */
export interface SwmaDecision {
  action: 'up' | 'down' | 'stay'
  /** Set on a switch: `start` for the move to the lowest rendition on attach. */
  cause?: 'start' | 'estimate' | 'fast' | 'congestion'
  /** The smoothed throughput in bits per second, NaN until two samples agree. */
  estimate: number
  /** The bitrate playing. */
  playing: number
  /** Set on a switch: the bitrate asked for. */
  switchedTo?: number
}

/** Shorter bursts are too short to time. */
const MIN_SAMPLE_SECONDS = 0.001
/** A keyframe in one read says the link is fast only when it spans several packets. */
const FAST_MIN_BYTES = 4_800

/** A player's video source and the renditions ABR may choose from, by bitrate. */
interface Ladder {
  source: MediaSourceElement
  renditions: Rendition[]
  playing: Rendition
}

/** Everything that lives as long as one attachment. */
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
 * group, the keyframe, and moves when three estimates in a row clear its bands.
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

    // Streams whose first object is still to come
    const fresh = new Set<number>()
    const unfollow = followData(player, (event, track, header) => {
      if (header.stream !== 'subgroup') return
      if (event.kind === 'header') fresh.add(event.streamId)
      if (event.kind === 'end') fresh.delete(event.streamId)
      if (event.kind !== 'object' || !fresh.delete(event.streamId)) return

      if (track !== undefined) this.#sampled(session, event, track)
    })

    const unclient = eachClient(player, (client) => {
      // Several gaps in one group count once
      const gapped = new Set<string>()
      const onGap = (requestId: bigint, from: { group: bigint }) => {
        const key = `${requestId}:${from.group}`
        if (gapped.has(key)) return

        gapped.add(key)
        this.#skipped(session)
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
  #sampled(session: Session, event: DataObjectEvent, track: string): void {
    const ladder = this.#start(session)
    if (!ladder || !ladder.renditions.some((r) => (r.ladder ?? [parseMsfUrl(r.src).track]).includes(track))) return

    const bitrates = ladder.renditions.map((r) => r.bitrate)
    const playing = ladder.playing.bitrate
    const spread = event.spread
    if (!spread) {
      if (event.payloadLength >= FAST_MIN_BYTES)
        this.#act(session, ladder, session.rule.fast(seconds(), bitrates, playing))
      return
    }

    const took = (event.at - spread.firstReadAt) / 1000
    if (!(took > MIN_SAMPLE_SECONDS)) return

    this.#act(session, ladder, session.rule.sample((spread.laterBytes * 8) / took, seconds(), bitrates, playing))
  }

  #skipped(session: Session): void {
    const ladder = this.#start(session)
    if (!ladder) return

    const bitrates = ladder.renditions.map((r) => r.bitrate)
    this.#act(session, ladder, session.rule.skipped(seconds(), bitrates))
  }

  /** The ladder, after the first move to its lowest rendition: SWMA climbs from there. */
  #start(session: Session): Ladder | undefined {
    const ladder = videoLadder(session.player)
    if (!ladder) return undefined
    if (session.requested === ladder.playing.id) session.requested = undefined
    if (this.#started) return ladder

    this.#started = true
    this.#switch(session, ladder, ladder.renditions[0]!, 'start')
    return ladder
  }

  #act(session: Session, ladder: Ladder, move: Move | undefined): void {
    const target = move && ladder.renditions.find((r) => r.bitrate === move.target)
    if (!target || !this.#switch(session, ladder, target, move.cause)) {
      this.#onDecision?.({ action: 'stay', estimate: session.rule.estimate, playing: ladder.playing.bitrate })
      return
    }

    session.rule.switched(seconds())
  }

  /** Asks for `target`; false when it plays already or was asked for and hasn't landed yet. */
  #switch(session: Session, ladder: Ladder, target: Rendition, cause: NonNullable<SwmaDecision['cause']>): boolean {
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

/** The source with video renditions, else the one with the most renditions. */
function videoSource(player: MOQtailPlayer): MediaSourceElement | undefined {
  const sources = player.mediaSources
  const sized = sources.find((s) => s.getRenditions().some((r) => r.width !== undefined || r.height !== undefined))
  return sized ?? [...sources].sort((a, b) => b.getRenditions().length - a.getRenditions().length)[0]
}

/** Undefined when there is nothing to choose between, a bitrate is unknown, or nothing plays yet. */
function videoLadder(player: MOQtailPlayer): Ladder | undefined {
  const source = videoSource(player)
  const renditions = (source?.getRenditions() ?? []).filter((r) => r.selected).sort((a, b) => a.bitrate - b.bitrate)
  const playing = renditions.find((r) => r.active)
  if (!source || !playing || renditions.length < 2 || renditions.some((r) => !(r.bitrate > 0))) return undefined

  return { source, renditions, playing }
}

function seconds(): number {
  return performance.now() / 1000
}

if (import.meta.vitest) {
  const { describe, test, expect, vi, afterEach } = import.meta.vitest
  const { Emitter } = await import('moqtail/util')
  const { FullTrackName } = await import('moqtail/model')

  const BITRATES = [500_000, 1_000_000, 2_000_000, 4_000_000]

  /** A player whose one video source plays `video2000000` and switches at once. */
  function fakePlayer() {
    const tracks = new Map<bigint, string>()
    const client = Object.assign(new Emitter<{ dataevent: (e: unknown) => void; orderinggap: () => void }>(), {
      trackNameOf: (header: { requestId: bigint }) => FullTrackName.tryNew('live', tracks.get(header.requestId)!),
    })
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

  describe('SwmaAbrController', () => {
    test('starts at the lowest rendition, then climbs on the keyframes of video groups alone', () => {
      let now = 0
      vi.spyOn(performance, 'now').mockImplementation(() => now)
      const { player, client, tracks, renditions } = fakePlayer()
      const decisions: SwmaDecision[] = []
      new SwmaAbrController(1.8, 1.2, (d) => decisions.push(d)).attach(player)

      let streamId = 0
      /** One group of `track` on its own stream: a first object that took 100 ms at `bps`, then `rest`. */
      const group = (track: string, bps: number, rest: number) => {
        const requestId = BigInt(track.length)
        tracks.set(requestId, track)
        const base = { direction: 'in', streamId: ++streamId, at: now }
        client.emit('dataevent', { ...base, kind: 'header', stream: 'subgroup', requestId })
        const object = (laterBytes: number) => ({
          ...base,
          kind: 'object',
          groupId: 1n,
          objectId: 0n,
          payloadLength: laterBytes,
          spread: { firstReadAt: now - 100, laterBytes },
        })
        client.emit('dataevent', object((bps * 0.1) / 8))
        client.emit('dataevent', object(rest))
      }

      for (let second = 0; second < 10; second++) {
        now = second * 1000
        // About 5 Mbps on the keyframe; the later objects, and audio, would read far higher
        group('video500000', 5_000_000 * (second % 2 === 0 ? 1.01 : 0.99), 10_000_000)
        group('audio', 50_000_000, 0)
      }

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
  })
}
