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
 * SWMA's rule, apart from the player. Each estimate is one event: `SIGNALS` estimates above the
 * up band, or below the down band, within `SIGNAL_WINDOW` s since the last switch move the
 * rendition. `SKIPS` skipped groups within `CONGESTION_WINDOW` s drop to the lowest rendition.
 * The demo's windows assume 1 s groups; with longer groups they stretch to fit as many groups.
 *
 * Two changes from the moq-vs-dash demo the rule comes from. When no lower rendition fits within
 * the estimate over the down band, the demo holds the current one; this rule goes to the lowest,
 * since a link below the lowest rendition times the band otherwise leaves the player stalling on
 * its rendition. And the cool-off after a switch holds only ups: waiting to go down on a link that
 * fell means stalling.
 *
 * One addition: a keyframe that arrives in one read can't be timed, and the demo drops it. On a
 * link much faster than the stream most keyframes do, so the rule would rarely get a sample and
 * never climb. Such a keyframe counts as a high signal instead, and moves up one rendition at a time,
 * since it gives no estimate to pick a target from.
 */

/** What the rule asks for: a bitrate from the ladder, and why. */
export interface Move {
  target: number
  cause: 'estimate' | 'fast' | 'congestion'
}

/** Up when the estimate is over this times the playing bitrate. */
export const UP = 1.8
/** Down when the estimate is under this times the playing bitrate. */
export const DOWN = 1.2

const WINDOW = 2
const SIGNALS = 3
const SIGNAL_WINDOW = 5
const COOL_OFF = 15
const STARTUP = 5
const SKIPS = 5
const CONGESTION_WINDOW = 5
/** Keyframes kept to find the group interval. */
const KEYFRAMES = 4

/** The mean of the last `size` values within 2 sample deviations of their mean; NaN for one value. */
export class SlidingAverage {
  readonly #size: number
  #values: number[] = []

  constructor(size: number) {
    this.#size = size
  }

  next(value: number): number {
    this.#values.push(value)
    if (this.#values.length > this.#size) this.#values.shift()

    const values = this.#values
    const mean = values.reduce((a, b) => a + b, 0) / values.length
    const deviation = Math.sqrt(values.reduce((sum, x) => sum + (x - mean) ** 2, 0) / (values.length - 1))
    // One value has no deviation, so nothing is kept and the average is NaN, which no rule acts on
    const kept = values.filter((x) => Math.abs(x - mean) < 2 * deviation && x > 0)
    return kept.reduce((a, b) => a + b, 0) / kept.length
  }

  reset(): void {
    this.#values = []
  }
}

/** SWMA's state for one attachment. Times are in seconds, bitrates in bits per second. */
export class SwmaRule {
  readonly #up: number
  readonly #down: number
  readonly #average = new SlidingAverage(WINDOW)
  #estimate = NaN
  #startedAt = NaN
  #switchedAt = -Infinity
  #signals: { at: number; kind: 'high' | 'low' | 'skip' }[] = []
  #keyframes: number[] = []

  constructor(up: number, down: number) {
    this.#up = up
    this.#down = down
  }

  /** The smoothed throughput, NaN until two samples agree. */
  get estimate(): number {
    return this.#estimate
  }

  /** One throughput sample while `current` plays; returns the move it calls for. */
  sample(bps: number, at: number, ladder: readonly number[], current: number): Move | undefined {
    this.#estimate = this.#average.next(bps)
    this.#keyframe(at)
    if (at - this.#startedAt < STARTUP) return undefined

    if (this.#estimate > current * this.#up) {
      if (at - this.#switchedAt < COOL_OFF) return undefined
      if (this.#signal(at, 'high') < SIGNALS) return undefined

      const target = highestWithin(ladder, this.#estimate, this.#up, (b) => b > current)
      return target === undefined ? undefined : { target, cause: 'estimate' }
    }

    if (this.#estimate < current * this.#down) {
      if (this.#signal(at, 'low') < SIGNALS) return undefined

      const target = downTarget(ladder, this.#estimate, current, this.#down)
      return target === undefined ? undefined : { target, cause: 'estimate' }
    }

    return undefined
  }

  /** A keyframe that arrived in one read while `current` plays: a high signal without an estimate. */
  fast(at: number, ladder: readonly number[], current: number): Move | undefined {
    this.#keyframe(at)
    if (at - this.#startedAt < STARTUP || at - this.#switchedAt < COOL_OFF) return undefined
    if (this.#signal(at, 'high') < SIGNALS) return undefined

    const target = ladder.filter((b) => b > current).sort((a, b) => a - b)[0]
    return target === undefined ? undefined : { target, cause: 'fast' }
  }

  /** A group the player stopped waiting for; returns the move to the lowest rendition on congestion. */
  skipped(at: number, ladder: readonly number[]): Move | undefined {
    if (Number.isNaN(this.#startedAt) || at - this.#startedAt < STARTUP) return undefined
    if (this.#signal(at, 'skip') < SKIPS) return undefined

    // Congestion starts the cool-off whether or not the player moves, and voids the estimate
    this.#switchedAt = at
    this.#average.reset()
    this.#estimate = NaN
    return { target: Math.min(...ladder), cause: 'congestion' }
  }

  /** The player asked for a switch at `at`: signals from before it no longer count. */
  switched(at: number): void {
    this.#switchedAt = at
  }

  #keyframe(at: number): void {
    if (Number.isNaN(this.#startedAt)) this.#startedAt = at
    this.#keyframes.push(at)
    if (this.#keyframes.length > KEYFRAMES) this.#keyframes.shift()
  }

  /** Records a signal and returns how many of its kind fell within their window since the last switch. */
  #signal(at: number, kind: 'high' | 'low' | 'skip'): number {
    this.#signals = this.#signals.filter((s) => at - s.at < this.#window(s.kind) && s.at >= this.#switchedAt)
    this.#signals.push({ at, kind })
    return this.#signals.filter((s) => s.kind === kind).length
  }

  /** The demo's window, or room for its count of groups and half one more when groups are longer. */
  #window(kind: 'high' | 'low' | 'skip'): number {
    const [window, count] = kind === 'skip' ? [CONGESTION_WINDOW, SKIPS] : [SIGNAL_WINDOW, SIGNALS]
    const keyframes = this.#keyframes
    const interval = Math.max(0, ...keyframes.slice(1).map((at, i) => at - keyframes[i]!))
    return Math.max(window, (count + 0.5) * interval)
  }
}

/** The highest bitrate that passes `keep` and fits `multiplier` times within `estimate`. */
function highestWithin(
  ladder: readonly number[],
  estimate: number,
  multiplier: number,
  keep: (b: number) => boolean,
): number | undefined {
  return ladder.filter((b) => keep(b) && b * multiplier <= estimate).sort((a, b) => b - a)[0]
}

/** The highest lower bitrate within `estimate` over `band`, else the lowest; none at the bottom. */
function downTarget(ladder: readonly number[], estimate: number, current: number, band: number): number | undefined {
  const lowest = Math.min(...ladder)
  if (lowest >= current) return undefined

  return highestWithin(ladder, estimate, band, (b) => b < current) ?? lowest
}

if (import.meta.vitest) {
  const { describe, test, expect } = import.meta.vitest
  const LADDER = [500_000, 1_000_000, 2_000_000, 4_000_000]

  /**
   * Feeds about `bps` once a second from `from` s while `current` plays; returns the first move and
   * when. Equal samples have no deviation, so the filter keeps none of them: the samples vary by 1 %.
   */
  function feed(rule: SwmaRule, bps: number, from: number, to: number, current: number) {
    for (let at = from; at <= to; at++) {
      const move = rule.sample(bps * (at % 2 === 0 ? 1.01 : 0.99), at, LADDER, current)
      if (move) return { at, ...move }
    }
    return undefined
  }

  describe('SlidingAverage', () => {
    test('one value has no average; two average; an outlier beyond 2 deviations is dropped', () => {
      const average = new SlidingAverage(2)
      expect(average.next(10)).toBeNaN()
      expect(average.next(20)).toBe(15)

      // Below 6 values none can lie 2 sample deviations out, so a window of 10 shows the filter
      const wide = new SlidingAverage(10)
      for (let i = 0; i < 9; i++) wide.next(10)
      expect(wide.next(1000)).toBe(10)
    })
  })

  describe('SwmaRule', () => {
    test('waits out the startup, then goes up after three high estimates, to the highest rendition that fits', () => {
      const rule = new SwmaRule(UP, DOWN)

      // 5 Mbps over 1.8 fits 2 Mbps; the third high signal after the 5 s startup is at 7 s
      expect(feed(rule, 5_000_000, 0, 20, 500_000)).toEqual({ at: 7, target: 2_000_000, cause: 'estimate' })
    })

    test('the cool-off after a switch holds ups but not downs', () => {
      const rule = new SwmaRule(UP, DOWN)
      feed(rule, 1_500_000, 0, 5, 1_000_000)
      rule.switched(6)

      expect(feed(rule, 9_000_000, 6, 30, 1_000_000)).toEqual({ at: 23, target: 4_000_000, cause: 'estimate' })

      const fell = new SwmaRule(UP, DOWN)
      feed(fell, 1_500_000, 0, 5, 1_000_000)
      fell.switched(6)
      expect(feed(fell, 700_000, 6, 20, 1_000_000)?.at).toBeLessThan(12)
    })

    test('a down goes to the highest lower rendition that fits, else to the lowest', () => {
      const fits = new SwmaRule(UP, DOWN)
      expect(feed(fits, 3_000_000, 0, 20, 4_000_000)?.target).toBe(2_000_000)

      // 0.4 Mbps fits nothing within 1.2: the demo held the rendition here
      const below = new SwmaRule(UP, DOWN)
      expect(feed(below, 400_000, 0, 20, 2_000_000)?.target).toBe(500_000)

      const bottom = new SwmaRule(UP, DOWN)
      expect(feed(bottom, 100_000, 0, 20, 500_000)).toBeUndefined()
    })

    test('keyframes that arrive in one read climb one rendition at a time, after the startup', () => {
      const rule = new SwmaRule(UP, DOWN)
      const moves = [0, 5, 6, 7].map((at) => rule.fast(at, LADDER, 500_000))
      expect(moves).toEqual([undefined, undefined, undefined, { target: 1_000_000, cause: 'fast' }])
      expect(rule.fast(8, LADDER, 4_000_000)).toBeUndefined()
    })

    test('with 2.5 s groups the windows stretch, so three estimates 5 s apart still move it', () => {
      const rule = new SwmaRule(UP, DOWN)
      const moves = [0, 2.5, 5, 7.5, 10].map((at, i) =>
        rule.sample(5_000_000 * (i % 2 ? 0.99 : 1.01), at, LADDER, 500_000),
      )
      expect(moves).toEqual([undefined, undefined, undefined, undefined, { target: 2_000_000, cause: 'estimate' }])
    })

    test('five skipped groups within 5 s drop to the lowest rendition and void the estimate', () => {
      const rule = new SwmaRule(UP, DOWN)
      feed(rule, 1_500_000, 0, 6, 1_000_000)

      const moves = [7, 7.5, 8, 8.5, 9].map((at) => rule.skipped(at, LADDER))
      expect(moves).toEqual([undefined, undefined, undefined, undefined, { target: 500_000, cause: 'congestion' }])
      expect(rule.estimate).toBeNaN()
      expect(new SwmaRule(UP, DOWN).skipped(1, LADDER)).toBeUndefined()
    })
  })
}
