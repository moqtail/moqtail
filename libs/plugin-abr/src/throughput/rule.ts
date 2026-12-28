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
 * dash.js v5.3.0's default rules for low-latency live: `ThroughputRule`, capped by
 * `SwitchHistoryRule`, on the EWMA throughput of `ThroughputModel`. The constants are its
 * `Settings.js` defaults. Times in milliseconds, bitrates in bits per second.
 */

/** `target` is a bitrate from the ladder; `history` when the switch history rule capped it. */
export interface Move {
  target: number
  cause: 'throughput' | 'fast' | 'history'
}

// abr.throughput: half-lives in units of download weight, 0.0015 a millisecond
const FAST_HALF_LIFE = 3
const SLOW_HALF_LIFE = 8
const WEIGHT_PER_MS = 0.0015
const SAFETY = 0.9
// abr.rules.switchHistoryRule.parameters
const HISTORY_SIZE = 8
const HISTORY_DROPS = 0.075

/** Two moving averages of the samples, weighted by how long each took to download. */
class Ewma {
  #fast = 0
  #slow = 0
  #weight = 0

  add(bps: number, ms: number): void {
    const weight = WEIGHT_PER_MS * ms
    const fast = 0.5 ** (weight / FAST_HALF_LIFE)
    const slow = 0.5 ** (weight / SLOW_HALF_LIFE)
    this.#fast = (1 - fast) * bps + fast * this.#fast
    this.#slow = (1 - slow) * bps + slow * this.#slow
    this.#weight += weight
  }

  /** `getSafeAverageThroughput`: the lower average, corrected for its start from zero, times the safety factor. */
  get safe(): number {
    if (this.#weight <= 0) return NaN

    const fast = this.#fast / (1 - 0.5 ** (this.#weight / FAST_HALF_LIFE))
    const slow = this.#slow / (1 - 0.5 ** (this.#weight / SLOW_HALF_LIFE))
    return Math.min(fast, slow) * SAFETY
  }
}

/** `SwitchRequestHistory` read by `SwitchHistoryRule`: the last decisions, and whether each dropped. */
class SwitchHistory {
  #entries: { from: number; drop: boolean }[] = []

  push(from: number, to: number): void {
    this.#entries.push({ from, drop: to < from })
    if (this.#entries.length > HISTORY_SIZE) this.#entries.shift()
  }

  /** Walking up the ladder, the first rung where drops pass 7.5 % of the decisions that held; the one below it when it dropped. */
  cap(ladder: readonly number[]): number | undefined {
    let drops = 0
    let holds = 0
    for (const [i, bitrate] of ladder.entries()) {
      const entries = this.#entries.filter((e) => e.from === bitrate)
      if (entries.length === 0) continue

      const here = entries.filter((e) => e.drop).length
      drops += here
      holds += entries.length - here
      if (drops + holds >= HISTORY_SIZE && drops / holds > HISTORY_DROPS) {
        return i > 0 && here > 0 ? ladder[i - 1] : bitrate
      }
    }
    return undefined
  }
}

export class ThroughputRule {
  readonly #ewma = new Ewma()
  readonly #history = new SwitchHistory()

  /** The safe average throughput, NaN before the first sample. */
  get estimate(): number {
    return this.#ewma.safe
  }

  /** One group's sample of `bps` over `ms` while `current` plays; `ladder` ascends. Returns a move off `current`. */
  sample(bps: number, ms: number, ladder: readonly number[], current: number): Move | undefined {
    this.#ewma.add(bps, ms)
    const estimate = this.#ewma.safe
    const wanted = ladder.filter((b) => b <= estimate).at(-1) ?? ladder[0]!
    return this.#decide(ladder, current, wanted, 'throughput')
  }

  /**
   * A group too fast to time while `current` plays: one rendition up, or none at the top. Not
   * dash.js: on a link much faster than the stream most groups arrive in one read each, and
   * without this the controller would stay at the rendition it starts on.
   */
  fast(ladder: readonly number[], current: number): Move | undefined {
    const wanted = ladder.find((b) => b > current) ?? current
    return this.#decide(ladder, current, wanted, 'fast')
  }

  #decide(
    ladder: readonly number[],
    current: number,
    wanted: number,
    cause: Exclude<Move['cause'], 'history'>,
  ): Move | undefined {
    const cap = this.#history.cap(ladder)
    // The lowest request of the rules wins, as `getMinSwitchRequest`
    const target = cap !== undefined && cap < wanted ? cap : wanted
    this.#history.push(current, target)
    if (target === current) return undefined

    return { target, cause: target === wanted ? cause : 'history' }
  }
}

if (import.meta.vitest) {
  const { describe, test, expect } = import.meta.vitest
  const LADDER = [500_000, 1_000_000, 2_000_000, 4_000_000]

  describe('ThroughputRule', () => {
    test('the estimate is the sample times 0.9 at first, then lags a change by the slower average', () => {
      const rule = new ThroughputRule()
      expect(rule.estimate).toBeNaN()

      rule.sample(3_000_000, 100, LADDER, 500_000)
      expect(rule.estimate).toBeCloseTo(2_700_000)

      for (let i = 0; i < 5; i++) rule.sample(1_000_000, 100, LADDER, 2_000_000)
      // Down fast: the lower of the two averages wins
      expect(rule.estimate).toBeGreaterThan(900_000)
      expect(rule.estimate).toBeLessThan(2_000_000)
    })

    test('goes straight to the highest rendition within the estimate, else the lowest', () => {
      expect(new ThroughputRule().sample(5_000_000, 100, LADDER, 500_000)).toEqual({
        target: 4_000_000,
        cause: 'throughput',
      })
      expect(new ThroughputRule().sample(2_000_000, 100, LADDER, 500_000)).toEqual({
        target: 1_000_000,
        cause: 'throughput',
      })
      expect(new ThroughputRule().sample(100_000, 100, LADDER, 2_000_000)).toEqual({
        target: 500_000,
        cause: 'throughput',
      })
      expect(new ThroughputRule().sample(1_500_000, 100, LADDER, 1_000_000)).toBeUndefined()
    })

    test('after one drop in eight decisions, it holds below the rung it dropped from', () => {
      const rule = new ThroughputRule()
      // Seven holds at 1 Mbps, then a drop from 2 Mbps
      for (let i = 0; i < 7; i++) rule.sample(1_200_000, 1000, LADDER, 1_000_000)
      rule.sample(100_000, 10_000, LADDER, 2_000_000)

      // The link is back at 10 Mbps, but 2 Mbps is capped to 1 Mbps
      expect(rule.sample(50_000_000, 100_000, LADDER, 1_000_000)).toBeUndefined()
      expect(rule.estimate).toBeGreaterThan(4_000_000)
    })

    test('a group too fast to time climbs one rendition, and none at the top', () => {
      const rule = new ThroughputRule()
      expect(rule.fast(LADDER, 500_000)).toEqual({ target: 1_000_000, cause: 'fast' })
      expect(rule.fast(LADDER, 4_000_000)).toBeUndefined()
      expect(rule.estimate).toBeNaN()
    })
  })
}
