import { describe, expect, it } from 'vitest';
import { isGifOrDirectMediaUrl } from './mediaUrl';

describe('isGifOrDirectMediaUrl', () => {
  it('blocks GIF providers and direct media', () => {
    for (const url of [
      'https://media.giphy.com/media/abc/giphy.gif?cid=123',
      'https://i.giphy.com/abc.webp',
      'https://c.tenor.com/abc/animation.gif',
      'https://media.tenor.com/abc.mp4',
      'https://cdn.klipy.com/abc.gif?x=1',
      'https://example.com/image.png?size=large',
      'https://example.com/clip.webm#t=1',
    ]) expect(isGifOrDirectMediaUrl(url), url).toBe(true);
  });
  it('keeps normal links previewable', () => {
    for (const url of ['https://github.com/a/b', 'https://youtu.be/PpojKEO9RU0', 'https://example.com/article']) {
      expect(isGifOrDirectMediaUrl(url), url).toBe(false);
    }
  });
});
