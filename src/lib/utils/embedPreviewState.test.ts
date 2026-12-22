import { describe, expect, it, vi } from 'vitest';
import { EmbedPreviewCoordinator } from './embedPreviewState';
import type { EmbedResult } from '$lib/api/tauri';

describe('EmbedPreviewCoordinator', () => {
  it('caches empty/negative results so un-previewable links never spin again', async () => {
    const coord = new EmbedPreviewCoordinator();
    const driveUrl = 'https://drive.google.com/drive/folders/abc123';
    const fetcher = vi.fn(async (): Promise<EmbedResult> => ({
      kind: 'web',
      url: driveUrl,
      title: '',
      start: 0,
      blocked: false,
      empty: true,
    }));

    const first = await coord.resolve(driveUrl, fetcher, 2000);
    expect(first).toBeNull();
    expect(coord.hasInflight(driveUrl)).toBe(false);
    expect(fetcher).toHaveBeenCalledTimes(1);

    // Second call hits negative cache immediately without calling fetcher
    const second = await coord.resolve(driveUrl, fetcher, 2000);
    expect(second).toBeNull();
    expect(fetcher).toHaveBeenCalledTimes(1);
  });

  it('cleans up inflight and caches negative entry on timeout or error without hanging', async () => {
    const coord = new EmbedPreviewCoordinator();
    const slowUrl = 'https://drive.google.com/drive/folders/hanging';
    const slowFetcher = vi.fn(
      () => new Promise<EmbedResult>(() => { /* intentionally never resolves */ }),
    );

    const res = await coord.resolve(slowUrl, slowFetcher, 25);
    expect(res).toBeNull();
    expect(coord.hasInflight(slowUrl)).toBe(false);
    expect(coord.getCached(slowUrl)).toEqual({ hit: true, embed: null });
  });

  it('deduplicates concurrent requests for the same URL', async () => {
    const coord = new EmbedPreviewCoordinator();
    const url = 'https://example.com/article';
    const fetcher = vi.fn(async (): Promise<EmbedResult> => ({
      kind: 'web',
      url,
      title: 'Example Article',
      start: 0,
      blocked: false,
      empty: false,
    }));

    const [a, b] = await Promise.all([
      coord.resolve(url, fetcher, 2000),
      coord.resolve(url, fetcher, 2000),
    ]);
    expect(fetcher).toHaveBeenCalledTimes(1);
    expect(a?.title).toBe('Example Article');
    expect(b?.title).toBe('Example Article');
  });
});
