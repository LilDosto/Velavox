export type ProfileGradientTone = 'dark' | 'light';

export interface ProfileGradientPreset {
  id: string;
  name: string;
  gradient: string;
  tone: ProfileGradientTone;
}

export const PROFILE_GRADIENTS: ProfileGradientPreset[] = [
  {
    id: 'glacier-mint',
    name: 'Buzul Nane',
    gradient: 'linear-gradient(180deg, #9AD8DE 0%, #D9F2EC 55%, #F4F7F5 100%)',
    tone: 'light',
  },
  {
    id: 'midnight-ocean',
    name: 'Gece Yarısı Okyanus',
    gradient: 'linear-gradient(160deg, #0F172A 0%, #1E293B 50%, #0E3A4D 100%)',
    tone: 'dark',
  },
  {
    id: 'aurora',
    name: 'Kuzey Işıkları',
    gradient: 'linear-gradient(155deg, #0B192C 0%, #114B5F 50%, #1A936F 100%)',
    tone: 'dark',
  },
  {
    id: 'lavender-mist',
    name: 'Lavanta Sisi',
    gradient: 'linear-gradient(170deg, #C7B8EA 0%, #E2D9F3 55%, #F5F2FB 100%)',
    tone: 'light',
  },
  {
    id: 'obsidian-emerald',
    name: 'Obsidyen & Zümrüt',
    gradient: 'linear-gradient(165deg, #0B0F10 0%, #102A24 55%, #164E3F 100%)',
    tone: 'dark',
  },
  {
    id: 'sunset-peach',
    name: 'Gün Batımı Şeftali',
    gradient: 'linear-gradient(165deg, #F6B89E 0%, #FAD6C4 55%, #FFF1E6 100%)',
    tone: 'light',
  },
  {
    id: 'deep-amethyst',
    name: 'Derin Ametist',
    gradient: 'linear-gradient(160deg, #1A1025 0%, #3B1D5A 55%, #5B2C82 100%)',
    tone: 'dark',
  },
  {
    id: 'crimson-velvet',
    name: 'Kızıl Kadife',
    gradient: 'linear-gradient(160deg, #1F0A12 0%, #4A1224 55%, #7A1C38 100%)',
    tone: 'dark',
  },
  {
    id: 'sakura-cloud',
    name: 'Sakura Bulutu',
    gradient: 'linear-gradient(170deg, #F3C6D3 0%, #F9E0E8 55%, #FFF5F8 100%)',
    tone: 'light',
  },
  {
    id: 'carbon-cobalt',
    name: 'Karbon & Kobalt',
    gradient: 'linear-gradient(160deg, #0D1117 0%, #162447 55%, #1F4068 100%)',
    tone: 'dark',
  },
  {
    id: 'amber-night',
    name: 'Kehribar Gece',
    gradient: 'linear-gradient(160deg, #1C140D 0%, #422915 55%, #73441D 100%)',
    tone: 'dark',
  },
  {
    id: 'arctic-blue',
    name: 'Arktik Mavi',
    gradient: 'linear-gradient(170deg, #A8D0F0 0%, #D5E8FA 55%, #F2F8FF 100%)',
    tone: 'light',
  },
  {
    id: 'cyber-indigo',
    name: 'Siber İndigo',
    gradient: 'linear-gradient(155deg, #13112B 0%, #262161 50%, #4338CA 100%)',
    tone: 'dark',
  },
  {
    id: 'forest-shadow',
    name: 'Orman Gölgeleri',
    gradient: 'linear-gradient(160deg, #0E1A14 0%, #1B3B2B 55%, #2D5A43 100%)',
    tone: 'dark',
  },
  {
    id: 'desert-sand',
    name: 'Çöl Kumu',
    gradient: 'linear-gradient(170deg, #D9C3A9 0%, #EDE0D1 55%, #FAF5EF 100%)',
    tone: 'light',
  },
  {
    id: 'storm-slate',
    name: 'Fırtına Grisi',
    gradient: 'linear-gradient(160deg, #181A1F 0%, #2C313A 55%, #434B59 100%)',
    tone: 'dark',
  },
  {
    id: 'coral-dusk',
    name: 'Mercan & Gece',
    gradient: 'linear-gradient(155deg, #1E1324 0%, #59253A 55%, #9B3B4E 100%)',
    tone: 'dark',
  },
  {
    id: 'sage-cream',
    name: 'Adaçayı & Krem',
    gradient: 'linear-gradient(170deg, #B5CDBF 0%, #D8E6DD 55%, #F3F8F5 100%)',
    tone: 'light',
  },
  {
    id: 'cosmic-petrol',
    name: 'Kozmik Petrol',
    gradient: 'linear-gradient(155deg, #09131C 0%, #103247 50%, #185A75 100%)',
    tone: 'dark',
  },
  {
    id: 'golden-dawn',
    name: 'Altın Şafak',
    gradient: 'linear-gradient(165deg, #211810 0%, #523A1E 50%, #8C622B 100%)',
    tone: 'dark',
  },
  {
    id: 'volcanic-ash',
    name: 'Volkanik Kül',
    gradient: 'linear-gradient(160deg, #161518 0%, #2D262B 55%, #5C3A3A 100%)',
    tone: 'dark',
  },
  {
    id: 'glacier-tulip',
    name: 'Buzul Lale',
    gradient: 'linear-gradient(170deg, #E4D5F5 0%, #F4E6F0 55%, #FAF7FB 100%)',
    tone: 'light',
  },
  {
    id: 'deep-emerald-steel',
    name: 'Derin Zümrüt & Çelik',
    gradient: 'linear-gradient(160deg, #091416 0%, #14363A 55%, #235357 100%)',
    tone: 'dark',
  },
  {
    id: 'nordic-fog',
    name: 'Kuzey Sisleri',
    gradient: 'linear-gradient(170deg, #B8C6D4 0%, #DCE4EC 55%, #F2F5F8 100%)',
    tone: 'light',
  },
  {
    id: 'copper-night',
    name: 'Bakır & Gece',
    gradient: 'linear-gradient(160deg, #171110 0%, #3E241C 55%, #733F2D 100%)',
    tone: 'dark',
  },
  {
    id: 'lemon-blossom',
    name: 'Limon Çiçeği',
    gradient: 'linear-gradient(170deg, #E8E5B5 0%, #F4F2D4 55%, #FCFCF0 100%)',
    tone: 'light',
  },
  {
    id: 'night-violet',
    name: 'Gece Menekşesi',
    gradient: 'linear-gradient(155deg, #120E1E 0%, #2B1F4E 55%, #48327A 100%)',
    tone: 'dark',
  },
];

export function getProfileGradient(id: string | null | undefined): ProfileGradientPreset | null {
  if (!id || id === 'none') return null;
  return PROFILE_GRADIENTS.find((p) => p.id === id) ?? null;
}
