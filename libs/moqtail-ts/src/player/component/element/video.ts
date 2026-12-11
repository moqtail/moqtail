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

import type { EngineAdapter } from '@videojs/media'
import { CustomMediaElement } from '@videojs/media/dom'
import type { MOQtailPlayer } from '@/player'
import { MOQtailMediaAdapter, timeRanges, upgradeSource } from './common'

/** @public HTMLMediaElement and the media-ui-extensions IDL over a `MOQtailPlayer` on a `<video>`, for Video.js v10. */
export class MOQtailVideoAdapter extends MOQtailMediaAdapter implements EngineAdapter<MOQtailPlayer, HTMLVideoElement> {
  /**
   * Live with an accessible window, the adapter's times count from the window's start: seekbars
   * such as Video.js's start at 0. The video and the player keep media time.
   */
  override get currentTime(): number {
    return super.currentTime - this.offset()
  }

  override set currentTime(value: number) {
    // Live without an accessible window has no DVR (MSF 5.2.46)
    if (this.streamType === 'live' && this.targetLiveWindow === 0) return
    super.currentTime = value + this.offset()
  }

  override get buffered(): TimeRanges {
    const offset = this.offset()
    const native = super.buffered ?? timeRanges([])
    if (offset === 0) return native

    const pairs: [number, number][] = []
    for (let i = 0; i < native.length; i++) {
      const end = native.end(i) - offset
      if (end > 0) pairs.push([Math.max(0, native.start(i) - offset), end])
    }

    return timeRanges(pairs)
  }
}

/** @public A `<video>`-backed element implementing HTMLMediaElement and the media-ui-extensions IDL. */
export class MOQtailVideoElement extends CustomMediaElement('video', MOQtailVideoAdapter) {
  constructor() {
    super()
    upgradeSource(this)
  }
}
