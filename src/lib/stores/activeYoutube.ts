import { writable } from 'svelte/store';

/** Only one in-chat YouTube player may be active at a time. */
export const activeYouTubeVideo = writable<string | null>(null);
