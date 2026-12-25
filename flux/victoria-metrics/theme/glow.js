// The sky of ksbh's city.js that answers the mouse: dots light up around it and fade behind it, and a
// click sends out a ring. It draws behind the page, over the still pictures of sky.css, and only while
// something glows. It reads nothing from the page and sends nothing anywhere.
(() => {
  if (matchMedia("(prefers-reduced-motion: reduce)").matches || !matchMedia("(hover: hover)").matches) return;
  const CELL = 8;
  const REACH = CELL * 14;
  const canvas = document.createElement("canvas");
  const ctx = canvas.getContext("2d");
  // Behind the city (-2), whose houses are solid.
  canvas.style.cssText = "position:fixed;top:0;left:0;width:100%;height:100%;z-index:-3;pointer-events:none";
  canvas.setAttribute("aria-hidden", "true");

  // Sky dots go from dim to bright blue.
  const BLUES = Array.from({ length: 8 }, (_, i) => {
    const mix = (from, to) => Math.round(from + ((to - from) * i) / 7);
    return `rgb(${mix(52, 223)},${mix(64, 231)},${mix(104, 255)})`;
  });
  const ease = (v) => {
    const x = Math.max(0, Math.min(1, v));
    return x * x * (3 - 2 * x);
  };

  let cols, rows, left, glow;
  const lit = new Set(); // cells that still glow
  const pointer = { x: 0, y: 0, fromX: 0, fromY: 0, inside: false };
  let rings = [];
  let last = 0;
  let running = false;

  const resize = () => {
    const ratio = Math.min(devicePixelRatio || 1, 2);
    canvas.width = innerWidth * ratio;
    canvas.height = innerHeight * ratio;
    ctx.setTransform(ratio, 0, 0, ratio, 0, 0);
    // The same grid as the stars: a tile of 1200px from the middle of the page.
    left = ((((innerWidth - 1200) / 2) % CELL) + CELL) % CELL - CELL;
    cols = Math.ceil((innerWidth - left) / CELL);
    rows = Math.ceil(innerHeight / CELL);
    glow = new Float32Array(cols * rows);
    lit.clear();
  };

  // Every cell of a box around a point.
  const around = (x, y, reach, visit) => {
    const toX = Math.min(cols - 1, Math.floor((x + reach - left) / CELL));
    const toY = Math.min(rows - 1, Math.floor((y + reach) / CELL));
    for (let j = Math.max(0, Math.floor((y - reach) / CELL)); j <= toY; j++)
      for (let i = Math.max(0, Math.floor((x - reach - left) / CELL)); i <= toX; i++)
        visit(j * cols + i, left + (i + 0.5) * CELL, (j + 0.5) * CELL);
  };

  const frame = (now) => {
    const step = Math.min(0.05, (now - last) / 1000);
    last = now;
    const follow = 1 - Math.exp(-step * 12);
    const { fromX, fromY } = pointer;
    const moveX = (pointer.x - fromX) * follow;
    const moveY = (pointer.y - fromY) * follow;
    const moved = moveX * moveX + moveY * moveY;
    pointer.fromX += moveX;
    pointer.fromY += moveY;

    const fall = Math.exp(-step * 1.9);
    for (const i of lit) if ((glow[i] *= fall) < 0.02) (glow[i] = 0), lit.delete(i);

    // A mouse that rests lets the sky go dark again, so that nothing has to be drawn.
    if (pointer.inside && now - pointer.at < 1500) {
      const rise = 1 - Math.exp(-step * 16);
      around(fromX + moveX / 2, fromY + moveY / 2, REACH + Math.sqrt(moved) / 2, (i, px, py) => {
        // Distance to the path the light took since the last frame, so a fast mouse leaves no gaps.
        const along = moved ? Math.max(0, Math.min(1, ((px - fromX) * moveX + (py - fromY) * moveY) / moved)) : 0;
        const light = ease(1 - Math.hypot(px - fromX - moveX * along, py - fromY - moveY * along) / REACH) * 0.9;
        if (light > glow[i]) (glow[i] += (light - glow[i]) * rise), lit.add(i);
      });
    }

    const blues = BLUES.map(() => []);
    const add = (light, x, y) => light > 0.02 && blues[Math.min(7, Math.floor(light * 9))].push(x, y, CELL * 0.44 * Math.sqrt(light));
    rings = rings.filter((ring) => now - ring.start < 1600);
    const wave = new Map();
    for (const ring of rings) {
      const age = (now - ring.start) / 1600;
      const radius = ease(age ** 0.7) * CELL * 60;
      around(ring.x, ring.y, radius + CELL * 9, (i, px, py) => {
        const off = (Math.hypot(px - ring.x, py - ring.y) - radius) / (CELL * 3.5);
        const light = Math.exp(-off * off) * (1 - age) * 0.8;
        if (light > 0.02 && light > (wave.get(i) ?? glow[i])) wave.set(i, light);
      });
    }
    const draw = (i, light) => add(light, left + ((i % cols) + 0.5) * CELL, (Math.floor(i / cols) + 0.5) * CELL);
    for (const i of lit) if (!wave.has(i)) draw(i, glow[i]);
    for (const [i, light] of wave) draw(i, light);

    ctx.clearRect(0, 0, innerWidth, innerHeight);
    blues.forEach((list, n) => {
      ctx.beginPath();
      for (let k = 0; k < list.length; k += 3) {
        ctx.moveTo(list[k] + list[k + 2], list[k + 1]);
        ctx.arc(list[k], list[k + 1], list[k + 2], 0, 7);
      }
      ctx.fillStyle = BLUES[n];
      ctx.fill();
    });
    running = lit.size > 0 || rings.length > 0;
    if (running) requestAnimationFrame(frame);
  };
  const run = () => {
    if (running) return;
    running = true;
    last = performance.now();
    requestAnimationFrame(frame);
  };

  const start = () => {
    resize();
    document.body.prepend(canvas);
    addEventListener("resize", resize);
    addEventListener("pointermove", (event) => {
      if (event.pointerType === "touch") return;
      if (!pointer.inside) (pointer.fromX = event.clientX), (pointer.fromY = event.clientY);
      Object.assign(pointer, { x: event.clientX, y: event.clientY, inside: true, at: performance.now() });
      run();
    }, { passive: true });
    document.documentElement.addEventListener("pointerleave", () => (pointer.inside = false));
    addEventListener("pointerdown", (event) => {
      rings.push({ x: event.clientX, y: event.clientY, start: performance.now() });
      run();
    }, { passive: true });
  };
  if (document.body) start();
  else addEventListener("DOMContentLoaded", start);
})();
