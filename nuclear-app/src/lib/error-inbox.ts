export interface ErrorSource {
  key: string;
  context: string;
  detail: string | null | undefined;
  occurrence?: string;
}

export interface ErrorEntry {
  id: number;
  context: string;
  detail: string;
  occurredAt: number;
  read: boolean;
  occurrence?: string;
}

export function createErrorInbox() {
  return {
    entries: [] as ErrorEntry[],
    active: {} as Record<string, string>,
    activeOccurrences: {} as Record<string, string | undefined>,
    reportedActive: {} as Record<string, string>,
    nextId: 1
  };
}

export function markErrorsRead(inbox: ReturnType<typeof createErrorInbox>): void {
  for (const entry of inbox.entries) entry.read = true;
}

export function recordError(
  inbox: ReturnType<typeof createErrorInbox>,
  source: ErrorSource,
  occurrence: string,
  settingsOpen: boolean,
  now = Date.now()
): void {
  if (!source.detail) return;
  inbox.reportedActive[source.key] = source.detail;
  upsertEntry(inbox, source, occurrence, settingsOpen, now);
}

function upsertEntry(
  inbox: ReturnType<typeof createErrorInbox>,
  source: ErrorSource,
  occurrence: string | undefined,
  settingsOpen: boolean,
  now: number
): void {
  if (!source.detail) return;
  const existing = occurrence
    ? inbox.entries.find((entry) => entry.occurrence === occurrence)
    : undefined;
  if (existing) {
    existing.context = source.context;
    existing.detail = source.detail;
    existing.read ||= settingsOpen;
    return;
  }
  inbox.entries.unshift({
    id: inbox.nextId++,
    context: source.context,
    detail: source.detail,
    occurredAt: now,
    read: settingsOpen,
    occurrence
  });
  if (inbox.entries.length > 200) inbox.entries.splice(200);
}

// Keep resolved errors available for investigation without repeatedly notifying
// for an unchanged failure on every progress event.
export function syncErrors(
  inbox: ReturnType<typeof createErrorInbox>,
  sources: ErrorSource[],
  settingsOpen: boolean,
  now = Date.now()
): void {
  const active: Record<string, string> = {};
  const activeOccurrences: Record<string, string | undefined> = {};
  for (const source of sources) {
    if (!source.detail) continue;
    active[source.key] = source.detail;
    activeOccurrences[source.key] = source.occurrence;
    if (
      inbox.active[source.key] !== source.detail ||
      inbox.activeOccurrences[source.key] !== source.occurrence
    ) {
      upsertEntry(inbox, source, source.occurrence, settingsOpen, now);
    }
  }
  inbox.active = active;
  inbox.activeOccurrences = activeOccurrences;
  if (inbox.entries.length > 200) inbox.entries.splice(200);
  if (settingsOpen) markErrorsRead(inbox);
}
