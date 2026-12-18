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

import { MOQtailCanvasElement } from './element/canvas'
import { MOQtailVideoElement } from './element/video'

export { MOQtailCanvasAdapter, MOQtailCanvasElement } from './element/canvas'
export type { MOQtailEngineConfig, MOQtailSource, MOQtailVideoAdapterProps } from './element/common'
export { MOQtailVideoAdapter, MOQtailVideoElement } from './element/video'

/**
 * @public Registers `<moqtail-video>` and `<moqtail-canvas>`, named `${prefix}-video` and `${prefix}-canvas`.
 * The player loads its sinks on first use, so the elements a page doesn't use cost little. A name
 * that's taken is skipped, and without `customElements` nothing is registered.
 */
export function defineMOQtailElements(prefix = 'moqtail'): void {
  if (typeof customElements === 'undefined') return

  const elements = { video: MOQtailVideoElement, canvas: MOQtailCanvasElement }
  for (const [kind, element] of Object.entries(elements)) {
    const name = `${prefix}-${kind}`
    if (!customElements.get(name)) customElements.define(name, element)
  }
}
