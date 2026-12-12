import { isTerminalOperation } from './backend-state';
import type { AppSnapshot } from './bindings/AppSnapshot';
import type { WorkflowCommands } from './frontend-workflow-ports';
import type { UiErrorReporter } from './ui-error-reporter';

interface CancellationAttempt {
  remaining: readonly string[] | null;
  snapshot: AppSnapshot | null;
}

export class QueueCancellationController {
  private attempt: CancellationAttempt | null = null;

  constructor(
    private readonly state: { cancelAllError: string | null },
    private readonly commands: WorkflowCommands,
    private readonly errors: UiErrorReporter
  ) {}

  async cancelAll(): Promise<void> {
    if (!this.commands.isActive()) return;
    const attempt: CancellationAttempt = { remaining: null, snapshot: null };
    this.attempt = attempt;
    this.state.cancelAllError = null;
    const report = this.errors.begin('cancel', 'Stopping downloads');
    try {
      const result = await this.commands.invoke('cancel_all_downloads');
      if (!this.commands.isActive() || this.attempt !== attempt) return;
      if (result.idle) {
        this.finish();
        return;
      }
      attempt.remaining = result.remainingOperationIds;
      const count = attempt.remaining.length;
      this.state.cancelAllError = report.fail(
        `Cancellation timed out with ${count} operation${count === 1 ? '' : 's'} still stopping. New work remains paused.`
      );
      this.resolveRecovered(attempt);
    } catch (error) {
      if (!this.commands.isActive() || this.attempt !== attempt) return;
      this.state.cancelAllError = `Cancel all did not drain cleanly: ${report.fail(error)}`;
      this.attempt = null;
    }
  }

  reconcileSnapshot(snapshot: AppSnapshot): void {
    if (!this.commands.isActive() || !this.attempt) return;
    this.attempt.snapshot = snapshot;
    this.resolveRecovered(this.attempt);
  }

  private resolveRecovered(attempt: CancellationAttempt): void {
    const { snapshot, remaining } = attempt;
    if (!snapshot || snapshot.draining || !remaining) return;
    if (
      remaining.every((id) => {
        const operation = snapshot.operations.find((candidate) => candidate.id === id);
        return !operation || isTerminalOperation(operation);
      })
    )
      this.finish();
  }

  private finish(): void {
    this.attempt = null;
    this.state.cancelAllError = null;
    this.errors.resolve('cancel');
  }
}
