import type { QueueItem } from './frontend-types';
import { isAudioOnlyFormat } from './queue-logic';
import { isEditablePendingStatus, canRetryItem } from './queue-presentation';

export function editable(item: QueueItem) {
  return item.infoLoaded && (isEditablePendingStatus(item.status) || canRetryItem(item));
}

export function bitsPerSecond(speed: string) {
  const m = speed.trim().match(/^([\d.]+)\s*([KMGT]?)(i?)B(?:\/s)?$/i);
  if (!m || !Number.isFinite(+m[1])) return 0;
  return (
    8 * Number(m[1]) * Math.pow(m[3] ? 1024 : 1000, ' KMGT'.indexOf(m[2].toUpperCase() || ' '))
  );
}

function sourceHeights(item: QueueItem) {
  return item.availableQualities.filter((h) => /^[1-9]\d{2,3}p$/.test(h));
}

export function heightWarning(item: QueueItem) {
  if (!editable(item) || item.quality === 'best' || isAudioOnlyFormat(item.format)) return '';
  const heights = sourceHeights(item);
  if (!heights.length) return 'Height unknown';
  return heights.every((h) => parseInt(h) > parseInt(item.quality)) ? 'Limit too low' : '';
}

export function qualityOptions(items: QueueItem[]) {
  let missingHeight = false;
  const heights = new Set<string>();
  let minimum = 0;
  for (const item of items) {
    const values = sourceHeights(item);
    if (!values.length) missingHeight = true;
    for (const h of values) heights.add(h);
    if (values.length) minimum = Math.max(minimum, Math.min(...values.map((h) => parseInt(h))));
  }
  return {
    minimum: Math.max(100, minimum),
    missingHeight,
    values: missingHeight
      ? ['best']
      : ['best', ...[...heights].sort((a, b) => parseInt(b) - parseInt(a))],
    video: items.every((x) => !isAudioOnlyFormat(x.format))
  };
}

export type PulseAppearance = {
  green: boolean;
  monitor: boolean;
  thumbs: boolean;
  compact: boolean;
};
export function pulseOptions(): PulseAppearance {
  return { green: false, monitor: true, thumbs: true, compact: false };
}
