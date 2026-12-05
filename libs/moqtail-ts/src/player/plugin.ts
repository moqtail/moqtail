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
 * Plugins offer features (switching set sources, controllers, elements) and the setup
 * parameters they need, so a protocol extension or a controller is one entry in `opts.plugins`.
 */

import type { Setup } from '@/model/messages'
import { KeyValuePair } from '@/model/common/pair'
import type { SetupOptions } from '@/model/parameters'
import {
  checkName,
  DEFAULT_PRIORITY,
  type ElementDefinition,
  type SourceElementDefinition,
} from '@/player/element/define'
import type { MediaSinkElement } from '@/player/element/interfaces'
import type { MOQtailPlayer } from '@/player/player'
import { canonicalJson } from '@/player/util/json'
import { PlayerError } from './error'

/**
 * @public
 * The player attaches it once a live stream is ready, and detaches it on `destroy()` and when
 * the stream turns on-demand. Times are in seconds.
 */
export interface BufferController {
  attach(player: MOQtailPlayer, sink: MediaSinkElement): void
  detach(): void
  /** Seconds kept behind `currentTime`; replaces the sink's own `backBuffer` while attached. */
  backBuffer?(): number
  /** The latency to hold when the catalog sets none, in seconds. Setting it applies while playing. */
  targetLatency?: number
}

/**
 * @public
 * Picks renditions for the media sources that don't switch themselves. The player attaches it
 * once a live stream is ready, and detaches it on `destroy()`, when the stream turns on-demand,
 * while a media source provides `ABR`, and while a rendition is picked manually.
 */
export interface AbrController {
  attach(player: MOQtailPlayer, sink: MediaSinkElement): void
  detach(): void
}

/** @public What a plugin offers. */
export type Feature =
  /** Loaded by the catalog for a media switching set whose first track it accepts, with `{ child }` (`SwitchingSetOptions`). */
  | { type: 'switch-source'; item: SourceElementDefinition }
  | { type: 'buffer-controller'; item: BufferController }
  | { type: 'abr-controller'; item: AbrController }
  /** A source, transform, or sink, registered like `registerElement`. */
  | { type: 'element'; item: ElementDefinition }

/** @public Every hook is optional: no `init` means ctx is `undefined`, no `setup` or `negotiated` means true. */
export interface PluginDefinition<Config = void, Ctx = undefined> {
  readonly name: string
  /** Lower wins, like `ElementDefinition.priority`. Default 100. Ties go to the earlier entry in `opts.plugins`. */
  readonly priority?: number
  /** Once per player, in the constructor. The config comes from `opts.plugins`. */
  init?(config: Config): Ctx
  /** Synchronous, in the constructor. Adds setup parameters to its own `clientSetup`; false drops the plugin. */
  setup?(ctx: Ctx, clientSetup: SetupOptions): boolean
  /** After SERVER_SETUP. False means none of its features are used (its parameters were already sent). */
  negotiated?(ctx: Ctx, serverSetup: Setup): boolean
  /** What the plugin offers, once per player after `init`. */
  features?(ctx: Ctx): Feature[]
}

/** @public An entry for `opts.plugins`, from calling what `definePlugin` returns. */
export interface Plugin {
  readonly definition: PluginDefinition<any, any>
  readonly config: unknown
}

/** A plugin of one player, after `init` and `setup`. */
export interface PluginInstance {
  readonly name: string
  readonly priority: number
  readonly ctx: unknown
  readonly definition: PluginDefinition<any, any>
  readonly setupOptions: SetupOptions
  readonly features: readonly Feature[]
}

/** The features one player uses. */
export interface Features {
  bufferController?: BufferController
  abrController?: AbrController
  /** In plugin order, before the built-in sources. */
  elements: ElementDefinition[]
  switchSources: SourceElementDefinition[]
}

/**
 * @public
 * Checks a plugin definition and returns a factory: calling it with the config gives an entry
 * for `opts.plugins`. A plugin whose config is all optional can be called with no arguments.
 */
// Pure, so bundlers drop the plugins an app doesn't import
/*#__NO_SIDE_EFFECTS__*/
export function definePlugin<Config = void, Ctx = undefined>(
  definition: PluginDefinition<Config, Ctx>,
): (...config: [Config] extends [void] ? [] : {} extends Config ? [config?: Config] : [config: Config]) => Plugin {
  checkName(`Plugin "${String(definition.name)}"`, definition.name)
  return (...config) => ({ definition, config: config[0] })
}

/**
 * Runs `init` then `setup` for each plugin, in order, and drops those whose `setup` refused.
 * @throws TypeError for two plugins with the same name.
 */
export function initPlugins(plugins: readonly Plugin[]): PluginInstance[] {
  const names = new Set<string>()
  for (const { definition } of plugins) {
    if (names.has(definition.name)) throw new TypeError(`Plugin "${definition.name}" is listed twice`)
    names.add(definition.name)
  }

  const instances: PluginInstance[] = []
  for (const { definition, config } of plugins) {
    const ctx = definition.init?.(config)
    const setupOptions: SetupOptions = {}
    if (definition.setup && !definition.setup(ctx, setupOptions)) continue

    instances.push({
      name: definition.name,
      priority: definition.priority ?? DEFAULT_PRIORITY,
      ctx,
      definition,
      setupOptions,
      features: definition.features?.(ctx) ?? [],
    })
  }

  return instances
}

/** The plugins whose `negotiated` accepted `serverSetup`, by priority (low first), then in list order. */
export function activePlugins(instances: readonly PluginInstance[], serverSetup: Setup): PluginInstance[] {
  return instances
    .filter((p) => p.definition.negotiated?.(p.ctx, serverSetup) ?? true)
    .sort((a, b) => a.priority - b.priority) // stable, so ties keep list order
}

/** Each controller comes from the first plugin offering one; elements and switch sources from all of them, in order. */
export function resolveFeatures(active: readonly PluginInstance[]): Features {
  const features = active.flatMap((p) => p.features)
  const items = <T extends Feature['type']>(type: T) =>
    features.flatMap((f) => (f.type === type ? [f.item as Extract<Feature, { type: T }>['item']] : []))

  const [bufferController] = items('buffer-controller')
  const [abrController] = items('abr-controller')

  return {
    ...(bufferController && { bufferController }),
    ...(abrController && { abrController }),
    elements: items('element'),
    switchSources: items('switch-source'),
  }
}

/**
 * `client.setupOptions` followed by each plugin's. A plugin setting an option to another
 * value than an earlier entry throws `UNSUPPORTED_ORIGIN`.
 */
export function mergeSetupOptions(
  base: SetupOptions | undefined,
  plugins: readonly PluginInstance[],
): SetupOptions | undefined {
  if (!plugins.some((p) => Object.keys(p.setupOptions).length > 0)) return base

  // Extensions are one entry per option type, like the named options
  const entries = (options: SetupOptions) => [
    ...Object.entries(options).filter(([key]) => key !== 'extensions'),
    ...(options.extensions ?? []).map((pair): [string, unknown] => [`0x${pair.typeValue.toString(16)}`, pair]),
  ]
  const merged = new Map(entries(base ?? {}))
  const owners = new Map([...merged.keys()].map((key) => [key, 'client.setupOptions']))

  for (const plugin of plugins) {
    for (const [key, value] of entries(plugin.setupOptions)) {
      const owner = owners.get(key)
      if (owner && canonicalJson(merged.get(key)) !== canonicalJson(value)) {
        throw new PlayerError(
          'UNSUPPORTED_ORIGIN',
          `${owner} and plugin "${plugin.name}" set setup option ${key} to different values`,
        )
      }
      if (owner) continue

      owners.set(key, `plugin "${plugin.name}"`)
      merged.set(key, value)
    }
  }

  const options: Record<string, unknown> = {}
  const extensions: KeyValuePair[] = []

  for (const [key, value] of merged) {
    if (value instanceof KeyValuePair) extensions.push(value)
    else options[key] = value
  }

  return (extensions.length > 0 ? { ...options, extensions } : options) as SetupOptions
}

if (import.meta.vitest) {
  const { describe, test, expect, expectTypeOf } = import.meta.vitest
  const { testSource } = await import('@/player/testing/elements')
  const buffer = (name: string): BufferController => ({ attach() {}, detach() {}, backBuffer: () => name.length })
  const abr = (name: string): AbrController & { name: string } => ({ name, attach() {}, detach() {} })

  describe('plugins', () => {
    test('the factory infers its config: optional when all of it is, none without init', () => {
      const optional = definePlugin({ name: 'a', init: (c: { n?: number } = {}) => c })
      const required = definePlugin({ name: 'b', init: (c: { n: number }) => c })
      const none = definePlugin({ name: 'c' })

      expectTypeOf(none).parameters.toEqualTypeOf<[]>()
      expect([optional().config, optional({ n: 1 }).config, required({ n: 2 }).config]).toEqual([
        undefined,
        { n: 1 },
        { n: 2 },
      ])

      // @ts-expect-error the config is required
      required()
      // @ts-expect-error a config of the wrong type
      optional({ n: '1' })
      expect(() => definePlugin({ name: 'a b' })).toThrow(TypeError)
    })

    test('init and setup run per player; a refused setup drops the plugin, a repeated name throws', () => {
      let inits = 0
      const counted = definePlugin({ name: 'counted', init: () => ({ n: ++inits }) })
      const refused = definePlugin({
        name: 'refused',
        setup: (_, s) => {
          s.maxRequestUpdates = 1n
          return false
        },
      })

      const [first] = initPlugins([counted(), refused()])
      const second = initPlugins([counted()])

      expect([first!.ctx, second[0]!.ctx, initPlugins([refused()])]).toEqual([{ n: 1 }, { n: 2 }, []])
      expect(() => initPlugins([counted(), counted()])).toThrow(TypeError)
    })

    test('active plugins go by priority then list order; controllers come from the first, sources from all', () => {
      const offer = (name: string, priority: number, accepted = true) =>
        definePlugin({
          name,
          priority,
          negotiated: () => accepted,
          features: () => [
            { type: 'buffer-controller', item: buffer(name) },
            { type: 'abr-controller', item: abr(name) },
            { type: 'element', item: testSource({ name }) },
            { type: 'switch-source', item: testSource({ name: `${name}-switch` }) },
          ],
        })()

      const plugins = initPlugins([
        offer('late', Infinity),
        offer('tie-1', 100),
        offer('tie-2', 100),
        offer('no', 1, false),
      ])
      const features = resolveFeatures(activePlugins(plugins, { kind: 'setup', options: {} }))

      expect(features.bufferController?.backBuffer?.()).toBe('tie-1'.length)
      expect((features.abrController as ReturnType<typeof abr>).name).toBe('tie-1')
      expect(features.elements.map((e) => e.name)).toEqual(['tie-1', 'tie-2', 'late'])
      expect(features.switchSources.map((e) => e.name)).toEqual(['tie-1-switch', 'tie-2-switch', 'late-switch'])
      expect(resolveFeatures([])).toEqual({ elements: [], switchSources: [] })
    })

    test('setup parameters merge after client.setupOptions; a conflict names both owners', () => {
      const algorithms = (name: string, ...ids: number[]) =>
        definePlugin({
          name,
          setup: (_, s) => {
            s.sstsAlgorithms = ids.map(BigInt)
            return true
          },
        })()

      const base: SetupOptions = { maxRequestUpdates: 4n }
      const merged = mergeSetupOptions(base, initPlugins([algorithms('a', 1), algorithms('b', 1)]))
      expect(merged).toEqual({ maxRequestUpdates: 4n, sstsAlgorithms: [1n] })

      const extension = (name: string, type: number) =>
        definePlugin({
          name,
          setup: (_, s) => {
            s.extensions = [KeyValuePair.tryNewVarInt(type, 1)]
            return true
          },
        })()
      const extended = mergeSetupOptions(undefined, initPlugins([extension('x', 0x7f00), extension('y', 0x7f02)]))
      expect(extended?.extensions?.map((pair) => pair.typeValue)).toEqual([0x7f00n, 0x7f02n])
      expect(mergeSetupOptions(base, initPlugins([definePlugin({ name: 'none' })()]))).toBe(base)
      expect(() => mergeSetupOptions(undefined, initPlugins([algorithms('a', 1), algorithms('b', 2)]))).toThrow(
        'plugin "a" and plugin "b"',
      )
    })
  })
}
