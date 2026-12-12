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
 * Sender-side track switching (draft-wilaw-moq-moqt-ssts): the relay picks the track of a
 * switching set. Listing `ssts()` in `opts.plugins` offers it at setup; once the peer accepts
 * it, the catalog loads `SstsSource` for each media switching set.
 */

import type { SstsAlgorithm } from '@/model/parameters'
import { definePlugin } from '@/player/plugin'
import { SSTS_ALGORITHMS, sstsAlgorithms } from './algorithms'
import { sstsSource } from './source'

export { SstsSource } from './source'
export { SSTS_ALGORITHMS } from './algorithms'

/** @public */
export interface SstsConfig {
  /**
   * Offered at setup, most preferred first, each with its own options; the source starts on the
   * first negotiated one. Default `SSTS_ALGORITHMS`.
   */
  algorithms?: readonly SstsAlgorithm[]
}

/** @public The SSTS plugin, for `opts.plugins`. */
export const ssts = definePlugin({
  name: 'ssts',
  init: ({ algorithms = SSTS_ALGORITHMS }: SstsConfig = {}) => {
    const ids = algorithms.map((a) => a.algorithmId)
    if (new Set(ids).size !== ids.length) throw new TypeError('SSTS algorithms must not repeat')

    const negative = algorithms.find((a) => Object.values(a).some((v) => typeof v === 'bigint' && v < 0n))
    if (negative) throw new TypeError(`SSTS algorithm ${negative.algorithmId} has a negative option`)

    return { algorithms, ids }
  },
  setup: ({ ids }, clientSetup) => {
    // An empty list offers nothing, which prohibits SSTS (SSTS 3)
    if (ids.length === 0) return false
    clientSetup.sstsAlgorithms = ids
    return true
  },
  negotiated: ({ algorithms }, serverSetup) => sstsAlgorithms(serverSetup, algorithms).length > 0,
  features: ({ algorithms }) => [{ type: 'switch-source', item: sstsSource(algorithms) }],
})

if (import.meta.vitest) {
  const { test, expect } = import.meta.vitest
  type Setup = import('@/model/messages').Setup
  const { activePlugins, initPlugins } = await import('@/player/plugin')
  const setup = (algorithms?: bigint[]): Setup => ({
    kind: 'setup',
    options: algorithms ? { sstsAlgorithms: algorithms } : {},
  })

  const offered = (...config: Parameters<typeof ssts>) =>
    initPlugins([ssts(...config)]).map((p) => Object.keys(p.setupOptions).length)

  test('sstsAlgorithms: the common algorithms in our order', () => {
    const ids = (algorithms: SstsAlgorithm[]) => algorithms.map((a) => a.algorithmId)
    const backpressure = { algorithmId: 0xff04n } as const

    expect(ids(sstsAlgorithms(setup([0xff04n, 7n, 0n]), SSTS_ALGORITHMS))).toEqual([0n, 0xff04n])
    expect(ids(sstsAlgorithms(setup([0xff04n, 7n, 0n]), [backpressure, { algorithmId: 0n }]))).toEqual([0xff04n, 0n])
    expect(sstsAlgorithms(setup([7n]), SSTS_ALGORITHMS)).toEqual([])
    expect(sstsAlgorithms(setup([]), SSTS_ALGORITHMS)).toEqual([])
    expect(sstsAlgorithms(setup(), SSTS_ALGORITHMS)).toEqual([])
  })

  test('ssts(): offers its algorithms, is active when the peer shares one, and an empty list drops it', () => {
    const backpressure = { algorithmId: 0xff04n } as const

    expect([offered(), offered({ algorithms: [backpressure] }), offered({ algorithms: [] })]).toEqual([[1], [1], []])
    expect(() => ssts({ algorithms: [backpressure, backpressure] })).not.toThrow() // checked per player, in init
    expect(() =>
      initPlugins([ssts({ algorithms: [backpressure, { algorithmId: 0xff04n, subscriberBufferMs: 1n }] })]),
    ).toThrow(TypeError)

    const plugins = initPlugins([ssts({ algorithms: [backpressure] })])
    expect([activePlugins(plugins, setup([0xff04n])).length, activePlugins(plugins, setup([0n])).length]).toEqual([
      1, 0,
    ])
  })

  test('ssts(): refuses a negative algorithm option', () => {
    expect(() => initPlugins([ssts({ algorithms: [{ algorithmId: 0xff04n, rhoPct: -1n }] })])).toThrow(TypeError)
  })
}
