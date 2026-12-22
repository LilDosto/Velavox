import { describe, expect, it } from 'vitest';
import {
  formatDurationHoursMinutes,
  getBadgeProgress,
  getCategoryTooltipStats,
  getVisibleActivityBadges,
} from './activityBadges';

const H = 3600;

describe('activityBadges', () => {
  it('formats total hours and minutes cleanly in Turkish', () => {
    expect(formatDurationHoursMinutes(0)).toBe('0 sa 0 dk');
    expect(formatDurationHoursMinutes(59)).toBe('0 sa 0 dk');
    expect(formatDurationHoursMinutes(2700)).toBe('0 sa 45 dk');
    expect(formatDurationHoursMinutes(5 * H)).toBe('5 sa 0 dk');
    expect(formatDurationHoursMinutes(64 * H + 20 * 60)).toBe('64 sa 20 dk');
  });

  it('unlocks exact 5, 10, 20, 50, 75 and 100 hour tiers for game and music independently', () => {
    expect(getBadgeProgress('game', 0).current).toBeNull();
    expect(getBadgeProgress('game', 4.99 * H).current).toBeNull();
    expect(getBadgeProgress('game', 4.99 * H).next?.hours).toBe(5);

    expect(getBadgeProgress('game', 5 * H).current?.title).toBe('Çaylak Oyuncu');
    expect(getBadgeProgress('music', 5 * H).current?.title).toBe('Dinleyici');

    expect(getBadgeProgress('game', 10 * H).current?.title).toBe('Düzenli Oyuncu');
    expect(getBadgeProgress('music', 10 * H).current?.title).toBe('Ritim Tutkunu');

    expect(getBadgeProgress('game', 20 * H).current?.title).toBe('Deneyimli');
    expect(getBadgeProgress('music', 20 * H).current?.title).toBe('Meloman');

    const vet = getBadgeProgress('game', 50 * H);
    expect(vet.current?.title).toBe('Veteran');
    expect(vet.current?.glow).toBe(true);
    expect(getBadgeProgress('music', 50 * H).current?.title).toBe('Odyofil');

    expect(getBadgeProgress('game', 75 * H).current?.title).toBe('Usta');
    expect(getBadgeProgress('music', 75 * H).current?.title).toBe('Ses Efsanesi');

    const legend = getBadgeProgress('game', 100 * H);
    expect(legend.current?.title).toBe('Efsane');
    expect(legend.current?.holographic).toBe(true);
    expect(legend.next).toBeNull();
    expect(legend.progressPct).toBe(100);

    const immortal = getBadgeProgress('music', 140 * H);
    expect(immortal.current?.title).toBe('Ölümsüz Ritim');
    expect(immortal.progressPct).toBe(100);
  });

  it('hides badges when showActivityBadges is false or user is a bot, unless ignoreVisibility is set', () => {
    const hidden = getVisibleActivityBadges({
      totalGameSeconds: 60 * H,
      totalMusicSeconds: 30 * H,
      showActivityBadges: false,
      isBot: false,
    });
    expect(hidden.visible).toBe(false);
    expect(hidden.hasAny).toBe(false);
    expect(hidden.game).toBeNull();
    expect(hidden.music).toBeNull();

    const selfPreview = getVisibleActivityBadges({
      totalGameSeconds: 60 * H,
      totalMusicSeconds: 30 * H,
      showActivityBadges: false,
      isBot: false,
      ignoreVisibility: true,
    });
    expect(selfPreview.visible).toBe(true);
    expect(selfPreview.hasAny).toBe(true);
    expect(selfPreview.game?.current?.title).toBe('Veteran');
    expect(selfPreview.music?.current?.title).toBe('Meloman');

    const bot = getVisibleActivityBadges({
      totalGameSeconds: 200 * H,
      totalMusicSeconds: 200 * H,
      showActivityBadges: true,
      isBot: true,
      ignoreVisibility: true,
    });
    expect(bot.visible).toBe(false);
    expect(bot.hasAny).toBe(false);
    expect(bot.totalGameSeconds).toBe(0);
  });

  it('builds category-specific hover tooltip rows without cross-leaking game and music stats', () => {
    const gameStats = getCategoryTooltipStats({
      kind: 'game',
      totalGameSeconds: 24 * H + 2 * 60,
      totalMusicSeconds: 99 * H,
      uniqueGamesCount: 12,
      uniqueArtistsCount: 44,
    });
    expect(gameStats).toEqual({
      durationLabel: 'Oyun Süresi',
      durationValue: '24 sa 2 dk',
      discoveryLabel: 'Keşfedilen Oyun',
      discoveryValue: '12 oyun',
    });

    const musicStats = getCategoryTooltipStats({
      kind: 'music',
      totalGameSeconds: 24 * H,
      totalMusicSeconds: 18 * H + 15 * 60,
      uniqueGamesCount: 12,
      uniqueArtistsCount: -3,
    });
    expect(musicStats).toEqual({
      durationLabel: 'Dinleme Süresi',
      durationValue: '18 sa 15 dk',
      discoveryLabel: 'Dinlenen Sanatçı',
      discoveryValue: '0 sanatçı',
    });
  });
});
