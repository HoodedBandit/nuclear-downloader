import assert from 'node:assert/strict';
import { assertInterruptedQueueRow } from './helpers.mjs';

describe('installed application process restart', () => {
  it('restores the backend-owned queue journal in a new process', async () => {
    const expectedTitle = process.env.NUCLEAR_E2E_RESTART_TITLE;
    assert.ok(expectedTitle, 'NUCLEAR_E2E_RESTART_TITLE is required.');

    await $('h1').waitForDisplayed();
    let restoredRow;
    await browser.waitUntil(
      async () => {
        const rows = await $$('tr.queue-item');
        for (const row of rows) {
          if ((await row.getText()).includes(expectedTitle)) {
            restoredRow = row;
            return true;
          }
        }
        return false;
      },
      {
        timeout: 30_000,
        timeoutMsg: `Persisted queue item ${expectedTitle} did not return after process restart.`
      }
    );
    await restoredRow.scrollIntoView({ block: 'center' });
    await assertInterruptedQueueRow(restoredRow);
  });
});
