import { describe, expect, it } from 'vitest';
import { coverCandidates } from './coverCandidates';

describe('coverCandidates', () => {
  it('orders local cover first and de-duplicates', () => {
    const candidates = coverCandidates('/game-covers/minecraft.svg', 'Minecraft');
    expect(candidates).toEqual(['/game-covers/minecraft.svg']);
  });

  it('falls back to the stored URL when no local cover exists', () => {
    expect(coverCandidates('https://cdn.example/header.jpg', 'How to Fish')).toEqual([
      'https://cdn.example/header.jpg',
    ]);
  });

  it('never re-derives the library_600x900.jpg guess', () => {
    const candidates = coverCandidates(
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/library_600x900.jpg',
      'How to Fish',
    );
    expect(candidates).toEqual([
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/4001890/library_600x900.jpg',
    ]);
  });
});
