import { describe, expect, it } from 'vitest';
import { asEmbed } from './api';

describe('asEmbed URL sanitization', () => {
  it('drops non-http/https schemes across author, icon, thumbnail, and image URLs', () => {
    const embed = asEmbed({
      title: 'Bilgi',
      author: {
        name: 'Bot',
        url: 'javascript:alert(1)',
        icon_url: 'data:image/svg+xml;base64,PHN2Zz4=',
      },
      thumbnail: 'file:///C:/Windows/win.ini',
      image: 'vbscript:msgbox(1)',
    });

    expect(embed).not.toBeNull();
    expect(embed?.authorName).toBe('Bot');
    expect(embed?.authorUrl).toBeNull();
    expect(embed?.authorIcon).toBeNull();
    expect(embed?.thumbnail).toBeNull();
    expect(embed?.image).toBeNull();
  });

  it('preserves valid http and https URLs', () => {
    const embed = asEmbed({
      title: 'Duyuru',
      author: {
        name: 'Bot',
        url: 'https://ttmadethat.shop/docs',
        icon_url: 'https://ttmadethat.shop/icon.png',
      },
      thumbnail: 'http://example.com/thumb.png',
      image: 'https://example.com/banner.webp',
    });

    expect(embed).not.toBeNull();
    expect(embed?.authorUrl).toBe('https://ttmadethat.shop/docs');
    expect(embed?.authorIcon).toBe('https://ttmadethat.shop/icon.png');
    expect(embed?.thumbnail).toBe('http://example.com/thumb.png');
    expect(embed?.image).toBe('https://example.com/banner.webp');
  });
});
