// @vitest-environment jsdom

import { cleanup, fireEvent, render, waitFor } from '@testing-library/svelte';
import { tick } from 'svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import type { AppSnapshot } from '$lib/bindings/AppSnapshot';
import type { QueueItemRecord } from '$lib/bindings/QueueItemRecord';
import type { StateDelta } from '$lib/bindings/StateDelta';
import Page from './+page.svelte';

const ipc = vi.hoisted(() => ({ invoke: vi.fn(), listen: vi.fn() }));

vi.mock('$lib/ipc-client', () => ({ invokeCommand: ipc.invoke, listenEvent: ipc.listen }));
vi.mock('@tauri-apps/api/app', () => ({ getVersion: vi.fn(async () => '0.6.0') }));
vi.mock('@tauri-apps/plugin-dialog', () => ({ open: vi.fn(), save: vi.fn() }));

const handlers = new Map<string, (event: { payload: StateDelta }) => void>();
const resizeObservers: ResizeObserverMock[] = [];

class ResizeObserverMock {
  readonly observe = vi.fn();
  readonly disconnect = vi.fn();

  constructor(readonly callback: (entries: Array<{ contentRect: { height: number } }>) => void) {
    resizeObservers.push(this);
  }
}

function validId(index: number): string {
  return `00000000-0000-4000-8000-${index.toString().padStart(12, '0')}`;
}

function record(index: number): QueueItemRecord {
  return {
    schemaVersion: 1,
    id: validId(index),
    sourceUrl: `https://example.test/video/${index}`,
    title: `Queue item ${index}`,
    availableQualities: ['best', '1080p'],
    hasAudio: true,
    cookieConfig: null,
    format: 'mp4',
    quality: 'best',
    outputDir: 'C:\\Downloads',
    filenameOverride: null,
    compatConfigPath: null,
    state: 'inert',
    latestOperationId: null,
    createdAtMs: index,
    updatedAtMs: index
  };
}

function snapshot(size = 1000): AppSnapshot {
  return {
    schemaVersion: 1,
    queue: Array.from({ length: size }, (_, index) => record(index)),
    operations: [],
    runtimeReadiness: 'ready',
    maintenanceActive: false,
    draining: false,
    persistenceHealth: { degraded: false, error: null },
    latestSequence: 0
  };
}

function commandResult(command: string): unknown {
  switch (command) {
    case 'get_app_snapshot':
      return snapshot();
    case 'default_download_dir':
    case 'validate_output_directory':
      return 'C:\\Downloads';
    case 'check_downloader_runtime':
      return {
        state: 'ready',
        runtimeVersion: 'test',
        source: 'test',
        updateAvailable: false,
        latestRuntimeVersion: null,
        runtimeDir: null,
        pluginDir: 'C:\\Plugins',
        message: null,
        tools: []
      };
    case 'check_runtime_update':
      return { updateAvailable: false, latestRuntimeVersion: null, message: null };
    case 'check_app_update':
      return {
        currentVersion: '0.6.0',
        hasUpdate: false,
        latestVersion: null,
        notes: null,
        publishedAt: null,
        installerName: null
      };
    case 'enqueue_queue_items':
      return [];
    default:
      return undefined;
  }
}

async function mountReadyPage() {
  const view = render(Page);
  await waitFor(() =>
    expect(
      (view.getByRole('button', { name: 'Download queued' }) as HTMLButtonElement).disabled
    ).toBe(false)
  );
  return view;
}

async function scrollQueue(
  view: Awaited<ReturnType<typeof mountReadyPage>>,
  index: number
): Promise<HTMLElement> {
  const viewport = view.container.querySelector<HTMLElement>('section.queue')!;
  Object.defineProperties(viewport, {
    clientHeight: { configurable: true, value: 530 },
    scrollHeight: { configurable: true, value: 66_000 },
    scrollTop: { configurable: true, writable: true, value: 0 }
  });
  viewport.scrollTop = index * 66;
  await fireEvent.scroll(viewport);
  await waitFor(() => expect(view.queryByLabelText(`Select Queue item ${index}`)).not.toBeNull());
  return viewport;
}

beforeEach(() => {
  vi.clearAllMocks();
  handlers.clear();
  resizeObservers.length = 0;
  vi.stubGlobal('ResizeObserver', ResizeObserverMock);
  vi.stubGlobal('reportError', vi.fn());
  ipc.invoke.mockImplementation(async (command: string) => commandResult(command));
  ipc.listen.mockImplementation(
    async (event: string, handler: (event: { payload: StateDelta }) => void) => {
      handlers.set(event, handler);
      return vi.fn();
    }
  );
});

afterEach(() => {
  cleanup();
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('mounted page queue component boundary', () => {
  it('lets a failed row change format and quality, then retry with a named icon button', async () => {
    const saved = snapshot(1);
    saved.queue[0].state = 'failed';
    saved.queue[0].quality = '720p';
    ipc.invoke.mockImplementation(async (command: string) =>
      command === 'get_app_snapshot' ? saved : commandResult(command)
    );
    const view = render(Page);
    const format = await view.findByRole('combobox', { name: 'Format for Queue item 0' });
    const quality = view.getByRole('combobox', {
      name: 'Quality for Queue item 0'
    }) as HTMLSelectElement;
    expect(quality.value).toBe('720p');
    await fireEvent.change(format, { target: { value: 'mkv' } });
    await fireEvent.change(quality, { target: { value: '1080p' } });
    const retry = view.getByRole('button', { name: 'Retry Queue item 0' });
    // The narrow layout hides the caption; the icon-only button must retain its name.
    retry.querySelector('span')!.style.display = 'none';
    await waitFor(() => expect((retry as HTMLButtonElement).disabled).toBe(false));
    await fireEvent.click(view.getByRole('button', { name: 'Retry Queue item 0' }));
    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('enqueue_queue_items', {
        itemIds: [validId(0)],
        priority: 'front'
      })
    );
    expect(ipc.invoke).toHaveBeenCalledWith('update_queue_item', {
      itemId: validId(0),
      input: { format: 'mkv' }
    });
    expect(ipc.invoke).toHaveBeenCalledWith('update_queue_item', {
      itemId: validId(0),
      input: { quality: '1080p' }
    });
  });

  it('offers quality caps and audio formats before a cancelled metadata read is retried', async () => {
    const saved = snapshot(1);
    Object.assign(saved.queue[0], {
      state: 'cancelled',
      preparation: 'pending',
      availableQualities: [],
      hasAudio: false
    });
    ipc.invoke.mockImplementation(async (command: string) =>
      command === 'get_app_snapshot' ? saved : commandResult(command)
    );
    const view = render(Page);
    const quality = await view.findByRole('combobox', { name: 'Quality for Queue item 0' });
    const format = view.getByRole('combobox', { name: 'Format for Queue item 0' });
    expect((format.querySelector('option[value="mp3"]') as HTMLOptionElement).disabled).toBe(false);
    await fireEvent.change(quality, { target: { value: '480p' } });
    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('update_queue_item', {
        itemId: validId(0),
        input: { quality: '480p' }
      })
    );
  });

  it('disables Clear completed when only cancelled rows remain', async () => {
    const saved = snapshot(1);
    saved.queue[0].state = 'cancelled';
    ipc.invoke.mockImplementation(async (command: string) =>
      command === 'get_app_snapshot' ? saved : commandResult(command)
    );
    const view = render(Page);
    await view.findByRole('button', { name: 'Retry Queue item 0' });
    expect(
      (view.getByText('Clear completed').closest('button') as HTMLButtonElement).disabled
    ).toBe(true);
  });

  it('opens the filename editor with a single click on a waiting download', async () => {
    const waiting = snapshot(1);
    waiting.queue[0].state = 'queued';
    ipc.invoke.mockImplementation(async (command: string) =>
      command === 'get_app_snapshot' ? waiting : commandResult(command)
    );
    const view = render(Page);
    const title = await view.findByRole('button', { name: 'Queue item 0' });
    await fireEvent.click(title);
    const editor = (await view.findByLabelText('Edit queued filename')) as HTMLInputElement;
    await waitFor(() => expect(document.activeElement).toBe(editor));
    expect(editor.selectionStart).toBe(0);
    expect(editor.selectionEnd).toBe(editor.value.length);
  });

  it('preserves the real bottom scroll range when the table header extends beyond row heights', async () => {
    ipc.invoke.mockImplementation(async (command: string) =>
      command === 'get_app_snapshot' ? snapshot(9) : commandResult(command)
    );
    const view = await mountReadyPage();
    const viewport = view.container.querySelector<HTMLElement>('section.queue')!;
    Object.defineProperties(viewport, {
      clientHeight: { configurable: true, value: 302 },
      scrollHeight: { configurable: true, value: 511 },
      scrollTop: { configurable: true, writable: true, value: 201 }
    });
    resizeObservers[0].callback([{ contentRect: { height: 302 } }]);

    await fireEvent.scroll(viewport);
    await tick();

    expect(viewport.scrollTop).toBe(201);
  });

  it('bounds rendered rows and downloads a selected virtual row by its stable id', async () => {
    const view = await mountReadyPage();
    expect(view.container.querySelectorAll('tr.queue-item').length).toBeLessThan(40);

    await scrollQueue(view, 800);
    const checkbox = view.getByLabelText('Select Queue item 800');
    await fireEvent.click(checkbox);
    await fireEvent.click(view.getByRole('button', { name: 'Download selected' }));

    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('enqueue_queue_items', {
        itemIds: [validId(800)],
        priority: 'normal'
      })
    );
    expect(view.container.querySelectorAll('tr.queue-item').length).toBeLessThan(40);
  });

  it('keeps focus while editing a visible virtual row and commits Enter to its id', async () => {
    const view = await mountReadyPage();
    await scrollQueue(view, 640);
    const row = view.getByLabelText('Select Queue item 640').closest('tr')!;
    const rename = row.querySelector<HTMLButtonElement>('button.title-button')!;
    expect(rename.textContent).toContain('Queue item 640');
    await fireEvent.click(rename);
    const editor = await view.findByLabelText('Edit queued filename');
    await waitFor(() => expect(document.activeElement).toBe(editor));
    await fireEvent.input(editor, { target: { value: 'Renamed virtual item' } });
    await fireEvent.keyDown(editor, { key: 'Enter' });

    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('update_queue_item', {
        itemId: validId(640),
        input: { filenameOverride: 'Renamed virtual item' }
      })
    );
  });

  it('observes the viewport and clamps scroll after the snapshot queue shrinks', async () => {
    const view = await mountReadyPage();
    const viewport = await scrollQueue(view, 900);
    let scrollHeight = 88_000;
    Object.defineProperties(viewport, {
      clientHeight: { configurable: true, value: 424 },
      scrollHeight: { configurable: true, get: () => scrollHeight }
    });
    expect(resizeObservers).toHaveLength(1);
    expect(resizeObservers[0].observe).toHaveBeenCalledOnce();
    expect(resizeObservers[0].observe).toHaveBeenCalledWith(viewport);
    resizeObservers[0].callback([{ contentRect: { height: 424 } }]);
    scrollHeight = 299;

    handlers.get('app-state-changed')!({
      payload: {
        schemaVersion: 1,
        sequence: 1,
        emittedAtMs: 1,
        kind: 'queue_items_removed',
        value: Array.from({ length: 995 }, (_, index) => validId(index + 5))
      }
    });

    await waitFor(() => expect(viewport.dataset.queueCount).toBe('5'));
    await waitFor(() => expect(viewport.scrollTop).toBe(0));
    expect(resizeObservers[0].disconnect).not.toHaveBeenCalled();
  });

  it('exposes mixed selection through the visible Select all control', async () => {
    const view = await mountReadyPage();
    const selectAll = view.getByRole('button', { name: 'Select all' });
    expect(selectAll.getAttribute('aria-pressed')).toBe('false');
    await fireEvent.click(view.getByLabelText('Select Queue item 0'));
    await waitFor(() => expect(selectAll.getAttribute('aria-pressed')).toBe('mixed'));
    await fireEvent.click(selectAll);
    await waitFor(() => expect(selectAll.getAttribute('aria-pressed')).toBe('true'));
  });
});
