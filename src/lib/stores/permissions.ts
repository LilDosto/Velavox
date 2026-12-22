/**
 * veilanon — Permissions Store
 * Reactive store for currently active space/channel permissions and hierarchy checks.
 */

import { derived, writable, get } from 'svelte/store';
import { uiStore } from '$lib/stores/ui';
import { spaceStore } from '$lib/stores/spaces';
import { authStore } from '$lib/stores/auth';
import {
  computeEffectivePermissions,
  getMemberHighestRolePosition,
  canActorManageTarget as utilCanActorManageTarget,
  canActorManageRole as utilCanActorManageRole,
  type EffectivePermissions,
} from '$lib/utils/permissions';
import { roleApi, memberApi, channelApi, type RoleInfo, type MemberInfo, type ChannelOverrideItem, type ChannelInfo } from '$lib/api/tauri';

export interface PermissionsCacheState {
  spaceId: string | null;
  channelId: string | null;
  roles: RoleInfo[];
  members: MemberInfo[];
  channelOverrides: Record<string, ChannelOverrideItem[]>; // keyed by channelId
  loading: boolean;
}

export function resolveChannelPermissionsFromState(
  cacheState: PermissionsCacheState,
  spaces: Array<{ id: string; isOwner?: boolean; ownerId?: string }>,
  channelsBySpace: Record<string, Array<Pick<ChannelInfo, 'id' | 'spaceId' | 'permissionOverrides'>>>,
  myId: string | null | undefined,
  spaceId: string | null | undefined,
  channel?: Pick<ChannelInfo, 'id' | 'spaceId' | 'permissionOverrides'> | null,
): EffectivePermissions {
  if (!spaceId || !myId) {
    return {
      has: () => true,
      isOwner: true,
      isAdmin: true,
      isTimedOut: false,
      timeoutRemainingSeconds: 0,
      allEnabledIds: [],
    };
  }

  const space = spaces.find((s) => s.id === spaceId);
  const isOwner = (space?.isOwner ?? false) || (space?.ownerId === myId);
  if (isOwner) {
    return computeEffectivePermissions({
      isOwner: true,
      spaceId,
      userId: myId,
      userRoles: [],
      allRoles: cacheState.roles,
    });
  }

  const spaceMatches = cacheState.spaceId === spaceId;
  const roles = spaceMatches ? cacheState.roles : [];
  const members = spaceMatches ? cacheState.members : [];
  const myMember = members.find((m) => m.userId === myId);
  const defaultRole = roles.find((r) => r.isDefault || r.name === '@everyone');
  const assignedRoles = roles.filter(
    (r) => r.id !== defaultRole?.id && Boolean(myMember?.roleIds?.includes(r.id))
  );

  const channelId = channel?.id ?? null;
  const listChannel = channelId
    ? (channelsBySpace[spaceId] ?? []).find((c) => c.id === channelId)
    : undefined;
  const channelOverrides =
    channel?.permissionOverrides ??
    listChannel?.permissionOverrides ??
    (channelId ? cacheState.channelOverrides[channelId] ?? [] : []);

  return computeEffectivePermissions({
    isOwner: false,
    spaceId,
    userId: myId,
    userRoles: assignedRoles,
    allRoles: roles,
    channelOverrides,
    timeoutUntil: (myMember as { timeoutUntil?: number | null } | undefined)?.timeoutUntil ?? null,
  });
}

function createPermissionsStore() {
  const cache = writable<PermissionsCacheState>({
    spaceId: null,
    channelId: null,
    roles: [],
    members: [],
    channelOverrides: {},
    loading: false,
  });

  let lastSpaceId: string | null = null;
  let lastChannelId: string | null = null;
  let fetchGeneration = 0;

  // Track active space / channel without re-fetching on unrelated UI updates
  uiStore.subscribe(async (ui) => {
    const spaceId = ui.activeSpaceId;
    const channelId = ui.activeChannelId;

    if (spaceId === lastSpaceId && channelId === lastChannelId) {
      return;
    }

    const spaceChanged = spaceId !== lastSpaceId;
    lastSpaceId = spaceId;
    lastChannelId = channelId;

    if (!spaceId) {
      fetchGeneration++;
      cache.set({
        spaceId: null,
        channelId: null,
        roles: [],
        members: [],
        channelOverrides: {},
        loading: false,
      });
      return;
    }

    const gen = ++fetchGeneration;
    const currentCache = get(cache);
    const hasCachedOverrides = Boolean(channelId && currentCache.channelOverrides[channelId]);
    if (!spaceChanged && hasCachedOverrides) {
      cache.update((c) => ({ ...c, spaceId, channelId }));
      return;
    }

    cache.update((c) => ({
      ...c,
      spaceId,
      channelId,
      channelOverrides: spaceChanged ? {} : c.channelOverrides,
      loading: true,
    }));

    try {
      const [roles, members] = spaceChanged
        ? await Promise.all([
            roleApi.list(spaceId).catch(() => []),
            memberApi.list(spaceId).catch(() => []),
          ])
        : [currentCache.roles, currentCache.members];

      if (gen !== fetchGeneration) return;

      let overrides: ChannelOverrideItem[] | null = null;
      if (channelId && !hasCachedOverrides) {
        overrides = await channelApi.getOverrides(channelId).catch(() => []);
      }

      if (gen !== fetchGeneration) return;

      cache.update((c) => {
        const baseOverrides = spaceChanged ? {} : c.channelOverrides;
        return {
          ...c,
          spaceId,
          channelId,
          roles,
          members,
          channelOverrides:
            channelId && overrides !== null
              ? { ...baseOverrides, [channelId]: overrides }
              : baseOverrides,
          loading: false,
        };
      });
    } catch {
      if (gen === fetchGeneration) {
        cache.update((c) => ({ ...c, loading: false }));
      }
    }
  });

  const effective = derived(
    [cache, spaceStore, authStore, uiStore],
    ([$cache, $spaces, $auth, $ui]): EffectivePermissions => {
      const spaceId = $ui.activeSpaceId;
      const channelId = $ui.activeChannelId;
      const channelObj =
        spaceId && channelId
          ? ($spaces.channelsBySpace[spaceId] ?? []).find((c) => c.id === channelId) ?? {
              id: channelId,
              spaceId,
            }
          : null;
      return resolveChannelPermissionsFromState(
        $cache,
        $spaces.spaces,
        $spaces.channelsBySpace,
        $auth.identity?.id,
        spaceId,
        channelObj,
      );
    }
  );

  return {
    subscribe: effective.subscribe,
    cache: { subscribe: cache.subscribe },

    forChannel(
      channel: Pick<ChannelInfo, 'id' | 'spaceId' | 'permissionOverrides'> | null | undefined,
    ): EffectivePermissions {
      const $cache = get(cache);
      const $spaces = get(spaceStore);
      const $auth = get(authStore);
      const $ui = get(uiStore);
      const sid = channel?.spaceId ?? $ui.activeSpaceId;
      return resolveChannelPermissionsFromState(
        $cache,
        $spaces.spaces,
        $spaces.channelsBySpace,
        $auth.identity?.id,
        sid,
        channel,
      );
    },

    async refresh(spaceId?: string, channelId?: string) {
      const ui = get(uiStore);
      const sid = spaceId ?? ui.activeSpaceId;
      const cid = channelId ?? ui.activeChannelId;
      if (!sid) return;

      try {
        const [roles, members] = await Promise.all([
          roleApi.list(sid).catch(() => []),
          memberApi.list(sid).catch(() => []),
        ]);

        let overrides: ChannelOverrideItem[] = [];
        if (cid) {
          overrides = await channelApi.getOverrides(cid).catch(() => []);
        }

        cache.update((c) => ({
          ...c,
          spaceId: sid,
          channelId: cid,
          roles,
          members,
          channelOverrides: cid ? { ...c.channelOverrides, [cid]: overrides } : c.channelOverrides,
          loading: false,
        }));
      } catch {
        // ignore
      }
    },

    getMemberHighestRole(member: MemberInfo | null | undefined, isOwner = false) {
      const c = get(cache);
      return getMemberHighestRolePosition(member, c.roles, isOwner);
    },

    canManageTarget(targetUserId: string, targetIsOwner = false, requiredPerm?: string) {
      const c = get(cache);
      const auth = get(authStore);
      const ui = get(uiStore);
      const spaces = get(spaceStore);

      const myId = auth.identity?.id;
      if (!myId) return false;
      const spaceId = ui.activeSpaceId;
      const space = spaces.spaces.find((s) => s.id === spaceId);
      const isActorOwner = (space?.isOwner ?? false) || (space?.ownerId === myId);

      return utilCanActorManageTarget(
        myId,
        targetUserId,
        c.roles,
        c.members,
        isActorOwner,
        targetIsOwner,
        requiredPerm
      );
    },

    canManageRole(targetRole: RoleInfo | { position?: number; permissions?: string[] } | null) {
      const c = get(cache);
      const auth = get(authStore);
      const ui = get(uiStore);
      const spaces = get(spaceStore);

      const myId = auth.identity?.id;
      if (!myId) return false;
      const spaceId = ui.activeSpaceId;
      const space = spaces.spaces.find((s) => s.id === spaceId);
      const isActorOwner = (space?.isOwner ?? false) || (space?.ownerId === myId);

      return utilCanActorManageRole(myId, targetRole, c.roles, c.members, isActorOwner);
    },

    /** Evaluate a specific user's permission in a space (e.g. whether sender can @everyone/@here). */
    canUserInSpace(spaceId: string | null | undefined, userId: string | null | undefined, perm: string): boolean {
      if (!spaceId) return true; // DMs & Group DMs allow @everyone/@here
      if (!userId) return false;
      const spaces = get(spaceStore);
      const sp = spaces.spaces.find((s) => s.id === spaceId);
      if (sp && sp.ownerId === userId) return true;
      const c = get(cache);
      if (c.spaceId === spaceId) {
        const member = c.members.find((m) => m.userId === userId);
        const defaultRole = c.roles.find((r) => r.isDefault || r.name === '@everyone');
        const userRoles = c.roles.filter(
          (r) => (defaultRole && r.id === defaultRole.id) || (member?.roleIds?.includes(r.id))
        );
        return userRoles.some((r) => r.permissions.includes('administrator') || r.permissions.includes(perm));
      }
      return false;
    },

    async canUserInSpaceAsync(spaceId: string | null | undefined, userId: string | null | undefined, perm: string): Promise<boolean> {
      if (!spaceId) return true;
      if (!userId) return false;
      const spaces = get(spaceStore);
      const sp = spaces.spaces.find((s) => s.id === spaceId);
      if (sp && sp.ownerId === userId) return true;
      const c = get(cache);
      if (c.spaceId === spaceId) {
        return this.canUserInSpace(spaceId, userId, perm);
      }
      try {
        const [roles, members] = await Promise.all([
          roleApi.list(spaceId).catch(() => [] as RoleInfo[]),
          memberApi.list(spaceId).catch(() => [] as MemberInfo[]),
        ]);
        const member = members.find((m) => m.userId === userId);
        const defaultRole = roles.find((r) => r.isDefault || r.name === '@everyone');
        const userRoles = roles.filter(
          (r) => (defaultRole && r.id === defaultRole.id) || (member?.roleIds?.includes(r.id))
        );
        return userRoles.some((r) => r.permissions.includes('administrator') || r.permissions.includes(perm));
      } catch {
        return false;
      }
    },
  };
}

export const permissionsStore = createPermissionsStore();
