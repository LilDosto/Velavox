import { describe, expect, it } from 'vitest';
import { resolveFullscreenPortalTarget } from './fullscreenPortal';
import { isEditableContextMenuTarget } from './webview-guard';

describe('Soundboard fullscreen portal target resolution', () => {
  it('mounts into document.fullscreenElement when fullscreen is active', () => {
    const fsEl = { appendChild: () => {} } as unknown as HTMLElement;
    const body = { appendChild: () => {} } as unknown as HTMLElement;
    expect(resolveFullscreenPortalTarget({ fullscreenElement: fsEl, body })).toBe(fsEl);
  });

  it('falls back to document.body when not in fullscreen', () => {
    const body = { appendChild: () => {} } as unknown as HTMLElement;
    expect(resolveFullscreenPortalTarget({ fullscreenElement: null, body })).toBe(body);
  });

  it('returns null safely when document is unavailable', () => {
    expect(resolveFullscreenPortalTarget(null)).toBeNull();
  });
});

describe('WebView contextmenu allowlist for editable text fields', () => {
  function mockEl(tag: string, attrs: Record<string, string> = {}, disabled = false) {
    const el: Record<string, unknown> = {
      nodeType: 1,
      tagName: tag.toUpperCase(),
      disabled,
      getAttribute: (k: string) => attrs[k] ?? null,
      closest(selector: string) {
        if (tag === 'textarea' && selector.includes('textarea')) return el;
        if (tag === 'input' && selector.includes('input')) return el;
        if (attrs.contenteditable === 'true' && selector.includes('[contenteditable="true"]')) return el;
        return null;
      },
    };
    return el as unknown as EventTarget;
  }

  it('allows native contextmenu on textarea, text/search inputs, and contenteditable', () => {
    expect(isEditableContextMenuTarget(mockEl('textarea'))).toBe(true);
    expect(isEditableContextMenuTarget(mockEl('input', { type: 'text' }))).toBe(true);
    expect(isEditableContextMenuTarget(mockEl('input', { type: 'search' }))).toBe(true);
    expect(isEditableContextMenuTarget(mockEl('input', {}))).toBe(true);
    expect(isEditableContextMenuTarget(mockEl('div', { contenteditable: 'true' }))).toBe(true);
  });

  it('blocks native contextmenu on non-editable chrome, disabled fields, and checkboxes', () => {
    expect(isEditableContextMenuTarget(mockEl('div'))).toBe(false);
    expect(isEditableContextMenuTarget(mockEl('button'))).toBe(false);
    expect(isEditableContextMenuTarget(mockEl('textarea', {}, true))).toBe(false);
    expect(isEditableContextMenuTarget(mockEl('input', { type: 'checkbox' }))).toBe(false);
    expect(isEditableContextMenuTarget(null)).toBe(false);
  });
});
