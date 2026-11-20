export type Point = { x: number; z: number };
export type Camera = Point & { zoom: number };
export const limit = (n: number, low: number, high: number) => Math.max(low, Math.min(n, high));
export function coords(p: Point) {
  const x = Math.floor(p.x),
    z = Math.floor(p.z),
    cx = Math.floor(x / 16),
    cz = Math.floor(z / 16);
  const rx = Math.floor(cx / 32),
    rz = Math.floor(cz / 32);
  return { x, z, cx, cz, rx, rz, slot: (cz - rz * 32) * 32 + cx - rx * 32 };
}
/** Upstream squaremap: native 512px tile at maximum zoom = one region. X right, Z down. */
export function projection(camera: Camera, max: number, width: number, height: number) {
  const scale = 2 ** (camera.zoom - max),
    native = Math.min(camera.zoom, max);
  const span = 512 * 2 ** (max - native),
    size = span * scale;
  const left = camera.x - width / (2 * scale),
    top = camera.z - height / (2 * scale);
  const world = (x: number, y: number) => ({ x: left + x / scale, z: top + y / scale });
  const pixel = (p: Point) => ({ x: (p.x - left) * scale, y: (p.z - top) * scale });
  const tiles = [];
  for (let z = Math.floor(top / span); z < Math.ceil((top + height / scale) / span); z++) {
    for (let x = Math.floor(left / span); x < Math.ceil((left + width / scale) / span); x++) {
      tiles.push({ x, z, pos: pixel({ x: x * span, z: z * span }) });
    }
  }
  return { world, pixel, scale, native, size, tiles, left, top };
}
