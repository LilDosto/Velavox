/**
 * Velavox — tek tıkla çeviri ve Steam/AniList zengin medya kartı IPC sarmalayıcıları.
 * Rust tarafı `#[serde(rename_all = "camelCase")]` ile serileştirir; alan adları birebir eşleşir.
 */
import { invoke } from '@tauri-apps/api/core';

export interface TranslateResult {
  translatedText: string;
  sourceLang: string;
  provider: string;
  sameLanguage?: boolean;
}

export interface MediaCard {
  kind: string;
  title: string;
  coverUrl: string | null;
  url: string;
  score: number | null;
  badge: string | null;
  genres: string[];
  summary: string | null;
}

/** Hedef dil verilmezse Rust `tl=tr` varsayar. */
export function translateText(text: string, target?: string): Promise<TranslateResult> {
  return invoke<TranslateResult>('translate_text', { text, target: target ?? null });
}

/** Yalnızca Steam uygulama ve AniList anime/manga bağlantılarını destekler. */
export function fetchMediaCard(url: string): Promise<MediaCard> {
  return invoke<MediaCard>('fetch_media_card', { url });
}
