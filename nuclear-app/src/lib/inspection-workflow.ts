import type { QueueItemRecord } from './bindings/QueueItemRecord';
import type { UrlInspection } from './bindings/UrlInspection';
import type { VideoInfo } from './bindings/VideoInfo';
import { normalizeAppError, downloadFailureDetail } from './frontend-errors';
import type {
  CookieConfig,
  OutputFormat,
  PlaylistModal,
  PlaylistModalEntry,
  QueueItem
} from './frontend-types';
import type { OperationWorkflow } from './frontend-workflow-ports';
import { resolveAvailableFormat } from './queue-logic';
import type { MediaSelection } from './bindings/MediaSelection';
import { mediaIdentityKey } from './media-identity';
import type { PlaylistAdmissionResult } from './bindings/PlaylistAdmissionResult';
import type { PlaylistEntry } from './bindings/PlaylistEntry';
import type { PlaylistMetadataLease } from './playlist-metadata-owner';

const PLAYLIST_PAGE_SIZE = 100;
const INSPECTION_TIMEOUT_MS = 5 * 60 * 1000;

export interface InspectionState {
  urlInput: string;
  urlError: string;
  waitingFor: 'startup' | 'folder' | null;
  readingLink: boolean;
  playlistLoading: boolean;
  activeInspectionId: string | null;
  cancelRequested: boolean;
  playlistModal: PlaylistModal | null;
  playlistPage: number;
}

export function createInspectionState(): InspectionState {
  return {
    urlInput: '',
    urlError: '',
    waitingFor: null,
    readingLink: false,
    playlistLoading: false,
    activeInspectionId: null,
    cancelRequested: false,
    playlistModal: null,
    playlistPage: 0
  };
}

export interface InspectionSettings {
  inspectionPhase: 'starting' | 'blocked' | 'ready';
  canStartDownloads: boolean;
  startupState: 'loading' | 'ready' | 'degraded' | 'error';
  runtimeCanDownload: boolean;
  outputDirError: string | null;
  globalFormat: OutputFormat;
  globalQuality: string;
  outputDir: string;
}

export interface InspectionQueuePort {
  getItems: () => readonly QueueItem[];
  retainMetadata: (
    url: string,
    metadata: Pick<QueueItem, 'duration' | 'channel' | 'thumbnail'>,
    selection?: MediaSelection | null
  ) => () => void;
  retainPlaylistMetadata: (
    entries: readonly {
      identity: string;
      metadata: Pick<QueueItem, 'duration' | 'channel' | 'thumbnail'>;
    }[]
  ) => PlaylistMetadataLease;
}

export interface InspectionWorkflowDependencies extends OperationWorkflow {
  getSettings: () => InspectionSettings;
  readCookie: () => CookieConfig | null;
  readCompat: () => string | null;
  queue: InspectionQueuePort;
  setQueueActionError: (message: string) => void;
}

interface CompletedInspection {
  operationId: string;
  inspection: UrlInspection;
}

export class InspectionWorkflow {
  private resume: (() => void) | null = null;

  // Wake only the current submission. Recheck the actual snapshot on every wake.
  readinessChanged(): void {
    this.resume?.();
    this.resume = null;
  }

  private waitForChange(reason: 'startup' | 'folder'): Promise<void> {
    this.state.waitingFor = reason;
    return new Promise<void>((resolve) => {
      this.resume = resolve;
    });
  }

  private playlistAdmission: {
    inspectionOperationId: string;
    selectionKey: string;
    requestId: string;
    settings: Pick<InspectionSettings, 'globalFormat' | 'globalQuality' | 'outputDir'>;
    compatConfigPath: string | null;
  } | null = null;

  constructor(
    readonly state: InspectionState,
    private readonly dependencies: InspectionWorkflowDependencies
  ) {}

  private active(): boolean {
    return this.dependencies.isActive();
  }

  private queueIdentities(): Set<string> {
    return new Set(this.dependencies.queue.getItems().map(mediaIdentityKey));
  }

  private async inspect(
    url: string,
    cookieConfig: CookieConfig | null,
    compatConfigPath: string | null,
    selection?: MediaSelection | null
  ): Promise<CompletedInspection> {
    const input = {
      url,
      cookieConfig,
      compatConfigPath,
      ...(selection ? { selection } : {})
    };
    const result = await this.dependencies.invoke('begin_inspection', {
      input
    });
    if (!this.active()) throw this.dependencies.unloadedError;
    this.state.activeInspectionId = result.operationId;
    if (this.state.cancelRequested) await this.sendCancellation(result.operationId);
    const operation = await this.dependencies.waitForOperation(
      result.operationId,
      INSPECTION_TIMEOUT_MS
    );
    if (!this.active()) throw this.dependencies.unloadedError;
    if (operation.state === 'cancelled') throw new Error('URL inspection was cancelled.');
    if (operation.state !== 'completed' || !operation.inspectionResult) {
      throw operation.error ?? new Error('URL inspection did not produce a result.');
    }
    return { operationId: result.operationId, inspection: operation.inspectionResult };
  }

  private async admit(
    info: VideoInfo,
    inspectionOperationId: string,
    cookieConfig: CookieConfig | null,
    settings: InspectionSettings,
    compatConfigPath: string | null
  ): Promise<QueueItemRecord> {
    const discardMetadata = this.dependencies.queue.retainMetadata(
      info.url,
      { duration: info.duration, channel: info.channel, thumbnail: info.thumbnail },
      info.selection
    );
    try {
      return await this.dependencies.invoke('add_inspection_result_to_queue', {
        input: {
          inspectionOperationId,
          format: resolveAvailableFormat(settings.globalFormat, info.has_audio, 'mp4'),
          quality: settings.globalQuality,
          outputDir: this.dependencies.getSettings().outputDir,
          cookieConfig,
          filenameOverride: null,
          compatConfigPath
        }
      });
    } catch (error) {
      discardMetadata();
      if (!this.active()) throw error;
      await this.dependencies
        .invoke('dismiss_operation', { operationId: inspectionOperationId })
        .catch(() => undefined);
      throw error;
    }
  }

  private validateLink(url: string, settings: InspectionSettings): boolean {
    if (settings.inspectionPhase === 'blocked') {
      this.state.urlError =
        settings.startupState === 'error'
          ? 'Work is disabled because renderer event delivery could not be initialized. Restart the app.'
          : !settings.runtimeCanDownload
            ? 'Downloader runtime is not ready.'
            : (settings.outputDirError ?? 'Choose a validated output folder before adding work.');
      return false;
    }

    let parsedUrl: URL;
    try {
      parsedUrl = new URL(url);
    } catch {
      this.state.urlError = 'Please enter a valid URL (must start with http:// or https://)';
      return false;
    }
    if (parsedUrl.protocol !== 'http:' && parsedUrl.protocol !== 'https:') {
      this.state.urlError = 'Please enter a valid URL (must start with http:// or https://)';
      return false;
    }
    if (
      settings.inspectionPhase !== 'starting' &&
      this.queueIdentities().has(mediaIdentityKey({ url }))
    ) {
      this.state.urlError = 'URL already in queue';
      return false;
    }

    return true;
  }

  async addToQueue(): Promise<void> {
    if (this.state.playlistLoading) return;
    this.state.urlError = '';
    const url = this.state.urlInput.trim();
    if (!url) return;

    const settings = this.dependencies.getSettings();
    if (!this.validateLink(url, settings)) return;
    const cookieConfig = this.dependencies.readCookie();
    const compatConfigPath = this.dependencies.readCompat();
    this.state.cancelRequested = false;
    this.state.playlistLoading = true;
    this.state.readingLink = true;
    try {
      const deferred = settings.inspectionPhase === 'starting';
      while (this.dependencies.getSettings().inspectionPhase === 'starting') {
        await this.waitForChange('startup');
        if (!this.active() || this.state.cancelRequested) return;
      }
      this.state.waitingFor = null;
      if (this.dependencies.getSettings().inspectionPhase === 'blocked') {
        this.state.urlError = 'Cannot read links right now. Check Settings and retry.';
        return;
      }
      if (deferred && this.queueIdentities().has(mediaIdentityKey({ url }))) {
        this.state.urlError = 'URL already in queue';
        return;
      }
      const completed = await this.inspect(url, cookieConfig, compatConfigPath);
      if (!this.active()) return;
      if (this.state.cancelRequested) {
        await this.dependencies.invoke('dismiss_operation', { operationId: completed.operationId });
        if (!this.active()) return;
        return;
      }

      this.state.activeInspectionId = null;
      while (
        this.active() &&
        !this.state.cancelRequested &&
        !this.dependencies.getSettings().canStartDownloads &&
        this.dependencies.getSettings().inspectionPhase === 'ready'
      ) {
        await this.waitForChange('folder');
      }
      this.state.waitingFor = null;
      if (!this.active()) return;
      if (this.state.cancelRequested || !this.dependencies.getSettings().canStartDownloads) {
        await this.dependencies.invoke('dismiss_operation', { operationId: completed.operationId });
        if (this.active() && !this.state.cancelRequested)
          this.state.urlError = 'Download settings changed. Please add the link again.';
        return;
      }
      this.state.readingLink = false;
      if (completed.inspection.kind === 'playlist') {
        this.state.urlInput = '';
        const info = completed.inspection.playlist;
        this.state.playlistPage = 0;
        this.state.playlistModal = {
          info,
          inspectionOperationId: completed.operationId,
          url,
          cookieConfig: cookieConfig ? { ...cookieConfig } : null,
          entries: info.entries.map((entry) => ({ ...entry, selected: true }))
        };
        return;
      }
      await this.admit(
        completed.inspection.video,
        completed.operationId,
        cookieConfig,
        settings,
        compatConfigPath
      );
      if (this.active()) this.state.urlInput = '';
    } catch (error) {
      if (!this.active()) return;
      const message = downloadFailureDetail(error);
      if (!this.state.cancelRequested && !message.toLowerCase().includes('cancelled')) {
        this.state.urlError =
          (this.state.readingLink ? 'Failed to inspect URL: ' : 'Could not add to queue: ') +
          message;
      }
    } finally {
      if (this.active()) {
        this.state.waitingFor = null;
        this.state.activeInspectionId = null;
        this.state.readingLink = false;
        this.state.playlistLoading = false;
        this.state.cancelRequested = false;
      }
    }
  }

  async cancelInspection(): Promise<void> {
    if (!this.state.readingLink || this.state.cancelRequested) return;
    this.state.cancelRequested = true;
    this.readinessChanged();
    if (this.state.activeInspectionId) await this.sendCancellation(this.state.activeInspectionId);
  }

  private async sendCancellation(operationId: string): Promise<void> {
    try {
      await this.dependencies.invoke('cancel_operation', { operationId });
    } catch (error) {
      if (!this.active()) return;
      this.state.urlError = 'Failed to cancel inspection: ' + downloadFailureDetail(error);
    }
  }

  closePlaylist(): void {
    if (this.state.playlistLoading) return;
    const operationId = this.state.playlistModal?.inspectionOperationId;
    this.state.playlistModal = null;
    this.state.playlistPage = 0;
    this.playlistAdmission = null;
    if (operationId) {
      void this.dependencies.invoke('dismiss_operation', { operationId }).catch((error) => {
        if (!this.active()) return;
        this.dependencies.setQueueActionError(
          `Could not dismiss completed inspection: ${normalizeAppError(error)}`
        );
      });
    }
  }

  pageCount(): number {
    return Math.max(
      1,
      Math.ceil((this.state.playlistModal?.entries.length ?? 0) / PLAYLIST_PAGE_SIZE)
    );
  }

  visibleEntries(): Array<{ entry: PlaylistModalEntry; index: number }> {
    if (!this.state.playlistModal) return [];
    const start = this.state.playlistPage * PLAYLIST_PAGE_SIZE;
    return this.state.playlistModal.entries
      .slice(start, start + PLAYLIST_PAGE_SIZE)
      .map((entry, offset) => ({ entry, index: start + offset }));
  }

  changePage(delta: number): void {
    this.state.playlistPage = Math.min(
      this.pageCount() - 1,
      Math.max(0, this.state.playlistPage + delta)
    );
  }

  toggleAll(checked: boolean): void {
    const modal = this.state.playlistModal;
    if (!modal) return;
    this.state.playlistModal = {
      ...modal,
      entries: modal.entries.map((entry) => ({ ...entry, selected: checked }))
    };
  }

  async addPlaylistSelection(): Promise<void> {
    if (this.state.playlistLoading) return;
    const modal = this.state.playlistModal;
    if (!modal) return;
    const entryIndices = modal.entries.flatMap((entry, index) => (entry.selected ? [index] : []));
    if (entryIndices.length === 0) return;
    this.state.urlError = '';
    const cookieConfig = modal.cookieConfig ? { ...modal.cookieConfig } : null;
    const selectionKey = entryIndices.join(',');
    let admission = this.playlistAdmission;
    if (
      !admission ||
      admission.inspectionOperationId !== modal.inspectionOperationId ||
      admission.selectionKey !== selectionKey
    ) {
      const settings = this.dependencies.getSettings();
      admission = {
        inspectionOperationId: modal.inspectionOperationId,
        selectionKey,
        requestId: crypto.randomUUID(),
        settings: {
          globalFormat: settings.globalFormat,
          globalQuality: settings.globalQuality,
          outputDir: settings.outputDir
        },
        compatConfigPath: this.dependencies.readCompat()
      };
      this.playlistAdmission = admission;
    }
    this.state.urlInput = '';
    this.state.playlistLoading = true;
    this.state.cancelRequested = false;
    let metadataLease: PlaylistMetadataLease | null = null;

    try {
      metadataLease = this.retainPlaylistMetadataLease(
        entryIndices.map((index) => modal.entries[index])
      );
      const result: PlaylistAdmissionResult = await this.dependencies.invoke(
        'add_inspection_result_to_queue',
        {
          input: {
            inspectionOperationId: modal.inspectionOperationId,
            format: admission.settings.globalFormat,
            quality: admission.settings.globalQuality,
            outputDir: admission.settings.outputDir,
            cookieConfig,
            filenameOverride: null,
            compatConfigPath: admission.compatConfigPath,
            playlist: { requestId: admission.requestId, entryIndices }
          }
        }
      );
      if (!this.active()) {
        metadataLease.discard();
        return;
      }
      if (result.kind !== 'playlist' || result.requestId !== admission.requestId) {
        throw new Error('Playlist admission returned an unexpected response.');
      }
      metadataLease.confirm(result.itemIds);
      this.state.playlistModal = null;
      this.state.playlistPage = 0;
      this.playlistAdmission = null;
    } catch (error) {
      metadataLease?.discard();
      if (!this.active()) return;
      this.state.urlError = 'Could not add the playlist selection. ' + normalizeAppError(error);
    } finally {
      if (this.active()) {
        this.state.waitingFor = null;
        this.state.activeInspectionId = null;
        this.state.readingLink = false;
        this.state.playlistLoading = false;
        this.state.cancelRequested = false;
      }
    }
  }

  private retainPlaylistMetadataLease(entries: readonly PlaylistEntry[]): PlaylistMetadataLease {
    const retained = entries.map((entry) => ({
      identity: mediaIdentityKey(entry),
      metadata: playlistEntryDisplayMetadata(entry)
    }));
    return this.dependencies.queue.retainPlaylistMetadata(retained);
  }
}

function playlistEntryDisplayMetadata(
  entry: PlaylistEntry
): Pick<QueueItem, 'duration' | 'channel' | 'thumbnail'> {
  const video = entry.video;
  return {
    duration: video?.duration ?? entry.duration,
    channel: video?.channel ?? null,
    thumbnail: video?.thumbnail ?? entry.thumbnail
  };
}
