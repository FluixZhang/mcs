import React from 'react';

/**
 * 16x16 pixel-art block textures authored inline as character grids. Each
 * character maps to one palette colour; the grids are converted to SVG paths at
 * module load, so no external images or binary assets are ever needed.
 */
const BLOCK_TEXTURES: Record<string, { rows: string[]; palette: Record<string, string> }> = {
  // Grass block side: green grass on top fading into brown dirt.
  grass_block: {
    palette: { H: '#8fd85f', G: '#5db83f', g: '#4a9c33', D: '#7a5433', d: '#5e3f26' },
    rows: [
      'HHGGGGGGGGGGGGGH',
      'GGGGGGGGGGGGGGGG',
      'GGGGGGGGGGGGGGGG',
      'GgGGGGGGGGGGGGgG',
      'DDGGGDDDDGGGDDDD',
      'DDDDDDDDDDDDDDDD',
      'DDdDDDDDDDDDDdDD',
      'DDDDDDDDdDDDDDDD',
      'DDDDdDDDDDDDDDDD',
      'DdDDDDDDDdDDDDDD',
      'DDDDDDDDDDDDdDDD',
      'DDDdDDDDDDDDDDDD',
      'DDDDDDDdDDDDDDdD',
      'DdDDDDDDDDdDDDDD',
      'DDDDdDDDDDDDDDDD',
      'dDDDDDDDDDDDDDDd',
    ],
  },
  // Netherrack: mottled dark maroon.
  netherrack: {
    palette: { N: '#7a2f2f', n: '#5a2020', m: '#944040' },
    rows: [
      'NNNnNNNNNNmNNNNN',
      'NnNNNNNNNNNNNnNN',
      'NNNNNnNNNNNNNNNN',
      'NNmNNNNNNnNNNNnN',
      'NNNNNNNNNNNNNNNN',
      'nNNNNnNNNNNNmNNN',
      'NNNNNNNNNnNNNNnN',
      'NNnNNNNNNNNNNNNN',
      'NNNNNNmNNNNnNNNN',
      'NnNNNNNNNNNNNNnN',
      'NNNNnNNNNNNNNNNN',
      'NNNNNNNNnNNNNNNN',
      'nNNNNNNNNNNnNNNN',
      'NNnNNNNNNNNNNNNn',
      'NNNNNNNNnNNNNNNN',
      'NNNNmNNNNNNNNNNN',
    ],
  },
  // End stone: pale yellow with faint speckles.
  end_stone: {
    palette: { E: '#e3e6b0', e: '#c6c983', f: '#f2f4cf' },
    rows: [
      'EEEEEEEEEEEEEEEE',
      'EEeEEEEEEEEEEeEE',
      'EEEEEEEEeEEEEEEE',
      'EeEEEEEEEEEEEeEE',
      'EEEEEEfEEEEEEEEE',
      'EEEEEeEEEEEEEEEE',
      'EEeEEEEEEEEeEEEE',
      'EEEEEEEEEEEEEEEE',
      'EEEEEEEEEeEEEEEE',
      'EeEEEEEEEEEEEeEE',
      'EEEEEeEEEEEEEEEE',
      'EEEEEEEEeEEEEEEE',
      'EeEEEEEEEEEEEEEE',
      'EEEEEEfEEEEEEeEE',
      'EEEEEEEEEEEEEEEE',
      'EEeEEEEEEEEEEEEE',
    ],
  },
};

/** Precompiles each texture into one SVG path per colour (unit 1x1 pixels). */
function compileTexture(rows: string[], palette: Record<string, string>) {
  const byColor = new Map<string, string>();
  rows.forEach((row, y) => {
    for (let x = 0; x < row.length; x += 1) {
      const color = palette[row[x]];
      if (!color) continue;
      byColor.set(color, `${byColor.get(color) ?? ''}M${x} ${y}h1v1h-1z`);
    }
  });
  return Array.from(byColor, ([fill, d]) => ({ fill, d }));
}

const BLOCK_PATHS: Record<string, { fill: string; d: string }[]> = Object.fromEntries(
  Object.entries(BLOCK_TEXTURES).map(([kind, texture]) => [
    kind,
    compileTexture(texture.rows, texture.palette),
  ]),
);

/** Inline-SVG pixel-art block icon; renders nothing for an unknown icon key. */
export const BlockIcon: React.FC<{ kind: string; size?: number }> = ({ kind, size = 24 }) => {
  const paths = BLOCK_PATHS[kind];
  if (!paths) return null;
  return (
    <svg
      width={size}
      height={size}
      viewBox="0 0 16 16"
      shapeRendering="crispEdges"
      role="img"
      aria-hidden="true"
      focusable="false"
    >
      {paths.map((path) => (
        <path key={path.fill} d={path.d} fill={path.fill} />
      ))}
    </svg>
  );
};
