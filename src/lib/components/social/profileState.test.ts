import { readFileSync } from 'node:fs';
import { resolve } from 'node:path';
import { describe, expect, it } from 'vitest';
import { resolveProfileFriendStatus, shouldResetProfileState } from './profileState';

describe('UserProfile state helpers', () => {
  it('uses friendsStore fallback status while full profile is null so the button never flashes none', () => {
    const friends = [
      { userId: 'u-pending', status: 'pending_outgoing' },
      { userId: 'u-friend', status: 'friends' },
      { userId: 'u-blocked', status: 'blocked' },
    ];

    expect(resolveProfileFriendStatus(null, friends, 'u-pending')).toBe('pending_outgoing');
    expect(resolveProfileFriendStatus(undefined, friends, 'u-friend')).toBe('friends');
    expect(resolveProfileFriendStatus(null, friends, 'u-blocked')).toBe('blocked');
    expect(resolveProfileFriendStatus(null, friends, 'u-stranger')).toBe('none');
  });

  it('prefers authoritative full.friendStatus once loaded, but falls back when stale none', () => {
    const friends = [
      { userId: 'u-1', status: 'pending_outgoing' },
      { userId: 'u-2', status: 'friends' },
    ];
    expect(resolveProfileFriendStatus('friends', friends, 'u-1')).toBe('friends');
    expect(resolveProfileFriendStatus('none', friends, 'u-2')).toBe('friends');
  });

  it('resets profile state only when switching to a different userId', () => {
    expect(shouldResetProfileState('u-1', 'u-1')).toBe(false);
    expect(shouldResetProfileState('u-1', 'u-2')).toBe(true);
    expect(shouldResetProfileState('', 'u-1')).toBe(true);
    expect(shouldResetProfileState('u-1', '')).toBe(true);
  });

  it('isolates UserProfile.svelte $effect loaders with untrack and avoids reactive store leaks in loadServerRoles', () => {
    const source = readFileSync(
      resolve(process.cwd(), 'src/lib/components/social/UserProfile.svelte'),
      'utf8',
    );
    expect(source).toContain('untrack(() => {');
    expect(source).toContain('resolveProfileFriendStatus(');
    expect(source).toContain("listen('friends:changed'");

    const loadRolesMatch = source.match(/async function loadServerRoles[\s\S]*?^  \}/m);
    expect(loadRolesMatch).not.toBeNull();
    const loadRolesBody = loadRolesMatch![0];
    expect(loadRolesBody).not.toContain('$spaceStore');
    expect(loadRolesBody).not.toContain('$uiStore');
    expect(loadRolesBody).not.toContain('$authStore');
    expect(loadRolesBody).toContain('get(spaceStore)');
    expect(loadRolesBody).toContain('get(authStore)');
    expect(loadRolesBody).toContain('rolesRequestGen');
  });

  it('places action buttons directly under identity, above tabs, and activity showcase directly under tabs', () => {
    const source = readFileSync(
      resolve(process.cwd(), 'src/lib/components/social/UserProfile.svelte'),
      'utf8',
    );
    const identityIdx = source.indexOf('<div class="ldp-identity-block">');
    const actionsIdx = source.indexOf('<div class="ldp-actions">');
    const tabsIdx = source.indexOf('<div class="ldp-tabs" role="tablist">');
    const overviewIdx = source.indexOf("{#if activeTab === 'overview' || isSelf}");
    const showcaseIdx = source.indexOf('<div class="ldp-activity-showcase">');

    expect(identityIdx).toBeGreaterThan(-1);
    expect(actionsIdx).toBeGreaterThan(identityIdx);
    expect(tabsIdx).toBeGreaterThan(actionsIdx);
    expect(overviewIdx).toBeGreaterThan(tabsIdx);
    expect(showcaseIdx).toBeGreaterThan(overviewIdx);

    expect(source).toMatch(/\.ldp-btn\s*\{[^}]*height:\s*38px;/);
    expect(source).toMatch(/\.ldp-btn\.primary\s*\{[^}]*background:\s*#10b981;[^}]*color:\s*#08110d;/);
    expect(source).toMatch(/\.ldp-tabs\s*\{[^}]*margin-top:\s*16px;/);
    expect(source).toMatch(/\.ldp-btn\s*\{[^}]*min-width:\s*0;/);
  });
});
