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

import { useAttachMedia, useMediaInstance } from '@videojs/react';
import { MOQtailVideoAdapter, type MOQtailVideoAdapterProps } from 'moqtail/player/component';
import type { VideoHTMLAttributes } from 'preact';

export interface MOQtailVideoProps
  extends
    Partial<MOQtailVideoAdapterProps>,
    Omit<VideoHTMLAttributes<HTMLVideoElement>, keyof MOQtailVideoAdapterProps> {}

/**
 * A `<video>` played by a `MOQtailVideoAdapter`: the media of the Video.js player around it.
 * `@videojs/react` runs on Preact through `preact/compat`, which `@preact/preset-vite` aliases.
 */
export function MOQtailVideo({ src, source, ...props }: MOQtailVideoProps) {
  const media = useMediaInstance(MOQtailVideoAdapter);
  const ref = useAttachMedia(media);

  // One write: a `source` without `src` would clear it. An equal source doesn't reload
  media.source = src === undefined ? (source ?? null) : { ...source, src };

  return <video ref={ref} {...props} />;
}
