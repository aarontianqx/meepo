/** Copies text to the clipboard; `false` when the browser refuses. */
export async function copyToClipboard(text: string): Promise<boolean> {
  // The async clipboard API exists only in secure contexts (https or localhost); a console
  // served over plain http on a LAN address has to use the legacy path.
  if (window.isSecureContext && navigator.clipboard) {
    try {
      await navigator.clipboard.writeText(text);
      return true;
    } catch {
      // Fall through to the legacy path (permissions policy, or a focus loss).
    }
  }
  const holder = document.createElement('textarea');
  holder.value = text;
  holder.setAttribute('readonly', '');
  holder.style.position = 'fixed';
  holder.style.top = '0';
  holder.style.opacity = '0';
  document.body.appendChild(holder);
  const previous = document.activeElement;
  holder.select();
  try {
    return document.execCommand('copy');
  } catch {
    return false;
  } finally {
    document.body.removeChild(holder);
    if (previous instanceof HTMLElement) previous.focus();
  }
}
