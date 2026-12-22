import { writable, get } from 'svelte/store';

export interface MediaDeviceLists {
  inputs: MediaDeviceInfo[];
  outputs: MediaDeviceInfo[];
  cameras: MediaDeviceInfo[];
  loaded: boolean;
}

const initial: MediaDeviceLists = { inputs: [], outputs: [], cameras: [], loaded: false };
const store = writable<MediaDeviceLists>(initial);

let acquired = 0;
let bound = false;

function deviceChangeHandler() {
  void refreshMediaDevices();
}

export async function refreshMediaDevices(): Promise<void> {
  if (typeof navigator === 'undefined' || !navigator.mediaDevices?.enumerateDevices) {
    store.update((s) => ({ ...s, loaded: true }));
    return;
  }
  try {
    const devices = await navigator.mediaDevices.enumerateDevices();
    store.set({
      inputs: devices.filter((d) => d.kind === 'audioinput'),
      outputs: devices.filter((d) => d.kind === 'audiooutput'),
      cameras: devices.filter((d) => d.kind === 'videoinput'),
      loaded: true,
    });
  } catch {
    store.update((s) => ({ ...s, loaded: true }));
  }
}

/**
 * Reference-counted `devicechange` listener. Call on component mount and invoke
 * the returned function on destroy; the list is refreshed on first acquire.
 */
export function acquireMediaDevices(): () => void {
  acquired += 1;
  if (typeof navigator !== 'undefined' && navigator.mediaDevices && !bound) {
    navigator.mediaDevices.addEventListener?.('devicechange', deviceChangeHandler);
    bound = true;
  }
  if (!get(store).loaded) void refreshMediaDevices();

  return () => {
    acquired = Math.max(0, acquired - 1);
    if (acquired === 0 && bound && typeof navigator !== 'undefined' && navigator.mediaDevices) {
      navigator.mediaDevices.removeEventListener?.('devicechange', deviceChangeHandler);
      bound = false;
    }
  };
}

export const mediaDevicesStore = {
  subscribe: store.subscribe,
  refresh: refreshMediaDevices,
};

export function deviceLabel(device: MediaDeviceInfo, fallbackIndex: number): string {
  const label = device.label?.trim();
  if (label) return label;
  return `Cihaz ${fallbackIndex + 1}`;
}
