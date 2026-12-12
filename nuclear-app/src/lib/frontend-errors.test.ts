import { describe, expect, it } from 'vitest';
import { downloadFailureDetail, normalizeDownloadError } from './frontend-errors';

describe('legacy downloader error presentation', () => {
  it('preserves typed backend guidance and its safe diagnostic detail', () => {
    const detail = downloadFailureDetail({
      code: 'cookie_decryption_failed',
      summary: 'Windows could not decrypt cookies from the selected browser.',
      detail: 'ERROR: Failed to decrypt with DPAPI. See [url]',
      correlationId: 'attempt-1'
    });
    expect(detail).toContain('(cookie_decryption_failed)');
    expect(detail).toContain('DPAPI');
    expect(detail).toContain('Correlation ID: attempt-1');
    expect(detail).not.toContain('locked');
  });
  it('distinguishes decryption from a locked database', () => {
    const decryption = normalizeDownloadError('ERROR: Failed to decrypt with DPAPI.');
    expect(decryption).toContain('decrypt');
    expect(decryption).toContain('Firefox');
    expect(decryption).not.toContain('Close your browser');
    expect(normalizeDownloadError('ERROR: Could not copy Chrome cookie database')).toContain(
      'Close'
    );
  });

  it('does not turn a named cookie flag or expired cookies into a database lock', () => {
    expect(
      normalizeDownloadError('cookies are no longer valid; use --cookies-from-browser')
    ).toContain('rejected');
    expect(
      normalizeDownloadError('Browser profile not found for --cookies-from-browser')
    ).not.toContain('locked');
  });

  it('does not describe an age restriction as bot verification', () => {
    expect(normalizeDownloadError('Sign in to confirm your age')).toContain('account');
  });
});
