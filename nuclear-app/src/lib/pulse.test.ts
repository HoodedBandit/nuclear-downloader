import { describe, it, expect } from 'vitest';
import { bitsPerSecond, qualityOptions, editable, heightWarning } from './pulse';
import { queueViewWindow } from './queue-view';
import type { QueueItem } from './frontend-types';

const video = (id: string, availableQualities = ['best', '1080p', '720p']) =>
  ({ id, availableQualities, format: 'mp4', infoLoaded: true, status: 'ready' }) as QueueItem;
describe('Pulse Direct', () => {
  it.each([
    ['1 MiB/s', 8388608],
    ['2.5KiB/s', 20480],
    ['5MB/s', 40000000],
    ['123B/s', 984],
    ['N/A', 0],
    ['', 0],
    ['--', 0]
  ])('converts downloader rate %s', (speed, expected) => {
    expect(bitsPerSecond(speed)).toBe(expected);
  });
  it('preserves unusual source heights, de-duplicates and respects the smallest shared cap', () => {
    const items = [video('1', ['4320p', '1080p', '540p', '240p', '144p']), video('2')];
    expect(qualityOptions(items)).toEqual({
      minimum: 720,
      missingHeight: false,
      values: ['best', '4320p', '1080p', '720p', '540p', '240p', '144p'],
      video: true
    });
    items[0].format = 'aac';
    expect(qualityOptions(items).video).toBe(false);
  });
  it('shows only Best for selections with a missing resolution and keeps the existing limit explicit', () => {
    const item = video('1', ['best']);
    item.quality = '720p';
    expect(qualityOptions([item, video('2')])).toMatchObject({
      missingHeight: true,
      values: ['best']
    });
    expect(heightWarning(item)).toBe('Height unknown');
    expect(heightWarning({ ...item, quality: 'best' })).toBe('');
    expect(heightWarning({ ...item, format: 'mp3' })).toBe('');
    expect(heightWarning({ ...item, status: 'downloading' })).toBe('');
  });
  it('identifies an inherited height below every available stream', () => {
    const item = video('1');
    item.quality = '480p';
    expect(heightWarning(item)).toBe('Limit too low');
    expect(heightWarning({ ...item, quality: '720p' })).toBe('');
  });
  it('keeps the last virtual row reachable when the expanded item has scrolled away', () => {
    const list = Array.from({ length: 1000 }, (_, n) => video(String(n)));
    for (const h of [50, 66]) {
      for (const expanded of [0, 550, 999]) {
        for (const index of [0, 7, 100, 550, 900, 999]) {
          const scroll = index * h + (index > expanded ? 108 : 0);
          const view = queueViewWindow(list, scroll, 400, h, expanded, 108);
          expect(view.rows.some((row) => row.index === index)).toBe(true);
          const strip = view.rows.some((row) => row.index === expanded) ? 108 : 0;
          expect(
            view.topSpacerHeight + view.bottomSpacerHeight + view.rows.length * h + strip
          ).toBe(1000 * h + 108);
        }
      }
    }
  });
  it('does not offer output edits for an active transfer, pending preparation or a finished file', () => {
    const x = video('1');
    expect(editable(x)).toBe(true);
    expect(editable({ ...x, infoLoaded: false })).toBe(false);
    for (const status of [
      'fetching',
      'queued',
      'downloading',
      'postprocessing',
      'completed'
    ] as const)
      expect(editable({ ...x, status })).toBe(false);
  });
});
