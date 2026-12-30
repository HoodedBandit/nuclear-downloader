import { fireEvent, render, waitFor } from '@testing-library/svelte';
import { afterEach, beforeEach, describe, expect, it, vi } from 'vitest';
import Page from './+page.svelte';

const ipc = vi.hoisted(() => ({
  invoke: vi.fn(),
  listen: vi.fn()
}));

vi.mock('$lib/ipc-client', () => ({
  invokeCommand: ipc.invoke,
  listenEvent: ipc.listen
}));
vi.mock('@tauri-apps/api/app', () => ({ getVersion: vi.fn(async () => '0.6.0') }));
vi.mock('@tauri-apps/plugin-dialog', () => ({
  open: vi.fn(),
  save: vi.fn()
}));

const eventNames = [
  'app-state-changed',
  'app-state-resync-required',
  'download-progress',
  'update-install-progress',
  'downloader-runtime-update-progress'
] as const;

const snapshot = {
  schemaVersion: 1,
  queue: [],
  operations: [],
  runtimeReadiness: 'ready',
  maintenanceActive: false,
  draining: false,
  persistenceHealth: { degraded: false, error: null },
  latestSequence: 0
};

function commandResult(command: string): unknown {
  switch (command) {
    case 'get_app_snapshot':
      return snapshot;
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
    default:
      return undefined;
  }
}

class ResizeObserverMock {
  observe = vi.fn();
  disconnect = vi.fn();
}

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal('ResizeObserver', ResizeObserverMock);
  vi.stubGlobal('reportError', vi.fn());
  ipc.invoke.mockImplementation(async (command: string) => commandResult(command));
  ipc.listen.mockImplementation(async () => vi.fn());
});

afterEach(() => {
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe('page lifecycle ownership', () => {
  it('recovers an initial snapshot failure using the still-active critical subscriptions', async () => {
    const handlers = new Map<string, (event: { payload: { latestSequence: number } }) => void>();
    ipc.listen.mockImplementation(async (name, handler) => {
      handlers.set(name, handler);
      return vi.fn();
    });
    let failed = false;
    ipc.invoke.mockImplementation(async (command) => {
      if (command === 'get_app_snapshot' && !failed) {
        failed = true;
        throw new Error('initial snapshot unavailable');
      }
      return commandResult(command);
    });
    const view = render(Page);
    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('check_downloader_runtime', { startup: true })
    );
    const add = view.getByRole('button', { name: 'Add link' }) as HTMLButtonElement;
    expect(add.disabled).toBe(true);
    handlers.get('app-state-resync-required')!({ payload: { latestSequence: 0 } });
    await waitFor(() => expect(add.disabled).toBe(false));
    expect(view.container.querySelector('.error-notice')).toBeNull();
    view.unmount();
  });
  it('keeps downloads blocked when a required subscription was not registered', async () => {
    ipc.listen.mockImplementation(async (name) => {
      if (name === 'app-state-resync-required') throw new Error('registration failed');
      return vi.fn();
    });
    const view = render(Page);
    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('check_downloader_runtime', { startup: true })
    );
    expect((view.getByRole('button', { name: 'Add link' }) as HTMLButtonElement).disabled).toBe(
      true
    );
    await waitFor(() => expect(view.container.querySelector('.notification-dot')).not.toBeNull());
    view.unmount();
  });

  it('keeps downloads usable when an optional progress subscription fails', async () => {
    ipc.listen.mockImplementation(async (name) => {
      if (name === 'download-progress') throw new Error('optional registration failed');
      return vi.fn();
    });
    const view = render(Page);
    await waitFor(() =>
      expect((view.getByRole('button', { name: 'Add link' }) as HTMLButtonElement).disabled).toBe(
        false
      )
    );
    await waitFor(() => expect(view.container.querySelector('.notification-dot')).not.toBeNull());
    view.unmount();
  });

  it('restores admission after a transient state resync failure without losing error history', async () => {
    const handlers = new Map<string, (event: { payload: { latestSequence: number } }) => void>();
    ipc.listen.mockImplementation(async (name, handler) => {
      handlers.set(name, handler);
      return vi.fn();
    });
    const view = render(Page);
    const add = view.getByRole('button', { name: 'Add link' }) as HTMLButtonElement;
    await waitFor(() => expect(add.disabled).toBe(false));
    await waitFor(() =>
      expect(ipc.invoke).toHaveBeenCalledWith('check_downloader_runtime', { startup: true })
    );
    let fail = true;
    ipc.invoke.mockImplementation(async (command) => {
      if (command === 'get_app_snapshot' && fail) throw new Error('temporary state failure');
      return commandResult(command);
    });
    handlers.get('app-state-resync-required')!({ payload: { latestSequence: 0 } });
    await waitFor(() => expect(add.disabled).toBe(true));
    fail = false;
    handlers.get('app-state-resync-required')!({ payload: { latestSequence: 0 } });
    await waitFor(() => expect(add.disabled).toBe(false));
    expect(view.container.querySelector('.error-notice')).toBeNull();
    await fireEvent.click(view.getByRole('button', { name: /Settings/ }));
    expect(view.container.querySelectorAll('.error-entry')).toHaveLength(1);
    expect(view.container.querySelector('.error-history')?.textContent).toContain(
      'temporary state failure'
    );
    view.unmount();
  });

  it.each(eventNames)(
    'releases a late %s listener and stops startup after unmount',
    async (heldEvent) => {
      const unlisteners = new Map(eventNames.map((event) => [event, vi.fn()]));
      let resolveHeld!: (unlisten: () => void) => void;
      ipc.listen.mockImplementation((event: (typeof eventNames)[number]) => {
        if (event === heldEvent) {
          return new Promise((resolve) => {
            resolveHeld = resolve;
          });
        }
        return Promise.resolve(unlisteners.get(event));
      });

      const view = render(Page);
      await waitFor(() => expect(resolveHeld).toBeTypeOf('function'));
      view.unmount();
      resolveHeld(unlisteners.get(heldEvent)!);
      await waitFor(() => expect(unlisteners.get(heldEvent)).toHaveBeenCalledOnce());

      for (const event of eventNames) {
        const callIndex = eventNames.indexOf(event);
        const heldIndex = eventNames.indexOf(heldEvent);
        const installed = heldIndex >= 2 || callIndex <= heldIndex;
        expect(ipc.listen.mock.calls.some(([name]) => name === event)).toBe(installed);
        expect(unlisteners.get(event)).toHaveBeenCalledTimes(installed ? 1 : 0);
      }
      expect(
        ipc.invoke.mock.calls.some(([command]) =>
          ['default_download_dir', 'check_downloader_runtime', 'check_app_update'].includes(command)
        )
      ).toBe(eventNames.indexOf(heldEvent) >= 2);
      expect(ipc.invoke.mock.calls.some(([command]) => command === 'cancel_operation')).toBe(false);
      expect(ipc.invoke.mock.calls.some(([command]) => command === 'dismiss_operation')).toBe(
        false
      );
    }
  );

  it('owns a fresh listener set for every mount and releases each set once', async () => {
    const unlisteners: Array<ReturnType<typeof vi.fn>> = [];
    ipc.listen.mockImplementation(async () => {
      const unlisten = vi.fn();
      unlisteners.push(unlisten);
      return unlisten;
    });

    for (let mount = 0; mount < 2; mount += 1) {
      const view = render(Page);
      await waitFor(() =>
        expect(ipc.listen).toHaveBeenCalledTimes((mount + 1) * eventNames.length)
      );
      view.unmount();
    }

    expect(unlisteners).toHaveLength(eventNames.length * 2);
    for (const unlisten of unlisteners) expect(unlisten).toHaveBeenCalledOnce();
  });

  it('does not publish delayed startup results after unmount', async () => {
    let resolveSnapshot!: (value: typeof snapshot) => void;
    ipc.invoke.mockImplementation((command: string) => {
      if (command === 'get_app_snapshot') {
        return new Promise((resolve) => {
          resolveSnapshot = resolve;
        });
      }
      return Promise.resolve(commandResult(command));
    });

    const view = render(Page);
    await waitFor(() => expect(resolveSnapshot).toBeTypeOf('function'));
    view.unmount();
    resolveSnapshot(snapshot);
    await Promise.resolve();

    expect(ipc.invoke.mock.calls.map(([command]) => command)).toEqual([
      'get_ui_theme',
      'get_pulse_appearance',
      'get_app_snapshot'
    ]);
  });

  it.each(['default_download_dir', 'check_downloader_runtime', 'check_app_update'])(
    'does not continue a delayed %s initializer after unmount',
    async (heldCommand) => {
      let resolveInitializer!: (value: unknown) => void;
      ipc.invoke.mockImplementation((command: string) => {
        if (command === heldCommand) {
          return new Promise((resolve) => {
            resolveInitializer = resolve;
          });
        }
        return Promise.resolve(commandResult(command));
      });

      const view = render(Page);
      await waitFor(() => expect(resolveInitializer).toBeTypeOf('function'));
      view.unmount();
      const callsAtUnmount = ipc.invoke.mock.calls.length;
      resolveInitializer(commandResult(heldCommand));
      await Promise.resolve();
      await Promise.resolve();

      expect(ipc.invoke).toHaveBeenCalledTimes(callsAtUnmount);
      expect(ipc.invoke.mock.calls.some(([command]) => command === 'cancel_operation')).toBe(false);
      expect(ipc.invoke.mock.calls.some(([command]) => command === 'dismiss_operation')).toBe(
        false
      );
    }
  );

  it.each(['resume', 'cancel', 'failure', 'close'])(
    'accepts a first link while tools are starting: %s',
    async (action) => {
      let release!: (result: unknown) => void;
      const gate = new Promise((resolve) => {
        release = resolve;
      });
      ipc.invoke.mockImplementation(async (command) => {
        if (command === 'check_downloader_runtime') return gate;
        if (command === 'begin_inspection') return { operationId: 'first' };
        return commandResult(command);
      });
      const view = render(Page);
      const input = view.getByLabelText('Video or playlist URL') as HTMLInputElement;
      expect(document.activeElement).toBe(input);
      expect(input.disabled).toBe(false);
      await fireEvent.input(input, { target: { value: 'https://example.com/first' } });
      await fireEvent.submit(input.form!);
      await fireEvent.submit(input.form!);
      await waitFor(() => expect(view.getByText('Starting…')).toBeTruthy());
      const starts = () => ipc.invoke.mock.calls.filter(([name]) => name === 'begin_inspection');
      expect(starts()).toHaveLength(0);
      if (action === 'cancel') await fireEvent.click(view.getByText('Cancel'));
      if (action === 'close') view.unmount();
      release(
        action === 'failure'
          ? { state: 'repair_required' }
          : commandResult('check_downloader_runtime')
      );
      if (action === 'resume') await waitFor(() => expect(starts()).toHaveLength(1));
      if (action === 'failure' || action === 'cancel')
        await waitFor(() => expect(input.disabled).toBe(false));
      await new Promise((resolve) => setTimeout(resolve, 10));
      expect(starts()).toHaveLength(action === 'resume' ? 1 : 0);
      if (action !== 'close') {
        expect(input.value).toBe('https://example.com/first');
        view.unmount();
      }
    }
  );

  it('does not admit or dismiss an inspection that completes after unmount', async () => {
    let stateHandler!: (event: { payload: unknown }) => void;
    ipc.listen.mockImplementation(async (event: string, handler: typeof stateHandler) => {
      if (event === 'app-state-changed') stateHandler = handler;
      return vi.fn();
    });
    ipc.invoke.mockImplementation(async (command: string) => {
      if (command === 'begin_inspection') return { operationId: 'inspection-1' };
      return commandResult(command);
    });

    const view = render(Page);
    const input = await view.findByLabelText('Video or playlist URL');
    const addButton = view.getByRole('button', { name: 'Add link' });
    await waitFor(() =>
      expect(ipc.invoke.mock.calls.some(([command]) => command === 'check_app_update')).toBe(true)
    );
    await waitFor(() => expect((addButton as HTMLButtonElement).disabled).toBe(false));
    await fireEvent.input(input, {
      target: { value: 'https://www.youtube.com/watch?v=lifecycle-test' }
    });
    await fireEvent.submit(input.closest('form')!);
    await waitFor(() =>
      expect(ipc.invoke.mock.calls.some(([command]) => command === 'begin_inspection')).toBe(true)
    );
    view.unmount();

    stateHandler({
      payload: {
        schemaVersion: 1,
        sequence: 1,
        emittedAtMs: 1,
        kind: 'operation_upserted',
        value: {
          id: 'inspection-1',
          state: 'completed',
          inspectionResult: { kind: 'video', video: { url: 'https://example.com/video' } }
        }
      }
    });
    await Promise.resolve();

    expect(
      ipc.invoke.mock.calls.some(([command]) => command === 'add_inspection_result_to_queue')
    ).toBe(false);
    expect(ipc.invoke.mock.calls.some(([command]) => command === 'dismiss_operation')).toBe(false);
    expect(ipc.invoke.mock.calls.some(([command]) => command === 'cancel_operation')).toBe(false);
  });
});
