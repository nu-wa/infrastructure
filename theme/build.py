#!/usr/bin/env python3
"""Build every app's stylesheet from theme/, in the look of ksbh.

    theme/build.py           write the files the apps use
    theme/build.py --check   fail if one of them is not up to date

theme/apps/<app>.css starts with a comment that says where the result goes:

    /* out: flux/media/theme/sonarr.css */

and may use:

    @theme tokens;                the --k-* names of tokens.css
    @theme fonts;                 the @font-face rules
    @theme light;                 light when the system is, pictures included; else the app stays dark
    @theme apps/_shared.css;      another file of this folder
    @theme sky;                   the night sky on html and body: sky.css
    theme-url(city)               the city, to sit at the bottom
    theme-url(windows)            the windows that go out now and then, same size as the city
    theme-url(stars)              the stars at their smallest, a tile that repeats
    theme-url(stars-1)            a sixth of them at their largest, same tile; up to stars-6
    theme-url(scene)              all of it in one 16:9 picture, for places that take only one
    theme-url(font <file>)        a font of fonts/

The pictures stand still on purpose: a browser draws a moving background again 60 times a second.
The only movement is glow.js, which draws while the mouse does.

Everything becomes part of the file, so that no app needs anything from another site. A line
"asset: scene > path" in that first comment also writes a picture as a file of its own. The same goes for
"asset: font <file> > path" and "asset: glow > path", which is glow.js.
"""
import base64, functools, math, pathlib, re, sys

ROOT = pathlib.Path(__file__).resolve().parent.parent
HERE = ROOT / "theme"
AMBER = "#ffb732"
STAR_PARTS = 6


def ident(x, y):
    """The same cell always gets the same random number."""
    s = math.sin(x * 127.1 + y * 311.7) * 43758.5453
    return s - math.floor(s)


def js_round(v):
    return math.floor(v + 0.5)


@functools.cache
def city(width=1920, height=1016):
    """buildCity of crates/ksbh-ui/static/js/city.js: the brightness of each cell, and the windows."""
    cell = min(8, max(4.4, width / 190))
    cols, rows = math.ceil(width / cell), math.ceil(height / cell)
    tone = [[0.0] * cols for _ in range(rows)]
    windows, seed = [], 7

    def random():
        nonlocal seed
        seed = seed * 16807 % 2147483647
        return seed / 2147483647

    def between(low, high):
        return low + math.floor(random() * (high - low + 1))

    def block(x, y, w, h, value):
        for j in range(max(0, y), min(rows, y + h)):
            for i in range(max(0, x), min(cols, x + w)):
                tone[j][i] = value

    mosque = js_round(cols * (0.74 if width > 820 else 0.72))
    scale = min(1, rows / 108)

    def hill(x):
        return scale * (17 + 27 * math.exp(-(((x - mosque) / max(24, cols * 0.17)) ** 2))
                        + 5 * math.exp(-(((x - cols * 0.16) / (cols * 0.12)) ** 2)))

    ground = rows - js_round(hill(mosque)) + 3
    for x, y, w, h, value in [
        (-13, -23, 6, 30, 0.5), (-8, -23, 1, 30, 0.16), (-14, -24, 8, 1, 0.95), (-12, -30, 4, 6, 0.7),
        (-11, -28, 2, 3, 0), (-11, -31, 2, 1, 0.9), (-10, -34, 1, 3, 0.6),
        (-3, -6, 20, 12, 0.45), (-4, -7, 22, 1, 0.95),
    ]:
        block(mosque + x, ground + y, w, h, value)
    windows.append((mosque - 11, ground - 28, 2))
    for y in range(9):
        half = js_round(math.sqrt(81 - (8.5 - y) ** 2) * 0.95)
        for i in range(-half, half + 1):
            block(mosque + 7 + i, ground - 16 + y, 1, 1, 0.3 if i > half * 0.35 else 0.85)
    block(mosque + 7, ground - 20, 1, 4, 0.7)

    for depth, value in enumerate([0.13, 0.22, 0.34, 0.5, 0.72]):
        x = -between(0, 6)
        while x < cols:
            w = between(9, 15)
            top = rows - max(5, js_round(hill(x + w / 2) * (1 - depth * 0.2) + between(-2, 2)))
            windows = [v for v in windows if v[0] < x - 1 or v[0] >= x + w or v[1] < top - 1]
            block(x, top, w, rows - top, value)
            block(x + w - 1, top, 1, rows - top, value * 0.22)
            block(x, top, w - 1, 1, min(1, value * 1.5))
            if random() < 0.25:
                block(x + 2, top - 2, 3, 2, value)
            across = 3 if w > 11 else 2
            gap = (w - 1) / across
            for floor in range(2 if depth > 2 else 1):
                for i in range(across):
                    if random() >= 0.72:
                        continue
                    wx, wy = x + math.floor(gap * i + gap / 2), top + 3 + floor * 6
                    block(wx, wy, 1, 2, 0)
                    if random() < 0.62:
                        windows.append((wx, wy, 1))
            x += w
    return cols, rows, tone, [v for v in windows if v[1] < rows - 2]


# Dots are the round ends of dashes without length: a row of n equal dots is one short path.
DOTS = "path{fill:none;stroke:var(--ink);stroke-linecap:round;stroke-dasharray:0 1}"
# The colours of tokens.css and light.css: a picture cannot read those of the page.
DARK = "svg{--ink:#f4f1ea;--paper:#0a0a0a}"
LIGHT = "@media (prefers-color-scheme:light){svg{--ink:#17140e;--paper:#faf7f0}}"


def city_shapes(flickering):
    """The city with the windows that stay lit, and the shapes of the other windows."""
    cols, rows, tone, windows = city()
    top = next(y for y, row in enumerate(tone) if any(row))
    sizes, outline, lit, others = {}, [], "", ""
    for y in range(top, rows):
        x = 0
        while x < cols:
            value, n = tone[y][x], 1
            while x + n < cols and tone[y][x + n] == value:
                n += 1
            if value:
                sizes.setdefault(f"{0.9 * math.sqrt(value):.2f}", []).append(f"M{x} {y - top}h{n - 1 or ''}.1")
            x += n
    # The buildings hide the stars behind them.
    for x in range(cols):
        outline.append(f"V{next(y for y in range(top, rows) if tone[y][x]) - top - .5:g}h1")
    for x, y, size in windows:
        dots = "".join(f"M{x} {y - top + j}h{size - 1 or ''}.1" for j in range(size + 1))
        if size == 1 and ident(x, y) < 0.4:
            others += dots
        else:
            lit += dots
    shapes = f'<path style="fill:var(--paper);stroke:none" d="M-.5 {rows - top}{"".join(outline)}V{rows - top}z"/>'
    shapes += "".join(f'<path stroke-width="{d}" d="{"".join(p)}"/>' for d, p in sizes.items())
    window = '<path style="stroke:%s;stroke-width:.94" d="%s"/>'
    if flickering:
        return cols, rows - top, window % (AMBER, others)
    return cols, rows - top, shapes + window % (AMBER, lit)


def star_shapes(cols, rows, width, part=None):
    """0.7% of the cells. The parts are mixed, so that neighbours do not shine together."""
    dots = "".join(f"M{x} {y}h.1" for y in range(rows) for x in range(cols)
                   if ident(x, y) < 0.007 and (part is None or int(ident(y, x) * 60) % STAR_PARTS == part))
    return f'<path stroke-width="{width}" d="{dots}"/>'


def svg(cols, rows, shapes, light, extra=""):
    return (f'<svg xmlns="http://www.w3.org/2000/svg" viewBox="-.5 -.5 {cols} {rows}" width="{cols * 8}" '
            f'height="{rows * 8}"{extra}><style>{DARK}{LIGHT if light else ''}{DOTS}</style>{shapes}</svg>')


@functools.cache
def picture(name, light):
    if name in ("city", "windows"):
        return svg(*city_shapes(name == "windows"), light)
    if name.startswith("stars"):
        part = int(name[6:]) - 1 if name != "stars" else None
        return svg(150, 110, star_shapes(150, 110, ".36" if part is None else ".8", part), light)
    if name == "scene":
        high = 135
        cols, rows, shapes = city_shapes(False)
        shapes += city_shapes(True)[2]
        return svg(cols, high, f'<path style="fill:var(--paper);stroke:none" d="M-1-1h{cols + 1}v{high + 1}H-1z"/>'
                   + star_shapes(cols, high, ".36") + f'<g transform="translate(0 {high - rows})">{shapes}</g>',
                   light, ' preserveAspectRatio="xMidYMax slice"')
    raise SystemExit(f"theme-url({name}): unknown")


def resource(match, light):
    name = match[1].strip()
    if name.startswith("font "):
        kind, data = "font/woff2", (HERE / "fonts" / f"{name[5:]}.woff2").read_bytes()
    else:
        kind, data = "image/svg+xml", picture(name, light).encode()
    return f'url("data:{kind};base64,{base64.b64encode(data).decode()}")'


def expand(text, light):
    def include(match):
        name = match[1].strip()
        path = HERE / (name if name.endswith(".css") else f"{name}.css")
        return expand(path.read_text(), light).rstrip()
    text = re.sub(r"^@theme ([^;]+);", include, text, flags=re.M)
    return re.sub(r"theme-url\(([^)]+)\)", lambda match: resource(match, light), text)


def outputs():
    for source in sorted((HERE / "apps").glob("[!_]*.css")):
        text = source.read_text()
        head, _, body = text.partition("*/")
        out = re.search(r"out: (\S+)", head)
        light = "@theme light;" in body
        if not out:
            raise SystemExit(f"{source}: the first comment does not say where it goes")
        yield out[1], (f"/* Made by theme/build.py from theme/apps/{source.name}. */\n" + expand(body.lstrip("\n"), light)).encode()
        for name, path in re.findall(r"asset: ([\w -]+?) > (\S+)", head):
            if name == "glow":
                yield path, (HERE / "glow.js").read_bytes()
            elif name.startswith("font "):
                yield path, (HERE / "fonts" / f"{name[5:]}.woff2").read_bytes()
            else:
                yield path, picture(name, light).encode() + b"\n"


def main():
    stale = []
    for path, data in outputs():
        target = ROOT / path
        if target.is_file() and target.read_bytes() == data:
            continue
        stale.append(path)
        if "--check" not in sys.argv:
            target.parent.mkdir(parents=True, exist_ok=True)
            target.write_bytes(data)
    print("\n".join(stale) or "theme: everything is up to date")
    sys.exit(1 if stale and "--check" in sys.argv else 0)


if __name__ == "__main__":
    main()
