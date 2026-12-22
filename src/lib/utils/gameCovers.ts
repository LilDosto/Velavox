const COVERS: Record<string, string> = {
  minecraft: '/game-covers/minecraft.svg',
};

export function localGameCover(name: string | null | undefined, kind: 'game' | 'music' = 'game'): string | null {
  if (kind !== 'game' || !name) return null;
  return COVERS[name.trim().toLowerCase()] ?? null;
}
