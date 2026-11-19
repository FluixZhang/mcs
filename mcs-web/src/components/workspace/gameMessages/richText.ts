/** Minecraft components are data, never HTML, CSS, commands or executable links. */
export interface MessageTextStyle {
  color?: string;
  bold?: boolean;
  italic?: boolean;
  underlined?: boolean;
  strikethrough?: boolean;
}
export interface MessageTextRun extends MessageTextStyle { text: string }

const COLORS: Record<string, string> = {
  black: '#000000', dark_blue: '#0000aa', dark_green: '#00aa00', dark_aqua: '#00aaaa',
  dark_red: '#aa0000', dark_purple: '#aa00aa', gold: '#ffaa00', gray: '#aaaaaa',
  dark_gray: '#555555', blue: '#5555ff', green: '#55ff55', aqua: '#55ffff',
  red: '#ff5555', light_purple: '#ff55ff', yellow: '#ffff55', white: '#ffffff',
};
const LEGACY_COLORS = Object.values(COLORS);
const MAX_TEXT = 32768;
const MAX_NODES = 2048;

export function safeMessageColor(value: unknown): string | undefined {
  if (typeof value !== 'string') return undefined;
  return Object.prototype.hasOwnProperty.call(COLORS, value) ? COLORS[value] : /^#[0-9a-f]{6}$/i.test(value) ? value : undefined;
}

/** Bounded traversal, allowlisted styles, literal text. Click/hover events are intentionally inert. */
export function messageTextRuns(component: unknown, fallback = ''): MessageTextRun[] {
  const runs: MessageTextRun[] = [];
  let remaining = MAX_TEXT;
  let nodes = 0;
  const emit = (text: string, inherited: MessageTextStyle) => {
    let style = { ...inherited };
    const pieces = text.slice(0, remaining).split(/(§[0-9a-fk-or])/gi);
    for (const piece of pieces) {
      if (/^§[0-9a-fk-or]$/i.test(piece)) {
        const code = piece[1].toLowerCase();
        const colorIndex = parseInt(code, 16);
        if (colorIndex >= 0 && colorIndex < 16) style = { color: LEGACY_COLORS[colorIndex] };
        else if (code === 'r') style = {};
        else if (code === 'l') style.bold = true;
        else if (code === 'o') style.italic = true;
        else if (code === 'n') style.underlined = true;
        else if (code === 'm') style.strikethrough = true;
        // Obfuscation is deliberately not animated or executed.
      } else if (piece && remaining > 0) {
        const bounded = piece.slice(0, remaining);
        remaining -= bounded.length;
        runs.push({ ...style, text: bounded });
      }
    }
  };
  const visit = (value: unknown, inherited: MessageTextStyle, depth: number) => {
    if (depth > 32 || ++nodes > MAX_NODES || remaining <= 0) return;
    if (typeof value === 'string' || typeof value === 'number') { emit(String(value), inherited); return; }
    if (Array.isArray(value)) {
      for (const child of value.slice(0, MAX_NODES)) visit(child, inherited, depth + 1);
      return;
    }
    if (!value || typeof value !== 'object') return;
    const record = value as Record<string, unknown>;
    const style = { ...inherited };
    const color = safeMessageColor(record.color);
    if (color) style.color = color;
    for (const key of ['bold', 'italic', 'underlined', 'strikethrough'] as const) {
      if (typeof record[key] === 'boolean') style[key] = record[key];
    }
    if (typeof record.text === 'string') emit(record.text, style);
    else if (typeof record.translate === 'string') {
      // No client language pack: show the supplied fallback, otherwise the translation key.
      emit(typeof record.fallback === 'string' ? record.fallback : record.translate, style);
      if (Array.isArray(record.with)) for (const argument of record.with.slice(0, MAX_NODES)) {
        emit(' ', style);
        visit(argument, style, depth + 1);
      }
    } else if (typeof record.keybind === 'string') emit(record.keybind, style);
    if (Array.isArray(record.extra)) for (const extra of record.extra.slice(0, MAX_NODES)) visit(extra, style, depth + 1);
  };
  // Strings (including JSON-looking player/panel input) remain literal. Only actual
  // structured components supplied as objects/arrays are traversed as components.
  visit(component, {}, 0);
  if (!runs.length && fallback) emit(fallback, {});
  return runs;
}
