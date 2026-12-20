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
import { followData, type AbrController, type MOQtailPlayer, type Rendition } from 'moqtail/player'
import { inLadder, videoLadder, type Ladder } from '../ladder'
import { ThroughputRule, type Move } from './rule'

/** @public What the controller did on a group's sample, for logging. */
export interface ThroughputDecision {
  action: 'up' | 'down' | 'stay'
  /**
   * Set on a switch: `start` for the move to the lowest rendition on attach, `fast` for a group
   * too fast to time, `history` when the switch history capped it.
   */
  cause?: 'start' | 'throughput' | 'fast' | 'history'
  /** dash.js's safe average throughput in bits per second, NaN before the first sample. */
  estimate: number
  playing: number
  /** Set on a switch: the bitrate asked for. */
  switchedTo?: number
}

/**
 * A group in one read says the link is fast only when its largest object, at the next rendition's
 * bitrate, would take longer than a long main-thread task: a task that delays the reader also puts
 * it in one read.
 */
const LONG_TASK_SECONDS = 0.05

interface Playing extends Ladder {
  playing: Rendition
}

/** One group of a track: its stream, the bytes that came in bursts over the time those took, and its largest object. */
interface Group {
  stream: number
  bytes: number
  ms: number
  largest: number
}

interface Session {
  player: MOQtailPlayer
  rule: ThroughputRule
  /** The group in progress, per track: the old and new track's groups interleave during a switch. */
  groups: Map<string, Group>
  /** The rendition last asked for, until it plays. */
  requested: string | undefined
  stop: () => void
}

/**
 * @public
 * dash.js's default ABR for low-latency live: its throughput rule, capped by its switch history
 * rule. A group stands for dash.js's segment, and the rule decides once a group.
 */
export class ThroughputAbrController implements AbrController {
  readonly #onDecision: ((decision: ThroughputDecision) => void) | undefined
  /** Only the first attach starts at the lowest rendition: a later one, say after a pick by hand, keeps what plays. */
  #started = false
  #session: Session | undefined

  constructor(onDecision?: (decision: ThroughputDecision) => void) {
    this.#onDecision = onDecision
  }

  attach(player: MOQtailPlayer): void {
    this.detach()
    const session: Session = {
      player,
      rule: new ThroughputRule(),
      groups: new Map(),
      requested: undefined,
      stop: () => {},
    }

    session.stop = followData(player, (event, track, header) => {
      if (header.stream !== 'subgroup' || event.kind !== 'object' || track === undefined) return

      const ladder = this.#start(session)
      if (ladder && inLadder(ladder, track)) this.#received(session, ladder, event, track)
    })
    this.#session = session
    this.#start(session)
  }

  detach(): void {
    this.#session?.stop()
    this.#session = undefined
  }

  /**
   * dash.js's low-latency sample: the bytes of the chunks that came in bursts over the time those
   * bursts took, idle time between them left out. A chunk here is an object read in more than one
   * read. A group's sample is taken when its track's next group starts; a large group in one read
   * is a fast signal instead.
   */
  #received(session: Session, ladder: Playing, event: DataObjectEvent, track: string): void {
    let group = session.groups.get(track)
    if (group?.stream !== event.streamId) {
      if (group) this.#ended(session, ladder, group)

      group = { stream: event.streamId, bytes: 0, ms: 0, largest: 0 }
      session.groups.set(track, group)
    }

    group.largest = Math.max(group.largest, event.payloadLength)
    const spread = event.spread
    if (spread && event.at > spread.firstReadAt) {
      group.bytes += spread.laterBytes
      group.ms += event.at - spread.firstReadAt
    }
  }

  #ended(session: Session, ladder: Playing, group: Group): void {
    const bitrates = ladder.renditions.map((r) => r.bitrate)
    const playing = ladder.playing.bitrate
    if (group.ms > 0) {
      this.#act(session, ladder, session.rule.sample((group.bytes * 8 * 1000) / group.ms, group.ms, bitrates, playing))
      return
    }

    const next = bitrates.find((b) => b > playing)
    if (next !== undefined && group.largest * 8 >= LONG_TASK_SECONDS * next) {
      this.#act(session, ladder, session.rule.fast(bitrates, playing))
    }
  }

  /** The ladder, after the first move to its lowest rendition: the rule climbs from there. */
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
    }
  }

  /** Asks for `target`; false when it plays already or was asked for and hasn't landed yet. */
  #switch(
    session: Session,
    ladder: Playing,
    target: Rendition,
    cause: NonNullable<ThroughputDecision['cause']>,
  ): boolean {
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

if (import.meta.vitest) {
  const { describe, test, expect } = import.meta.vitest
  const { Emitter } = await import('moqtail/util')
  const { FullTrackName } = await import('moqtail/model')

  const BITRATES = [500_000, 1_000_000, 2_000_000, 4_000_000]

  /** A player whose one video source plays `video2000000` and switches at once. */
  function fakePlayer() {
    const tracks = new Map<bigint, string>()
    const client = Object.assign(new Emitter<{ dataevent: (e: unknown) => void }>(), {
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

  /** Emits one group of `track` on stream `stream`: two objects, each read over 100 ms at `bps`. */
  function emitGroup(fake: ReturnType<typeof fakePlayer>, stream: number, track: string, bps: number) {
    const requestId = BigInt(track.length)
    fake.tracks.set(requestId, track)
    const at = stream * 1000
    const base = { direction: 'in', streamId: stream, at }
    fake.client.emit('dataevent', { ...base, kind: 'header', stream: 'subgroup', requestId })
    for (const objectId of [0n, 1n]) {
      const laterBytes = (bps * 0.1) / 8
      const spread = { firstReadAt: at - 100, laterBytes }
      fake.client.emit('dataevent', {
        ...base,
        kind: 'object',
        groupId: 1n,
        objectId,
        payloadLength: laterBytes,
        spread,
      })
    }
  }

  describe('ThroughputAbrController', () => {
    test('starts at the lowest rendition, then goes up on the samples of video groups alone', () => {
      const fake = fakePlayer()
      const decisions: ThroughputDecision[] = []
      new ThroughputAbrController((d) => decisions.push(d)).attach(fake.player)

      for (let stream = 1; stream <= 4; stream++) {
        emitGroup(fake, stream, 'video500000', 3_000_000)
        // Audio reads far faster, and counts nothing
        emitGroup(fake, 100 + stream, 'audio', 50_000_000)
      }

      const switches = decisions.filter((d) => d.action !== 'stay')
      expect(switches.map((d) => [d.action, d.cause, d.switchedTo])).toEqual([
        ['down', 'start', 500_000],
        ['up', 'throughput', 2_000_000],
      ])
      expect(fake.renditions.find((r) => r.active)?.bitrate).toBe(2_000_000)
    })

    test('large groups in one read climb one rendition at a time; small ones say nothing', () => {
      const fake = fakePlayer()
      const decisions: ThroughputDecision[] = []
      new ThroughputAbrController((d) => decisions.push(d)).attach(fake.player)
      fake.tracks.set(1n, 'video500000')

      // 1 kB takes under 50 ms at 1 Mbps; 20 kB doesn't
      for (const [stream, payloadLength] of [
        [1, 1000],
        [2, 1000],
        [3, 20_000],
        [4, 20_000],
      ] as const) {
        const base = { direction: 'in', streamId: stream, at: stream * 1000 }
        fake.client.emit('dataevent', { ...base, kind: 'header', stream: 'subgroup', requestId: 1n })
        fake.client.emit('dataevent', { ...base, kind: 'object', groupId: 1n, objectId: 0n, payloadLength })
      }

      expect(decisions.filter((d) => d.action !== 'stay').map((d) => [d.cause, d.switchedTo])).toEqual([
        ['start', 500_000],
        ['fast', 1_000_000],
      ])
    })
  })
}
