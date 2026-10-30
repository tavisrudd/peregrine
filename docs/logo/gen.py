"""Procedural peregrine stoop, rasterised to quadrant blocks.

Body frame: u runs from the beak (0) to the tail tip (~0.95); v is perpendicular
(v>0 = near wing, lower-right on screen). The frame is rotated so the bird
dives toward the lower left at ANGLE below horizontal; 63.4 deg matches the
slope of a chain of '╱' characters, so speed lines align with the body axis.
"""
import math, sys

P = dict(angle=63.4, splay=8.0, chest=0.10, wing_w=1.0, far_w=0.85, tail_end=0.88, eye=0.015, mous_w=0.014, head=0.10, bar=4, eye_u=0.06, ring=1.8, mous_f=0.02, mous_b=0.025, back='scallop', bar_tilt=0.0, bar_gap=0, plain_breast=False, mini=False)

def catmull(pts, n=8):
    out = []
    pts = [pts[0]] + pts + [pts[-1]]
    for i in range(1, len(pts) - 2):
        p0, p1, p2, p3 = pts[i - 1], pts[i], pts[i + 1], pts[i + 2]
        for k in range(n):
            t = k / n
            out.append(tuple(0.5 * ((2 * p1[d]) + (-p0[d] + p2[d]) * t +
                                   (2 * p0[d] - 5 * p1[d] + 4 * p2[d] - p3[d]) * t * t +
                                   (-p0[d] + 3 * p1[d] - 3 * p2[d] + p3[d]) * t ** 3) for d in (0, 1)))
    out.append(pts[-2])
    return out

def in_poly(x, y, pts):
    c = False
    for i in range(len(pts)):
        x1, y1 = pts[i]; x2, y2 = pts[i - 1]
        if (y1 > y) != (y2 > y) and x < x1 + (y - y1) * (x2 - x1) / (y2 - y1):
            c = not c
    return c

def body_r(u):
    c = P['chest']
    if u < 0 or u > P['tail_end']: return 0
    if u < 0.15:  # round head
        hr = P['head']
        if u < 0.08:
            return hr * math.sqrt(max(0, 1 - ((u - 0.08) / 0.08) ** 2))
        return hr - (hr - 0.067) * (u - 0.08) / 0.07
    if u < 0.34:  # neck swelling into chest
        return 0.067 + (c - 0.067) * math.sin((u - 0.15) / 0.19 * math.pi / 2)
    if u < 0.68:  # chest tapering to tail base
        t = (u - 0.34) / 0.34
        return c - (c - 0.03) * (t ** 1.3)
    t = (u - 0.68) / (P['tail_end'] - 0.68)  # tail: closed, faintly fanned
    return 0.03 + 0.02 * t

def make_wing(side):
    lead = [(0.25, 0.06), (0.29, 0.16), (0.37, 0.225), (0.50, 0.245), (0.70, 0.23), (0.88, 0.20), (1.04, 0.16)]
    trail = [(1.04, 0.16), (0.94, 0.15), (0.84, 0.14), (0.72, 0.12), (0.62, 0.09), (0.56, 0.05)]
    pts = catmull(lead) + catmull(trail)
    a = math.radians(P['splay'])
    su, sv = 0.27, 0.06
    w = P['wing_w'] * (P['far_w'] if side < 0 else 1)
    out = []
    for u, v in pts:
        du, dv = u - su, (v - sv) * w
        out.append((su + du * math.cos(a) - dv * math.sin(a), side * (sv + du * math.sin(a) + dv * math.cos(a))))
    return out

def build():
    global NEAR, FAR
    NEAR, FAR = make_wing(1), make_wing(-1)

BEAK = [(0.02, -0.035), (-0.02, -0.022), (-0.05, 0.0), (-0.045, 0.02), (-0.03, 0.03), (-0.025, 0.016), (-0.008, 0.02), (0.01, 0.045), (0.035, 0.0)]

EMPTY, CHEEK, HOOD, MOUS, EYE, RING, BEAKT, BREAST, BACK, NEARW, FARW, TAIL = range(12)

def classify(u, v):
    r = body_r(u)
    if in_poly(u, v, BEAK):
        return BEAKT
    if r > 0 and abs(v) <= r:
        e = (u - P['eye_u']) ** 2 + (v + 0.016) ** 2
        if e < P['eye'] ** 2: return EYE
        if e < (P['eye'] * P['ring']) ** 2: return RING
        if u < 0.19:
            if v > 0.06: return CHEEK                      # white throat
            if P['eye_u'] - P['mous_f'] < u < P['eye_u'] + P['mous_b'] + 0.2 * v and v > -0.005:
                return MOUS                                # malar stripe under the eye
            if u > P['eye_u'] + P['mous_b'] + 0.2 * v and v > -0.012 and u < 0.17:
                return CHEEK                               # cheek patch behind it
            return HOOD
        if u > 0.68: return TAIL
        if v > 0.2 * r and u < 0.62:
            return CHEEK if u < 0.2 else BREAST
        return BACK
    if in_poly(u, v, NEAR): return NEARW
    if in_poly(u, v, FAR): return FARW
    return EMPTY

def to_frame(x, y):
    a = math.radians(P['angle'])
    ca, sa = math.cos(a), math.sin(a)
    return x * ca - y * sa, (x * sa + y * ca)

def sample(W, H, px_w, px_h, scale, hx, hy):
    """Cell grid W x H, px_w x px_h samples per cell; head at (hx, hy) in row units.
    Returns rows of (tone, u, v)."""
    g = []
    for j in range(H * px_h):
        row = []
        for i in range(W * px_w):
            x = (i + 0.5) / px_w * 0.5 / scale - hx
            y = (j + 0.5) / px_h / scale - hy
            u, v = to_frame(x, y)
            row.append((classify(u, v), u, v))
        g.append(row)
    return g

def stripe(x, period, on):
    """True on `on` fraction of a stripe pattern with the given period (frame units)."""
    return (x / period) % 1.0 < on

BODY = (CHEEK, HOOD, MOUS, EYE, RING, BREAST, BACK, TAIL)

def lit(g, i, j, texture, px):
    """Ink convention: a lit pixel is ink (dark plumage on a print)."""
    t, u, v = g[j][i]
    if t == EMPTY: return False
    if not texture: return t != EYE
    nb = []
    for di, dj in ((1, 0), (-1, 0), (0, 1), (0, -1)):
        jj, ii = j + dj, i + di
        nb.append(g[jj][ii][0] if (0 <= jj < len(g) and 0 <= ii < len(g[0])) else EMPTY)
    if EMPTY in nb: return True                  # outline of the block
    if t in (NEARW, FARW) and any(n in BODY for n in nb): return False   # carved gap where wing meets body
    if P['mini']: return t != EYE
    if t in (HOOD, MOUS, BEAKT, EYE): return True
    if t in (CHEEK, RING): return False
    if t == BREAST and P['plain_breast']: return False
    if t == BREAST: return stripe(u + P['bar_tilt'] * v, px * P['bar'], 0.3) and not (P['bar_gap'] and stripe(v, px * P['bar_gap'], 0.25))
    if t == BACK: return P['back'] == 'solid' or not (stripe(u + 1.2 * abs(v), px * 6, 0.17) and stripe(v, px * 5, 0.6))
    if t == TAIL: return P['back'] == 'solid' or not stripe(u, px * 3, 0.34)
    if t == NEARW: return stripe(v - 0.12 * u, px * 2.6, 0.62)        # long primaries
    if t == FARW: return stripe(v + 0.12 * u, px * 3, 0.55)
    return True

QUAD = ' ▘▝▀▖▌▞▛▗▚▐▜▄▙▟█'

def quads(W, H, scale, hx, hy, texture=False):
    g = sample(W, H, 2, 2, scale, hx, hy)
    px = 0.5 / scale
    out = []
    for cy in range(H):
        line = ''
        for cx in range(W):
            m = 0
            for k, (dx, dy) in enumerate(((0, 0), (1, 0), (0, 1), (1, 1))):
                if lit(g, cx * 2 + dx, cy * 2 + dy, texture, px):
                    m |= 1 << k
            line += QUAD[m]
        out.append(line)
    return out

def to_cell(u, v, scale, hx, hy):
    """Inverse of to_frame + sample: body-frame point -> (row, col) cell."""
    a = math.radians(P['angle'])
    ca, sa = math.cos(a), math.sin(a)
    x = u * ca + v * sa
    y = -u * sa + v * ca
    return int((y + hy) * scale), int((x + hx) * scale * 2)

def streaks(lines, specs, scale, hx, hy, ch='╱'):
    """Speed lines parallel to the body axis: each spec (v, u0, u1, dash, gap) runs from
    body-frame (u0, v) toward the tail to u1, as dashes of `dash` cells split by `gap` blanks."""
    grid = [list(l) for l in lines]
    a = math.radians(P['angle'])
    step_u = math.hypot(0.5 / scale, 1.0 / scale)  # one cell up-right along the axis
    for v, u0, u1, dash, gap in specs:
        r, c = to_cell(u0, v, scale, hx, hy)
        k, u = 0, u0
        while u <= u1:
            if 0 <= r < len(grid) and 0 <= c < len(grid[0]) and k % (dash + gap) < dash:
                if grid[r][c] == ' ':
                    grid[r][c] = ch
            r -= 1; c += 1; k += 1; u += step_u
    return [''.join(g) for g in grid]

def show(lines):
    for l in lines:
        print(l.rstrip())

if __name__ == '__main__':
    import json
    cfg = json.loads(sys.argv[1]) if len(sys.argv) > 1 else {}
    P.update(cfg.get('P', {}))
    build()
    W, H, scale, hx, hy = cfg.get('W', 70), cfg.get('H', 36), cfg.get('scale', 30), cfg.get('hx', 0.25), cfg.get('hy', 1.1)
    out = quads(W, H, scale, hx, hy, texture=cfg.get('tex', False))
    if 'streaks' in cfg:
        out = streaks(out, cfg['streaks'], scale, hx, hy, cfg.get('ch', '╱'))
    show(out)
