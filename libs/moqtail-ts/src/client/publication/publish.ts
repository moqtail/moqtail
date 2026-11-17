/**
 * Copyright 2026 The MOQtail Authors
 *
 * Licensed under the Apache License, Version 2.0 (the "License");
 * you may not use this file except in compliance with the License.
 * You may obtain a copy of the License at
 *
 * http://www.apache.org/licenses/LICENSE-2.0
 *
 * Unless required by applicable law or agreed to in writing, software
 * distributed under the License is distributed on an "AS IS" BASIS,
 * WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
 * See the License for the specific language governing permissions and
 * limitations under the License.
 */

import type { MOQtailClient } from '@/client/client'
import type { Track } from '@/client/track/track'
import { InternalError, Location, ProtocolViolationError } from '@/model'
import type { Publish, RequestUpdate } from '@/model/messages'
import { applyParameterUpdate } from '@/model/parameters'
import type { MessageParameters } from '@/model/parameters'
import { CombinedFilter } from './filter'
import { SendStream } from '@/client/data_stream'
import { MoqtObject } from '@/model/data/object'
import { SubgroupIds, subgroupHeaderFor } from './subgroup'
import { assertWithinFilterRangeLimit } from '@/client/util/validators'
import { SimpleLock } from '@/util/simple_lock'
import { getTransportPriority } from '@/client/util/priority'
import { logger } from '@/util/logger'

/**
 * @public
 * Manages the proactive publication of MOQT objects from a publisher to the relay.
 * Handles live object streaming and stream management.
 */
export class PublishPublication {
  /**
   * The latest location that was published to the relay.
   */
  public latestLocation: Location | undefined

  /**
   * The alias for the track being published.
   */
  #trackAlias: bigint

  /**
   * The priority of the publisher.
   */
  #publisherPriority: number

  /**
   * The number of streams opened for this publication.
   */
  #streamsOpened: bigint = 0n

  /**
   * Function to cancel publishing, if set.
   */
  #cancelPublishing?: () => void

  /**
   * Whether publishing is completed/cancelled.
   */
  #isCompleted = false

  /**
   * Lock for synchronizing stream operations.
   */
  #lock: SimpleLock = new SimpleLock()

  /**
   * Map of group IDs to their corresponding send streams.
   */
  #streams: Map<bigint, SendStream> = new Map()

  /**
   * Unique identifier for this publication instance.
   */
  #id = Math.floor(Math.random() * 1000000)

  /**
   * Whether the peer is taking Objects right now. A PUBLISH may declare FORWARD=0, and
   * then nothing is sent until the peer raises it -- in its PUBLISH_OK, or later with a
   * REQUEST_UPDATE on this publication's own request stream.
   */
  #forward: boolean

  /**
   * The parameters this publication currently holds. An update amends them rather than
   * replacing them, so a parameter the update leaves out keeps the value it had.
   */
  #parameters: MessageParameters

  /**
   * What the subscriber's Range Filters let through. A PUBLISH carries none, so this
   * passes everything until a REQUEST_UPDATE says otherwise.
   */
  #filter: CombinedFilter = new CombinedFilter({})

  /**
   * The Subgroup ID of each Object, which the filter and the stream header need.
   */
  #subgroupIds = new SubgroupIds()

  /**
   * Highest group this publication has already opened a stream for or skipped objects of.
   * A stream for a group at or below it reopens a subgroup, so it cannot claim FIRST_OBJECT.
   */
  #highestGroupSeen: bigint | undefined

  /**
   * Creates a new PublishPublication instance.
   * @param client - The MOQT client managing the connection.
   * @param track - The track being proactively published.
   * @param publishMsg - The publish message that initiated this session.
   */
  constructor(
    private readonly client: MOQtailClient,
    readonly track: Track,
    private readonly publishMsg: Publish,
  ) {
    this.#trackAlias = track.trackAlias!
    this.#publisherPriority = track.publisherPriority
    this.#parameters = publishMsg.parameters
    // An omitted FORWARD means the publisher sends immediately; FORWARD=0 means it
    // holds off until told otherwise.
    this.#forward = publishMsg.parameters.forward ?? true

    // Attaches to the track source. Whether anything is written from here is the
    // Forward State's call, which may move for as long as the publication lives.
    this.publishToRelay()
  }

  /**
   * How many data streams this publication has opened, which is what a PUBLISH_DONE
   * reports to the subscriber.
   */
  get streamsOpened(): bigint {
    return this.#streamsOpened
  }

  /**
   * Whether Objects are being sent right now. False while the peer holds this
   * publication at FORWARD=0.
   */
  get forwarding(): boolean {
    return this.#forward
  }

  /**
   * Moves the Forward State: false parks the publication, true resumes it. The
   * application hears about the move through the client's `forwardstatechange` event,
   * which is where a publisher starts or stops the work behind the track -- a camera
   * and an encoder cost the same whether or not anything is listening.
   */
  setForwardState(forward: boolean): void {
    if (this.#forward === forward) return
    this.#forward = forward
    this.client.emit('forwardstatechange', this.publishMsg.requestId, forward)
  }

  /**
   * Applies a REQUEST_UPDATE the peer sent on this publication's request stream. It
   * can move the Forward State and the Range Filters; what a publisher sends, and
   * when, is otherwise its own to decide.
   * @throws :`InvalidFilterError` If the Range Filters the publication would be
   * left with cannot be applied; nothing is updated.
   */
  update(msg: RequestUpdate): void {
    const parameters = applyParameterUpdate(this.#parameters, msg.parameters)

    assertWithinFilterRangeLimit(parameters, this.client.maxFilterRanges, 'REQUEST_UPDATE')
    this.#filter = new CombinedFilter(parameters)
    this.#parameters = parameters

    const { forward } = msg.parameters
    if (forward !== undefined) this.setForwardState(forward)
  }

  /**
   * Calculates the stream priority based on publisher priority.
   * (Since this is a proactive push, there is no subscriber priority to average with).
   */
  get #streamPriority(): number {
    return getTransportPriority(this.#publisherPriority)
  }

  /**
   * Cancels the publication and cleans up resources.
   * Removes the publication from the client's publication map.
   */
  cancel(): void {
    if (this.#cancelPublishing) {
      this.#cancelPublishing()
      this.client.publications.delete(this.publishMsg.requestId)
    }
    this.#isCompleted = true

    // Attempt to cleanly close any open streams
    this.#lock.acquire().then(() => {
      for (const [groupId, stream] of this.#streams.entries()) {
        stream
          .close()
          .catch((e) => logger.warn('publication/publish', `Failed to close stream for group ${groupId}:`, e))
      }
      this.#streams.clear()
      this.#lock.release()
    })
  }

  #markGroupSeen(group: bigint): void {
    if (this.#highestGroupSeen === undefined || group > this.#highestGroupSeen) {
      this.#highestGroupSeen = group
    }
  }

  /**
   * Publishes MOQT objects to the relay as they become available.
   * Handles stream creation, object writing, and stream closure.
   * @throws :{@link InternalError} If the track does not support live content.
   */
  async publishToRelay(): Promise<void> {
    if (!this.track.trackSource.live)
      throw new InternalError('PublishPublication.publishToRelay', 'Track does not support live content')

    this.track.trackSource.live.onDone(() => {
      this.cancel()
    })

    // Objects produced before publishing started are never sent, so the group they belong to
    // cannot claim to start at its first object.
    this.#highestGroupSeen = this.track.trackSource.live.largestLocation?.group

    this.#cancelPublishing = this.track.trackSource.live.onNewObject(async (obj: MoqtObject) => {
      if (this.#isCompleted) return
      this.#subgroupIds.note(obj)

      // Parked at FORWARD=0: Objects are dropped rather than queued, because a live
      // track that resumes wants what is happening then, not a backlog. The group is
      // still marked seen, so a stream opened for it later cannot claim to start at
      // its first Object.
      if (!this.#forward) {
        this.#markGroupSeen(obj.location.group)
        return
      }

      // Filtered out: marked seen, so a stream opened for this group later does not
      // claim its first Object.
      const subgroupId = this.#subgroupIds.of(obj)
      if (!this.#filter.matches(obj, subgroupId)) {
        this.#markGroupSeen(obj.location.group)
        return
      }

      try {
        if (!this.#streams.has(obj.location.group)) {
          await this.#lock.acquire()
          // Double-check after acquiring lock
          if (!this.#streams.has(obj.location.group)) {
            // New group requires a new Unidirectional stream
            const writeStream = await this.client.webTransport.createUnidirectionalStream({
              sendOrder: this.#streamPriority,
            })

            const firstObject = this.#highestGroupSeen === undefined || obj.location.group > this.#highestGroupSeen
            const header = subgroupHeaderFor(
              obj,
              subgroupId ?? obj.location.object,
              this.#trackAlias,
              this.#publisherPriority,
              firstObject,
            )

            const sendStream = await SendStream.new(
              writeStream,
              header,
              this.client,
              undefined,
              () => this.track.fullTrackName,
            )
            this.#streams.set(obj.location.group, sendStream)
            this.#streamsOpened++
            this.#markGroupSeen(obj.location.group)
          }
          await this.#lock.release()
        }

        const sendStream = this.#streams.get(obj.location.group)!
        await this.#lock.acquire()
        try {
          await sendStream.write(obj.tryIntoSubgroupObject())
        } catch (err) {
          // Encoding failed: not a stopped stream, so fail the publication
          if (err instanceof ProtocolViolationError) {
            throw err
          }

          // The peer stopped this one subgroup stream (STOP_SENDING). That ends this subgroup,
          // not the track: the stream stays mapped so the rest of the group is skipped, and
          // later groups still go out on new streams.
          logger.warn(
            'publication/publish',
            'subgroup stream write failed, skipping rest of group',
            obj.location.group,
            err,
          )
        } finally {
          await this.#lock.release()
        }

        // Nothing follows an end-of-group or end-of-track Object on this stream, so it
        // closes now; otherwise it would idle until the next group, and a quiet track
        // leaves it open long enough for the relay to time it out.
        if (obj.isEndOfGroup() || obj.isEndOfTrack()) {
          await this.#lock.acquire()
          const stream = this.#streams.get(obj.location.group)
          this.#streams.delete(obj.location.group)
          await this.#lock.release()
          await stream?.close().catch((err) => logger.warn('publication/publish', 'error in closing stream', err))
        }

        // Close previous group's stream if the group ID has incremented
        if (this.latestLocation && this.latestLocation.group !== obj.location.group) {
          const prevGroup = this.latestLocation.group
          try {
            await this.#lock.acquire()
            const prevStream = this.#streams.get(prevGroup)
            if (prevStream) {
              try {
                await prevStream.close()
              } catch (err) {
                logger.warn('publication/publish', 'error in closing stream', prevGroup, err)
              }
              this.#streams.delete(prevGroup)
            }
            await this.#lock.release()
          } catch (err) {
            logger.warn(
              'publication/publish',
              'error in closing stream: id, latestLocation.group, err',
              this.#id,
              this.latestLocation.group,
              err,
            )
          }
        }

        await this.#lock.acquire()
        this.latestLocation = obj.location
        await this.#lock.release()
      } catch (err) {
        this.cancel()
        throw err
      }
    })
  }
}

if (import.meta.vitest) {
  const { describe, test, expect, vi } = import.meta.vitest
  const { LiveTrackSource } = await import('@/client/track/content_source')
  const { FrozenByteBuffer } = await import('@/model/common/byte_buffer')
  const { ObjectForwardingPreference, ObjectStatus, SubgroupHeaderType } = await import('@/model/data/constant')
  const { FullTrackName } = await import('@/model/data/full_track_name')
  const { SubgroupHeader: Header } = await import('@/model/data/subgroup_header')

  describe('PublishPublication stream closing', () => {
    test('an end-of-group Object closes its stream without waiting for the next group', async () => {
      const ftn = FullTrackName.tryNew('room/alice', 'signalling')
      let closed = 0
      const webTransport = {
        createUnidirectionalStream: async () => new WritableStream<Uint8Array>({ close: () => void closed++ }),
      }
      let source!: ReadableStreamDefaultController<MoqtObject>
      const live = new LiveTrackSource(new ReadableStream<MoqtObject>({ start: (controller) => (source = controller) }))
      const track: Track = { fullTrackName: ftn, trackSource: { live }, publisherPriority: 0, trackAlias: 1n }
      const client = { webTransport, publications: new Map(), emit: () => {} } as unknown as MOQtailClient
      new PublishPublication(client, track, { requestId: 0n, parameters: [] } as unknown as Publish)

      const at = (object: number) => new Location(5n, BigInt(object))
      source.enqueue(
        MoqtObject.newWithPayload(ftn, at(0), 0, ObjectForwardingPreference.Subgroup, 0n, null, new Uint8Array([1])),
      )
      await new Promise((r) => setTimeout(r, 20))
      expect(closed).toBe(0)
      source.enqueue(
        MoqtObject.newWithStatus(ftn, at(1), 0, ObjectForwardingPreference.Subgroup, 0n, null, ObjectStatus.EndOfGroup),
      )
      await vi.waitFor(() => expect(closed).toBe(1))
    })
  })

  describe('PublishPublication FIRST_OBJECT', () => {
    const ftn = FullTrackName.tryNew('room/alice', 'video')

    /** Header types of the subgroup streams the publication opened, in order. */
    function publishing(): { headerTypes: number[]; push: (group: number, object: number) => void; done: () => void } {
      const headerTypes: number[] = []
      const webTransport = {
        createUnidirectionalStream: async () => {
          let first = true
          return new WritableStream<Uint8Array>({
            write: (chunk) => {
              if (!first) return
              first = false
              headerTypes.push(Number(Header.deserialize(new FrozenByteBuffer(chunk)).type))
            },
          })
        },
      }

      let source!: ReadableStreamDefaultController<MoqtObject>
      const live = new LiveTrackSource(new ReadableStream<MoqtObject>({ start: (controller) => (source = controller) }))
      const track: Track = {
        fullTrackName: ftn,
        trackSource: { live },
        publisherPriority: 0,
        trackAlias: 1n,
      }
      const client = {
        webTransport,
        publications: new Map(),
        emit: () => {},
      } as unknown as MOQtailClient
      new PublishPublication(client, track, { requestId: 0n, parameters: [] } as unknown as Publish)

      const push = (group: number, object: number) =>
        source.enqueue(
          MoqtObject.newWithPayload(
            ftn,
            new Location(BigInt(group), BigInt(object)),
            0,
            ObjectForwardingPreference.Subgroup,
            0n,
            null,
            new Uint8Array([1]),
          ),
        )
      return { headerTypes, push, done: () => source.close() }
    }

    test('sets the bit on each new subgroup', async () => {
      const { headerTypes, push } = publishing()
      push(0, 0)
      push(1, 0)
      await vi.waitFor(() => expect(headerTypes).toHaveLength(2))
      expect(headerTypes.map(SubgroupHeaderType.isFirstObject)).toEqual([true, true])
    })

    test('leaves the bit clear when a closed subgroup is reopened', async () => {
      const { headerTypes, push } = publishing()
      push(0, 0)
      push(1, 0)
      await vi.waitFor(() => expect(headerTypes).toHaveLength(2))
      // Group 0's stream was closed when group 1 arrived; a later group 0 object reopens it.
      push(0, 1)
      await vi.waitFor(() => expect(headerTypes).toHaveLength(3))
      expect(headerTypes.map(SubgroupHeaderType.isFirstObject)).toEqual([true, true, false])
    })

    test('leaves the bit clear for a group already in progress when publishing starts', async () => {
      const headerTypes: number[] = []
      const webTransport = {
        createUnidirectionalStream: async () => {
          let first = true
          return new WritableStream<Uint8Array>({
            write: (chunk) => {
              if (!first) return
              first = false
              headerTypes.push(Number(Header.deserialize(new FrozenByteBuffer(chunk)).type))
            },
          })
        },
      }
      let source!: ReadableStreamDefaultController<MoqtObject>
      const live = new LiveTrackSource(new ReadableStream<MoqtObject>({ start: (controller) => (source = controller) }))
      const object = (group: number, objectId: number) =>
        MoqtObject.newWithPayload(
          ftn,
          new Location(BigInt(group), BigInt(objectId)),
          0,
          ObjectForwardingPreference.Subgroup,
          0n,
          null,
          new Uint8Array([1]),
        )

      // Group 3 is already flowing before anyone publishes it, so its first object is gone.
      source.enqueue(object(3, 0))
      await vi.waitFor(() => expect(live.largestLocation?.group).toBe(3n))

      const client = {
        webTransport,
        publications: new Map(),
        emit: () => {},
      } as unknown as MOQtailClient
      new PublishPublication(
        client,
        { fullTrackName: ftn, trackSource: { live }, publisherPriority: 0, trackAlias: 1n },
        {
          requestId: 0n,
          parameters: [],
        } as unknown as Publish,
      )

      source.enqueue(object(3, 1))
      source.enqueue(object(4, 0))
      await vi.waitFor(() => expect(headerTypes).toHaveLength(2))
      expect(headerTypes.map(SubgroupHeaderType.isFirstObject)).toEqual([false, true])
    })
  })

  describe('PublishPublication stopped subgroup', () => {
    test('keeps publishing later groups after the peer stops one subgroup stream', async () => {
      const ftn = FullTrackName.tryNew('room/alice', 'pos')
      let opened = 0
      const delivered: number[] = []
      const webTransport = {
        createUnidirectionalStream: async () => {
          const index = opened++
          let headerWritten = false
          return new WritableStream<Uint8Array>({
            write: () => {
              // The first stream is stopped by the peer right after its header.
              if (index === 0 && headerWritten) throw new Error('Received STOP_SENDING')
              if (headerWritten) delivered.push(index)
              headerWritten = true
            },
          })
        },
      }
      let source!: ReadableStreamDefaultController<MoqtObject>
      const live = new LiveTrackSource(new ReadableStream<MoqtObject>({ start: (controller) => (source = controller) }))
      const client = {
        webTransport,
        publications: new Map(),
        emit: () => {},
      } as unknown as MOQtailClient
      new PublishPublication(
        client,
        { fullTrackName: ftn, trackSource: { live }, publisherPriority: 0, trackAlias: 1n },
        { requestId: 0n, parameters: [] } as unknown as Publish,
      )
      const push = (group: number) =>
        source.enqueue(
          MoqtObject.newWithPayload(
            ftn,
            new Location(BigInt(group), 0n),
            0,
            ObjectForwardingPreference.Subgroup,
            0n,
            null,
            new Uint8Array([1]),
          ),
        )

      push(0)
      push(1)
      push(2)
      await vi.waitFor(() => expect(delivered).toEqual([1, 2]))
    })
  })

  describe('PublishPublication Forward State', () => {
    const ftn = FullTrackName.tryNew('room/alice', 'video')

    /** A publication that declared `forward`, the wire under it, and its source. */
    function publishing(forward: boolean) {
      const chunks: Uint8Array[] = []
      const webTransport = {
        createUnidirectionalStream: async () =>
          new WritableStream<Uint8Array>({
            write: (chunk) => {
              chunks.push(chunk)
            },
          }),
      }

      let source!: ReadableStreamDefaultController<MoqtObject>
      const live = new LiveTrackSource(new ReadableStream<MoqtObject>({ start: (controller) => (source = controller) }))
      const track: Track = {
        fullTrackName: ftn,
        trackSource: { live },
        publisherPriority: 0,
        trackAlias: 1n,
      }
      const moves: { requestId: bigint; forward: boolean }[] = []
      const client = {
        webTransport,
        publications: new Map(),
        emit: (event: string, requestId: bigint, forward: boolean) => {
          if (event === 'forwardstatechange') moves.push({ requestId, forward })
        },
      } as unknown as MOQtailClient
      const publication = new PublishPublication(client, track, {
        requestId: 7n,
        parameters: { forward: forward },
      } as unknown as Publish)

      const push = (group: number, object: number) =>
        source.enqueue(
          MoqtObject.newWithPayload(
            ftn,
            new Location(BigInt(group), BigInt(object)),
            0,
            ObjectForwardingPreference.Subgroup,
            0n,
            null,
            new Uint8Array([1]),
          ),
        )

      return { publication, live, chunks, push, moves }
    }

    test('sends nothing while the publisher declared FORWARD=0', async () => {
      const { publication, live, chunks, push } = publishing(false)
      expect(publication.forwarding).toBe(false)

      push(0, 0)
      await vi.waitFor(() => expect(live.largestLocation?.group).toBe(0n))
      expect(chunks).toHaveLength(0)
    })

    test('starts sending when the peer raises the Forward State', async () => {
      const { publication, live, chunks, push, moves } = publishing(false)

      push(0, 0)
      await vi.waitFor(() => expect(live.largestLocation?.group).toBe(0n))

      publication.update({ kind: 'requestUpdate', requestId: 0n, parameters: { forward: true } })
      expect(publication.forwarding).toBe(true)
      expect(moves).toEqual([{ requestId: 7n, forward: true }])

      push(1, 0)
      await vi.waitFor(() => expect(chunks.length).toBeGreaterThan(0))
      // Group 1 opened the only stream: what arrived while the publication was parked
      // was dropped rather than held back for this moment.
      expect(Header.deserialize(new FrozenByteBuffer(chunks[0]!)).groupId).toBe(1n)
    })

    test('parks the publication when the peer drops the Forward State', async () => {
      const { publication, live, chunks, push, moves } = publishing(true)

      push(0, 0)
      await vi.waitFor(() => expect(chunks.length).toBeGreaterThan(0))

      const sent = chunks.length

      publication.update({ kind: 'requestUpdate', requestId: 0n, parameters: { forward: false } })
      expect(publication.forwarding).toBe(false)
      expect(moves).toEqual([{ requestId: 7n, forward: false }])

      push(1, 0)
      await vi.waitFor(() => expect(live.largestLocation?.group).toBe(1n))
      expect(chunks).toHaveLength(sent)
    })

    test('leaves the Forward State alone when an update does not name it', async () => {
      const { publication, moves } = publishing(true)

      publication.update({ kind: 'requestUpdate', requestId: 0n, parameters: {} })
      expect(publication.forwarding).toBe(true)
      expect(moves).toHaveLength(0)
    })
  })
}
