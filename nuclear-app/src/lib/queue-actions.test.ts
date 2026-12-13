import { describe, expect, it, vi } from 'vitest';
import type { invokeCommand } from './ipc-client';
import type { QueueItem } from './frontend-types';
import {
  createSettingsDiagnosticsState,
  retrySettingsSnapshot
} from './settings-diagnostics-workflow';
import { InterfaceErrorReporter } from './ui-error-reporter';
import { createErrorInbox } from './error-inbox';
import {
  createQueueActionState,
  QueueActionsController,
  type QueueActionDependencies
} from './queue-actions';

function item(overrides: Partial<QueueItem> = {}): QueueItem {
  return {
    id: 'one',
    downloadId: null,
    url: 'https://example.test/one',
    title: 'One',
    customFilename: null,
    duration: null,
    channel: null,
    thumbnail: null,
    infoLoaded: true,
    hasAudio: true,
    status: 'ready',
    quality: 'best',
    format: 'mp4',
    cookieConfig: null,
    availableQualities: ['best', '1080p'],
    progress: 0,
    downloadProgress: 0,
    conversionProgress: null,
    phase: null,
    speed: '',
    eta: '',
    error: null,
    errorCode: null,
    errorDetail: null,
    filename: null,
    selected: false,
    ...overrides
  };
}

function setup(initialItems: QueueItem[] = [item()]) {
  const items = initialItems;
  let active = true;
  let canStart = true;
  let editingTitleId: string | null = null;
  let globalQuality = '1080p';
  let globalFormat: QueueItem['format'] = 'mp3';
  const invokeMock = vi.fn();
  const clearProgressDisplayState = vi.fn();
  const cancelFilenameEdit = vi.fn();
  const reloadAppSnapshot = vi.fn(async () => undefined);
  const flushFilenameEdits = vi.fn(async (_ids: readonly string[]) => true);
  const settings = createSettingsDiagnosticsState();
  settings.outputDir = 'C:\\Downloads';
  const dependencies: QueueActionDependencies = {
    errors: new InterfaceErrorReporter(
      createErrorInbox(),
      () => false,
      () => active
    ),
    readRetrySettings: () => retrySettingsSnapshot(settings),
    invoke: invokeMock as unknown as typeof invokeCommand,
    isActive: () => active,
    unloadedError: new Error('unloaded'),
    getItems: () => items,
    replaceItem: (itemId, replace) => {
      const index = items.findIndex((candidate) => candidate.id === itemId);
      if (index === -1) return;
      items[index] = replace(items[index]);
    },
    getCanStartDownloads: () => canStart,
    getGlobalQuality: () => globalQuality,
    getGlobalFormat: () => globalFormat,
    clearProgressDisplayState,
    getEditingTitleId: () => editingTitleId,
    cancelFilenameEdit,
    flushFilenameEdits,
    reloadAppSnapshot
  };
  const state = createQueueActionState();
  const controller = new QueueActionsController(state, dependencies);
  return {
    controller,
    state,
    invokeMock,
    clearProgressDisplayState,
    cancelFilenameEdit,
    reloadAppSnapshot,
    flushFilenameEdits,
    settings,
    getItems: () => items,
    setActive: (value: boolean) => (active = value),
    setCanStart: (value: boolean) => (canStart = value),
    setEditingTitleId: (value: string | null) => (editingTitleId = value),
    setGlobalQuality: (value: string) => (globalQuality = value),
    setGlobalFormat: (value: QueueItem['format']) => (globalFormat = value)
  };
}

describe('QueueActionsController', () => {
  it('commits pending names before duplicating and targets the original IDs', async () => {
    const rows = [item({ id: 'left' }), item({ id: 'right' })];
    const t = setup(rows);
    t.invokeMock.mockResolvedValue(['a', 'b']);
    const ids = await t.controller.editOutputs(rows, 'duplicate');
    expect(ids).toEqual(['a', 'b']);
    expect(t.flushFilenameEdits).toHaveBeenCalledWith(['left', 'right']);
    expect(t.invokeMock).toHaveBeenCalledExactlyOnceWith('edit_outputs', {
      itemIds: ['left', 'right'],
      change: 'duplicate'
    });
  });
  it('blocks output creation on a failed rename and requests an authoritative reload', async () => {
    const t = setup();
    t.flushFilenameEdits.mockResolvedValue(false);
    expect(await t.controller.editOutputs(t.getItems(), 'duplicate')).toEqual([]);
    expect(t.invokeMock).not.toHaveBeenCalled();
    expect(t.reloadAppSnapshot).toHaveBeenCalledOnce();
  });
  it('holds a pending download behind a rejected batch edit', async () => {
    const t = setup();
    let reject!: (e: Error) => void;
    t.invokeMock.mockImplementationOnce(
      () =>
        new Promise((_, fail) => {
          reject = fail;
        })
    );
    const editing = t.controller.editOutputs(t.getItems(), { format: 'flac' });
    const start = t.controller.downloadAll();
    await Promise.resolve();
    reject(new Error('batch rejected'));
    await Promise.all([editing, start]);
    expect(t.invokeMock).toHaveBeenCalledTimes(1);
    expect(t.state.queueActionError).toContain('batch rejected');
  });
  it('excludes submitted downloads from a mixed removal selection', async () => {
    const test = setup([
      item({ id: 'ready', selected: true }),
      item({ id: 'waiting', status: 'queued', downloadId: 'queued-op', selected: true }),
      item({ id: 'preparing', status: 'fetching', downloadId: 'prep-op', selected: true })
    ]);
    await test.controller.removeSelected();
    expect(test.invokeMock).toHaveBeenCalledWith('remove_queue_items', {
      itemIds: ['ready', 'preparing']
    });
  });

  it('does not let a stale cancellation failure modify a newer operation', async () => {
    const test = setup([item({ status: 'queued', downloadId: 'old-op' })]);
    let fail!: (error: Error) => void;
    test.invokeMock.mockReturnValueOnce(
      new Promise((_, reject) => {
        fail = reject;
      })
    );
    const pending = test.controller.cancelItem(test.getItems()[0]);
    test.getItems()[0].downloadId = 'new-op';
    fail(new Error('old failure'));
    await pending;
    expect(test.getItems()[0].error).toBeNull();
  });

  it('waits for filename persistence and does not enqueue after a failed save', async () => {
    const test = setup();
    let finish!: (saved: boolean) => void;
    test.flushFilenameEdits.mockReturnValueOnce(
      new Promise((resolve) => {
        finish = resolve;
      })
    );
    const downloading = test.controller.downloadAll();
    expect(test.flushFilenameEdits).toHaveBeenCalledWith(['one']);
    expect(test.invokeMock).not.toHaveBeenCalled();
    finish(false);
    await downloading;
    expect(test.invokeMock).not.toHaveBeenCalled();
    await test.controller.downloadAll();
    expect(test.invokeMock).toHaveBeenCalledWith('enqueue_queue_items', {
      itemIds: ['one'],
      priority: 'normal'
    });
  });

  it('deduplicates enqueue payloads and preserves front/normal priority', async () => {
    const test = setup();
    test.invokeMock.mockResolvedValue([]);
    await test.controller.enqueueItems(['one', 'one', 'two'], true);
    await test.controller.enqueueItems(['two']);
    expect(test.invokeMock.mock.calls).toEqual([
      ['enqueue_queue_items', { itemIds: ['one', 'two'], priority: 'front' }],
      ['enqueue_queue_items', { itemIds: ['two'], priority: 'normal' }]
    ]);
  });

  it('filters all and selected downloads and honors guards', async () => {
    const test = setup([
      item({ id: 'ready' }),
      item({ id: 'selected', selected: true }),
      item({ id: 'done', status: 'completed', selected: true })
    ]);
    test.invokeMock.mockResolvedValue([]);
    await test.controller.downloadAll();
    await test.controller.downloadSelected();
    test.setCanStart(false);
    await test.controller.downloadItem(item({ id: 'blocked' }));
    expect(test.invokeMock.mock.calls).toEqual([
      ['enqueue_queue_items', { itemIds: ['ready', 'selected'], priority: 'normal' }],
      ['enqueue_queue_items', { itemIds: ['selected'], priority: 'normal' }]
    ]);
  });

  it('never includes fetching preparation rows in all or selected downloads', async () => {
    const test = setup([
      item({ id: 'ready', selected: true }),
      item({ id: 'preparing', status: 'fetching', selected: true })
    ]);
    test.invokeMock.mockResolvedValue([]);
    await test.controller.downloadAll();
    await test.controller.downloadSelected();
    expect(test.invokeMock.mock.calls).toEqual([
      ['enqueue_queue_items', { itemIds: ['ready'], priority: 'normal' }],
      ['enqueue_queue_items', { itemIds: ['ready'], priority: 'normal' }]
    ]);
  });

  it('optimistically cancels and rolls back the exact status on failure', async () => {
    const original = item({
      status: 'postprocessing',
      downloadId: 'operation-1',
      error: 'old',
      errorCode: 'old_code',
      errorDetail: 'old detail'
    });
    const test = setup([original]);
    let rejectCancel!: (reason: unknown) => void;
    test.invokeMock.mockImplementation(
      () => new Promise((_resolve, reject) => (rejectCancel = reject))
    );
    const pending = test.controller.cancelItem(original);
    expect(test.getItems()[0]).toMatchObject({ status: 'cancelling', error: null });
    rejectCancel({ safe_summary: 'backend refused', code: 'busy' });
    await pending;
    expect(test.getItems()[0]).toMatchObject({
      status: 'postprocessing',
      error: 'Cancellation failed: backend refused (busy)',
      errorCode: 'cancel_failed'
    });
  });

  it('cancels a preparing row through its latest inspection operation', async () => {
    const preparing = item({ status: 'fetching', downloadId: 'inspection-operation' });
    const test = setup([preparing]);
    test.invokeMock.mockResolvedValue(undefined);
    await test.controller.cancelItem(preparing);
    expect(test.invokeMock).toHaveBeenCalledWith('cancel_operation', {
      operationId: 'inspection-operation'
    });
  });

  it('does not overwrite a newer item status when cancellation fails', async () => {
    const original = item({ status: 'downloading', downloadId: 'operation-1' });
    const test = setup([original]);
    let rejectCancel!: (reason: unknown) => void;
    test.invokeMock.mockImplementation(
      () => new Promise((_resolve, reject) => (rejectCancel = reject))
    );
    const pending = test.controller.cancelItem(original);
    test.getItems()[0] = { ...test.getItems()[0], status: 'completed' };
    rejectCancel(new Error('late'));
    await pending;
    expect(test.getItems()[0].status).toBe('completed');
  });

  it('does not report late cancellation failures after disposal', async () => {
    const original = item({ status: 'downloading', downloadId: 'operation-1' });
    const test = setup([original]);
    test.invokeMock.mockRejectedValue(new Error('late'));
    test.setActive(false);
    await test.controller.cancelItem(original);
    expect(test.getItems()[0].status).toBe('downloading');
    expect(test.state.queueActionError).toBeNull();
  });

  it('reports cancel-all timeout counts and failures exactly', async () => {
    const test = setup();
    test.invokeMock.mockResolvedValueOnce({ idle: false, remainingOperationIds: ['a'] });
    await test.controller.cancelAll();
    expect(test.state.cancelAllError).toBe(
      'Cancellation timed out with 1 operation still stopping. New work remains paused.'
    );
    test.invokeMock.mockRejectedValueOnce(new Error('drain failed'));
    await test.controller.cancelAll();
    expect(test.state.cancelAllError).toBe('Cancel all did not drain cleanly: drain failed');
  });

  it('retries only retryable items and clears their display progress first', async () => {
    const test = setup();
    test.invokeMock.mockResolvedValue([]);
    await test.controller.retryItem(item({ id: 'bad', status: 'error' }));
    await test.controller.retryItem(item({ id: 'ready', status: 'ready' }));
    expect(test.clearProgressDisplayState).toHaveBeenCalledWith('bad');
    // Startup has a default folder and disabled cookies. Neither was selected by the user.
    expect(test.invokeMock).toHaveBeenCalledOnce();
    expect(test.invokeMock).toHaveBeenCalledWith('enqueue_queue_items', {
      itemIds: ['bad'],
      priority: 'front'
    });
  });

  it('retries with the current signed-in browser and compatibility settings', async () => {
    const test = setup();
    const cookies = {
      enabled: true,
      mode: 'browser' as const,
      browser: 'firefox' as const,
      cookie_file: null
    };
    Object.assign(test.settings, {
      cookiesChosen: true,
      useCookies: true,
      compatChosen: true,
      compatConfigPath: 'C:\\Downloads\\compat.conf'
    });
    test.invokeMock.mockResolvedValue(undefined);
    await test.controller.retryItem(item({ status: 'error' }));
    expect(test.invokeMock).toHaveBeenNthCalledWith(1, 'update_queue_item', {
      itemId: 'one',
      input: {
        cookieConfig: cookies,
        compatConfigPath: 'C:\\Downloads\\compat.conf'
      }
    });
    expect(test.invokeMock).toHaveBeenNthCalledWith(2, 'enqueue_queue_items', {
      itemIds: ['one'],
      priority: 'front'
    });
  });

  it('clears only access settings the user explicitly disabled', async () => {
    const test = setup();
    test.settings.cookiesChosen = true;
    await test.controller.retryItem(item({ status: 'cancelled' }));
    expect(test.invokeMock).toHaveBeenNthCalledWith(1, 'update_queue_item', {
      itemId: 'one',
      input: { cookieConfig: null }
    });
  });

  it('keeps the failed item intact if refreshed access settings cannot be saved', async () => {
    const test = setup();
    test.settings.folderChosen = true;
    test.invokeMock.mockRejectedValue(new Error('settings unavailable'));
    await test.controller.retryItem(item({ status: 'error' }));
    expect(test.invokeMock).toHaveBeenCalledOnce();
    expect(test.clearProgressDisplayState).not.toHaveBeenCalled();
    expect(test.state.queueActionError).toContain('settings unavailable');
  });

  it('deduplicates pending retries and does not enqueue after disposal', async () => {
    const test = setup();
    let finish!: () => void;
    test.invokeMock.mockImplementation(() => new Promise<void>((resolve) => (finish = resolve)));
    test.settings.cookiesChosen = true;
    const failed = item({ status: 'error' });
    const retry = test.controller.retryItem(failed);
    await test.controller.retryItem(failed);
    expect(test.invokeMock).toHaveBeenCalledOnce();
    test.setActive(false);
    finish();
    await retry;
    expect(test.invokeMock).toHaveBeenCalledOnce();
    expect(test.clearProgressDisplayState).not.toHaveBeenCalled();
  });

  it('removes only selected inactive rows and closes their active title editor', async () => {
    const test = setup([
      item({ id: 'ready', selected: true }),
      item({ id: 'active', selected: true, status: 'downloading' }),
      item({ id: 'other', selected: false })
    ]);
    test.setEditingTitleId('ready');
    test.invokeMock.mockResolvedValue(undefined);
    await test.controller.removeSelected();
    expect(test.invokeMock).toHaveBeenCalledWith('remove_queue_items', { itemIds: ['ready'] });
    expect(test.cancelFilenameEdit).toHaveBeenCalledOnce();
  });

  it('routes selected preparing rows through backend removal', async () => {
    const test = setup([item({ id: 'preparing', status: 'fetching', selected: true })]);
    test.invokeMock.mockResolvedValue(undefined);
    await test.controller.removeSelected();
    expect(test.invokeMock).toHaveBeenCalledWith('remove_queue_items', {
      itemIds: ['preparing']
    });
  });

  it('clears completed rows and preserves cancelled rows for retry', async () => {
    const test = setup([
      item({ id: 'done', status: 'completed' }),
      item({ id: 'failed', status: 'error' }),
      item({ id: 'cancelled', status: 'cancelled' })
    ]);
    test.invokeMock.mockResolvedValue(undefined);
    await test.controller.clearCompleted();
    expect(test.invokeMock).toHaveBeenCalledWith('remove_queue_items', {
      itemIds: ['done']
    });
  });

  it('reloads the snapshot after a settings failure and suppresses reload errors', async () => {
    const test = setup();
    test.invokeMock.mockRejectedValue({ safeSummary: 'save failed' });
    test.reloadAppSnapshot.mockRejectedValue(new Error('reload failed'));
    await expect(
      test.controller.updateQueueItemSettings(item(), { outputDir: 'C:\\Downloads' })
    ).resolves.toBeUndefined();
    expect(test.state.queueActionError).toBe('save failed');
    expect(test.reloadAppSnapshot).toHaveBeenCalledOnce();
  });

  it.each([true, false])(
    'starts retry only after a successful format save (%s)',
    async (success) => {
      const test = setup();
      const failed = item({ status: 'error' });
      test.settings.cookiesChosen = true;
      let finish!: () => void;
      test.invokeMock.mockImplementationOnce(
        () =>
          new Promise<void>((resolve, reject) => {
            finish = () => (success ? resolve() : reject(new Error('disk full')));
          })
      );
      const change = test.controller.updateQueueItemSettings(failed, { format: 'mkv' });
      const retry = test.controller.retryItem(failed);
      await Promise.resolve();
      expect(test.invokeMock).toHaveBeenCalledOnce();
      finish();
      await Promise.all([change, retry]);
      expect(test.invokeMock.mock.calls.some(([name]) => name === 'enqueue_queue_items')).toBe(
        success
      );
    }
  );

  it('sends one batch command per default change for a 1,000-row queue', async () => {
    const test = setup(Array.from({ length: 1000 }, (_, index) => item({ id: String(index) })));
    test.invokeMock.mockResolvedValue(undefined);
    await test.controller.applyGlobalQuality();
    test.setGlobalFormat('mp3');
    await test.controller.applyGlobalFormat();
    expect(test.invokeMock.mock.calls).toEqual([
      ['apply_queue_default', { setting: { quality: '1080p' } }],
      ['apply_queue_default', { setting: { format: 'mp3' } }]
    ]);
  });
});

it.each(['download', 'retry'])(
  'blocks %s after a previous edit in the same group failed',
  async (action) => {
    const row = item({ status: action === 'retry' ? 'error' : 'ready' });
    const test = setup([row]);
    test.invokeMock.mockRejectedValueOnce(new Error('format failed')).mockResolvedValue(undefined);
    const first = test.controller.updateQueueItemSettings(row, { format: 'mkv' });
    const second = test.controller.updateQueueItemSettings(row, { quality: '720p' });
    const start =
      action === 'retry' ? test.controller.retryItem(row) : test.controller.downloadItem(row);
    await Promise.all([first, second, start]);
    expect(test.invokeMock.mock.calls.map(([name]) => name)).toEqual([
      'update_queue_item',
      'update_queue_item'
    ]);
    expect(test.state.queueActionError).toContain('format failed');
    await test.controller.updateQueueItemSettings(row, { format: 'mkv' });
    await test.controller.enqueueItems([row.id]);
    expect(test.invokeMock.mock.calls.at(-1)?.[0]).toBe('enqueue_queue_items');
  }
);
