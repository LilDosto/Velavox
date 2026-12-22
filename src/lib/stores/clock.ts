import { readable } from 'svelte/store';

/**
 * Shared 1-second Unix timestamp (seconds) ticker.
 * Starts a single interval ONLY while at least one subscriber is active,
 * and clears it automatically when the last subscriber unsubscribes.
 */
export const clockSeconds = readable<number>(Math.floor(Date.now() / 1000), (set) => {
  set(Math.floor(Date.now() / 1000));
  const timer = setInterval(() => {
    set(Math.floor(Date.now() / 1000));
  }, 1000);

  return () => {
    clearInterval(timer);
  };
});
