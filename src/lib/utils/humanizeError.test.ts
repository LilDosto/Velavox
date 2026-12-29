import { describe, expect, it, vi } from 'vitest';
import { humanizeMediaError, type MediaErrorContext } from './humanizeError';

describe('humanizeMediaError (K8)', () => {
  it('sanitizes 15+ raw COM/WinRT/MFT/WASAPI/WGC/DOMException errors into actionable Turkish and logs raw error', () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});

    const cases: Array<{ err: unknown; ctx: MediaErrorContext; mustMatch: RegExp }> = [
      { err: 'VideoProcessorBlt failed: 0x887A0005', ctx: 'screen', mustMatch: /sürücüsü sıfırlandı/i },
      { err: 'DXGI_ERROR_DEVICE_RESET', ctx: 'screen', mustMatch: /sürücüsü sıfırlandı/i },
      { err: 'E_ACCESSDENIED (0x80070005)', ctx: 'screen', mustMatch: /yönetici haklarıyla/i },
      { err: 'E_ACCESSDENIED (0x80070005)', ctx: 'picker', mustMatch: /Ekranlar/i },
      { err: { name: 'NotAllowedError', message: 'Permission denied' }, ctx: 'camera', mustMatch: /Kamera izni/i },
      { err: { name: 'PermissionDeniedError', message: 'Permission denied' }, ctx: 'screen', mustMatch: /Ekran paylaşımı izni/i },
      { err: { name: 'SecurityError', message: 'Not allowed' }, ctx: 'audio', mustMatch: /Mikrofon izni/i },
      { err: { name: 'NotFoundError', message: 'Requested device not found' }, ctx: 'camera', mustMatch: /Kamera bulunamadı/i },
      { err: { name: 'DevicesNotFoundError', message: 'not found' }, ctx: 'audio', mustMatch: /Mikrofon.*bulunamadı/i },
      { err: { name: 'NotReadableError', message: 'Could not start video source' }, ctx: 'camera', mustMatch: /başka bir uygulama/i },
      { err: { name: 'TrackStartError', message: 'failed' }, ctx: 'camera', mustMatch: /başka bir uygulama/i },
      { err: { name: 'AbortError', message: 'aborted' }, ctx: 'camera', mustMatch: /başka bir uygulama/i },
      { err: { name: 'OverconstrainedError', message: 'constraints' }, ctx: 'camera', mustMatch: /çözünürlüğü desteklemiyor/i },
      { err: 'MFTEnumEx failed: 0xC00D36E5', ctx: 'screen', mustMatch: /kodlayıcısı başlatılamadı/i },
      { err: 'ProcessInput(async) failed: 0x80004005', ctx: 'screen', mustMatch: /kodlayıcısı başlatılamadı/i },
      { err: 'IAudioClient::Initialize failed: 0x88890004', ctx: 'screen', mustMatch: /sesi yakalanamadı/i },
      { err: 'CreateForWindow failed: E_INVALIDARG', ctx: 'screen', mustMatch: /yakalanamadı/i },
      { err: 'LiveKit publish_track timed out', ctx: 'screen', mustMatch: /sunucusuna bağlanılamadı/i },
      { err: 'video track ended unexpectedly', ctx: 'camera', mustMatch: /Kamera başlatılamadı/i },
    ];

    for (const c of cases) {
      const msg = humanizeMediaError(c.err, c.ctx);
      expect(msg, `failed for ${JSON.stringify(c.err)}`).toMatch(c.mustMatch);
      expect(msg).not.toMatch(/0x[0-9a-f]{6,}|MFTEnumEx|IAudioClient|CreateForWindow|DXGI_ERROR|NotAllowedError|video track/i);
      expect(msg).not.toMatch(/Aradığın kayıt veya kanal bulunamadı|Bu işlem için yetkin bulunmuyor/);
    }

    expect(warnSpy.mock.calls.length).toBe(cases.length);
    warnSpy.mockRestore();
  });

  it('preserves clean Turkish user-facing messages verbatim', () => {
    const warnSpy = vi.spyOn(console, 'warn').mockImplementation(() => {});
    const clean = 'Paylaşmak istediğiniz pencere simge durumuna küçültülmüş.';
    expect(humanizeMediaError(clean, 'screen')).toBe(clean);
    warnSpy.mockRestore();
  });
});
