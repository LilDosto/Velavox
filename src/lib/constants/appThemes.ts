import { THEME_CATALOG, type ThemePreset } from '$lib/themes/presets';

export const DEFAULT_APP_THEME_ID = 'royal-indigo';

export type AppThemeTone = 'dark' | 'light';

export interface AppThemePreset {
  id: string;
  name: string;
  description: string;
  tone: AppThemeTone;
  preview: {
    void: string;
    base: string;
    elevated: string;
    surface: string;
    brand: string;
    text: string;
  };
  /** Full token set; when present it is applied inline and overrides CSS presets. */
  tokens?: Record<string, string>;
}

function catalogTheme(
  id: string,
  tone: AppThemeTone,
  name: string,
  description: string,
): AppThemePreset {
  const preset = THEME_CATALOG.find((entry: ThemePreset) => entry.id === id);
  if (!preset) throw new Error(`Missing theme catalog entry: ${id}`);
  const tokens = { ...(tone === 'light' ? preset.light : preset.dark) } as Record<string, string>;
  // Compatibility aliases used by older components.
  tokens['--veil-border-strong'] ??= tokens['--veil-border'];
  tokens['--veil-border-default'] ??= tokens['--veil-border'];
  tokens['--veil-channel-item'] ??= tokens['--veil-channel-bg'];
  tokens['--veil-muted'] ??= tokens['--veil-text-muted'];
  tokens['--veil-msg-bg'] ??= tokens['--veil-bg-surface'];
  tokens['--veil-app-bg-gradient'] ??= 'none';
  tokens['--veil-rail-divider'] ??= tokens['--veil-border'];
  // The catalog preview block is always the dark variant. Light themes must
  // derive their card mockup from the actual light token set.
  if (tone === 'light') {
    const palette: Record<string, [string, string, string, string, string]> = {
      'sakura-dawn': ['#fdf2f6', '#fce7f0', '#f8d7e6', '#be185d', '#1e1318'],
      'desert-sand': ['#faf6ef', '#f3ece0', '#e8decb', '#b45309', '#1f1a14'],
      'lavender-fog': ['#f5f3ff', '#ece8ff', '#dfd8fc', '#7c3aed', '#181526'],
      'glacier-blue': ['#f0f7ff', '#e3effd', '#d0e4fa', '#0369a1', '#0f1c2e'],
    };
    const values = palette[id];
    if (values) {
      const [voidColor, baseColor, surfaceColor, brandColor, textColor] = values;
      tokens['--veil-bg-void'] = voidColor;
      tokens['--veil-bg-base'] = baseColor;
      tokens['--veil-bg-elevated'] = baseColor;
      tokens['--veil-bg-surface'] = surfaceColor;
      tokens['--veil-bg-overlay'] = surfaceColor;
      tokens['--veil-bg-raised'] = voidColor;
      tokens['--veil-sidebar-bg'] = baseColor;
      tokens['--veil-sidebar-item'] = surfaceColor;
      tokens['--veil-sidebar-active'] = surfaceColor;
      tokens['--veil-channel-bg'] = baseColor;
      tokens['--veil-channel-hover'] = surfaceColor;
      tokens['--veil-channel-active'] = surfaceColor;
      tokens['--veil-msg-bg'] = surfaceColor;
      tokens['--veil-text-primary'] = textColor;
      tokens['--veil-text-secondary'] = textColor;
      tokens['--veil-text-inverse'] = voidColor;
      tokens['--veil-brand'] = brandColor;
      tokens['--veil-border-focus'] = brandColor;
      tokens['--veil-app-background'] = baseColor;
    }
  }
  return {
    id,
    name,
    description,
    tone,
    preview: {
      void: tokens['--veil-bg-void'],
      base: tokens['--veil-bg-base'],
      elevated: tokens['--veil-bg-elevated'],
      surface: tokens['--veil-bg-surface'],
      brand: tokens['--veil-brand'],
      text: tokens['--veil-text-primary'],
    },
    tokens,
  };
}

export const APP_THEMES: AppThemePreset[] = [
  {
    id: 'ld-obsidian',
    name: 'LD Obsidian',
    description: 'Nötr koyu grafit yüzeyler ve mat zümrüt vurgu rengi.',
    tone: 'dark',
    preview: {
      void: '#090b0e',
      base: '#0b0d11',
      elevated: '#0e1116',
      surface: '#14181f',
      brand: '#10b981',
      text: '#f3f4f6',
    },
  },
  {
    id: 'oled-void',
    name: 'OLED Siyah',
    description: 'Saf siyah AMOLED panel derinliği ve parlak nane vurgusu.',
    tone: 'dark',
    preview: {
      void: '#000000',
      base: '#030406',
      elevated: '#07090c',
      surface: '#0d1015',
      brand: '#14d694',
      text: '#f8fafc',
    },
  },
  {
    id: 'midnight-ocean',
    name: 'Gece Okyanusu',
    description: 'Derin okyanus laciverti ve ferah camgöbeği aksanları.',
    tone: 'dark',
    preview: {
      void: '#07101c',
      base: '#0a1524',
      elevated: '#0e1c2f',
      surface: '#14253d',
      brand: '#38bdf8',
      text: '#f0f7ff',
    },
  },
  {
    id: 'nordic-frost',
    name: 'Nordik Buz',
    description: 'Soğuk İskandinav arduvaz tonları ve buzul mavisi dokunuşu.',
    tone: 'dark',
    preview: {
      void: '#161b24',
      base: '#1b212c',
      elevated: '#212836',
      surface: '#283142',
      brand: '#7dd3fc',
      text: '#eef4fc',
    },
  },
  {
    id: 'emerald-forest',
    name: 'Zümrüt Orman',
    description: 'Derin çam yeşili katmanlar ve canlı doğal zümrüt.',
    tone: 'dark',
    preview: {
      void: '#06100c',
      base: '#091611',
      elevated: '#0e1f18',
      surface: '#142a21',
      brand: '#22c55e',
      text: '#ecfdf5',
    },
  },
  {
    id: 'amethyst-dusk',
    name: 'Ametist Gece',
    description: 'Kadifemsi koyu mor gölgeler ve yumuşak lavanta vurgusu.',
    tone: 'dark',
    preview: {
      void: '#100b18',
      base: '#150f20',
      elevated: '#1c142b',
      surface: '#241a37',
      brand: '#a78bfa',
      text: '#f5f3ff',
    },
  },
  {
    id: 'amber-espresso',
    name: 'Kehribar Espresso',
    description: 'Göz yormayan sıcak kahve tonları ve kehribar altın dengesi.',
    tone: 'dark',
    preview: {
      void: '#120e0b',
      base: '#18120e',
      elevated: '#201813',
      surface: '#2a2019',
      brand: '#f59e0b',
      text: '#fef3c7',
    },
  },
  {
    id: 'sakura-noir',
    name: 'Sakura Koyu',
    description: 'Koyu bordo-gül arka planlar ve zarif gül pembesi aksanı.',
    tone: 'dark',
    preview: {
      void: '#150b10',
      base: '#1c0f15',
      elevated: '#24131b',
      surface: '#2e1923',
      brand: '#f472b6',
      text: '#fdf2f8',
    },
  },
  {
    id: 'clean-daylight',
    name: 'Temiz Gündüz',
    description: 'Yüksek okunabilirliğe sahip ferah açık yüzeyler ve okyanus mavisi.',
    tone: 'light',
    preview: {
      void: '#e6ebf2',
      base: '#f2f5f9',
      elevated: '#ffffff',
      surface: '#e9eef5',
      brand: '#0284c7',
      text: '#0f172a',
    },
  },
  {
    id: 'arctic-pastel',
    name: 'Arktik Pastel',
    description: 'Yumuşak buzul nane pastel tonları ve petrol yeşili kontrast.',
    tone: 'light',
    preview: {
      void: '#dfecee',
      base: '#eef6f7',
      elevated: '#f8fcfc',
      surface: '#e2f0f1',
      brand: '#0d9488',
      text: '#0f2428',
    },
  }, 

  catalogTheme('veil-origin', 'dark', 'Veil Kökeni', 'Mor imza vurgulu, derin gece yüzeyleri.'),
  catalogTheme('obsidian-cyan', 'dark', 'Obsidyen Camgöbeği', 'Koyu obsidyen zemin ve canlı camgöbeği aksan.'),
  catalogTheme('royal-indigo', 'dark', 'Kraliyet Çiviti', 'Safir çiviti katmanlar ve sakin gece tonu.'),
  catalogTheme('ruby-noir', 'dark', 'Yakut Gece', 'Koyu bordo gölgeler ve yakut kırmızısı vurgu.'),
  catalogTheme('emerald-signal', 'dark', 'Zümrüt Sinyal', 'Derin orman yeşili ve parlak zümrüt sinyal.'),
  catalogTheme('solar-flare', 'dark', 'Güneş Patlaması', 'Sıcak kömür zemin ve turuncu güneş vurgusu.'),
  catalogTheme('sakura-dawn', 'light', 'Sakura Şafağı', 'Yumuşak pembe pastel yüzeyler ve gül tonu.'),
  catalogTheme('desert-sand', 'light', 'Çöl Kumu', 'Kum ve krem tonlarında sıcak, ferah açık tema.'),
  catalogTheme('lavender-fog', 'light', 'Lavanta Sisi', 'Açık lavanta yüzeyler ve mor vurgular.'),
  catalogTheme('glacier-blue', 'light', 'Buzul Mavisi', 'Serin buzul mavisi ve yüksek kontrastlı açık tema.'),

];

export const APP_THEME_STORAGE_KEY = 'ldchat_app_theme_v1';
export const APP_THEME_TONE_STORAGE_KEY = 'ldchat_app_theme_tone_v1';

export function getAppTheme(id: string | null | undefined): AppThemePreset {
  if (!id) return APP_THEMES.find((t) => t.id === DEFAULT_APP_THEME_ID) ?? APP_THEMES[0];
  return APP_THEMES.find((t) => t.id === id)
    ?? APP_THEMES.find((t) => t.id === DEFAULT_APP_THEME_ID)
    ?? APP_THEMES[0];
}

export function applyAppTheme(id: string | null | undefined): AppThemePreset {
  const theme = getAppTheme(id);
  if (typeof document !== 'undefined') {
    const root = document.documentElement;
    root.setAttribute('data-app-theme', theme.id);
    root.setAttribute('data-theme', theme.tone);
    root.removeAttribute('data-amoled');
    for (let i = root.style.length - 1; i >= 0; i -= 1) {
      const prop = root.style.item(i);
      if (prop.startsWith('--veil-')) root.style.removeProperty(prop);
    }
    if (theme.tokens) {
      for (const [prop, value] of Object.entries(theme.tokens)) {
        root.style.setProperty(prop, value);
      }
    }
    const metaThemeColor = document.querySelector('meta[name="theme-color"]');
    if (metaThemeColor) {
      metaThemeColor.setAttribute('content', theme.preview.void);
    }
  }
  if (typeof localStorage !== 'undefined') {
    try {
      localStorage.setItem(APP_THEME_STORAGE_KEY, theme.id);
      localStorage.setItem(APP_THEME_TONE_STORAGE_KEY, theme.tone);
    } catch { /* storage unavailable */ }
  }
  return theme;
}
