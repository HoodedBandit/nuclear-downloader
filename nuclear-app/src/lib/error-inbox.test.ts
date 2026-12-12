import { describe, expect, it } from 'vitest';
import { createErrorInbox, syncErrors } from './error-inbox';

describe('Settings error history', () => {
  it('enriches one operation failure without notifying twice after terminal reconciliation', () => {
    const inbox = createErrorInbox();
    const source = {
      key: 'download-item-1',
      occurrence: 'operation-1',
      context: 'Video',
      detail: 'The server refused the download.'
    };
    syncErrors(inbox, [source], false, 100);
    syncErrors(inbox, [source], true, 101);
    syncErrors(
      inbox,
      [{ ...source, detail: 'The server refused the download.\nCorrelation ID: 1' }],
      false,
      102
    );
    expect(inbox.entries).toHaveLength(1);
    expect(inbox.entries[0]).toMatchObject({ read: true, occurredAt: 100 });
    expect(inbox.entries[0].detail).toContain('Correlation ID: 1');
    syncErrors(inbox, [], false, 103);
    syncErrors(inbox, [{ ...source, occurrence: 'operation-2' }], false, 104);
    expect(inbox.entries).toHaveLength(2);
    expect(inbox.entries[0]).toMatchObject({ read: false, occurredAt: 104 });
    expect(inbox.reportedActive).toEqual({});
  });
  const source = {
    key: 'download-1',
    context: 'My video',
    detail: 'Download failed: diagnostic detail'
  };
  it('notifies once, clears on opening Settings, and preserves details after resolution', () => {
    const inbox = createErrorInbox();
    syncErrors(inbox, [source], false, 100);
    syncErrors(inbox, [source], false, 101);
    expect(inbox.entries).toHaveLength(1);
    expect(inbox.entries[0].read).toBe(false);
    syncErrors(inbox, [source], true, 102);
    expect(inbox.entries[0].read).toBe(true);
    syncErrors(inbox, [], false, 103);
    expect(inbox.entries[0].detail).toBe(source.detail);
    syncErrors(inbox, [source], false, 104);
    expect(inbox.entries).toHaveLength(2);
    expect(inbox.entries[0]).toMatchObject({ read: false, occurredAt: 104 });
  });
  it('marks errors received while Settings is open as seen, but not later failures', () => {
    const inbox = createErrorInbox();
    syncErrors(inbox, [source], true);
    expect(inbox.entries[0].read).toBe(true);
    syncErrors(inbox, [source, { ...source, key: 'download-2' }], false);
    expect(inbox.entries.map((entry) => entry.read)).toEqual([false, true]);
  });
  it('bounds history and retains the latest errors first', () => {
    const inbox = createErrorInbox();
    syncErrors(
      inbox,
      Array.from({ length: 210 }, (_, i) => ({ ...source, key: String(i), context: String(i) })),
      false
    );
    expect(inbox.entries).toHaveLength(200);
    expect(inbox.entries[0].context).toBe('209');
  });
  it('does not notify again for active attempts evicted from the bounded history', () => {
    const inbox = createErrorInbox();
    const sources = Array.from({ length: 210 }, (_, i) => ({
      ...source,
      key: String(i),
      occurrence: `attempt-${i}`
    }));
    syncErrors(inbox, sources, true);
    syncErrors(inbox, sources, false);
    expect(inbox.entries).toHaveLength(200);
    expect(inbox.entries.every((entry) => entry.read)).toBe(true);
    expect(inbox.nextId).toBe(211);
  });
});
