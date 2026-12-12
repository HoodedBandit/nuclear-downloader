import { describe, it, expect, vi } from 'vitest';
import { AppSessionController, createAppSessionState } from './app-session';
import { PageLifetime } from './page-lifetime';
import { QueuePresentationController, createQueuePresentationState } from './queue-presentation';
import { createRuntimeWorkflowState } from './runtime-workflow';
import { createAppUpdateWorkflowState } from './app-update-workflow';
import { InterfaceErrorReporter } from './ui-error-reporter';
import { createErrorInbox } from './error-inbox';
import type { invokeCommand, listenEvent } from './ipc-client';
import type { AppSnapshot } from './bindings/AppSnapshot';

function setup() {
  const lifetime = new PageLifetime(vi.fn());
  const inbox = createErrorInbox();
  const state = createAppSessionState();
  const snapshot: AppSnapshot = {
    schemaVersion: 1,
    latestSequence: 1,
    queue: [],
    operations: [],
    runtimeReadiness: 'ready',
    maintenanceActive: false,
    draining: false,
    persistenceHealth: { degraded: false, error: null }
  };
  const invoke = vi.fn(async () => snapshot);
  const listen = vi.fn(async () => vi.fn());
  const queue = new QueuePresentationController(createQueuePresentationState(), {
    isActive: () => lifetime.isActive,
    now: () => Date.now()
  });
  const session = new AppSessionController(state, {
    lifetime,
    invoke: invoke as unknown as typeof invokeCommand,
    listen: listen as typeof listenEvent,
    errors: new InterfaceErrorReporter(
      inbox,
      () => false,
      () => lifetime.isActive
    ),
    queue,
    runtime: createRuntimeWorkflowState(),
    appUpdate: createAppUpdateWorkflowState()
  });
  const queueActions = { reconcileSnapshot: vi.fn() };
  const start = () =>
    session.start({
      queueActions,
      runtime: { initialize: vi.fn(async () => {}), applyProgress: vi.fn() },
      appUpdate: {
        initializeAppVersion: vi.fn(async () => {}),
        initializeUpdateCheck: vi.fn(async () => {}),
        applyProgress: vi.fn()
      },
      initializeOutputDirectory: vi.fn(async () => {})
    });
  return { session, state, inbox, invoke, listen, snapshot, queueActions, start };
}

describe('session recovery', () => {
  it('recovers controls, preserves error history and leaves waiters on their original deadline', async () => {
    vi.useFakeTimers();
    const test = setup();
    try {
      await test.start();
      const waiting = test.session.waitForOperation('missing', 2_000);
      const deadline = expect(waiting).rejects.toThrow('Timed out');
      test.invoke.mockRejectedValue(new Error('offline'));
      await expect(test.session.reload()).rejects.toThrow('offline');
      await vi.advanceTimersByTimeAsync(750);
      expect(test.state.synchronized).toBe(false);
      expect(test.inbox.entries).toHaveLength(1);
      test.invoke.mockResolvedValue({ ...test.snapshot, latestSequence: 3 });
      await vi.advanceTimersByTimeAsync(1_000);
      expect(test.state.subsystems.listeners).toBe('ready');
      expect(test.state.backendStateError).toBeNull();
      expect(test.inbox.entries).toHaveLength(1);
      expect(test.inbox.reportedActive).toEqual({});
      expect(test.queueActions.reconcileSnapshot).toHaveBeenCalledWith(
        expect.objectContaining({ latestSequence: 3 })
      );
      await vi.advanceTimersByTimeAsync(250);
      await deadline;
    } finally {
      test.session.dispose();
      vi.useRealTimers();
    }
  });

  it('never recovers failed critical listener registration from a snapshot refresh', async () => {
    const test = setup();
    test.listen.mockRejectedValueOnce(new Error('registration failed'));
    await test.start();
    await test.session.reload();
    expect(test.state.criticalSubscribed).toBe(false);
    expect(test.state.subsystems.listeners).toBe('error');
    expect(test.invoke).not.toHaveBeenCalled();
    test.session.dispose();
  });
});
