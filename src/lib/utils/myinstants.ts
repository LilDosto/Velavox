/** MyInstants sounds via the Tauri Rust bridge (VPS cache + direct scrape fallback). */
import { invoke } from '@tauri-apps/api/core';

export interface MyInstantsSound {
  id: string;
  name: string;
  url: string;
  slug?: string;
}

type Endpoint = 'trending' | 'best' | 'search';

function get(endpoint: Endpoint, query: string, page = 1): Promise<MyInstantsSound[]> {
  return invoke<MyInstantsSound[]>('fetch_myinstants', {
    endpoint,
    query,
    page,
  });
}

export function fetchTrending(page = 1): Promise<MyInstantsSound[]> {
  return get('trending', 'tr', page);
}

export function fetchBest(page = 1): Promise<MyInstantsSound[]> {
  return get('best', 'tr', page);
}

export function searchSounds(query: string, page = 1): Promise<MyInstantsSound[]> {
  return get('search', query, page);
}
