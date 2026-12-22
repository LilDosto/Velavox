import { describe, expect, it } from 'vitest';
import { localGameCover } from './gameCovers';

describe('localGameCover', () => {
  it('maps Minecraft case-insensitively and leaves other games alone', () => {
    expect(localGameCover('Minecraft')).toBe('/game-covers/minecraft.svg');
    expect(localGameCover(' minecraft ')).toBe('/game-covers/minecraft.svg');
    expect(localGameCover('Stardew Valley')).toBeNull();
    expect(localGameCover('Minecraft', 'music')).toBeNull();
  });
});
