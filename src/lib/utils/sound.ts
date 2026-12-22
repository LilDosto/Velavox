/**
 * veilanon — legacy sound helpers.
 *
 * These names are kept for existing callers (notification settings previews,
 * `notifyCallJoin` / `notifyCallLeave`), but every one of them now delegates to
 * the soft, warm {@link soundEngine}. No harsh beeps are synthesized here any
 * more, and the engine's own enable flag / volume / output-device routing apply.
 *
 * Nothing else may suppress these cues: streamer mode and DND used to swallow
 * them before the engine was ever reached, which made SFX look dead.
 */

import { playSound, type SoundEvent } from '$lib/utils/soundEngine';

function delegate(event: SoundEvent, volume: number) {
  playSound(event, { volume });
}

/** Incoming message — soft E5→B5 double bloop. */
export function playMessageSound(volume = 0.4) {
  delegate('message', volume);
}

/** Mention / DM — same warm bloop, a touch louder. */
export function playMentionSound(volume = 0.5) {
  delegate('message', volume);
}

/** Friend request — bright three-note rise (the 3-note sibling of `join`). */
export function playFriendRequestSound(volume = 0.45) {
  delegate('streamStart', volume);
}

/** Voice channel joined — warm rising D5→A5. */
export function playCallJoinSound(volume = 0.35) {
  delegate('join', volume);
}

/** Voice channel left — soft falling A4→D4. */
export function playCallLeaveSound(volume = 0.3) {
  delegate('leave', volume);
}
