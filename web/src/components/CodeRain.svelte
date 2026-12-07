<script lang="ts">
  // The logo's code rain, falling: hex digits in phosphor green with a bright head, filling the parent (which
  // needs position: relative). About 14 frames a second; one still frame when the reader prefers reduced motion.
  let canvas: HTMLCanvasElement | undefined = $state();

  const BG = '#06120a', GREEN = '#3dff74', HEAD = '#dcffe6', GLYPHS = '0123456789ABCDEF', CELL = 15, STEP_MS = 70;

  $effect(() => {
    const c = canvas;
    const ctx = c?.getContext('2d');
    if (!c || !ctx) return;
    const still = matchMedia('(prefers-reduced-motion: reduce)').matches;
    const glyph = () => GLYPHS[(Math.random() * GLYPHS.length) | 0];
    let w = 0, h = 0, rows = 0;
    let ys: number[] = [], heads: string[] = [];

    const size = () => {
      const dpr = Math.min(window.devicePixelRatio || 1, 2);
      w = c.clientWidth;
      h = c.clientHeight;
      c.width = Math.round(w * dpr);
      c.height = Math.round(h * dpr);
      ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
      rows = Math.ceil(h / CELL);
      const cols = Math.ceil(w / CELL);
      // Columns start at staggered heights above the top, so the rain arrives unevenly.
      ys = Array.from({ length: cols }, () => -Math.floor(Math.random() * rows * 1.5));
      heads = Array.from({ length: cols }, glyph);
      ctx.fillStyle = BG;
      ctx.fillRect(0, 0, w, h);
    };

    const step = () => {
      ctx.fillStyle = 'rgba(6, 18, 10, 0.16)';
      ctx.fillRect(0, 0, w, h);
      ctx.font = `600 ${CELL - 3}px ui-monospace, SFMono-Regular, Menlo, Consolas, monospace`;
      ctx.textBaseline = 'top';
      ys.forEach((y, i) => {
        const x = i * CELL + 2;
        // Last frame's head turns green; the new head is bright.
        if (y > 0) {
          ctx.fillStyle = BG;
          ctx.fillRect(i * CELL, (y - 1) * CELL, CELL, CELL);
          ctx.fillStyle = GREEN;
          ctx.fillText(heads[i], x, (y - 1) * CELL + 1);
        }
        if (y >= 0) {
          heads[i] = glyph();
          ctx.fillStyle = HEAD;
          ctx.fillText(heads[i], x, y * CELL + 1);
        }
        ys[i] = y > rows && Math.random() > 0.9 ? -Math.floor(Math.random() * rows) : y + 1;
      });
    };

    size();
    const ro = new ResizeObserver(() => {
      size();
      if (still) for (let i = 0; i < rows * 2; i++) step();
    });
    ro.observe(c);
    if (still) {
      for (let i = 0; i < rows * 2; i++) step();
      return () => ro.disconnect();
    }
    let raf = 0, last = 0;
    const frame = (t: number) => {
      if (t - last >= STEP_MS) {
        last = t;
        step();
      }
      raf = requestAnimationFrame(frame);
    };
    raf = requestAnimationFrame(frame);
    return () => {
      cancelAnimationFrame(raf);
      ro.disconnect();
    };
  });
</script>

<canvas bind:this={canvas} aria-hidden="true"></canvas>

<style>
  canvas { position: absolute; inset: 0; width: 100%; height: 100%; display: block; }
</style>
