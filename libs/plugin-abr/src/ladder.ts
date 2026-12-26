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

import { parseMsfUrl, type MediaSourceElement, type MOQtailPlayer, type Rendition } from 'moqtail/player'

/** A player's video source and the renditions ABR may choose from, by bitrate. */
export interface Ladder {
  source: MediaSourceElement
  renditions: Rendition[]
}

/** A ladder and the rendition playing from it. */
export interface Playing extends Ladder {
  playing: Rendition
}

/** Undefined when there is nothing to choose between, or a bitrate is unknown. */
export function videoLadder(player: MOQtailPlayer): Ladder | undefined {
  const source = videoSource(player)
  const renditions = (source?.getRenditions() ?? []).filter((r) => r.selected).sort((a, b) => a.bitrate - b.bitrate)
  if (!source || renditions.length < 2 || renditions.some((r) => !(r.bitrate > 0))) return undefined

  return { source, renditions }
}

export function seconds(): number {
  return performance.now() / 1000
}

/** The source with video renditions, else the one with the most renditions. */
export function videoSource(player: MOQtailPlayer): MediaSourceElement | undefined {
  const sources = player.mediaSources
  const sized = sources.find((s) => s.getRenditions().some((r) => r.width !== undefined || r.height !== undefined))
  return sized ?? [...sources].sort((a, b) => b.getRenditions().length - a.getRenditions().length)[0]
}

/** Whether `track` is one of the ladder's renditions, or a track of one. */
export function inLadder(ladder: Ladder, track: string): boolean {
  return ladder.renditions.some((r) => (r.ladder ?? [parseMsfUrl(r.src).track]).includes(track))
}
