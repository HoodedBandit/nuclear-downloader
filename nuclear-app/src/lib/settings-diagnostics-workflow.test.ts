import { InterfaceErrorReporter } from './ui-error-reporter';
import { createErrorInbox } from './error-inbox';
import { describe, expect, it, vi } from 'vitest';
import type { WorkflowCommands } from './frontend-workflow-ports';
import {
  createSettingsDiagnosticsState,
  cookieConfigSnapshot,
  compatConfigSnapshot,
  getPathBasename,
  pickFirstPath,
  SettingsDiagnosticsWorkflow,
  type SettingsDiagnosticsWorkflowOptions
} from './settings-diagnostics-workflow';

function setup(overrides: Partial<SettingsDiagnosticsWorkflowOptions> = {}) {
  const state = createSettingsDiagnosticsState();
  const invoke = vi.fn();
  const open = vi.fn();
  const save = vi.fn();
  const updateQueueItemSettings = vi.fn().mockResolvedValue(undefined);
  const setSubsystem = vi.fn();
  const inbox = createErrorInbox();
  const options: SettingsDiagnosticsWorkflowOptions = {
    errors: new InterfaceErrorReporter(
      inbox,
      () => false,
      () => true
    ),
    commands: {
      invoke: invoke as unknown as WorkflowCommands['invoke'],
      isActive: () => true,
      unloadedError: new Error('unloaded')
    },
    ui: {
      dialogs: { open, save },
      confirm: () => true
    },
    startup: { setSubsystem },
    ...overrides
  };
  return {
    workflow: new SettingsDiagnosticsWorkflow(state, options),
    state,
    invoke,
    open,
    save,
    updateQueueItemSettings,
    setSubsystem,
    inbox
  };
}

describe('settings diagnostics workflow', () => {
  it('changes the default folder for new links without moving existing outputs or retries', async () => {
    const { workflow, state, open, invoke } = setup();
    open.mockResolvedValue('C:\\Media');
    invoke.mockResolvedValue('C:\\Media');
    await workflow.browseOutputDir('new');
    expect(invoke).toHaveBeenCalledExactlyOnceWith('validate_output_directory', {
      path: 'C:\\Media'
    });
    expect(state.outputDir).toBe('C:\\Media');
    expect(state.folderChosen).toBe(false);
  });
  it('keeps the prior destination until the queue-wide folder change commits', async () => {
    const { workflow, state, open, invoke } = setup();
    state.outputDir = 'C:\\Old';
    state.outputDirValidated = true;
    open.mockResolvedValue('C:\\New');
    let fail!: (error: Error) => void;
    invoke.mockImplementation(
      () =>
        new Promise((_, reject) => {
          fail = reject;
        })
    );
    const changing = workflow.browseOutputDir();
    await vi.waitFor(() => expect(invoke).toHaveBeenCalled());
    expect(state.outputDir).toBe('C:\\Old');
    fail(new Error('journal unavailable'));
    await changing;
    expect(state.outputDir).toBe('C:\\Old');
    expect(state.outputDirValidated).toBe(true);
    expect(invoke).toHaveBeenCalledWith('update_queue_output_directory', { outputDir: 'C:\\New' });
  });

  it.each(['browseCookieFile', 'browseCompatConfigFile', 'exportDiagnostics'] as const)(
    'captures failures from %s exactly once without changing settings',
    async (method) => {
      const { workflow, state, open, save, inbox } = setup();
      state.cookieFilePath = 'existing.txt';
      state.compatConfigPath = 'existing.conf';
      open.mockRejectedValue(new Error('dialog failed'));
      save.mockRejectedValue(new Error('dialog failed'));
      await expect(workflow[method]()).resolves.toBeUndefined();
      expect(state.cookieFilePath).toBe('existing.txt');
      expect(state.compatConfigPath).toBe('existing.conf');
      expect(inbox.entries).toHaveLength(1);
      expect(inbox.entries[0].detail).toBe('dialog failed');
    }
  );
  it('keeps folder recovery available if a replacement picker is cancelled', async () => {
    const { workflow, state, open, invoke } = setup();
    state.outputDirError = 'Folder unavailable';
    state.outputDirValidated = false;
    open.mockResolvedValueOnce(null).mockResolvedValueOnce('D:/Media');
    await workflow.browseOutputDir('new');
    expect(state.outputDirError).toBe('Folder unavailable');
    invoke.mockResolvedValue('D:/Media');
    await workflow.browseOutputDir('new');
    expect(state.outputDirError).toBeNull();
    expect(state.outputDirValidated).toBe(true);
  });

  it('treats cancelled pickers as no-op outcomes', async () => {
    const { workflow, state, open, save, inbox, invoke } = setup();
    state.outputDir = 'C:\\Downloads';
    state.outputDirValidated = true;
    open.mockResolvedValue(null);
    save.mockResolvedValue(null);
    await workflow.browseOutputDir();
    await workflow.browseCookieFile();
    await workflow.browseCompatConfigFile();
    await workflow.exportDiagnostics();
    expect(state.outputDir).toBe('C:\\Downloads');
    expect(state.outputDirValidated).toBe(true);
    expect(inbox.entries).toHaveLength(0);
    expect(invoke).not.toHaveBeenCalled();
  });
  it('ignores a dialog failure after the workflow has been disposed', async () => {
    let active = true;
    const invoke = vi.fn();
    const configured = setup({
      commands: {
        invoke: invoke as WorkflowCommands['invoke'],
        isActive: () => active,
        unloadedError: new Error('unloaded')
      }
    });
    let reject!: (error: Error) => void;
    configured.open.mockReturnValueOnce(
      new Promise((_, fail) => {
        reject = fail;
      })
    );
    const pending = configured.workflow.browseCookieFile();
    active = false;
    reject(new Error('late dialog error'));
    await pending;
    expect(configured.inbox.entries).toHaveLength(0);
    expect(configured.state.accessError).toBeNull();
  });
  it('records rejected folder dialogs without changing a valid destination', async () => {
    const { workflow, state, open, invoke } = setup();
    state.outputDir = 'C:\\Downloads';
    state.outputDirValidated = true;
    open.mockRejectedValueOnce(new Error('picker unavailable'));
    await expect(workflow.browseOutputDir()).resolves.toBeUndefined();
    expect(state.outputDir).toBe('C:\\Downloads');
    expect(state.outputDirValidated).toBe(true);
    expect(state.outputDirError).toContain('picker unavailable');
    expect(invoke).not.toHaveBeenCalled();
  });

  it('creates the exact settings defaults and snapshots cookies and config at read time', () => {
    const { state } = setup();
    expect(state).toEqual({
      folderChosen: false,
      cookiesChosen: false,
      compatChosen: false,
      outputDir: '',
      outputDirValidated: false,
      outputDirChanging: false,
      outputDirError: null,
      globalQuality: 'best',
      globalFormat: 'mp4',
      useCookies: false,
      cookieMode: 'browser',
      cookieBrowser: 'firefox',
      cookieFilePath: '',
      compatConfigPath: '',
      accessError: null,
      diagnosticsMessage: null,
      diagnosticsError: null
    });
    expect(cookieConfigSnapshot(state)).toBeNull();
    state.useCookies = true;
    state.cookieMode = 'file';
    state.cookieFilePath = 'cookies.txt';
    state.compatConfigPath = '  yt-dlp.conf  ';
    const snapshot = cookieConfigSnapshot(state);
    expect(snapshot).toEqual({
      enabled: true,
      mode: 'file',
      browser: 'firefox',
      cookie_file: 'cookies.txt'
    });
    state.cookieFilePath = 'changed.txt';
    expect(snapshot?.cookie_file).toBe('cookies.txt');
    expect(compatConfigSnapshot(state)).toBe('yt-dlp.conf');
  });

  it('validates and initializes the output directory with the original startup callbacks', async () => {
    const { workflow, state, invoke, setSubsystem } = setup();
    invoke.mockResolvedValueOnce('C:\\Downloads').mockResolvedValueOnce('C:\\Downloads');
    await workflow.initializeOutputDirectory();
    expect(invoke.mock.calls).toEqual([
      ['default_download_dir'],
      ['validate_output_directory', { path: 'C:\\Downloads' }]
    ]);
    expect(state.outputDir).toBe('C:\\Downloads');
    expect(state.outputDirValidated).toBe(true);
    expect(setSubsystem).toHaveBeenCalledWith('outputDirectory', 'ready');
  });

  it('reports discovery and validation failures with the existing messages', async () => {
    const first = setup();
    first.invoke.mockRejectedValueOnce(new Error('discovery failed'));
    await first.workflow.initializeOutputDirectory();
    expect(first.state.outputDirError).toBe('Choose a writable output folder before downloading.');
    expect(first.inbox.entries[0].detail).toBe('discovery failed');
    expect(first.setSubsystem).toHaveBeenCalledWith('outputDirectory', 'error');

    const second = setup();
    expect(await second.workflow.validateOutputDirectory('  ')).toBe(false);
    expect(second.state.outputDirError).toBe('Choose a writable output folder before downloading.');
    expect(second.invoke).not.toHaveBeenCalled();
  });

  it('commits a selected output folder with one backend command', async () => {
    const configured = setup();
    configured.open.mockResolvedValueOnce(['D:\\Media']);
    configured.invoke.mockResolvedValueOnce({
      outputDir: 'D:\\Media',
      updatedItemIds: ['ready', 'failed']
    });
    await configured.workflow.browseOutputDir();
    expect(configured.open).toHaveBeenCalledWith({ directory: true });
    expect(configured.invoke).toHaveBeenCalledExactlyOnceWith('update_queue_output_directory', {
      outputDir: 'D:\\Media'
    });
    expect(configured.state.outputDir).toBe('D:\\Media');
    expect(configured.state.outputDirChanging).toBe(false);
  });

  it('browses cookie and compatibility config files with unchanged filters', async () => {
    const { workflow, state, open } = setup();
    open.mockResolvedValueOnce('cookies.txt').mockResolvedValueOnce(['yt-dlp.conf']);
    await workflow.browseCookieFile();
    await workflow.browseCompatConfigFile();
    expect(open.mock.calls).toEqual([
      [{ filters: [{ name: 'Cookie Files', extensions: ['txt'] }] }],
      [
        {
          multiple: false,
          filters: [{ name: 'yt-dlp config', extensions: ['conf', 'txt'] }]
        }
      ]
    ]);
    expect(state.cookieFilePath).toBe('cookies.txt');
    expect(state.compatConfigPath).toBe('yt-dlp.conf');
  });

  it('exports and clears diagnostics with unchanged UI text and command ordering', async () => {
    const { workflow, state, save, invoke } = setup();
    save.mockResolvedValueOnce('diagnostics.jsonl');
    invoke.mockResolvedValue(undefined);
    await workflow.exportDiagnostics();
    expect(save).toHaveBeenCalledWith({
      defaultPath: 'nuclear-downloader-diagnostics.jsonl',
      filters: [{ name: 'JSON Lines', extensions: ['jsonl'] }]
    });
    expect(invoke).toHaveBeenNthCalledWith(1, 'export_diagnostics', {
      destination: 'diagnostics.jsonl'
    });
    expect(state.diagnosticsMessage).toBe('Diagnostics exported successfully.');
    await workflow.clearDiagnostics();
    expect(invoke).toHaveBeenNthCalledWith(2, 'clear_diagnostics');
    expect(state.diagnosticsMessage).toBe('Local diagnostics were cleared.');
  });

  it('does not mutate state after the workflow becomes inactive', async () => {
    let active = true;
    const pending = Promise.resolve('C:\\Validated');
    const configured = setup({
      commands: {
        invoke: vi.fn(async () => {
          active = false;
          return pending;
        }) as unknown as WorkflowCommands['invoke'],
        isActive: () => active,
        unloadedError: new Error('unloaded')
      }
    });
    configured.state.outputDir = 'original';
    expect(await configured.workflow.validateOutputDirectory('candidate')).toBe(false);
    expect(configured.state.outputDir).toBe('original');
  });
});

describe('path helpers', () => {
  it('handles both path separators and all dialog result shapes', () => {
    expect(getPathBasename('C:\\folder\\cookies.txt')).toBe('cookies.txt');
    expect(getPathBasename('/folder/config.conf')).toBe('config.conf');
    expect(pickFirstPath(['a', 'b'])).toBe('a');
    expect(pickFirstPath([])).toBeNull();
    expect(pickFirstPath(null)).toBeNull();
  });
});
