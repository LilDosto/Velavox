/**
 * veilanon — WebView hardening helpers.
 *
 * Installs only inside the Tauri WebView (guarded by `__TAURI_INTERNALS__`);
 * the browser preview keeps normal browser behaviour.
 */
import { openExternalUrl } from '$lib/utils/openExternal';
import { uiStore } from '$lib/stores/ui';
import { toastStore } from '$lib/stores/notifications';

/** True when running inside the Tauri WebView. */
export function isTauriWebview(): boolean {
  return typeof window !== 'undefined' && '__TAURI_INTERNALS__' in window;
}

/**
 * Blocks dev-tools / browser chrome shortcuts that have no meaning in the app.
 * Handles: F12, Ctrl|Cmd+Shift+I/J/C (devtools), Ctrl|Cmd+U (view-source),
 * Ctrl|Cmd+S (save), Ctrl|Cmd+P (print).
 */
function isBlockedShortcut(e: KeyboardEvent): boolean {
  if (e.key === 'F12') return true;
  if (!e.ctrlKey && !e.metaKey) return false;
  const k = e.key.toLowerCase();
  if (e.shiftKey) return k === 'i' || k === 'j' || k === 'c';
  return k === 'u' || k === 's' || k === 'p';
}

const EDITABLE_INPUT_TYPES = new Set([
  '',
  'text',
  'search',
  'url',
  'email',
  'tel',
  'password',
  'number',
]);

/**
 * True when the contextmenu target is inside an editable text field where the
 * native WebView2 Cut / Copy / Paste / Select All menu should remain available.
 */
export function isEditableContextMenuTarget(target: EventTarget | null): boolean {
  if (!target || typeof target !== 'object') return false;
  const node = target as Node;
  const el =
    node.nodeType === 1
      ? (node as HTMLElement)
      : (node.parentElement as HTMLElement | null);
  if (!el || typeof el.closest !== 'function') return false;

  const editable = el.closest(
    'textarea, input, [contenteditable=""], [contenteditable="true"], [contenteditable="plaintext-only"]',
  ) as HTMLElement | null;
  if (!editable) return false;

  const tag = editable.tagName?.toLowerCase();
  if (tag === 'textarea') {
    return !(editable as HTMLTextAreaElement).disabled;
  }
  if (tag === 'input') {
    const input = editable as HTMLInputElement;
    if (input.disabled) return false;
    const type = (input.getAttribute('type') ?? '').trim().toLowerCase();
    return EDITABLE_INPUT_TYPES.has(type);
  }
  return true;
}

/**
 * Install all WebView guards. Returns a cleanup function that removes
 * every listener (the `window.open` override stays — nothing in the app
 * relies on it and restoring a native popup path is never wanted).
 */
export function installWebviewGuard(): () => void {
  if (!isTauriWebview()) return () => {};

  // 1. Disable the native context menu on app chrome, but allow it on editable
  //    text fields so Cut / Copy / Paste / Select All work natively in WebView2.
  function onContextMenu(e: Event) {
    if (isEditableContextMenuTarget(e.target)) return;
    e.preventDefault();
  }
  document.addEventListener('contextmenu', onContextMenu, true);

  // 2. Kill dev-tools / browser shortcuts in the capture phase.
  function onKeydown(e: KeyboardEvent) {
    if (isBlockedShortcut(e)) e.preventDefault();
  }
  document.addEventListener('keydown', onKeydown, true);

  // 3. Disable popups: no new WebView windows can ever be created.
  window.open = () => null;

  // 4. Route every native dialog through in-app UI. WebView2 renders
  //    alert/confirm/prompt as ugly system popups on top of the webview —
  //    a desktop app must never show them. confirm() becomes the custom
  //    ConfirmDialog; alert()/prompt() degrade to toasts.
  window.alert = (message?: unknown) => {
    toastStore.warning(String(message ?? ''));
  };
  window.confirm = (message?: string) => {
    // The dialog is async; the caller that needs a blocking answer must use
    // uiStore.confirm() directly (AccountSettings etc.). The window.confirm
    // shim returns true so legacy code never dead-locks on a null answer.
    void uiStore.confirm(message ?? 'Onayla', { title: 'Onayla' });
    return true;
  };
  window.prompt = (_message?: string, _defaultValue?: string) => {
    toastStore.warning('Bu uygulama metin girişi için tarayıcı pencereleri kullanmaz.');
    return null;
  };

  // 5. Route external (http/https) links and target="_blank" links through
  //    tauri-plugin-opener so the WebView itself never navigates away.
  function onClick(e: MouseEvent) {
    if (e.defaultPrevented || e.button !== 0) return;
    if (e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return;
    const target = e.target as Element | null;
    const anchor = target?.closest?.('a[href]');
    if (!anchor) return;
    if (anchor.closest('.veil-markdown')) return;
    const href = anchor.getAttribute('href') ?? '';
    const isExternal = /^https?:\/\//i.test(href);
    if (!isExternal) return;
    e.preventDefault();
    e.stopPropagation();
    void openExternalUrl(href).then((opened) => {
      if (!opened) toastStore.error('Bağlantı sistem tarayıcısında açılamadı.');
    });
  }
  document.addEventListener('click', onClick, true);

  return () => {
    document.removeEventListener('contextmenu', onContextMenu, true);
    document.removeEventListener('keydown', onKeydown, true);
    document.removeEventListener('click', onClick, true);
  };
}
