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
import { ThroughputAbrController, type ThroughputDecision } from './controller'

export { ThroughputAbrController, type ThroughputDecision } from './controller'

/** @public */
export interface ThroughputAbrConfig {
  /** Called on every group's sample, for logging. */
  onDecision?: (decision: ThroughputDecision) => void
}

/**
 * @public
 * dash.js's throughput rule with its switch history rule, a throughput ABR controller for live
 * streams. Priority `Infinity`, so any other active ABR plugin wins over it.
 */
export const throughputAbr: (config?: ThroughputAbrConfig) => Plugin = definePlugin({
  name: 'throughput-abr',
  priority: Infinity,
  init: ({ onDecision }: ThroughputAbrConfig = {}) => new ThroughputAbrController(onDecision),
  features: (controller) => [{ type: 'abr-controller', item: controller }],
})
