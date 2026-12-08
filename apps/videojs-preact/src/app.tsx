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

import '@videojs/react/video/skin.css';
import { VideoPlayer, VideoSkin } from '@videojs/react/video';
import { useState } from 'preact/hooks';
import { MOQtailVideo } from './moqtail-video';

const STREAMS = [
  { label: 'Live: Channel 07', src: 'moqt://relay.moqtail.dev#msf:moqtail-ch07--catalog' },
  { label: 'VOD: Channel 07', src: 'moqt://relay.moqtail.dev#msf:moqtail-ch07_vod--catalog' },
];

export function App() {
  const [src, setSrc] = useState(STREAMS[0]!.src);

  return (
    <main style={{ maxWidth: 960, margin: '2rem auto', fontFamily: 'system-ui' }}>
      <label>
        Stream{' '}
        <select value={src} onChange={event => setSrc(event.currentTarget.value)}>
          {STREAMS.map(stream => (
            <option key={stream.src} value={stream.src}>
              {stream.label}
            </option>
          ))}
        </select>
      </label>

      <VideoPlayer>
        <VideoSkin style={{ marginTop: '1rem' }}>
          <MOQtailVideo src={src} autoPlay muted playsInline />
        </VideoSkin>
      </VideoPlayer>
    </main>
  );
}
