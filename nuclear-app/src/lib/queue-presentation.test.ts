import { describe, expect, it, vi } from 'vitest';
import type { AppSnapshot } from './bindings/AppSnapshot';
import type { OperationSnapshot } from './bindings/OperationSnapshot';
import type { QueueItemRecord } from './bindings/QueueItemRecord';
import type { DownloadProgressPayload } from './frontend-types';
import { QueuePresentationController, createQueuePresentationState } from './queue-presentation';
import { collectInterfaceErrors } from './interface-errors';
import { createErrorInbox, syncErrors } from './error-inbox';
import { createInspectionState } from './inspection-workflow';
import { createQueueActionState } from './queue-actions';
import { createRuntimeWorkflowState } from './runtime-workflow';

function record(id = 'item-1'): QueueItemRecord {
  return {
    schemaVersion: 1,
    id,
    sourceUrl: `https://fixture.test/${id}`,
    title: `Title ${id}`,
    availableQualities: ['1080p'],
    hasAudio: true,
    cookieConfig: null,
    format: 'mp4',
    quality: 'best',
    outputDir: 'C:\\output',
    filenameOverride: null,
    compatConfigPath: null,
    state: 'inert',
    latestOperationId: null,
    createdAtMs: 1,
    updatedAtMs: 1
  };
}

function operation(state: OperationSnapshot['state'], progress = 0): OperationSnapshot {
  return {
    schemaVersion: 1,
    id: 'operation-1',
    queueItemId: 'item-1',
    kind: 'download',
    state,
    progress,
    phase: state === 'running' ? 'download' : null,
    sequence: 1,
    createdAtMs: 1,
    updatedAtMs: 1,
    finishedAtMs: state === 'completed' ? 2 : null,
    error: null,
    inspectionResult: null,
    publishedOutput: null,
    intendedTerminalOutcome: null,
    correlationId: 'correlation-1'
  };
}

function videoInfo(url: string) {
  return {
    id: 'inspection-video',
    title: 'Inspection title',
    duration: 90,
    channel: 'Inspection channel',
    thumbnail: 'inspection-thumb',
    url,
    available_qualities: ['1080p'],
    has_audio: true
  };
}

function snapshot(queue = [record()], operations: OperationSnapshot[] = []): AppSnapshot {
  return {
    schemaVersion: 1,
    queue,
    operations,
    runtimeReadiness: 'ready',
    maintenanceActive: false,
    draining: false,
    persistenceHealth: { degraded: false, error: null },
    latestSequence: 1
  };
}

function setup(now = vi.fn(() => 1_000)) {
  const state = createQueuePresentationState();
  const controller = new QueuePresentationController(state, {
    isActive: () => true,
    now
  });
  return { state, controller, now };
}

function progress(
  value: number,
  overrides: Partial<DownloadProgressPayload> = {}
): DownloadProgressPayload {
  return {
    download_id: 'operation-1',
    status: 'downloading',
    progress: value,
    download_progress: value,
    conversion_progress: null,
    phase: 'download',
    speed: '1 MiB/s',
    eta: '10s',
    error: null,
    error_code: null,
    error_detail: null,
    filename: null,
    ...overrides
  };
}

describe('QueuePresentationController', () => {
  it('keeps recorded output after operations are pruned, including a cold renderer', () => {
    const { controller, state } = setup();
    const item = {
      ...record(),
      state: 'completed' as const,
      publishedOutput: { path: 'C:\\output\\saved.mp4', recordedAtMs: 2 }
    };
    controller.applySnapshot(snapshot([item]));
    expect(state.items[0].filename).toBe(item.publishedOutput.path);
    const changed = { ...item, publishedOutput: { path: 'C:\\output\\new.mp4', recordedAtMs: 3 } };
    controller.applySnapshot(snapshot([changed]), {
      schemaVersion: 1,
      sequence: 2,
      emittedAtMs: 3,
      kind: 'queue_item_upserted',
      value: changed
    });
    expect(state.items[0].filename).toBe(changed.publishedOutput.path);
  });

  it('reports one failure across progress, terminal reconciliation and reload, then notifies on a new attempt', () => {
    const { controller, state } = setup();
    const inbox = createErrorInbox();
    const sync = (open = false) =>
      syncErrors(
        inbox,
        collectInterfaceErrors({
          queueState: {
            items: state.items,
            get backendSnapshot(): never {
              throw new Error(
                'Error collection must not scan the backend queue on progress updates.'
              );
            }
          },
          inspectionState: createInspectionState(),
          queueActionState: createQueueActionState(),
          runtimeState: createRuntimeWorkflowState(),
          themeError: null
        }),
        open
      );
    const queued = { ...record(), state: 'running' as const, latestOperationId: 'operation-1' };
    const error = {
      code: 'http_forbidden',
      summary: 'Media access refused.',
      detail: 'HTTP 403',
      retryable: true,
      correlationId: 'correlation-1'
    };
    controller.applySnapshot(snapshot([queued], [operation('running')]));
    controller.applyProgress(
      progress(0, {
        status: 'error',
        error: error.summary,
        error_code: error.code,
        error_detail: error.detail
      })
    );
    sync();
    expect(inbox.entries).toHaveLength(1);
    sync(true);
    const failed = snapshot([{ ...queued, state: 'failed' }], [{ ...operation('failed'), error }]);
    controller.applySnapshot(failed);
    sync();
    controller.applySnapshot(failed);
    sync();
    expect(state.items[0].downloadId).toBeNull();
    expect(inbox.entries).toHaveLength(1);
    expect(inbox.entries[0].read).toBe(true);
    expect(inbox.entries[0].detail).toContain('Correlation ID: correlation-1');
    controller.applySnapshot(
      snapshot(
        [{ ...queued, state: 'failed', latestOperationId: 'operation-2' }],
        [{ ...operation('failed'), id: 'operation-2', error }]
      )
    );
    sync();
    expect(inbox.entries).toHaveLength(2);
    expect(inbox.entries[0].read).toBe(false);
  });
  it('projects pending playlist preparation from inspection operations without download completion', () => {
    const { controller, state } = setup();
    const pending = { ...record(), preparation: 'pending' as const };
    const inspection = {
      ...operation('running', 25),
      kind: 'inspection' as const,
      phase: 'inspection'
    };
    pending.latestOperationId = inspection.id;
    controller.applySnapshot(snapshot([pending], [inspection]));
    expect(state.items[0]).toMatchObject({
      status: 'fetching',
      infoLoaded: false,
      downloadId: inspection.id,
      duration: null,
      channel: null
    });

    const completed = {
      ...inspection,
      state: 'completed' as const,
      progress: 100,
      inspectionResult: {
        kind: 'video' as const,
        video: videoInfo('https://fixture.test/item-1')
      }
    };
    controller.applySnapshot(snapshot([pending], [completed]));
    expect(state.items[0]).toMatchObject({
      status: 'ready',
      duration: 90,
      channel: 'Inspection channel'
    });
    expect(state.items[0].status).not.toBe('completed');
  });

  it.each(['failed', 'cancelled', 'interrupted'] as const)(
    'projects %s playlist preparation as a retryable terminal row',
    (terminalState) => {
      const { controller, state } = setup();
      const pending = { ...record(), preparation: 'pending' as const };
      const inspection = { ...operation(terminalState), kind: 'inspection' as const };
      pending.latestOperationId = inspection.id;
      controller.applySnapshot(snapshot([pending], [inspection]));
      expect(state.items[0].status).toBe(terminalState === 'cancelled' ? 'cancelled' : 'error');
    }
  );

  it('reconstructs preparation state on reload and follows authoritative resync transitions', () => {
    const { controller, state } = setup();
    const pending = { ...record(), preparation: 'pending' as const };
    const running = { ...operation('running', 12), kind: 'inspection' as const };
    pending.latestOperationId = running.id;

    controller.applySnapshot(snapshot([pending], [running]));
    expect(state.items[0]).toMatchObject({ status: 'fetching', downloadId: running.id });

    const ready = { ...pending, preparation: null, updatedAtMs: 2 };
    const completed = { ...running, state: 'completed' as const, progress: 100 };
    controller.applySnapshot(snapshot([ready], [completed]));
    expect(state.items[0]).toMatchObject({ status: 'ready', infoLoaded: true, downloadId: null });
  });

  it('applies a just-completed queue-linked inspection result after latest id is cleared', () => {
    const { controller, state } = setup();
    const ready = record();
    controller.applySnapshot(snapshot([ready]));
    expect(state.items[0].duration).toBeNull();
    const completed = {
      ...operation('completed', 100),
      kind: 'inspection' as const,
      inspectionResult: { kind: 'video' as const, video: videoInfo(ready.sourceUrl) }
    };
    controller.applySnapshot(snapshot([ready], [completed]), {
      schemaVersion: 1,
      sequence: 2,
      emittedAtMs: 2,
      kind: 'operation_upserted',
      value: completed
    });
    expect(state.items[0]).toMatchObject({
      status: 'ready',
      duration: 90,
      channel: 'Inspection channel',
      thumbnail: 'inspection-thumb'
    });
  });

  it('rejects stale inspection metadata when a newer preparation attempt owns the row', () => {
    const { controller, state } = setup();
    const pending = {
      ...record(),
      preparation: 'pending' as const,
      latestOperationId: 'new-attempt'
    };
    const stale = {
      ...operation('completed', 100),
      id: 'old-attempt',
      kind: 'inspection' as const,
      inspectionResult: { kind: 'video' as const, video: videoInfo(pending.sourceUrl) }
    };
    const current = {
      ...operation('running', 5),
      id: 'new-attempt',
      kind: 'inspection' as const,
      inspectionResult: null
    };
    controller.applySnapshot(snapshot([pending], [stale, current]));
    expect(state.items[0]).toMatchObject({ status: 'fetching', duration: null, channel: null });
  });

  it('does not apply metadata from a late cancelled inspection', () => {
    const { controller, state } = setup();
    const pending = { ...record(), preparation: 'pending' as const };
    const cancelled = {
      ...operation('cancelled', 25),
      kind: 'inspection' as const,
      inspectionResult: { kind: 'video' as const, video: videoInfo(pending.sourceUrl) }
    };
    pending.latestOperationId = cancelled.id;
    controller.applySnapshot(snapshot([pending], [cancelled]));
    expect(state.items[0]).toMatchObject({ status: 'cancelled', duration: null, channel: null });
  });

  it('consumes retained metadata only after a matching snapshot projection', () => {
    const { controller, state } = setup();
    controller.retainMetadata('https://fixture.test/item-1', {
      duration: 65,
      channel: 'Fixture Channel',
      thumbnail: 'fixture.jpg'
    });
    controller.applySnapshot(snapshot([record('other')]));
    expect(
      (controller as unknown as { metadataByIdentity: Map<string, unknown> }).metadataByIdentity
        .size
    ).toBe(1);
    controller.applySnapshot(snapshot());
    expect(state.items[0].duration).toBe(65);
    expect(
      (controller as unknown as { metadataByIdentity: Map<string, unknown> }).metadataByIdentity
        .size
    ).toBe(0);
  });

  it('does not let an existing same-URL row consume a newer admission or stale discard', () => {
    const { controller, state } = setup();
    const old = record('old');
    old.sourceUrl = 'https://fixture.test/shared';
    controller.applySnapshot(snapshot([old]));
    const discardOld = controller.retainMetadata(old.sourceUrl, {
      duration: 10,
      channel: 'first',
      thumbnail: null
    });
    controller.applySnapshot(snapshot([old]));
    const discardNew = controller.retainMetadata(old.sourceUrl, {
      duration: 20,
      channel: 'second',
      thumbnail: null
    });
    discardOld();
    const added = { ...record('new'), sourceUrl: old.sourceUrl };
    controller.applySnapshot(snapshot([old, added]));

    expect(state.items.find((item) => item.id === 'old')?.duration).toBeNull();
    expect(state.items.find((item) => item.id === 'new')).toMatchObject({
      duration: 20,
      channel: 'second'
    });
    discardNew();
  });

  it('applies retry-retained metadata only to item ids confirmed by an admission receipt', () => {
    const { controller, state } = setup();
    const existing = record('existing');
    controller.applySnapshot(snapshot([existing]));
    const lease = controller.retainPlaylistMetadata([
      {
        identity: `["${existing.sourceUrl}"]`,
        metadata: {
          duration: 75,
          channel: 'Recovered display metadata',
          thumbnail: 'recovered-thumb'
        }
      }
    ]);
    controller.applySnapshot(snapshot([existing]));
    expect(state.items[0].duration).toBeNull();

    lease.confirm(['unrelated']);
    expect(state.items[0].duration).toBeNull();
    controller.applySnapshot(snapshot([existing, { ...existing, id: 'unrelated' }]));
    expect(state.items[0].duration).toBeNull();
    const retryLease = controller.retainPlaylistMetadata([
      {
        identity: `["${existing.sourceUrl}"]`,
        metadata: {
          duration: 75,
          channel: 'Recovered display metadata',
          thumbnail: 'recovered-thumb'
        }
      }
    ]);
    retryLease.confirm([existing.id]);
    expect(state.items[0]).toMatchObject({
      duration: 75,
      channel: 'Recovered display metadata',
      thumbnail: 'recovered-thumb'
    });
  });

  it('applies confirmed playlist metadata when the receipt precedes the queue event', () => {
    const { controller, state } = setup();
    const admitted = record('admitted');
    const lease = controller.retainPlaylistMetadata([
      {
        identity: `["${admitted.sourceUrl}"]`,
        metadata: { duration: 66, channel: 'Later row', thumbnail: 'later-thumb' }
      }
    ]);
    lease.confirm([admitted.id]);
    expect(state.items).toHaveLength(0);

    controller.applySnapshot(snapshot([admitted]));
    expect(state.items[0]).toMatchObject({
      duration: 66,
      channel: 'Later row',
      thumbnail: 'later-thumb'
    });
  });

  it('assigns duplicate-URL admissions to distinct newly projected rows', () => {
    const { controller, state } = setup();
    const url = 'https://fixture.test/shared';
    controller.retainMetadata(url, { duration: 10, channel: 'first', thumbnail: null });
    controller.retainMetadata(url, { duration: 20, channel: 'second', thumbnail: null });
    const first = { ...record('first'), sourceUrl: url };
    const second = { ...record('second'), sourceUrl: url };

    controller.applySnapshot(snapshot([first]));
    controller.applySnapshot(snapshot([first, second]));

    expect(state.items.map((item) => [item.id, item.duration, item.channel])).toEqual([
      ['first', 10, 'first'],
      ['second', 20, 'second']
    ]);
  });

  it('keeps retained metadata isolated between selected siblings with one parent URL', () => {
    const { controller, state } = setup();
    const url = 'https://social.example/parent';
    const firstSelection = { entryId: 'one', extractorKey: 'twitter', playlistIndex: 1 };
    const secondSelection = { entryId: 'two', extractorKey: 'twitter', playlistIndex: 2 };
    controller.retainMetadata(
      url,
      { duration: 10, channel: 'first', thumbnail: 'first-thumb' },
      firstSelection
    );
    controller.retainMetadata(
      url,
      { duration: 20, channel: 'second', thumbnail: 'second-thumb' },
      secondSelection
    );

    controller.applySnapshot(
      snapshot([
        { ...record('second'), sourceUrl: url, selection: secondSelection },
        { ...record('first'), sourceUrl: url, selection: firstSelection }
      ])
    );

    expect(
      state.items.map(({ id, duration, channel, thumbnail }) => ({
        id,
        duration,
        channel,
        thumbnail
      }))
    ).toEqual([
      { id: 'second', duration: 20, channel: 'second', thumbnail: 'second-thumb' },
      { id: 'first', duration: 10, channel: 'first', thumbnail: 'first-thumb' }
    ]);
  });

  it('clears retained metadata and display ownership on disposal', () => {
    const { controller } = setup();
    controller.retainMetadata('pending', { duration: null, channel: null, thumbnail: null });
    const running = operation('running');
    controller.applySnapshot(
      snapshot([{ ...record(), state: 'running', latestOperationId: running.id }], [running])
    );
    controller.applyProgress(progress(10));
    controller.dispose();
    expect(
      (controller as unknown as { metadataByIdentity: Map<string, unknown> }).metadataByIdentity
        .size
    ).toBe(0);
    expect(
      (controller as unknown as { displayUpdatedAt: Map<string, unknown> }).displayUpdatedAt.size
    ).toBe(0);
  });

  it('prunes display ownership after an authoritative terminal snapshot', () => {
    const { controller } = setup();
    const running = operation('running');
    controller.applySnapshot(
      snapshot([{ ...record(), state: 'running', latestOperationId: running.id }], [running])
    );
    controller.applyProgress(progress(10));
    expect(
      (controller as unknown as { displayUpdatedAt: Map<string, unknown> }).displayUpdatedAt.size
    ).toBe(1);
    const completed = operation('completed', 100);
    controller.applySnapshot(
      snapshot([{ ...record(), state: 'completed', latestOperationId: completed.id }], [completed])
    );
    expect(
      (controller as unknown as { displayUpdatedAt: Map<string, unknown> }).displayUpdatedAt.size
    ).toBe(0);
  });

  it('refreshes immediately after a row is removed and reused by a new operation', () => {
    const now = vi.fn(() => 1_000);
    const { controller, state } = setup(now);
    const first = { ...operation('running', 10), phase: 'conversion' };
    const active = {
      ...record(),
      format: 'webm',
      state: 'running' as const,
      latestOperationId: first.id
    };
    controller.applySnapshot(snapshot([active], [first]));
    controller.applyProgress(
      progress(10, { status: 'postprocessing', phase: 'conversion', conversion_progress: 10 })
    );
    controller.applySnapshot(snapshot([]), {
      schemaVersion: 1,
      sequence: 2,
      emittedAtMs: 2,
      kind: 'queue_items_removed',
      value: ['item-1']
    });
    const next = { ...first, id: 'operation-2' };
    controller.applySnapshot(snapshot([{ ...active, latestOperationId: next.id }], [next]));
    now.mockReturnValue(1_100);
    controller.applyProgress({
      ...progress(20, {
        status: 'postprocessing',
        phase: 'conversion',
        conversion_progress: 20
      }),
      download_id: next.id
    });
    expect(state.items[0].conversionProgress).toBe(20);
  });

  it('projects retained metadata and preserves row-owned selection across snapshots', () => {
    const { controller, state } = setup();
    controller.retainMetadata('https://fixture.test/item-1', {
      duration: 65,
      channel: 'Fixture Channel',
      thumbnail: 'fixture.jpg'
    });
    controller.applySnapshot(snapshot());
    state.items.find((item) => item.id === 'item-1')!.selected = true;
    controller.applySnapshot(snapshot([{ ...record(), updatedAtMs: 2 }]));

    expect(state.items[0]).toMatchObject({
      duration: 65,
      channel: 'Fixture Channel',
      thumbnail: 'fixture.jpg',
      selected: true
    });
  });

  it('ignores a projection-irrelevant delta and applies terminal operation state', () => {
    const { controller, state } = setup();
    const initial = snapshot();
    controller.applySnapshot(initial);
    const identity = state.items[0];
    const unchanged = { ...record(), updatedAtMs: 2 };
    controller.applySnapshot(snapshot([unchanged]), {
      schemaVersion: 1,
      sequence: 2,
      emittedAtMs: 2,
      kind: 'queue_item_upserted',
      value: unchanged
    });
    expect(state.items[0]).toBe(identity);

    const completed = operation('completed', 100);
    const completedRecord = {
      ...record(),
      state: 'completed' as const,
      latestOperationId: completed.id
    };
    controller.applySnapshot(snapshot([completedRecord], [completed]), {
      schemaVersion: 1,
      sequence: 3,
      emittedAtMs: 3,
      kind: 'operation_upserted',
      value: completed
    });
    expect(state.items[0]).toMatchObject({ status: 'completed', progress: 100, downloadId: null });
  });

  it('throttles display-only progress while retaining errors and terminal transitions', () => {
    const now = vi.fn(() => 1_000);
    const { controller, state } = setup(now);
    const running = operation('running', 0);
    const queued = { ...record(), state: 'running' as const, latestOperationId: running.id };
    controller.applySnapshot(snapshot([queued], [running]));
    controller.applyProgress(progress(10));
    now.mockReturnValue(1_100);
    controller.applyProgress(progress(20, { eta: '9s' }));
    expect(state.items[0].progress).toBe(10);
    controller.applyProgress(progress(20, { error: 'failed', status: 'error' }));
    expect(state.items[0]).toMatchObject({ status: 'error', error: 'failed' });
  });

  it('refreshes at 500ms and immediately while downloading ETA is empty', () => {
    const now = vi.fn(() => 1_000);
    const { controller, state } = setup(now);
    const running = operation('running');
    controller.applySnapshot(
      snapshot([{ ...record(), state: 'running', latestOperationId: running.id }], [running])
    );
    controller.applyProgress(progress(10));
    now.mockReturnValue(1_499);
    controller.applyProgress(progress(20));
    expect(state.items[0].progress).toBe(10);
    now.mockReturnValue(1_500);
    controller.applyProgress(progress(20));
    expect(state.items[0].progress).toBe(20);

    state.items[0].eta = '';
    now.mockReturnValue(1_501);
    controller.applyProgress(progress(30, { eta: '8s' }));
    expect(state.items[0]).toMatchObject({ progress: 30, eta: '8s' });
  });

  it('ignores progress for another operation and active progress after terminal state', () => {
    const { controller, state } = setup();
    const running = operation('running');
    controller.applySnapshot(
      snapshot([{ ...record(), state: 'running', latestOperationId: running.id }], [running])
    );
    const before = { ...state.items[0] };
    controller.applyProgress({ ...progress(50), download_id: 'another-operation' });
    expect(state.items[0]).toEqual(before);
    controller.applyProgress(progress(100, { status: 'completed' }));
    controller.applyProgress(progress(20));
    expect(state.items[0]).toMatchObject({ status: 'completed', progress: 100, downloadId: null });
  });

  it('projects WebM download and conversion phases independently', () => {
    const { controller, state } = setup();
    const running = operation('running');
    controller.applySnapshot(
      snapshot(
        [{ ...record(), format: 'webm', state: 'running', latestOperationId: running.id }],
        [running]
      )
    );
    controller.applyProgress(progress(40));
    controller.applyProgress(
      progress(20, { status: 'postprocessing', phase: 'conversion', conversion_progress: 20 })
    );
    expect(state.items[0]).toMatchObject({
      status: 'postprocessing',
      progress: 40,
      downloadProgress: 100,
      conversionProgress: 20,
      phase: 'conversion'
    });
  });

  it('preserves unaffected row identity and selection across upserts and removals', () => {
    const { controller, state } = setup();
    const first = record('first');
    const second = record('second');
    controller.applySnapshot(snapshot([first, second]));
    state.items.find((item) => item.id === 'second')!.selected = true;
    const retained = state.items[1];
    const changed = { ...first, title: 'Changed first', updatedAtMs: 2 };
    controller.applySnapshot(snapshot([changed, second]), {
      schemaVersion: 1,
      sequence: 2,
      emittedAtMs: 2,
      kind: 'queue_item_upserted',
      value: changed
    });
    expect(state.items[1]).toBe(retained);
    expect(state.items[1].selected).toBe(true);
    controller.applySnapshot(snapshot([second]), {
      schemaVersion: 1,
      sequence: 3,
      emittedAtMs: 3,
      kind: 'queue_items_removed',
      value: ['first']
    });
    expect(state.items).toEqual([retained]);
  });

  it('projects published filenames and interrupted failure diagnostics', () => {
    const { controller, state } = setup();
    const completed = {
      ...operation('completed', 100),
      publishedOutput: { path: 'C:\\output\\done.mp4', recordedAtMs: 2 }
    };
    controller.applySnapshot(
      snapshot([{ ...record(), state: 'completed', latestOperationId: completed.id }], [completed])
    );
    expect(state.items[0].filename).toBe('C:\\output\\done.mp4');
    const interrupted = {
      ...operation('interrupted'),
      error: {
        code: 'stopped',
        summary: 'Stopped during shutdown.',
        detail: 'safe detail',
        retryable: true,
        correlationId: 'correlation-1'
      },
      intendedTerminalOutcome: { state: 'failed' as const, error: null }
    };
    controller.applySnapshot(
      snapshot(
        [{ ...record(), state: 'interrupted', latestOperationId: interrupted.id }],
        [interrupted]
      )
    );
    expect(state.items[0]).toMatchObject({
      status: 'error',
      error: 'Stopped during shutdown.',
      errorCode: 'stopped',
      errorDetail: 'safe detail\nCorrelation ID: correlation-1'
    });
  });
});

it('keeps a waiting WebM transfer in postprocessing after a snapshot refresh', () => {
  const { controller, state } = setup();
  controller.applySnapshot(
    snapshot(
      [{ ...record(), format: 'webm', latestOperationId: 'operation-1', state: 'running' }],
      [{ ...operation('running'), phase: 'waiting_conversion' }]
    )
  );
  expect(state.items[0]).toMatchObject({
    status: 'postprocessing',
    downloadProgress: 100,
    outputDir: 'C:\\output'
  });
});
it('attaches late playlist rows once and keeps indexes aligned through removal', () => {
  const { controller, state } = setup();
  const rows = Array.from({ length: 1000 }, (_, i) => record(String(i)));
  controller.applySnapshot(snapshot([]));
  const lease = controller.retainPlaylistMetadata(
    rows.map((r, i) => ({
      identity: JSON.stringify([r.sourceUrl]),
      metadata: { duration: i + 1, channel: null, thumbnail: null }
    }))
  );
  lease.confirm(rows.map((row) => row.id));
  const queue: QueueItemRecord[] = [];
  for (const [i, row] of rows.entries()) {
    queue.push(row);
    controller.applySnapshot(snapshot([...queue]), {
      schemaVersion: 1,
      sequence: i + 2,
      emittedAtMs: i,
      kind: 'queue_item_upserted',
      value: row
    });
  }
  expect(state.items.map((row) => row.duration)).toEqual(rows.map((_, i) => i + 1));
  controller.applySnapshot(snapshot(rows.slice(1)), {
    schemaVersion: 1,
    sequence: 1002,
    emittedAtMs: 2,
    kind: 'queue_items_removed',
    value: ['0']
  });
  const changed = { ...rows[1], title: 'Updated' };
  controller.applySnapshot(snapshot([changed, ...rows.slice(2)]), {
    schemaVersion: 1,
    sequence: 1003,
    emittedAtMs: 3,
    kind: 'queue_item_upserted',
    value: changed
  });
  expect(state.items[0]).toMatchObject({ id: '1', duration: 2, title: 'Updated' });
});
