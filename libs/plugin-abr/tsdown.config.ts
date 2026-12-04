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

import { globSync } from 'node:fs'
import { defineConfig } from 'tsdown'

/** Each controller folder, an entry point at `@moqtail/plugin-abr/<folder>`. */
const CONTROLLERS = globSync('src/*/index.ts').map((file) => file.split('/').at(-2)!)

export default defineConfig({
  entry: {
    index: 'src/index.ts',
    ...Object.fromEntries(CONTROLLERS.map((name) => [`controllers/${name}`, `src/${name}/index.ts`])),
  },
  format: 'esm',
  dts: true,
  outDir: 'dist',
  sourcemap: false,
  clean: true,
  treeshake: true,
  define: {
    'import.meta.vitest': 'undefined',
  },
  target: false,
})
