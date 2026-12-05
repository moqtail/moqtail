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

import type { SendDatagramStream } from '@/client/datagram_stream'
import { LiveTrackSource } from '@/client/track/content_source'
import type { Track } from '@/client/track/track'
import { Location } from '@/model/common/location'
import { PublishDoneStatusCode } from '@/model/constants'
import { ObjectForwardingPreference } from '@/model/data/constant'
import type { FullTrackName } from '@/model/data/full_track_name'
import { MoqtObject } from '@/model/data/object'
import { isRequestError } from '@/model/messages'
import type { RequestError } from '@/model/messages'
import { errorMessage } from '@/util/error'
import { logger } from '@/util/logger'
import { addOrUpdateTrack, publish, publishDone } from './publish'
import type { Session } from './session'

/** @public */
export interface DataTrackOptions {
  /** The publisher priority of every object, 0 (highest) to 255. Default 128. */
  priority?: number
  /** Send each object as a datagram, which can be lost, rather than on a stream. Needs `enableDatagrams`. */
  datagrams?: boolean
}

/**
 * @public
 * A track you publish one payload at a time: each {@link DataTrack.send} is a new group holding one
 * object. Open one with {@link MOQtailClient.openDataTrack}.
 */
export class DataTrack {
  readonly #track: Track
  readonly #objects: ReadableStreamDefaultController<MoqtObject>
  readonly #datagrams: SendDatagramStream | undefined
  readonly #end: () => Promise<void>
  #group = 0n
  #closed = false

  /** @internal */
  constructor(
    track: Track,
    objects: ReadableStreamDefaultController<MoqtObject>,
    datagrams: SendDatagramStream | undefined,
    end: () => Promise<void>,
  ) {
    this.#track = track
    this.#objects = objects
    this.#datagrams = datagrams
    this.#end = end
  }

  /** Sends `payload` as the first object of the next group. Does nothing once the track is closed. */
  send(payload: Uint8Array): void {
    if (this.#closed) return

    const preference = this.#datagrams ? ObjectForwardingPreference.Datagram : ObjectForwardingPreference.Subgroup
    const object = MoqtObject.newWithPayload(
      this.#track.fullTrackName,
      new Location(this.#group, 0n),
      this.#track.publisherPriority,
      preference,
      this.#datagrams ? null : 0n,
      null,
      payload,
    )
    this.#group++

    if (!this.#datagrams) {
      this.#objects.enqueue(object)
      return
    }

    // A datagram can be lost anyway: a failed write is one more loss, not a broken track
    this.#datagrams.write(object).catch((error: unknown) => {
      logger.warn('MOQtailClient', `datagram for ${this.#track.fullTrackName} not sent: ${errorMessage(error)}`)
    })
  }

  /** Ends the track with PUBLISH_DONE and stops publishing it. Calling it again does nothing. */
  async close(): Promise<void> {
    if (this.#closed) return
    this.#closed = true

    await this.#end()
  }
}

/** Registers a track that `send()` feeds, then pushes it to the relay with PUBLISH. */
export async function openDataTrack(
  session: Session,
  fullTrackName: FullTrackName,
  options: DataTrackOptions = {},
): Promise<DataTrack | RequestError> {
  const { priority = 128, datagrams = false } = options

  let objects!: ReadableStreamDefaultController<MoqtObject>
  const stream = new ReadableStream<MoqtObject>({
    start: (controller) => {
      objects = controller
    },
  })
  const track: Track = {
    fullTrackName,
    trackSource: { live: new LiveTrackSource(stream) },
    publisherPriority: priority,
  }
  addOrUpdateTrack(session, track)

  const forget = () => {
    objects.close()
    session.client.trackSources.delete(fullTrackName.toString())
  }

  let sender: SendDatagramStream | undefined
  let published: RequestError | { requestId: bigint; trackAlias: bigint }
  try {
    sender = datagrams ? session.datagrams.sender(track.trackAlias!) : undefined
    published = await publish(session, fullTrackName, true, track.trackAlias!)
  } catch (error) {
    forget()
    throw error
  }

  if (isRequestError(published)) {
    forget()
    return published
  }

  const { requestId } = published
  const end = async () => {
    try {
      // A session that ended took the PUBLISH with it
      if (!session.destroyed) await publishDone(session, requestId, PublishDoneStatusCode.TrackEnded, 'Track Ended')
    } finally {
      forget()
    }
  }

  return new DataTrack(track, objects, sender, end)
}

if (import.meta.vitest) {
  const { describe, it, expect, vi } = import.meta.vitest
  const { connected, openedStream, restoreWebTransport } = await import('@/client/testing')
  const { RequestErrorCode } = await import('@/model/constants')
  const { FullTrackName } = await import('@/model/data/full_track_name')
  const { requestError, requestOk } = await import('@/model/messages')
  type Datagram = import('@/model/data/datagram').Datagram

  describe('MOQtailClient.openDataTrack', () => {
    restoreWebTransport()

    const ftn = FullTrackName.tryNew('room/alice', 'chat')

    it('sends each payload as a new group on its own stream and ends with PUBLISH_DONE', async () => {
      const { client, transport } = await connected()

      const opening = client.openDataTrack(ftn)
      const publishStream = await openedStream(transport, 0)
      expect(publishStream.messages[0]).toMatchObject({ kind: 'publish', parameters: { forward: true } })
      publishStream.respond(requestOk())
      const track = (await opening) as DataTrack

      const streamsBefore = transport.uniStreamOptions.length
      track.send(new Uint8Array([1]))
      track.send(new Uint8Array([2]))
      await vi.waitFor(() => expect(transport.uniStreamOptions).toHaveLength(streamsBefore + 2))

      await track.close()
      await track.close()

      expect(publishStream.messages.map((m) => m.kind)).toEqual(['publish', 'publishDone'])
      expect(client.trackSources.size).toBe(0)
      await vi.waitFor(() => expect(client.publications.size).toBe(0))

      await client.disconnect()
    })

    it('sends each payload as a datagram of the next group with datagrams: true', async () => {
      const { client, transport } = await connected({}, { enableDatagrams: true })
      const sent: Datagram[] = []
      client.on('datagramsent', (datagram) => sent.push(datagram))

      const opening = client.openDataTrack(ftn, { datagrams: true, priority: 7 })
      ;(await openedStream(transport, 0)).respond(requestOk())
      const track = (await opening) as DataTrack

      track.send(new Uint8Array([1]))
      track.send(new Uint8Array([2]))

      await vi.waitFor(() => expect(sent).toHaveLength(2))
      expect(sent.map((d) => d.location.group)).toEqual([0n, 1n])
      expect(sent[0]).toMatchObject({ publisherPriority: 7 })

      await client.disconnect()
    })

    it("returns the relay's REQUEST_ERROR and forgets the track", async () => {
      const { client, transport } = await connected()

      const opening = client.openDataTrack(ftn)
      ;(await openedStream(transport, 0)).respond(requestError(RequestErrorCode.Unauthorized, 'no'))

      expect(await opening).toMatchObject({ kind: 'requestError' })
      expect(client.trackSources.size).toBe(0)

      await client.disconnect()
    })
  })
}
