import type { RuntimeReadiness } from './bindings/RuntimeReadiness';
import type { DownloaderRuntimeStatus } from './bindings/DownloaderRuntimeStatus';
import type { DownloaderRuntimeUpdateCheck } from './bindings/DownloaderRuntimeUpdateCheck';
import type { DownloaderToolStatus } from './bindings/DownloaderToolStatus';
import type { DownloaderRuntimeUpdateProgressPayload } from './frontend-types';
import type { OperationWorkflow } from './frontend-workflow-ports';
import type { ErrorAttempt, UiErrorReporter } from './ui-error-reporter';
import {
  runtimeAllowsDownloads,
  runtimeStartupSubsystemState,
  type StartupSubsystemState
} from './startup-state';

export interface RuntimeWorkflowState {
  status: DownloaderRuntimeStatus | null;
  updateCheck: DownloaderRuntimeUpdateCheck | null;
  checkState: 'checking' | 'idle';
  updateRunning: boolean;
  updateProgress: DownloaderRuntimeUpdateProgressPayload | null;
  healthError: string | null;
  updateError: string | null;
  readonly error: string | null;
}

export interface RuntimeWorkflowDependencies extends OperationWorkflow {
  errors: UiErrorReporter;
  appUpdateRunning: () => boolean;
  hasUpdateBlockingWork: () => boolean;
  backendReadiness: () => RuntimeReadiness | null;
  setStartupSubsystem: (state: StartupSubsystemState) => void;
}

export function createRuntimeWorkflowState(): RuntimeWorkflowState {
  return {
    status: null,
    updateCheck: null,
    checkState: 'checking',
    updateRunning: false,
    updateProgress: null,
    healthError: null,
    updateError: null,
    get error() {
      return this.updateError ?? this.healthError;
    }
  };
}

export class RuntimeWorkflowController {
  private updateAttempt: ErrorAttempt | null = null;
  private updatePending = false;
  constructor(
    readonly state: RuntimeWorkflowState,
    private readonly dependencies: RuntimeWorkflowDependencies
  ) {}

  async recheck(): Promise<void> {
    await this.refresh();
    if (this.dependencies.isActive()) await this.checkForUpdate();
  }
  async initialize(): Promise<void> {
    await this.refresh(true);
    if (!this.dependencies.isActive()) return;
    void this.checkForUpdate();
  }

  async refresh(startup = false): Promise<void> {
    if (!this.dependencies.isActive()) return;
    this.state.checkState = 'checking';
    this.state.healthError = null;
    const attempt = this.dependencies.errors.begin('runtime-health', 'Checking download tools');
    try {
      const status = await this.dependencies.invoke('check_downloader_runtime', { startup });
      if (!this.dependencies.isActive()) return;
      this.state.status = status;
      this.dependencies.setStartupSubsystem(runtimeStartupSubsystemState(status.state));
    } catch (error) {
      if (!this.dependencies.isActive()) return;
      this.state.status = null;
      this.state.healthError = attempt.fail(error);
      this.dependencies.setStartupSubsystem(runtimeStartupSubsystemState(null));
    } finally {
      if (this.dependencies.isActive()) this.state.checkState = 'idle';
    }
  }

  async checkForUpdate(): Promise<void> {
    try {
      const updateCheck = await this.dependencies.invoke('check_runtime_update');
      if (!this.dependencies.isActive()) return;
      this.state.updateCheck = updateCheck;
    } catch {
      if (!this.dependencies.isActive()) return;
      this.state.updateCheck = null;
    }
  }

  async update(): Promise<void> {
    if (this.updatePending || !this.dependencies.isActive()) return;
    this.updateAttempt = this.dependencies.errors.begin(
      'runtime-update',
      'Updating download tools'
    );
    if (this.dependencies.appUpdateRunning()) {
      this.state.updateError = this.updateAttempt.fail(
        'Wait for the app update operation to finish.'
      );
      return;
    }
    if (this.dependencies.hasUpdateBlockingWork()) {
      this.state.updateError = this.updateAttempt.fail(
        'Finish or cancel queued downloads before updating the runtime.'
      );
      return;
    }

    this.updatePending = true;
    this.state.updateRunning = true;
    this.state.updateError = null;
    this.state.updateProgress = {
      status: 'checking',
      version: this.state.updateCheck?.latestRuntimeVersion ?? null,
      downloadedBytes: 0,
      totalBytes: null,
      message: 'Checking downloader runtime release...'
    };

    try {
      const result = await this.dependencies.invoke('begin_runtime_update');
      if (!this.dependencies.isActive()) return;
      const operation = await this.dependencies.waitForOperation(result.operationId);
      if (!this.dependencies.isActive()) return;
      if (operation.state === 'failed') {
        throw operation.error ?? new Error('Downloader runtime update failed.');
      }
    } catch (error) {
      if (!this.dependencies.isActive()) return;
      this.state.updateError = this.updateAttempt.fail(error);
      this.state.updateProgress = {
        ...this.state.updateProgress!,
        status: 'error',
        message: this.state.updateError
      };
    } finally {
      if (this.dependencies.isActive()) {
        this.state.updateRunning = false;
        await this.refresh();
        if (this.dependencies.isActive()) await this.checkForUpdate();
      }
      this.updatePending = false;
    }
  }

  applyProgress(progress: DownloaderRuntimeUpdateProgressPayload): void {
    this.state.updateProgress = progress;
    if (progress.status === 'error') {
      this.state.updateRunning = false;
      this.updateAttempt ??= this.dependencies.errors.begin(
        'runtime-update',
        'Updating download tools'
      );
      this.state.updateError = this.updateAttempt.fail(
        progress.message ?? 'Downloader runtime update failed.'
      );
    }
    if (progress.status === 'complete') this.state.updateRunning = false;
  }

  canDownload(): boolean {
    return runtimeAllowsDownloads(
      this.state.status?.state ?? null,
      this.dependencies.backendReadiness()
    );
  }

  getUpdatePercent(): number {
    const progress = this.state.updateProgress;
    if (!progress) return 0;
    if (progress.status === 'complete') return 100;
    if (!progress.totalBytes || progress.totalBytes <= 0) return 0;
    return Math.max(0, Math.min(100, (progress.downloadedBytes / progress.totalBytes) * 100));
  }

  getTool(name: string): DownloaderToolStatus | null {
    return this.state.status?.tools.find((tool) => tool.name === name) ?? null;
  }

  badgeClass(): string {
    if (!this.state.status || this.state.checkState === 'checking') return 'neutral';
    if (this.state.status.state === 'ready') return 'ok';
    if (this.state.status.state === 'ready_with_warnings') return 'warn';
    return 'err';
  }

  missingRequiredTools(): string[] {
    return (
      this.state.status?.tools
        .filter((tool) => tool.required && !tool.available)
        .map((tool) => tool.name) ?? []
    );
  }

  badgeText(): string {
    if (!this.state.status || this.state.checkState === 'checking') return 'Runtime checking';
    const ytDlp = this.getTool('yt-dlp');
    const deno = this.getTool('deno');
    const missingRequired = this.missingRequiredTools();
    const parts = [
      `Runtime ${this.state.status.state}`,
      missingRequired.length > 0 ? `Missing ${missingRequired.join(', ')}` : null,
      runtimeToolBadgeLabel(ytDlp, 'yt-dlp'),
      runtimeToolBadgeLabel(deno, 'Deno') ?? 'No Deno'
    ].filter(Boolean);
    return parts.join(' | ');
  }

  badgeTitle(): string {
    if (!this.state.status) return this.state.error ?? '';
    const toolLines = this.state.status.tools.map((tool) => {
      const state = tool.available
        ? (tool.version ?? 'available')
        : `missing${tool.error ? `: ${tool.error}` : ''}`;
      const source = [tool.source, tool.path].filter(Boolean).join(' ');
      return `${tool.name}: ${state} (${source})`;
    });
    return [this.state.status.message, ...toolLines].filter(Boolean).join('\n');
  }
}

export function compactRuntimeToolVersion(tool: DownloaderToolStatus): string | null {
  const version = tool.version?.trim();
  if (!version) return null;
  const firstLine = version.split(/\r?\n/)[0]?.trim() ?? '';
  if (!firstLine) return null;
  if (tool.name === 'deno') return firstLine.match(/^deno\s+([^\s]+)/i)?.[1] ?? firstLine;
  if (tool.name === 'ffmpeg')
    return firstLine.match(/^ffmpeg version\s+([^\s]+)/i)?.[1] ?? firstLine;
  if (tool.name === 'ffprobe')
    return firstLine.match(/^ffprobe version\s+([^\s]+)/i)?.[1] ?? firstLine;
  return firstLine.split(/\s+/)[0] ?? firstLine;
}

export function runtimeToolBadgeLabel(
  tool: DownloaderToolStatus | null,
  displayName: string
): string | null {
  if (!tool || !tool.available) return null;
  const version = compactRuntimeToolVersion(tool);
  return version ? `${displayName} ${version}` : displayName;
}
