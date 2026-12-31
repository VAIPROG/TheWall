export const PALETTE = [
  "#ffffff", "#E8A8A0", "#F0C8A0", "#F0DC95", "#B8D898",
  "#90C8B8", "#9CC0D8", "#A0B0DC", "#B4A0CC", "#D0A8C4",
  "#E8B8C4", "#9FA9A9", "#C8362C", "#E8851F", "#E8C420",
  "#5BA833", "#1E8FA8", "#2A6FB8", "#1F4FA8", "#5B2D8C",
  "#A82D6E", "#E84A8F", "#465050", "#7A2218", "#9C5418",
  "#A88420", "#3D6E20", "#155D6E", "#1A4870", "#15326E",
  "#3A1C5C", "#6E1C48", "#9C2E5E", "#161A1A",
];

export const PALETTE_RGB: [number, number, number][] = PALETTE.map((h) => {
  const n = parseInt(h.slice(1), 16);
  return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
});

/* ---------------------------------------------------------------------------
 * LUT-accelerated quantization
 * ------------------------------------------------------------------------ */

/** 16×16×16 lookup table: quantized (r>>4, g>>4, b>>4) → packed RGBA.
 *  Built once at module load. Error ≤ 8/255 per channel — imperceptible. */
const LUT_DIM = 16;
// Build the table through a byte view so native word writes preserve RGBA
// order on either endianness. No per-pixel palette array dereference.
const LUT = new Uint32Array(LUT_DIM ** 3);
const bytes = new Uint8Array(LUT.buffer);
{
  const P = PALETTE_RGB;
  for (let ri = 0; ri < LUT_DIM; ri++) {
    for (let gi = 0; gi < LUT_DIM; gi++) {
      for (let bi = 0; bi < LUT_DIM; bi++) {
        const r = (ri << 4) | (ri > 0 ? 8 : 0);
        const g = (gi << 4) | (gi > 0 ? 8 : 0);
        const b = (bi << 4) | (bi > 0 ? 8 : 0);
        let best = 0, bd = Infinity;
        for (let j = 0; j < P.length; j++) {
          const p = P[j];
          const dr = r - p[0]; const dg = g - p[1]; const db = b - p[2];
          const dist = dr * dr + dg * dg + db * db;
          if (dist < bd) { bd = dist; best = j; }
        }
        const offset = ((ri << 8) | (gi << 4) | bi) << 2;
        bytes.set(P[best], offset);
        bytes[offset + 3] = 255;
      }
    }
  }
}

/** In-place nearest-palette quantization for an ImageData buffer.
 *  O(1) per pixel via 16³ LUT — replaces the O(N×P) brute-force. */
export function quantizeImageData(d: ImageData): void {
  quantizeBuffer(d.data);
}

/** Quantize complete pixels only, including unaligned views of shared buffers. */
export function quantizeBuffer(a: Uint8ClampedArray): void {
  const words = a.byteOffset % 4 === 0
    ? new Uint32Array(a.buffer, a.byteOffset, a.length >>> 2)
    : null;
  for (let i = 0; i + 3 < a.length; i += 4) {
    if (a[i + 3] < 128) { a[i + 3] = 0; continue; }
    const key = ((a[i] >> 4) << 8) | ((a[i + 1] >> 4) << 4) | (a[i + 2] >> 4);
    if (words) words[i >>> 2] = LUT[key];
    else {
      const j = key << 2;
      a[i] = bytes[j]; a[i + 1] = bytes[j + 1]; a[i + 2] = bytes[j + 2]; a[i + 3] = 255;
    }
  }
}

/* ---------------------------------------------------------------------------
 * HEX string cache (for SVG builder)
 * ------------------------------------------------------------------------ */

/** Pre-computed "00"–"ff" strings. Avoids per-pixel toString(16).padStart. */
export const HEX = Array.from({ length: 256 }, (_, i) => i.toString(16).padStart(2, "0"));

export let activeColor = "#161A1A";

export function setActiveColor(hex: string): void {
  activeColor = hex;
}
