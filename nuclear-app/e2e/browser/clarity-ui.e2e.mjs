import assert from 'node:assert/strict';
import path from 'node:path';
import { Key } from 'webdriverio';
import {
  initialSnapshot,
  video,
  queueItem,
  operation,
  registerRenderer,
  waitForMockCalls
} from './support/renderer-fixture.mjs';

const scale = Number(process.env.NUCLEAR_E2E_SCALE ?? '1');
let previousMocks = [];
async function start(seed = initialSnapshot, setup) {
  await browser.refresh();
  const mocks = await registerRenderer(seed, previousMocks, setup);
  previousMocks = Object.values(mocks);
  return mocks;
}
const itemId = (i) => `20000000-0000-4000-8000-${String(i).padStart(12, '0')}`;
const opId = (i) => `30000000-0000-4000-8000-${String(i).padStart(12, '0')}`;
function sampleQueue() {
  const titles = [
    'The coast at dawn',
    'Designing a quieter workspace',
    'Piano session No. 4',
    'Walking Kyoto at night',
    'Color and light'
  ];
  const queue = titles.map((title, i) => ({
    ...queueItem(itemId(i), { ...video, title }),
    quality: i === 2 ? '720p' : '1080p',
    state: i < 2 ? 'running' : i === 4 ? 'completed' : 'inert',
    latestOperationId: i < 2 || i === 4 ? opId(i) : null
  }));
  return {
    ...structuredClone(initialSnapshot),
    queue,
    operations: [
      operation(opId(0), 'download', 'running', {
        queueItemId: itemId(0),
        progress: 62,
        phase: 'download'
      }),
      operation(opId(1), 'download', 'running', {
        queueItemId: itemId(1),
        progress: 100,
        phase: 'postprocess'
      }),
      operation(opId(4), 'download', 'completed', {
        queueItemId: itemId(4),
        publishedOutput: { path: 'C:\\fixture-output\\Color and light.mp4', recordedAtMs: 1 }
      })
    ]
  };
}
async function capture(name) {
  if (process.env.NUCLEAR_VISUAL_OUTPUT_DIRECTORY) {
    await browser.saveScreenshot(
      path.join(process.env.NUCLEAR_VISUAL_OUTPUT_DIRECTORY, `${name}.png`)
    );
  }
}
async function noOverflow() {
  const dimensions = await browser.execute(() => {
    const queue = document.querySelector('.queue');
    return {
      body: document.documentElement.scrollWidth,
      viewport: innerWidth,
      queue: queue.scrollWidth,
      queueViewport: queue.clientWidth
    };
  });
  assert.ok(dimensions.body <= dimensions.viewport, JSON.stringify(dimensions));
  assert.ok(dimensions.queue <= dimensions.queueViewport + 1, JSON.stringify(dimensions));
}

describe('Clarity UI', () => {
  it('keeps focus on each side of the URL and Add link seam without moving either control', async () => {
    await start();
    const input = await $('#video-url');
    const submit = await $('.url-bar .primary');
    await submit.waitForEnabled();
    const bounds = () =>
      browser.execute(() => {
        const box = (selector) => {
          const element = document.querySelector(selector);
          const { left, top, right, bottom } = element.getBoundingClientRect();
          const style = getComputedStyle(element);
          const width = style.outlineStyle === 'none' ? 0 : parseFloat(style.outlineWidth);
          return {
            rect: [left, top, right, bottom],
            width,
            reach: width + parseFloat(style.outlineOffset)
          };
        };
        return { field: box('.url-input-wrap'), action: box('.url-bar .primary') };
      });
    const before = await bounds();
    await input.click();
    await expect(input).toBeFocused();
    const typing = await bounds();
    await browser.keys('Tab');
    await expect(submit).toBeFocused();
    const tabbed = await bounds();
    for (const current of [typing, tabbed]) {
      assert.deepEqual(current.field.rect, before.field.rect);
      assert.deepEqual(current.action.rect, before.action.rect);
      assert.equal(current.field.rect[2], current.action.rect[0]);
    }
    for (const focused of [typing.field, tabbed.action]) {
      assert.ok(focused.width >= 2, 'Keyboard focus must remain visible.');
      assert.ok(focused.reach <= 0, 'The focus ring overlaps the adjacent control.');
    }
    assert.equal(typing.action.width, 0);
    assert.equal(tabbed.field.width, 0);
  });

  it('keeps search, fast transfers and rename errors inside their controls when resizing', async () => {
    await browser.setViewport({ width: 800, height: 500, devicePixelRatio: scale });
    const seed = sampleQueue();
    seed.queue[2].availableQualities = ['best'];
    await start(seed, async (mocks) => {
      await mocks.get_pulse_appearance.mockResolvedValue({
        compact: true,
        monitor: true,
        green: false,
        thumbs: true
      });
    });
    await $('.cap-fix').waitForDisplayed();
    await browser.tauri.emitEvent('download-progress', {
      download_id: opId(0),
      status: 'downloading',
      phase: 'download',
      progress: 72,
      download_progress: 72,
      conversion_progress: null,
      speed: '987.65 MiB/s',
      eta: '12:45:25',
      error: null,
      error_code: null,
      error_detail: null,
      filename: null
    });
    await expect($('.speed strong')).toHaveText(expect.stringContaining('1035.6'));
    await $('button[aria-label="Search downloads"]').click();
    await expect($('.search-bar input')).toBeFocused();
    const searchFits = await browser.execute(() => {
      const input = document.querySelector('.search-bar input');
      const ctx = document.createElement('canvas').getContext('2d');
      ctx.font = getComputedStyle(input).font;
      const ring = getComputedStyle(input.parentElement);
      return (
        ctx.measureText(input.placeholder).width <= input.clientWidth &&
        parseFloat(ring.outlineWidth) >= 2 &&
        parseFloat(ring.outlineWidth) + parseFloat(ring.outlineOffset) <= 0
      );
    });
    assert.ok(searchFits, 'The search hint and focus ring must fit inside the field.');
    await browser.keys('Escape');
    await $('.cap-fix').scrollIntoView({ block: 'center' });
    await $('button.title-button=Piano session No. 4').click();
    await expect($('.title-editor')).toBeFocused();
    await browser.keys([Key.Ctrl, 'a']);
    await browser.keys('   ');
    await browser.keys('Enter');
    await $('.filename-error').waitForDisplayed();
    const clipped = await browser.execute(() =>
      ['.speed', '.filename-error', '.cap-fix'].filter((selector) => {
        const el = document.querySelector(selector);
        const row = (
          el.closest('.queue-item') || el.closest('.pulse-meter')
        ).getBoundingClientRect();
        const box = el.getBoundingClientRect();
        return box.top < row.top || box.bottom > row.bottom || el.scrollWidth > el.clientWidth + 1;
      })
    );
    assert.deepEqual(clipped, []);
    await browser.setViewport({ width: 1920, height: 600, devicePixelRatio: scale });
    assert.ok(
      await browser.execute(() => {
        const meter = document.querySelector('.pulse-meter');
        const filters = document.querySelector('.sidebar nav').getBoundingClientRect();
        return (
          meter.scrollHeight <= meter.clientHeight + 1 &&
          meter.querySelector('.scope').getBoundingClientRect().bottom <= filters.top
        );
      }),
      'The graph must stay above the filters in wide, short windows.'
    );
  });

  it('keeps reverse keyboard focus below the sticky queue heading', async () => {
    await browser.setViewport({ width: 800, height: 500, devicePixelRatio: scale });
    const seed = sampleQueue();
    for (let i = 5; i < 10; i++) seed.queue.push(queueItem(itemId(i), video));
    await start(seed);
    await $('.queue-item:nth-child(3) input').waitForDisplayed();
    await browser.execute(() => {
      const queue = document.querySelector('.queue');
      const row = queue.querySelectorAll('.queue-item')[2];
      queue.scrollTop +=
        row.getBoundingClientRect().top -
        queue.querySelector('thead').getBoundingClientRect().bottom;
      row.querySelector('.col-check input').focus({ preventScroll: true });
    });
    await browser.keys([Key.Shift, Key.Tab]);
    await expect($('.queue-item:nth-child(2) .col-actions button')).toBeFocused();
    assert.ok(
      await browser.execute(() => {
        const top = document.querySelector('.queue thead').getBoundingClientRect().bottom;
        const focused = document.activeElement;
        const css = getComputedStyle(focused);
        return (
          focused.getBoundingClientRect().top -
            parseFloat(css.outlineOffset) -
            parseFloat(css.outlineWidth) >=
          top
        );
      }),
      'The sticky heading covered the focused control.'
    );
  });

  for (const theme of ['light', 'dark']) {
    for (const [width, height] of [
      [1340, 850],
      [800, 500]
    ]) {
      it(`cancels a waiting download and commits folder changes in ${theme} at ${width}x${height}`, async () => {
        await browser.setViewport({ width, height, devicePixelRatio: scale });
        const waiting = {
          ...queueItem(itemId(8), { ...video, title: 'Waiting fixture' }),
          state: 'queued',
          latestOperationId: opId(8)
        };
        const seed = {
          ...structuredClone(initialSnapshot),
          queue: [waiting],
          operations: [operation(opId(8), 'download', 'queued', { queueItemId: waiting.id })]
        };
        const mocks = await start(seed, async (mocks) => {
          await mocks.get_ui_theme.mockResolvedValue(theme);
        });
        await $('button[aria-label="Cancel Waiting fixture"]').click();
        await waitForMockCalls(mocks.cancel_operation, 1);
        assert.deepEqual(mocks.cancel_operation.mock.calls[0][0], { operationId: opId(8) });
        await expect($('button[aria-label="Cancel Waiting fixture"]')).toBeDisabled();
        await mocks['plugin:dialog|open'].mockResolvedValueOnce('C:\\new-output');
        const validations = mocks.validate_output_directory.mock.calls.length;
        await mocks.validate_output_directory.mockRejectedValueOnce('Folder transaction rejected');
        await $('#outdir').click();
        await waitForMockCalls(mocks.validate_output_directory, validations + 1);
        await expect($('#outdir')).toHaveAttribute('title', 'C:\\fixture-output');
        await $('.output-dir .error-text').waitForDisplayed();
        assert.ok(
          await browser.execute(() => {
            const footer = document.querySelector('.pulse-footer');
            return (
              footer.scrollHeight <= footer.clientHeight && footer.scrollWidth <= footer.clientWidth
            );
          }),
          'A rejected folder must not push controls outside the footer.'
        );
        await $('.notification-dot').waitForDisplayed();
        await mocks['plugin:dialog|open'].mockResolvedValueOnce('C:\\new-output');
        await $('#outdir').click();
        await waitForMockCalls(mocks.validate_output_directory, validations + 2);
        await expect($('#outdir')).toHaveAttribute('title', 'C:\\new-output');
        await noOverflow();
      });

      it(`uses changed cookie settings on Retry in ${theme} at ${width}x${height}`, async () => {
        await browser.setViewport({ width, height, devicePixelRatio: scale });
        const failed = {
          ...queueItem(itemId(1), video),
          state: 'failed',
          latestOperationId: opId(1)
        };
        const seed = {
          ...structuredClone(initialSnapshot),
          queue: [failed],
          operations: [
            operation(opId(1), 'download', 'failed', {
              queueItemId: failed.id,
              error: {
                code: 'http_forbidden',
                summary: 'The site refused access to the media.',
                detail: 'HTTP 403 fixture',
                correlationId: 'access-test',
                retryable: true
              }
            })
          ]
        };
        const mocks = await start(seed, async (mocks) => {
          await mocks.get_ui_theme.mockResolvedValue(theme);
        });
        await $('.settings-nav').click();
        await expect($('.notification-dot')).not.toBeExisting();
        assert.equal((await $$('.error-entry')).length, 1);
        await $('label=Use cookies for sign-in').click();
        await $('#cookie-browser').selectByAttribute('value', 'chrome');
        await expect($('.cookie-warn')).toHaveText(expect.stringContaining('decryption'));
        await $('#cookie-browser').selectByAttribute('value', 'firefox');
        await expect($('.cookie-warn')).not.toBeExisting();
        await $('#cookie-browser').scrollIntoView();
        assert.ok(
          await browser.execute(() => {
            const dialog = document.querySelector('.settings-dialog');
            const body = dialog.querySelector('.settings-body');
            body.scrollTop = body.scrollHeight;
            const close = dialog.querySelector('.modal-header button').getBoundingClientRect();
            return (
              dialog.scrollHeight <= dialog.clientHeight + 1 &&
              close.top >= dialog.getBoundingClientRect().top &&
              close.bottom <= body.getBoundingClientRect().top
            );
          }),
          'Only the Settings body should scroll when cookie controls are shown.'
        );
        await $('#cookie-browser').scrollIntoView();
        await capture(`clarity-access-${theme}-${width}`);
        await browser.keys('Escape');
        await $('button[aria-label^="Retry "]').click();
        await waitForMockCalls(mocks.enqueue_queue_items, 1);
        await mocks.update_queue_item.update();
        assert.deepEqual(mocks.update_queue_item.mock.calls[0][0], {
          itemId: failed.id,
          input: {
            cookieConfig: {
              enabled: true,
              mode: 'browser',
              browser: 'firefox',
              cookie_file: null
            }
          }
        });
        await $('.settings-nav').click();
        await $('label=Use cookies for sign-in').click();
        await browser.keys('Escape');
        await $('button[aria-label^="Retry "]').click();
        await waitForMockCalls(mocks.enqueue_queue_items, 2);
        await mocks.update_queue_item.update();
        assert.deepEqual(mocks.update_queue_item.mock.calls[1][0], {
          itemId: failed.id,
          input: { cookieConfig: null }
        });
        await noOverflow();
      });
    }
  }
  it('retains a failed draft when its virtualized row scrolls out of view and returns through a filter', async () => {
    await browser.setViewport({ width: 1340, height: 850, devicePixelRatio: scale });
    const seed = {
      ...structuredClone(initialSnapshot),
      queue: Array.from({ length: 1000 }, (_, i) =>
        queueItem(itemId(i), { ...video, title: `Virtual item ${i}` })
      )
    };
    const mocks = await start(seed);
    await mocks.update_queue_item.mockRejectedValue('The worker claimed this item');
    await browser.execute(() => {
      document.querySelector('.queue').scrollTop = 150 * 66;
    });
    const title = $('button.title-button=Virtual item 150');
    await title.waitForDisplayed();
    await title.click();
    await browser.keys('Preserved virtual draft');
    await browser.keys('Enter');
    await $('.filename-error').waitForDisplayed();
    await $('button*=Queued').click();
    await browser.waitUntil(async () => !(await $('.title-editor').isExisting()));
    await browser.execute(() => {
      document.querySelector('.queue').scrollTop = 150 * 66;
    });
    await expect($('.title-editor')).toHaveValue('Preserved virtual draft');
    assert.ok(
      (await $$('tr.queue-item')).length < 40,
      'The live table must still virtualize the queue.'
    );
    await mocks.update_queue_item.mockResolvedValue(null);
    await browser.keys('Enter');
    await expect($('.title-editor')).not.toBeExisting();
    assert.ok(mocks.update_queue_item.mock.calls.every(([args]) => args.itemId === itemId(150)));
    await $('button[aria-label="Search downloads"]').click();
    await $('input[aria-label="Search downloads"]').setValue('Virtual item 999');
    await expect($('.queue')).toHaveAttribute('data-queue-count', '1');
    await $('button.title-button=Virtual item 999').click();
    await expect($('.title-editor')).toBeFocused();
    await browser.keys('Escape');
  });
  for (const theme of ['light', 'dark']) {
    for (const [width, height] of [
      [1340, 850],
      [800, 500]
    ]) {
      it(`edits ready and waiting filenames with a single pointer click in ${theme} at ${width}x${height}`, async () => {
        await browser.setViewport({ width, height, devicePixelRatio: scale });
        const seed = sampleQueue();
        seed.queue[3].state = 'queued';
        seed.queue[3].latestOperationId = opId(3);
        seed.operations.push(operation(opId(3), 'download', 'queued', { queueItemId: itemId(3) }));
        const mocks = await start(seed, async (mocks) => {
          await mocks.get_ui_theme.mockResolvedValue(theme);
        });
        for (const [index, title] of [
          [2, 'Piano session No. 4'],
          [3, 'Walking Kyoto at night']
        ]) {
          await $(`button.title-button=${title}`).click();
          await $('.title-editor').waitForDisplayed();
          const selection = await browser.execute(() => ({
            focused: document.activeElement?.classList.contains('title-editor'),
            start: document.activeElement?.selectionStart,
            end: document.activeElement?.selectionEnd,
            value: document.activeElement?.value
          }));
          assert.deepEqual(selection, { focused: true, start: 0, end: title.length, value: title });
          await browser.keys(`Renamed ${index}`);
          await capture(`rename-${theme}-${width}-${index}`);
          if (index === 2) await browser.keys('Enter');
          else await $('h1').click();
          await waitForMockCalls(mocks.update_queue_item, index - 1);
          assert.deepEqual(mocks.update_queue_item.mock.calls[index - 2][0], {
            itemId: itemId(index),
            input: { filenameOverride: `Renamed ${index}` }
          });
          await expect($('.title-editor')).not.toBeExisting();
        }
        await $('button.title-button=Piano session No. 4').click();
        await browser.keys('Discarded draft');
        await browser.keys('Escape');
        await expect($('.title-editor')).not.toBeExisting();
        assert.equal(mocks.update_queue_item.mock.calls.length, 2);
        await noOverflow();
      });
    }
  }
  it('renders both themes at desktop and minimum size, with working filters and search', async () => {
    await browser.setViewport({ width: 1340, height: 850, devicePixelRatio: scale });
    const mocks = await start(sampleQueue());
    await capture('clarity-light');
    await noOverflow();
    await $('.settings-nav').click();
    await $('button=Dark').click();
    await waitForMockCalls(mocks.set_ui_theme, 1);
    assert.deepEqual(mocks.set_ui_theme.mock.calls[0][0], { theme: 'dark' });
    await expect($('html')).toHaveAttribute('data-theme', 'dark');
    await capture('clarity-settings-dark');
    await browser.keys('Escape');
    await capture('clarity-dark');
    await $('button*=Completed').click();
    assert.equal((await $$('tr.queue-item')).length, 1);
    await $('button[aria-label="Show Color and light in folder"]').click();
    await waitForMockCalls(mocks.reveal_download, 1);
    assert.deepEqual(mocks.reveal_download.mock.calls[0][0], { itemId: itemId(4) });
    await $('button*=Queued').click();
    await $('button=Select all').click();
    await $('button=Download selected').click();
    await waitForMockCalls(mocks.enqueue_queue_items, 1);
    assert.deepEqual(mocks.enqueue_queue_items.mock.calls[0][0].itemIds, [itemId(2), itemId(3)]);
    await $('button*=All downloads').click();
    await $('button[aria-label="Search downloads"]').click();
    await $('input[aria-label="Search downloads"]').setValue('piano');
    await expect($('.queue')).toHaveAttribute('data-queue-count', '1');
    await browser.keys('Escape');
    await expect($('.queue')).toHaveAttribute('data-queue-count', '5');
    await browser.setViewport({ width: 800, height: 500, devicePixelRatio: scale });
    await noOverflow();
    await capture('clarity-dark-small');
    await $('.settings-nav').click();
    await $('button=Light').click();
    await expect($('html')).toHaveAttribute('data-theme', 'light');
    await capture('clarity-settings-light-small');
    await browser.keys('Escape');
    await noOverflow();
    await capture('clarity-light-small');
  });

  it('keeps errors out of the main UI and automatically clears and renews the Settings dot', async () => {
    await browser.setViewport({ width: 1340, height: 850, devicePixelRatio: scale });
    const mocks = await start();
    await mocks.begin_inspection.mockRejectedValueOnce(
      'Detailed failure: extractor_fixture_code_77'
    );
    await $('#video-url').setValue(video.url);
    await $('button=Add link').click();
    await $('.notification-dot').waitForDisplayed();
    await expect($('.error-notice')).toHaveText(
      expect.stringContaining('An error occurred. Check Settings')
    );
    assert.ok(!(await $('main').getText()).includes('extractor_fixture_code_77'));
    await capture('clarity-error-notification');
    await $('.settings-nav').click();
    await expect($('.notification-dot')).not.toBeExisting();
    await $('.error-entry summary').click();
    await expect($('.error-history')).toHaveText(
      expect.stringContaining('extractor_fixture_code_77')
    );
    await capture('clarity-errors-settings');
    await browser.keys('Escape');
    await expect($('.notification-dot')).not.toBeExisting();
    await mocks.begin_inspection.mockRejectedValueOnce('Second detailed failure');
    await $('button=Add link').click();
    await $('.notification-dot').waitForDisplayed();
    await $('.settings-nav').click();
    await expect($('.notification-dot')).not.toBeExisting();
    assert.equal((await $$('.error-entry')).length, 2);
    await browser.keys('Escape');
  });

  it('restores a saved dark theme and rolls back failed preference writes', async () => {
    const mocks = await start(initialSnapshot, async (mocks) => {
      await mocks.get_ui_theme.mockResolvedValue('dark');
    });
    await expect($('html')).toHaveAttribute('data-theme', 'dark');
    await $('.settings-nav').click();
    await mocks.set_ui_theme.mockRejectedValueOnce('Preference write was rejected');
    await $('button=Light').click();
    await waitForMockCalls(mocks.set_ui_theme, 1);
    await expect($('html')).toHaveAttribute('data-theme', 'dark');
    await expect($('.settings-dialog')).toHaveText(
      expect.stringContaining('Preference write was rejected')
    );
    await expect($('.notification-dot')).not.toBeExisting();
    await browser.keys('Escape');
    await capture('clarity-empty-dark');
  });
});
