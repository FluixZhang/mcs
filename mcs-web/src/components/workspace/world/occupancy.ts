const MAX_VISIBLE = 16;
export function regionWindow(left: number, top: number, w: number, h: number, scale: number) {
  const firstX = Math.floor(left / 512),
    firstZ = Math.floor(top / 512);
  const cols = Math.ceil((left + w / scale) / 512) - firstX;
  const rows = Math.ceil((top + h / scale) / 512) - firstZ;
  const limited = cols * rows > MAX_VISIBLE;
  // Bounded arithmetic, not a sort/scan of the visible world. Check the central
  // 4x4 for a wide viewport; reclaim unused columns/rows on skinny viewports.
  const nx = limited ? Math.min(cols, Math.floor(MAX_VISIBLE / Math.min(rows, 4))) : cols;
  const nz = limited ? Math.min(rows, Math.floor(MAX_VISIBLE / nx)) : rows;
  const minX = firstX + Math.floor((cols - nx) / 2),
    minZ = firstZ + Math.floor((rows - nz) / 2);
  return { minX, minZ, maxX: minX + nx - 1, maxZ: minZ + nz - 1, limited, active: w > 0 && h > 0 };
}

/** Group consecutive occupied chunks on a row into one SVG path segment, in region-local block coordinates. */
export function maskPath(hex: string) {
  if (typeof hex !== 'string' || !/^[\da-f]{256}$/i.test(hex)) throw new Error('位图无效');
  const bytes = Uint8Array.from(hex.match(/../g)!, (v) => parseInt(v, 16));
  const out: string[] = [];
  for (let z = 0; z < 32; z++) {
    let start = -1;
    for (let x = 0; x <= 32; x++) {
      const slot = z * 32 + x,
        occupied = x < 32 && (bytes[slot >> 3] & (1 << (slot & 7))) !== 0;
      if (occupied && start === -1) start = x;
      if (!occupied && start !== -1) {
        const width = (x - start) * 16;
        out.push(`M${start * 16} ${z * 16}h${width}v16h-${width}z`);
        start = -1;
      }
    }
  }
  return out.join('');
}
