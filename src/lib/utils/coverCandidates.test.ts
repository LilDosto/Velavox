import { describe, expect, it } from 'vitest';
import { coverCandidates } from './coverCandidates';

describe('coverCandidates', () => {
  it('orders local cover first and de-duplicates', () => {
    const candidates = coverCandidates('/game-covers/minecraft.svg', 'Minecraft');
    expect(candidates).toEqual(['/game-covers/minecraft.svg']);
  });

  it('falls back to the stored URL when no local cover exists and never guesses library_600x900 from header.jpg', () => {
    expect(
      coverCandidates(
        'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/header.jpg',
        'Back 4 Blood',
      ),
    ).toEqual([
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/header.jpg',
    ]);
  });

  it('appends Steam header.jpg fallback when a library_600x900 vertical capsule URL 404s', () => {
    const candidates = coverCandidates(
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/library_600x900.jpg',
      'Back 4 Blood',
    );
    expect(candidates).toEqual([
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/library_600x900.jpg',
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/header.jpg',
    ]);
  });

  it('appends Steam header.jpg fallback for hashed library_capsule_2x URLs too', () => {
    const candidates = coverCandidates(
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/abc123/library_capsule_2x.jpg',
      'Back 4 Blood',
    );
    expect(candidates).toEqual([
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/abc123/library_capsule_2x.jpg',
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/header.jpg',
    ]);
  });

  it('keeps the verified Back 4 Blood capsule and a header fallback after history backfill', () => {
    const capsule = 'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/library_600x900_2x.jpg?t=1793901590';
    expect(coverCandidates(capsule, 'back4blood')).toEqual([
      capsule,
      'https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/924970/header.jpg',
    ]);
  });
});
