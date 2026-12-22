/**
 * Favori GIF'ler — localStorage'da (ldchat_favorite_gifs) JSON olarak saklanır.
 * Depo ilk kullanımda (ensureGifFavoritesLoaded) tembel olarak doldurulur.
 */
import { get, writable } from 'svelte/store';
import type { GiphyGif } from '$lib/utils/giphy';

export const GIF_FAVORITES_STORAGE_KEY = 'ldchat_favorite_gifs';

const MAX_FAVORITES = 200;

function hasStorage(): boolean {
  return typeof localStorage !== 'undefined';
}

function isGiphyGif(value: unknown): value is GiphyGif {
  if (!value || typeof value !== 'object') return false;
  const gif = value as Partial<GiphyGif>;
  return (
    typeof gif.id === 'string' &&
    typeof gif.previewUrl === 'string' &&
    typeof gif.fullUrl === 'string'
  );
}

function readStorage(): GiphyGif[] {
  if (!hasStorage()) return [];
  try {
    const raw = localStorage.getItem(GIF_FAVORITES_STORAGE_KEY);
    if (!raw) return [];
    const parsed: unknown = JSON.parse(raw);
    if (!Array.isArray(parsed)) return [];
    return parsed.filter(isGiphyGif).map((gif) => ({
      id: gif.id,
      title: typeof gif.title === 'string' ? gif.title : '',
      previewUrl: gif.previewUrl,
      fullUrl: gif.fullUrl,
      width: Number(gif.width) || 0,
      height: Number(gif.height) || 0,
      fixedWidthUrl: gif.fixedWidthUrl,
      fixedWidthSmallUrl: gif.fixedWidthSmallUrl,
      originalUrl: gif.originalUrl,
      downsizedMediumUrl: gif.downsizedMediumUrl,
    }));
  } catch {
    return [];
  }
}

function writeStorage(list: GiphyGif[]): void {
  if (!hasStorage()) return;
  try {
    localStorage.setItem(GIF_FAVORITES_STORAGE_KEY, JSON.stringify(list));
  } catch {
    // Kota / gizli mod hatalarını yut — favoriler oturum içinde çalışmaya devam eder.
  }
}

export const gifFavorites = writable<GiphyGif[]>([]);

let loaded = false;

/** Depoyu localStorage'dan ilk kullanımda bir kez doldurur. */
export function ensureGifFavoritesLoaded(): void {
  if (loaded) return;
  loaded = true;
  gifFavorites.set(readStorage());
}

export function isGifFavorite(id: string): boolean {
  ensureGifFavoritesLoaded();
  return get(gifFavorites).some((gif) => gif.id === id);
}

export function toggleGifFavorite(gif: GiphyGif): void {
  ensureGifFavoritesLoaded();
  gifFavorites.update((list) => {
    const exists = list.some((item) => item.id === gif.id);
    const next = exists
      ? list.filter((item) => item.id !== gif.id)
      : [gif, ...list].slice(0, MAX_FAVORITES);
    writeStorage(next);
    return next;
  });
}
