import type { ErrorSource } from './error-inbox';
import type { InspectionState } from './inspection-workflow';
import type { QueueActionState } from './queue-actions';
import type { RuntimeWorkflowState } from './runtime-workflow';
import { getQueueItemDisplayTitle, type QueuePresentationState } from './queue-presentation';

export function collectInterfaceErrors({
  inspectionState,
  queueActionState,
  runtimeState,
  themeError,
  queueState
}: {
  inspectionState: InspectionState;
  queueActionState: QueueActionState;
  runtimeState: RuntimeWorkflowState;
  themeError: string | null;
  queueState: QueuePresentationState;
}): ErrorSource[] {
  // Reading the entire reactive snapshot here would invalidate every error
  // source on each progress delta. Row projection retains the terminal ID.
  return [
    { key: 'link', context: 'Reading a link', detail: inspectionState.urlError },
    { key: 'queue', context: 'Updating downloads', detail: queueActionState.queueActionError },
    {
      key: 'runtime',
      context: 'Download tools',
      detail: runtimeState.status?.state !== 'ready' ? runtimeState.status?.message : null
    },
    { key: 'appearance', context: 'Saving appearance', detail: themeError },
    ...queueState.items
      .filter((item) => item.error)
      .map((item) => {
        const attempt = item.downloadId ?? item.latestOperationId;
        return {
          key: 'download-' + item.id,
          occurrence: attempt
            ? `download-${item.id}:${attempt}:${item.errorCode ?? ''}`
            : undefined,
          context: getQueueItemDisplayTitle(item),
          detail: [item.error, item.errorCode, item.errorDetail].filter(Boolean).join('\n')
        };
      })
  ];
}
