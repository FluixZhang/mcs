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
