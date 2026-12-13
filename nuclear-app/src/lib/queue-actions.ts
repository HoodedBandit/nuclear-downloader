import { appErrorDetail, normalizeAppError } from './frontend-errors';
import type { OutputFormat, QueueItem } from './frontend-types';
import type { WorkflowCommands } from './frontend-workflow-ports';
import type { QueueDefault } from './bindings/QueueDefault';
import { canRetryItem, isEditablePendingStatus } from './queue-presentation';
import { canCancelItem, canRemoveItem } from './queue-presentation-helpers';
import type { UiErrorReporter } from './ui-error-reporter';
import type { AppSnapshot } from './bindings/AppSnapshot';
import type { UpdateQueueItemInput } from './bindings/UpdateQueueItemInput';
import { QueueCancellationController } from './queue-cancellation';

export interface QueueActionState {
  queueActionError: string | null;
  cancelAllError: string | null;
}

export function createQueueActionState(): QueueActionState {
  return { queueActionError: null, cancelAllError: null };
}

export interface QueueActionDependencies extends WorkflowCommands {
  errors: UiErrorReporter;
  readRetrySettings: () => Pick<
    UpdateQueueItemInput,
    'outputDir' | 'cookieConfig' | 'compatConfigPath'
  >;
  getItems: () => readonly QueueItem[];
  replaceItem: (itemId: string, replace: (item: QueueItem) => QueueItem) => void;
  getCanStartDownloads: () => boolean;
  getGlobalQuality: () => string;
  getGlobalFormat: () => OutputFormat;
  clearProgressDisplayState: (itemId: string) => void;
  getEditingTitleId: () => string | null;
  cancelFilenameEdit: () => void;
  flushFilenameEdits: (itemIds: readonly string[]) => Promise<boolean>;
  reloadAppSnapshot: () => Promise<void>;
}

export class QueueActionsController {
  private pendingOptions: Promise<boolean> | null = null;
  private readonly pendingRetries = new Set<string>();
  private readonly pendingCancellations = new Set<string>();
  private readonly cancellation: QueueCancellationController;

  constructor(
    readonly state: QueueActionState,
    private readonly dependencies: QueueActionDependencies
  ) {
    this.cancellation = new QueueCancellationController(state, dependencies, dependencies.errors);
  }

  async revealDownload(item: QueueItem): Promise<void> {
    try {
      await this.dependencies.invoke('reveal_download', { itemId: item.id });
    } catch (error) {
      if (this.dependencies.isActive()) this.state.queueActionError = normalizeAppError(error);
    }
  }

  async enqueueItems(itemIds: string[], prioritize = false): Promise<void> {
    const uniqueIds = [...new Set(itemIds)];
    if (uniqueIds.length === 0 || !this.dependencies.getCanStartDownloads()) return;
    this.state.queueActionError = null;
    try {
      if (!(await this.dependencies.flushFilenameEdits(uniqueIds))) return;
      while (this.pendingOptions) {
        if (!(await this.pendingOptions)) return;
      }
      if (!this.dependencies.isActive() || !this.dependencies.getCanStartDownloads()) return;
      await this.dependencies.invoke('enqueue_queue_items', {
        itemIds: uniqueIds,
        priority: prioritize ? 'front' : 'normal'
      });
    } catch (error) {
      if (!this.dependencies.isActive()) return;
      this.state.queueActionError = normalizeAppError(error);
    }
  }

  async downloadItem(item: QueueItem): Promise<void> {
    if (!this.dependencies.getCanStartDownloads()) return;
    if (!isEditablePendingStatus(item.status)) return;
    await this.enqueueItems([item.id], true);
  }

  async downloadAll(): Promise<void> {
    if (!this.dependencies.getCanStartDownloads()) return;
    const readyIds = this.dependencies
      .getItems()
      .filter((item) => item.status === 'ready')
      .map((item) => item.id);
    await this.enqueueItems(readyIds);
  }

  async downloadSelected(): Promise<void> {
    if (!this.dependencies.getCanStartDownloads()) return;
    const selectedIds = this.dependencies
      .getItems()
      .filter((item) => item.selected && item.status === 'ready')
      .map((item) => item.id);
    await this.enqueueItems(selectedIds);
  }

  async cancelItem(item: QueueItem): Promise<void> {
    const current = this.dependencies.getItems().find((candidate) => candidate.id === item.id);
    if (
      !this.dependencies.isActive() ||
      !current ||
      !canCancelItem(current) ||
      !current.downloadId ||
      current.downloadId !== item.downloadId ||
      this.pendingCancellations.has(current.downloadId)
    )
      return;
    const operationId = current.downloadId;
    this.pendingCancellations.add(operationId);
    const previousStatus = current.status;
    this.dependencies.replaceItem(item.id, (candidate) => ({
      ...candidate,
      status: 'cancelling',
      error: null,
      errorCode: null,
      errorDetail: null
    }));

    try {
      await this.dependencies.invoke('cancel_operation', { operationId });
    } catch (error) {
      if (!this.dependencies.isActive()) return;
      this.dependencies.replaceItem(item.id, (candidate) =>
        candidate.status === 'cancelling' && candidate.downloadId === operationId
          ? {
              ...candidate,
              status: previousStatus,
              error: `Cancellation failed: ${normalizeAppError(error)}`,
              errorCode: 'cancel_failed',
              errorDetail: appErrorDetail(error)
            }
          : candidate
      );
    } finally {
      this.pendingCancellations.delete(operationId);
    }
  }

  async cancelAll(): Promise<void> {
    await this.cancellation.cancelAll();
  }

  reconcileSnapshot(snapshot: AppSnapshot): void {
    this.cancellation.reconcileSnapshot(snapshot);
  }

  async retryItem(item: QueueItem): Promise<void> {
    if (
      !canRetryItem(item) ||
      this.pendingRetries.has(item.id) ||
      !this.dependencies.isActive() ||
      !this.dependencies.getCanStartDownloads()
    )
      return;
    this.pendingRetries.add(item.id);
    this.state.queueActionError = null;
    try {
      while (this.pendingOptions) {
        if (!(await this.pendingOptions)) return;
      }
      if (!this.dependencies.isActive()) return;
      const input = this.dependencies.readRetrySettings();
      if (Object.keys(input).length > 0) {
        await this.dependencies.invoke('update_queue_item', { itemId: item.id, input });
      }
      if (!this.dependencies.isActive()) return;
      this.dependencies.clearProgressDisplayState(item.id);
      await this.enqueueItems([item.id], true);
    } catch (error) {
      if (this.dependencies.isActive()) this.state.queueActionError = normalizeAppError(error);
    } finally {
      this.pendingRetries.delete(item.id);
    }
  }

  async removeSelected(only?: string): Promise<void> {
    const removableIds = this.dependencies
      .getItems()
      .filter((item) => (only ? item.id === only : item.selected) && canRemoveItem(item))
      .map((item) => item.id);
    if (removableIds.length === 0) return;
    this.state.queueActionError = null;
    try {
      await this.dependencies.invoke('remove_queue_items', { itemIds: removableIds });
      if (!this.dependencies.isActive()) return;
      const editingTitleId = this.dependencies.getEditingTitleId();
      if (editingTitleId && removableIds.includes(editingTitleId)) {
        this.dependencies.cancelFilenameEdit();
      }
    } catch (error) {
      if (!this.dependencies.isActive()) return;
      this.state.queueActionError = normalizeAppError(error);
    }
  }

  async clearCompleted(): Promise<void> {
    const itemIds = this.dependencies
      .getItems()
      .filter((item) => item.status === 'completed')
      .map((item) => item.id);
    if (itemIds.length === 0) return;
    try {
      await this.dependencies.invoke('remove_queue_items', { itemIds });
    } catch (error) {
      if (!this.dependencies.isActive()) return;
      this.state.queueActionError = normalizeAppError(error);
    }
  }

  async updateQueueItemSettings(
    item: QueueItem,
    input: {
      format?: OutputFormat;
      quality?: string;
      outputDir?: string;
      filenameOverride?: string | null;
    }
  ): Promise<void> {
    await this.saveOptions(() =>
      this.dependencies.invoke('update_queue_item', { itemId: item.id, input })
    );
  }

  async editOutputs(
    items: QueueItem[],
    change: import('./ipc-client').OutputEdit
  ): Promise<string[]> {
    const itemIds = items.map((item) => item.id);
    let result: string[] = [];
    if (!itemIds.length) return result;
    await this.saveOptions(async () => {
      if (change === 'duplicate' && !(await this.dependencies.flushFilenameEdits(itemIds)))
        throw new Error('Finish renaming the file first.');
      result = await this.dependencies.invoke('edit_outputs', { itemIds, change });
    });
    return result;
  }

  async applyGlobalQuality(): Promise<void> {
    await this.applyDefault({ quality: this.dependencies.getGlobalQuality() });
  }

  async applyGlobalFormat(): Promise<void> {
    await this.applyDefault({ format: this.dependencies.getGlobalFormat() });
  }

  private async applyDefault(setting: QueueDefault): Promise<void> {
    await this.saveOptions(() => this.dependencies.invoke('apply_queue_default', { setting }));
  }

  private async saveOptions(save: () => Promise<void>): Promise<void> {
    this.state.queueActionError = null;
    const previous = this.pendingOptions;
    const pending = (async () => {
      // An unrelated successful save must not authorize a waiting download
      // after an earlier edit in this group failed.
      const priorSucceeded = previous ? await previous : true;
      if (!this.dependencies.isActive()) return false;
      try {
        await save();
        return priorSucceeded;
      } catch (error) {
        if (this.dependencies.isActive()) {
          this.state.queueActionError = normalizeAppError(error);
          await this.dependencies.reloadAppSnapshot().catch(() => undefined);
        }
        return false;
      }
    })();
    this.pendingOptions = pending;
    try {
      await pending;
    } finally {
      if (this.pendingOptions === pending) this.pendingOptions = null;
    }
  }
}
