// A GIF taken apart, frame by frame. A browser plays one without letting
// anybody choose the moment; `ImageDecoder` would, but only over HTTPS,
// and at home Moli is often read over plain HTTP.

/** The frames of a GIF, each a full picture: `{ width, height, frames }`,
 *  a frame being RGBA bytes. Throws on what is not a GIF. */
export function readGif(buffer) {
  const b = new Uint8Array(buffer);
  const u16 = (i) => b[i] | (b[i + 1] << 8);
  if (b.length < 13 || String.fromCharCode(...b.subarray(0, 4)) !== 'GIF8') throw new Error('not a GIF');
  const width = u16(6);
  const height = u16(8);
  if (!width || !height || width * height > 4_000_000) throw new Error('GIF size');
  const colours = (flags) => 3 << ((flags & 7) + 1);
  let i = 13;
  let global = null;
  if (b[10] & 0x80) {
    global = b.subarray(i, i + colours(b[10]));
    i += global.length;
  }
  const screen = new Uint8ClampedArray(width * height * 4);
  const frames = [];
  let clear = -1;
  let disposal = 0;
  const blocks = () => {
    const parts = [];
    while (i < b.length && b[i]) {
      parts.push(b.subarray(i + 1, i + 1 + b[i]));
      i += b[i] + 1;
    }
    i += 1;
    return parts;
  };
  while (i < b.length && b[i] !== 0x3b) {
    if (b[i] === 0x21) {
      if (b[i + 1] === 0xf9) {
        disposal = (b[i + 3] >> 2) & 7;
        clear = b[i + 3] & 1 ? b[i + 6] : -1;
      }
      i += 2;
      blocks();
      continue;
    }
    if (b[i] !== 0x2c) throw new Error('GIF block');
    const [x0, y0, w, h, flags] = [u16(i + 1), u16(i + 3), u16(i + 5), u16(i + 7), b[i + 9]];
    i += 10;
    if (x0 + w > width || y0 + h > height) throw new Error('GIF frame');
    let palette = global;
    if (flags & 0x80) {
      palette = b.subarray(i, i + colours(flags));
      i += palette.length;
    }
    if (!palette) throw new Error('GIF colours');
    const bits = b[i];
    i += 1;
    const pixels = unpack(blocks(), bits, w * h);
    const before = disposal === 3 ? screen.slice() : null;
    const rows = flags & 0x40 ? interlaced(h) : null;
    for (let k = 0; k < pixels.length; k++) {
      const c = pixels[k];
      if (c === clear) continue;
      const y = Math.floor(k / w);
      const at = ((y0 + (rows ? rows[y] : y)) * width + x0 + (k % w)) * 4;
      screen[at] = palette[c * 3];
      screen[at + 1] = palette[c * 3 + 1];
      screen[at + 2] = palette[c * 3 + 2];
      screen[at + 3] = 255;
    }
    frames.push(screen.slice());
    if (before) screen.set(before);
    else if (disposal === 2) for (let y = y0; y < y0 + h; y++) screen.fill(0, (y * width + x0) * 4, (y * width + x0 + w) * 4);
    clear = -1;
    disposal = 0;
  }
  if (!frames.length) throw new Error('empty GIF');
  return { width, height, frames };
}

const interlaced = (h) => [[0, 8], [4, 8], [2, 4], [1, 2]].flatMap(([from, step]) => Array.from({ length: Math.max(0, Math.ceil((h - from) / step)) }, (_, k) => from + k * step));

/** GIF's LZW: the colour numbers of `size` pixels. */
function unpack(parts, bits, size) {
  if (bits < 1 || bits > 8) throw new Error('GIF data');
  const out = new Uint8Array(size);
  const prefix = new Uint16Array(4096);
  const suffix = new Uint8Array(4096);
  const stack = new Uint8Array(4097);
  const reset = 1 << bits;
  const end = reset + 1;
  let next = end + 1;
  let width = bits + 1;
  let last = -1;
  let first = 0;
  let n = 0;
  let held = 0;
  let count = 0;
  for (let c = 0; c < reset; c++) suffix[c] = c;
  for (const part of parts) {
    for (const byte of part) {
      held |= byte << count;
      count += 8;
      while (count >= width) {
        let code = held & ((1 << width) - 1);
        held >>>= width;
        count -= width;
        if (code === end) return out;
        if (code === reset) {
          next = end + 1;
          width = bits + 1;
          last = -1;
          continue;
        }
        if (code > next || (last < 0 && code >= reset)) throw new Error('GIF data');
        const seen = code;
        let top = 0;
        if (code === next) {
          stack[top++] = first;
          code = last;
        }
        while (code >= reset) {
          stack[top++] = suffix[code];
          code = prefix[code];
        }
        first = suffix[code];
        stack[top++] = first;
        while (top && n < size) out[n++] = stack[--top];
        if (last >= 0 && next < 4096) {
          prefix[next] = last;
          suffix[next] = first;
          next += 1;
          if (next === 1 << width && width < 12) width += 1;
        }
        last = seen;
      }
    }
  }
  return out;
}
