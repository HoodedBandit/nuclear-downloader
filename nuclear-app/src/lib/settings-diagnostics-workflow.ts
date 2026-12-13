import type { WorkflowCommands } from './frontend-workflow-ports';
import type { BrowserName, CookieConfig, OutputFormat } from './frontend-types';
import type { UiErrorReporter } from './ui-error-reporter';
import type { StartupSubsystem, StartupSubsystemState } from './startup-state';

export interface SettingsDiagnosticsState {
  folderChosen: boolean;
  cookiesChosen: boolean;
  compatChosen: boolean;
  outputDir: string;
  outputDirValidated: boolean;
  outputDirChanging: boolean;
  outputDirError: string | null;
  globalQuality: string;
  globalFormat: OutputFormat;
  useCookies: boolean;
  cookieMode: 'browser' | 'file';
  cookieBrowser: BrowserName;
  cookieFilePath: string;
  compatConfigPath: string;
  accessError: string | null;
  diagnosticsMessage: string | null;
  diagnosticsError: string | null;
}

export function createSettingsDiagnosticsState(): SettingsDiagnosticsState {
  return {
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
  };
}

export type PathSelection = string | string[] | null;

export interface SettingsDiagnosticsDialogs {
  open: (options: {
    directory?: boolean;
    multiple?: boolean;
    filters?: Array<{ name: string; extensions: string[] }>;
  }) => Promise<PathSelection>;
  save: (options: {
    defaultPath: string;
    filters: Array<{ name: string; extensions: string[] }>;
  }) => Promise<string | null>;
}

export interface SettingsDiagnosticsStartupPort {
  setSubsystem: (subsystem: StartupSubsystem, state: StartupSubsystemState) => void;
}

export interface SettingsDiagnosticsUi {
  dialogs: SettingsDiagnosticsDialogs;
  confirm: (message: string) => boolean;
}

export interface SettingsDiagnosticsWorkflowOptions {
  errors: UiErrorReporter;
  commands: WorkflowCommands;
  ui: SettingsDiagnosticsUi;
  startup: SettingsDiagnosticsStartupPort;
}

export function getPathBasename(path: string): string {
  return path.split(/[\\/]/).pop() || path;
}

export function pickFirstPath(selection: PathSelection): string | null {
  if (typeof selection === 'string') return selection;
  if (Array.isArray(selection)) return selection[0] ?? null;
  return null;
}

export function cookieConfigSnapshot(state: SettingsDiagnosticsState): CookieConfig | null {
  if (!state.useCookies) return null;
  return {
    enabled: true,
    mode: state.cookieMode,
    browser: state.cookieBrowser,
    cookie_file: state.cookieMode === 'file' ? state.cookieFilePath || null : null
  };
}

export function compatConfigSnapshot(state: SettingsDiagnosticsState): string | null {
  return state.compatConfigPath.trim() || null;
}

export function retrySettingsSnapshot(state: SettingsDiagnosticsState) {
  return {
    ...(state.folderChosen ? { outputDir: state.outputDir } : {}),
    ...(state.cookiesChosen ? { cookieConfig: cookieConfigSnapshot(state) } : {}),
    ...(state.compatChosen ? { compatConfigPath: compatConfigSnapshot(state) } : {})
  };
}

export class SettingsDiagnosticsWorkflow {
  private folderRevision = 0;
  private changing: Promise<void> | null = null;

  async waitForFolder(): Promise<void> {
    while (this.changing) await this.changing;
  }
  constructor(
    readonly state: SettingsDiagnosticsState,
    private readonly options: SettingsDiagnosticsWorkflowOptions
  ) {}

  async validateOutputDirectory(candidate: string): Promise<boolean> {
    const revision = this.folderRevision;
    const { commands } = this.options;
    const { state } = this;
    if (!commands.isActive()) return false;
    state.outputDirError = null;
    const attempt = this.options.errors.begin('folder', 'Validating the download folder');
    if (!candidate.trim()) {
      state.outputDirValidated = false;
      state.outputDirError = attempt.fail('Choose a writable output folder before downloading.');
      return false;
    }
    try {
      const validated = await commands.invoke('validate_output_directory', { path: candidate });
      if (!commands.isActive() || revision !== this.folderRevision) return false;
      state.outputDir = validated;
      state.outputDirValidated = true;
      return true;
    } catch (error) {
      if (!commands.isActive() || revision !== this.folderRevision) return false;
      state.outputDirValidated = false;
      state.outputDirError = attempt.fail(error);
      return false;
    }
  }

  async initializeOutputDirectory(): Promise<void> {
    const revision = this.folderRevision;
    const { commands, startup } = this.options;
    const { state } = this;
    try {
      const candidate = await commands.invoke('default_download_dir');
      if (!commands.isActive() || revision !== this.folderRevision) return;
      state.outputDir = candidate;
      if (await this.validateOutputDirectory(candidate)) {
        if (!commands.isActive() || revision !== this.folderRevision) return;
        startup.setSubsystem('outputDirectory', 'ready');
      } else {
        if (!commands.isActive() || revision !== this.folderRevision) return;
        startup.setSubsystem('outputDirectory', 'error');
      }
    } catch (error) {
      if (!commands.isActive() || revision !== this.folderRevision) return;
      state.outputDir = '';
      state.outputDirValidated = false;
      state.outputDirError = 'Choose a writable output folder before downloading.';
      this.options.errors.begin('folder', 'Finding the download folder').fail(error);
      startup.setSubsystem('outputDirectory', 'error');
    }
  }

  async browseCookieFile(): Promise<void> {
    const file = await this.choosePath('accessError', 'cookies', 'Choosing a cookie file', () =>
      this.options.ui.dialogs.open({
        filters: [{ name: 'Cookie Files', extensions: ['txt'] }]
      })
    );
    if (!this.options.commands.isActive()) return;
    if (file) {
      this.state.cookieFilePath = file;
      this.state.cookiesChosen = true;
    }
  }

  async browseCompatConfigFile(): Promise<void> {
    const file = await this.choosePath(
      'accessError',
      'compatibility',
      'Choosing a compatibility configuration',
      () =>
        this.options.ui.dialogs.open({
          multiple: false,
          filters: [{ name: 'yt-dlp config', extensions: ['conf', 'txt'] }]
        })
    );
    if (!this.options.commands.isActive()) return;
    if (file) {
      this.state.compatConfigPath = file;
      this.state.compatChosen = true;
    }
  }

  browseOutputDir(scope: 'queue' | 'new' = 'queue'): Promise<void> {
    if (this.changing) return this.changing;
    this.changing = this.changeOutputDir(scope).finally(() => {
      this.changing = null;
    });
    return this.changing;
  }

  private async changeOutputDir(scope: 'queue' | 'new'): Promise<void> {
    const { commands, ui, errors, startup } = this.options;
    if (!commands.isActive() || this.state.outputDirChanging) return;
    this.state.outputDirChanging = true;
    this.state.outputDirError = null;
    const attempt = errors.begin('folder', 'Changing the download folder');
    try {
      const dir = pickFirstPath(await ui.dialogs.open({ directory: true }));
      if (!commands.isActive() || !dir) return;
      this.folderRevision += 1;
      const result =
        scope === 'new'
          ? { outputDir: await commands.invoke('validate_output_directory', { path: dir }) }
          : await commands.invoke('update_queue_output_directory', { outputDir: dir });
      if (!commands.isActive()) return;
      this.state.outputDir = result.outputDir;
      this.state.folderChosen = scope === 'queue';
      this.state.outputDirValidated = true;
      startup.setSubsystem('outputDirectory', 'ready');
    } catch (error) {
      if (commands.isActive()) {
        this.state.outputDirError = attempt.fail(error);
        if (!this.state.outputDirValidated) startup.setSubsystem('outputDirectory', 'error');
      }
    } finally {
      if (commands.isActive()) this.state.outputDirChanging = false;
    }
  }

  async exportDiagnostics(): Promise<void> {
    const { commands } = this.options;
    const { state } = this;
    state.diagnosticsError = null;
    state.diagnosticsMessage = null;
    const attempt = this.options.errors.begin('diagnostics', 'Exporting diagnostics');
    try {
      const destination = await this.options.ui.dialogs.save({
        defaultPath: 'nuclear-downloader-diagnostics.jsonl',
        filters: [{ name: 'JSON Lines', extensions: ['jsonl'] }]
      });
      if (!commands.isActive() || !destination) return;
      await commands.invoke('export_diagnostics', { destination });
      if (!commands.isActive()) return;
      state.diagnosticsMessage = 'Diagnostics exported successfully.';
    } catch (error) {
      if (!commands.isActive()) return;
      state.diagnosticsError = attempt.fail(error);
    }
  }

  async clearDiagnostics(): Promise<void> {
    const { commands } = this.options;
    const { state } = this;
    state.diagnosticsError = null;
    state.diagnosticsMessage = null;
    const attempt = this.options.errors.begin('diagnostics', 'Clearing diagnostics');
    if (!this.options.ui.confirm('Clear all local Nuclear Downloader diagnostics logs?')) return;
    try {
      await commands.invoke('clear_diagnostics');
      if (!commands.isActive()) return;
      state.diagnosticsMessage = 'Local diagnostics were cleared.';
    } catch (error) {
      if (!commands.isActive()) return;
      state.diagnosticsError = attempt.fail(error);
    }
  }

  private async choosePath(
    field: 'outputDirError' | 'accessError',
    source: string,
    context: string,
    choose: () => Promise<PathSelection>
  ): Promise<string | null> {
    this.state[field] = null;
    const attempt = this.options.errors.begin(source, context);
    try {
      const selected = pickFirstPath(await choose());
      return this.options.commands.isActive() ? selected : null;
    } catch (error) {
      if (this.options.commands.isActive()) this.state[field] = attempt.fail(error);
      return null;
    }
  }
}
