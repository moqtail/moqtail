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

import { definePlugin, type Plugin } from 'moqtail/player'
import { SwmaAbrController, type SwmaDecision } from './controller'
import { DOWN, UP } from './rule'

export { SwmaAbrController, type SwmaDecision } from './controller'

/** @public */
export interface SwmaAbrConfig {
  /** Up when the estimate is over this times the playing bitrate, to the highest rendition it covers this many times. Default 1.8. */
  up?: number
  /** Down when the estimate is under this times the playing bitrate, to the highest lower rendition it covers this many times. Default 1.2. */
  down?: number
  /** Called on every estimate and skipped group, for logging. */
  onDecision?: (decision: SwmaDecision) => void
}

/**
 * @public
 * SWMA, a throughput ABR controller for live streams. Priority `Infinity`, so any other active ABR
 * plugin wins over it.
 */
export const swmaAbr: (config?: SwmaAbrConfig) => Plugin = definePlugin({
  name: 'swma-abr',
  priority: Infinity,
  init: ({ up = UP, down = DOWN, onDecision }: SwmaAbrConfig = {}) => {
    if (!(down > 0 && down < up && up < Infinity)) throw new TypeError('up and down must be finite, with 0 < down < up')

    return new SwmaAbrController(up, down, onDecision)
  },
  features: (controller) => [{ type: 'abr-controller', item: controller }],
})
