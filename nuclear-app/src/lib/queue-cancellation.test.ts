import { describe, it, expect, vi } from 'vitest';
import { QueueCancellationController } from './queue-cancellation';
import { InterfaceErrorReporter } from './ui-error-reporter';
import { createErrorInbox } from './error-inbox';
import type { WorkflowCommands } from './frontend-workflow-ports';
import type { AppSnapshot } from './bindings/AppSnapshot';

const idle: AppSnapshot = {
  schemaVersion: 1,
  latestSequence: 5,
  queue: [],
  operations: [],
  runtimeReadiness: 'ready',
  maintenanceActive: false,
  draining: false,
  persistenceHealth: { degraded: false, error: null }
};

function setup() {
  const state = { cancelAllError: null as string | null };
  const inbox = createErrorInbox();
  const invoke = vi.fn();
  let active = true;
  const controller = new QueueCancellationController(
    state,
    {
      invoke: invoke as WorkflowCommands['invoke'],
      isActive: () => active,
      unloadedError: new Error('unloaded')
    },
    new InterfaceErrorReporter(
      inbox,
      () => false,
      () => active
    )
  );
  return {
    state,
    inbox,
    invoke,
    controller,
    dispose: () => {
      active = false;
    }
  };
}

describe('cancellation recovery', () => {
  it.each([false, true])(
    'resolves timeout without deleting history (snapshot first=%s)',
    async (snapshotFirst) => {
      const test = setup();
      let finish!: (value: unknown) => void;
      test.invoke.mockReturnValue(
        new Promise((resolve) => {
          finish = resolve;
        })
      );
      const stopping = test.controller.cancelAll();
      if (snapshotFirst) test.controller.reconcileSnapshot(idle);
      finish({ idle: false, remainingOperationIds: ['old-operation'] });
      await stopping;
      if (!snapshotFirst) {
        expect(test.state.cancelAllError).toContain('timed out');
        test.controller.reconcileSnapshot({ ...idle, draining: true });
        expect(test.state.cancelAllError).not.toBeNull();
        test.controller.reconcileSnapshot(idle);
      }
      expect(test.state.cancelAllError).toBeNull();
      expect(test.inbox.entries).toHaveLength(1);
      expect(test.inbox.reportedActive).toEqual({});
    }
  );

  it('does not resurrect a warning from an older request or after disposal', async () => {
    const test = setup();
    let finish!: (value: unknown) => void;
    test.invoke
      .mockReturnValueOnce(
        new Promise((resolve) => {
          finish = resolve;
        })
      )
      .mockResolvedValue({ idle: true, remainingOperationIds: [] });
    const old = test.controller.cancelAll();
    await test.controller.cancelAll();
    finish({ idle: false, remainingOperationIds: ['old'] });
    await old;
    expect(test.state.cancelAllError).toBeNull();
    test.dispose();
    await test.controller.cancelAll();
    expect(test.invoke).toHaveBeenCalledTimes(2);
    expect(test.inbox.entries).toHaveLength(0);
  });
});
