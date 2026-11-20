/** Native tooltips for actions, including lazy panels, menus and portaled dialogs.
 * Read on hover/focus rather than observing every log/chat update in the DOM.
 * Component-provided titles (e.g. disabled reasons) always take precedence.
 */
export function installButtonTooltips(doc: Document) {
  const generated = new WeakMap<Element, string>();
  const update = (event: Event) => {
    const target = event.target;
    if (!(target instanceof Element)) return;
    const button = target.closest<HTMLElement>('button, [role="button"], a.ui-btn, a.mc-btn');
    if (!button || (button.title && button.title !== generated.get(button))) return;
    const labelledBy = button.getAttribute('aria-labelledby')?.trim().split(/\s+/)
      .map(id => doc.getElementById(id)?.textContent?.trim()).filter(Boolean).join(' ');
    const label = (labelledBy || button.getAttribute('aria-label') || button.innerText || '').trim();
    if (label) { button.title = label; generated.set(button, label); }
  };
  doc.addEventListener('pointerover', update, true);
  doc.addEventListener('focusin', update, true);
  return () => {
    doc.removeEventListener('pointerover', update, true);
    doc.removeEventListener('focusin', update, true);
  };
}
