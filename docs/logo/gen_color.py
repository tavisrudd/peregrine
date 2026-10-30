"""Truecolor ANSI peregrine: reuses gen.py's body/wing geometry, adds a detailed beak,
per-region palettes with lighting, shade-glyph gradients and stippled textures.

Each cell holds 2x2 pixels. A cell whose pixels all sit in one smoothly shaded region
is drawn with a shade glyph (space, ░ ▒ ▓ █) mixing that region's dark and light
colours; any other cell picks the best two-colour quadrant glyph for its pixels.
"""
import json, math, sys
import gen
from gen import P, in_poly, catmull, stripe

# ---- beak (body frame: u<0 is in front of the face, v>0 is the throat side) ----
UPPER, LOWER, CERE, NOSTRIL, GAPE = range(20, 25)

UPPER_HI, GAPE_Y = 25, 26

def bez(p0, p1, p2, p3, n=24):
    out = []
    for k in range(n + 1):
        t = k / n; m = 1 - t
        out.append(tuple(m**3 * p0[d] + 3 * m * m * t * p1[d] + 3 * m * t * t * p2[d] + t**3 * p3[d] for d in (0, 1)))
    return out

def beak_shapes():
    """Peregrine bill as vector curves in units of the bill length L:
    a = forward from the base, b = across (+ toward the throat).
    The culmen is one cubic arc that rolls over into a claw-like hook bending back
    under toward the lower mandible; the cutting edge returns from the tip through
    the tomial tooth to the gape."""
    G = P['bill']
    tip = G['tip']
    culmen = bez((0.0, G['base']), G['c1'], G['c2'], tip, 40)
    inner = bez(tip, G['i1'], G['i2'], G['notch'], 16)             # underside of the hook
    na, nb = G['notch']
    tooth = [(na - 0.035, nb + 0.05), (na - 0.07, nb - 0.01)]       # tomial tooth
    e = G['edge']
    edge = bez((na - 0.09, nb - 0.02), (0.40, e), (0.18, e), (0.0, e), 10)
    up = culmen + inner[1:] + tooth + edge
    la, lb0, lb1 = G['lower']                                       # length, top b, bottom b
    lo = bez((0.0, lb0), (0.45 * la, lb0), (0.85 * la, lb0 + 0.02), (la, lb0 + 0.05), 10) + \
         bez((la, lb0 + 0.05), (0.9 * la, lb1), (0.4 * la, lb1), (0.0, lb1), 10)[1:]
    return culmen, up, lo

def beak_polys():
    s, L, ub = P['beak'], 0.066 * P['beak'], P['beak_base']
    culmen, up, lo = beak_shapes()
    th = math.radians(P['bill']['turn'])
    fu, fv = -math.cos(th), -math.sin(th)          # forward along the bill (turned toward the back)
    su_, sv_ = -math.sin(th), math.cos(th)          # across the bill, toward the throat
    tf = lambda pts: [(ub + a * L * fu + b * L * su_, a * L * fv + b * L * sv_) for a, b in pts]
    global CULMEN
    CULMEN = tf(culmen)
    return tf(up), tf(lo)

def seg_dist(px_, py_, ax, ay, bx, by):
    dx, dy = bx - ax, by - ay
    t = max(0.0, min(1.0, ((px_ - ax) * dx + (py_ - ay) * dy) / (dx * dx + dy * dy + 1e-12)))
    return math.hypot(px_ - ax - t * dx, py_ - ay - t * dy), t

def culmen_pos(u, v):
    """(distance to the culmen curve, arc parameter 0..1 of the nearest point)."""
    best = (9.0, 0.0)
    n = len(CULMEN) - 1
    for k in range(n):
        d, t = seg_dist(u, v, *CULMEN[k], *CULMEN[k + 1])
        if d < best[0]:
            best = (d, (k + t) / n)
    return best

def beak_ab(u, v):
    th = math.radians(P['bill']['turn'])
    du = u - P['beak_base']
    return du * -math.cos(th) + v * -math.sin(th), du * -math.sin(th) + v * math.cos(th)

CHIN = []

def face(u, v):
    """Base classifier with the stoop-photo face: pale chin and throat running forward
    under the bill, a moustache wedge widening as it drops, and a smooth chin line
    filling the notch between the lower mandible and the throat."""
    t = base_classify(u, v)
    F = P.get('face')
    if not F:
        return t
    if F.get('chin_line') and t != E.EMPTY and v > 0:
        # straight chin line: from just behind the lower mandible back to the throat,
        # so the head tapers to the bill as in the stoop photo
        u0, v0, u1 = F['chin_line']
        if u < u1:
            lim = v0 + (gen.body_r(u1) - v0) * max(0.0, (u - u0) / (u1 - u0))
            if v > lim:
                return E.EMPTY
    eu = P['eye_u']
    if F.get('halo') and t in (E.HOOD, E.MOUS, E.CHEEK):
        # grey hood all around the yellow eye ring
        if math.hypot(u - eu, v + 0.016) < P['eye'] * P['ring'] + F['halo']:
            return E.HOOD
    if F.get('mous_poly') and t in (E.HOOD, E.MOUS, E.CHEEK) and u < 0.19 and v > -0.006:
        # moustache as one dark band from the corner of the mouth, under and behind
        # the eye, back to the throat edge; grey hood in front, pale cheek behind
        if in_poly(u, v, F['mous_poly']):
            lim = gen.body_r(u)
            if F.get('chin_line'):
                u0, v0, u1 = F['chin_line']
                if u < u1:
                    lim = min(lim, v0 + (gen.body_r(u1) - v0) * max(0.0, (u - u0) / (u1 - u0)))
            if v > lim - F.get('edge_grey', 0.0):
                return E.HOOD                       # grey strip along the throat edge
            return E.MOUS
        return E.HOOD if u < F['cheek_u'] else E.CHEEK
    if t in (E.HOOD, E.MOUS, E.CHEEK) and u < 0.17 and v > -0.004:
        front = eu - F['mf'] - F['mf_slope'] * v
        back = eu + F['mb'] + F['mb_slope'] * v
        if front < u < back and v < F['mous_end']:
            return E.MOUS                                   # dark malar wedge dropping from the eye
        if v > F['chin_v'] and u <= front:
            return F.get('chin_region', E.CHEEK)            # chin in front of the moustache (grey hood in the photo)
        if t == E.MOUS:
            return E.CHEEK
    if t == E.EMPTY and CHIN and in_poly(u, v, CHIN):
        return E.CHEEK
    return t

def classify(u, v):
    s, L = P['beak'], 0.066 * P['beak']
    a, b = beak_ab(u, v)
    if -0.002 < a < L * 1.1:
        if in_poly(u, v, UP):
            if P['cere'] and a < P['bill'].get('cere_a', 0.16) * L and (b < 0.0 or P['bill'].get('cere_wrap')):
                if (a - 0.08 * L) ** 2 + (b + 0.14 * L) ** 2 < (P['bill'].get('nostril', 0.07) * L) ** 2:
                    return NOSTRIL
                return CERE
            d, t = culmen_pos(u, v)
            if d < P['bill']['ridge'] * L and t < 0.97:
                return UPPER_HI                   # lit ridge following the culmen arc
            return UPPER
        if in_poly(u, v, LO):
            if a < 0.1 * L and P['gape_yellow']:
                return GAPE_Y
            return LOWER
        G = P['bill']
        if 0.0 < a < 0.95 * G['lower'][0] * L and G['edge'] * L < b < G['lower'][1] * L:
            return GAPE                           # dark line of the mouth under the cutting edge
    return face(u, v)

# ---- bill drawn in screen space ----
# At the dive angle the bill points almost straight down, where half-cell pixels are
# coarsest. Designing it in screen space lets the bill sit in classic profile (pointing
# down-left, hook curling down), which puts the arc along the finer horizontal axis.
# Coordinates are row-height units, isotropic, origin at the front of the head, y down.
SB = {}

def to_screen(u, v):
    a = math.radians(P['angle'])
    return u * math.cos(a) + v * math.sin(a), -u * math.sin(a) + v * math.cos(a)

def screen_bill():
    S = P['bill']['S']
    sc = lambda pts: [(x * S, y * S) for x, y in pts]
    A, G = (-0.045, -0.036), (0.020, 0.010)
    T = P['bill']['T']
    culmen = bez(A, P['bill']['k1'], P['bill']['k2'], T, 48)
    inner = bez(T, P['bill']['j1'], P['bill']['j2'], (-0.071, 0.019), 16)
    tooth = [(-0.064, 0.025), (-0.057, 0.016)]
    edge = bez((-0.050, 0.015), (-0.030, 0.013), (0.000, 0.011), G, 10)
    up = culmen + inner[1:] + tooth + edge + [(0.004, -0.014)]
    lo = bez((0.020, 0.016), (-0.010, 0.018), (-0.035, 0.019), (-0.050, 0.022), 10) + \
         bez((-0.050, 0.022), (-0.045, 0.032), (-0.020, 0.036), (0.012, 0.030), 10)[1:]
    SB.update(up=sc(up), lo=sc(lo), culmen=sc(culmen), A=sc([A])[0], G=sc([G])[0],
              nostril=sc([(-0.040, -0.020)])[0], S=S)

def culmen_pos_s(x, y):
    best = (9.0, 0.0)
    C = SB['culmen']; n = len(C) - 1
    for k in range(n):
        d, t = seg_dist(x, y, *C[k], *C[k + 1])
        if d < best[0]:
            best = (d, (k + t) / n)
    return best

def classify_screen(u, v):
    x, y = to_screen(u, v)
    S = SB['S']
    if -0.13 * S < x < 0.04 * S and -0.06 * S < y < 0.08 * S:
        if in_poly(x, y, SB['up']):
            d_base, tb = seg_dist(x, y, *SB['A'], *SB['G'])
            if P['cere'] and d_base < P['bill']['cere_w'] * S and tb < P['bill']['cere_t']:   # fleshy saddle at the top of the base
                if math.hypot(x - SB['nostril'][0], y - SB['nostril'][1]) < 0.0065 * S:
                    return NOSTRIL
                return CERE
            d, t = culmen_pos_s(x, y)
            if d < P['bill']['ridge'] * S and t < 0.96:
                return UPPER_HI
            return UPPER
        if in_poly(x, y, SB['lo']):
            return LOWER
    return base_classify(u, v)

def bill_colour_screen(t, u, v):
    x, y = to_screen(u, v)
    if t == LOWER:
        f = 1.0 - max(0.0, min(1.0, (SB['G'][0] - x) / (0.07 * SB['S'])))
        return (t, mix(*PAL[t], 0.3 + 0.7 * f), None)
    d, tc = culmen_pos_s(x, y)
    f = 1.0 - max(0.0, min(1.0, (tc - 0.25) / 0.45))
    if t == UPPER:
        f -= 0.25 * max(0.0, min(1.0, d / (0.03 * SB['S'])))     # flank turns into shadow below the ridge
    col = mix(*PAL[t], f)
    if tc > P['bill']['dark']:
        col = mix(col, TIP_C, min(1.0, (tc - P['bill']['dark']) / 0.18))
    return (t, col, None)

def near_bill_screen(u, v):
    x, y = to_screen(u, v)
    S = SB['S']
    return -0.14 * S < x < 0.05 * S and -0.07 * S < y < 0.09 * S

# ---- palette ----
def hx(c):
    return tuple(int(c[i:i + 2], 16) for i in (1, 3, 5))

def mix(a, b, f):
    f = max(0.0, min(1.0, f))
    return tuple(round(a[k] + (b[k] - a[k]) * f) for k in range(3))

E = gen
# region -> (dark, light); f in [0,1] picks between them
PAL = {
    E.HOOD:   ('#2e3945', '#6d7e90'),
    E.MOUS:   ('#262e38', '#323b46'),
    E.CHEEK:  ('#cdbf9f', '#f2e9d5'),
    E.EYE:    ('#060606', '#202020'),
    E.RING:   ('#cf8a18', '#f6b734'),
    E.BREAST: ('#d0bc93', '#ecdec2'),
    E.BACK:   ('#262e37', '#6b7988'),
    E.TAIL:   ('#2c3540', '#66737f'),
    E.NEARW:  ('#2a333d', '#7e8d9d'),
    E.FARW:   ('#1c232b', '#4f5b68'),
    UPPER:    ('#333d48', '#8ea2b5'),
    UPPER_HI: ('#5d6b79', '#d3dee8'),
    GAPE_Y:   ('#d0820f', '#f7b52c'),
    LOWER:    ('#4a5560', '#9fadba'),
    CERE:     ('#d0820f', '#f7b52c'),
    NOSTRIL:  ('#2a1c08', '#3a2a10'),
    GAPE:     ('#141414', '#2a2a2a'),
}
PAL = {k: (hx(a), hx(b)) for k, (a, b) in PAL.items()}
BAR = hx('#4a3c30')          # breast barring
FEATHER = hx('#b3c0cc')      # pale carved feather edges on the wings
FEATHER_FAR = hx('#7a8796')
TAIL_BAR = hx('#a2aebb')
EYE_GLINT = hx('#f4f4f4')
RIM_C = hx('#a9b7c5')
TIP_C = hx('#0d0f12')
RIM = {UPPER, UPPER_HI, LOWER, E.HOOD}
STREAK = (hx('#9aa6b2'), hx('#38414a'))

# regions drawn as smooth shade gradients when a cell is entirely inside them
SMOOTH = {E.HOOD, E.CHEEK, E.BACK, E.NEARW, E.FARW, E.TAIL, E.BREAST}

def light(u, v, r):
    """Lighting: light from the bird's back (v<0), falling off toward the belly."""
    return 0.55 - 0.45 * (v / max(r, 0.04))

def pixel(t, u, v, i, j, px):
    """Return (region, rgb, f) for one pixel; region None = background."""
    if t == E.EMPTY:
        return None
    r = gen.body_r(u)
    if t in (E.NEARW, E.FARW):
        span = (u - 0.25) / 0.8                    # 0 at shoulder, 1 at tip
        f = 0.75 - 0.45 * span
        if t == E.NEARW and not P['flat'] and stripe(v - 0.12 * u, px * 2.6, 0.3):
            return (t, mix(FEATHER, PAL[t][0], span * 0.6), None)
        if t == E.FARW and not P['flat'] and stripe(v + 0.12 * u, px * 3, 0.25):
            return (t, FEATHER_FAR, None)
        return (t, mix(*PAL[t], f), f)
    if t == E.BREAST:
        if not P['flat'] and stripe(u, px * P['bar'], 0.3) and not stripe(v - 0.3 * u, px * 5, 0.3):
            return (t, BAR, None)
        f = 0.85 - 0.6 * max(0.0, (v - 0.2 * r) / max(r, 0.04)) ** 1.5
        return (t, mix(*PAL[t], f), f)
    if t == E.TAIL:
        if not P['flat'] and stripe(u, px * 3, 0.34):
            return (t, TAIL_BAR, None)
        return (t, mix(*PAL[t], 0.5), 0.5)
    if t == E.EYE:
        e = math.hypot(u - P['eye_u'] + 0.004, v + 0.016 + 0.004)
        return (t, EYE_GLINT if e < P['eye'] * 0.45 else PAL[t][0], None)
    if t == E.RING:
        return (t, PAL[t][1], None)
    if t == E.CHEEK:
        f = 0.95 - 0.5 * max(0.0, (u - 0.12) / 0.08)
        return (t, mix(*PAL[t], f), f)
    if t == E.HOOD:
        f = light(u, v, r) * 0.8
        return (t, mix(*PAL[t], f), f)
    if t == E.MOUS:
        return (t, PAL[t][0], None)
    if t == E.BACK:
        f = light(u, v, r)
        return (t, mix(*PAL[t], f), f)
    if t in (UPPER, UPPER_HI, LOWER) and P['bill'].get('screen'):
        return bill_colour_screen(t, u, v)
    if t in (UPPER, UPPER_HI, LOWER):
        L = 0.066 * P['beak']
        a, b = beak_ab(u, v)
        d, tc = culmen_pos(u, v)
        if t == LOWER:
            f = 1.0 - max(0.0, min(1.0, (a / L - 0.15) / 0.5))
            return (t, mix(*PAL[t], f), f)
        # pale blue-grey at the base, darkening along the arc to a dark slate claw
        f = 1.0 - max(0.0, min(1.0, (tc - P['bill']['pale']) / 0.35))
        if t == UPPER:
            f -= 0.12 * max(0.0, b / L + 0.1)               # underside in shadow
        col = mix(*PAL[t], f)
        if tc > P['bill']['dark']:
            col = mix(col, TIP_C, min(1.0, (tc - P['bill']['dark']) / 0.15))
        return (t, col, f)
    if t in (CERE, NOSTRIL, GAPE, GAPE_Y):
        f = 0.8 if t in (CERE, GAPE_Y) else 0.0
        return (t, mix(*PAL[t], f), None)
    return (t, (128, 128, 128), None)

SHADES = [(' ', 0.0), ('░', 0.25), ('▒', 0.5), ('▓', 0.75), ('█', 1.0)]
QUAD = gen.QUAD

MODE = {'c256': False}

def to256(c):
    """Nearest xterm-256 index: 6x6x6 cube or the grey ramp."""
    lv = [0, 95, 135, 175, 215, 255]
    q = [min(range(6), key=lambda k: abs(lv[k] - x)) for x in c]
    cube = tuple(lv[k] for k in q)
    gi = max(0, min(23, round((sum(c) / 3 - 8) / 10)))
    grey = (8 + 10 * gi,) * 3
    # the cube has no muted blue-greys: send low-saturation colours to the grey ramp
    if max(c) - min(c) < 40 or dist(c, grey) < dist(c, cube):
        return 232 + gi
    return 16 + 36 * q[0] + 6 * q[1] + q[2]

def fg(c):
    return '\033[38;5;%dm' % to256(c) if MODE['c256'] else '\033[38;2;%d;%d;%dm' % c
def bg(c):
    return '\033[48;5;%dm' % to256(c) if MODE['c256'] else '\033[48;2;%d;%d;%dm' % c
RESET = '\033[0m'

def dist(a, b):
    return sum((a[k] - b[k]) ** 2 for k in range(3))

def cell(pix):
    """pix: 4 entries (TL,TR,BL,BR) of None or (region, rgb, f). Returns (glyph, fg, bg)."""
    if all(p is None for p in pix):
        return (' ', None, None)
    regs = {p[0] for p in pix if p}
    if None not in pix and len(regs) == 1 and all(p[2] is not None for p in pix):
        t = regs.pop()
        if t in SMOOTH:
            f = sum(p[2] for p in pix) / 4
            spread = max(p[2] for p in pix) - min(p[2] for p in pix)
            if spread < 0.12:
                a, b = PAL[t]
                if not P['stipple']:
                    return ('█', mix(a, b, f), None)
                # stipple: a shade glyph mixing a darker and a lighter tone around f,
                # so flat areas carry a fine engraved grain instead of a flat fill
                lo, hi = mix(a, b, f - P['grain']), mix(a, b, f + P['grain'])
                return (P['shade'], hi, lo)
    best = None
    cols = [p[1] if p else None for p in pix]
    for mask in range(1, 16):
        on = [cols[k] for k in range(4) if mask >> k & 1]
        off = [cols[k] for k in range(4) if not mask >> k & 1]
        if any(c is None for c in on):
            continue  # foreground glyph pixels must be coloured
        cf = tuple(sum(c[k] for c in on) / len(on) for k in range(3))
        err = sum(dist(c, cf) for c in on)
        if off:
            if any(c is None for c in off):
                if not all(c is None for c in off):
                    err += 1e9 * sum(1 for c in off if c is not None)  # cannot mix bg and colour
                cb = None
            else:
                cb = tuple(sum(c[k] for c in off) / len(off) for k in range(3))
                err += sum(dist(c, cb) for c in off)
        else:
            cb = None
        if best is None or err < best[0]:
            best = (err, mask, cf, cb)
    _, mask, cf, cb = best
    rnd = lambda c: tuple(int(round(x)) for x in c) if c else None
    return (QUAD[mask], rnd(cf), rnd(cb))

BILL_REGIONS = {UPPER, UPPER_HI, LOWER, CERE, NOSTRIL, GAPE, GAPE_Y}

def near_bill(u, v):
    if P['bill'].get('screen'):
        return near_bill_screen(u, v)
    L = 0.066 * P['beak']
    a, b = beak_ab(u, v)
    return -0.15 * L < a < 1.2 * L and -0.75 * L < b < 0.85 * L

def bill_pixel(i, j, u0, v0, scale, hx_, hy_, px, n=4):
    """Supersample one half-cell pixel around the bill: coverage decides whether it
    is drawn against the background; covered samples are averaged so the bill's
    edge against the hood and cheek is anti-aliased."""
    cols, regs, empty = [], {}, 0
    for sy in range(n):
        for sx in range(n):
            x = (i + (sx + 0.5) / n) / 2 * 0.5 / scale - hx_
            y = (j + (sy + 0.5) / n) / 2 / scale - hy_
            u, v = gen.to_frame(x, y)
            t = gen.classify(u, v)
            if t == E.EMPTY:
                empty += 1; continue
            pv = pixel(t, u, v, i, j, px)
            if pv is None:
                empty += 1; continue
            cols.append((t, pv[1])); regs[t] = regs.get(t, 0) + 1
    if not any(r in BILL_REGIONS for r in regs):
        t0 = gen.classify(u0, v0)                  # nothing of the bill here: draw the face as before
        return [pixel(t0, u0, v0, i, j, px)] if t0 != E.EMPTY else 'done'
    cov = 1 - empty / (n * n)
    aa = P['bill']['aa_bg']
    if cov < (0.2 if aa else 0.5):
        return 'done'
    reg = max(regs, key=regs.get)
    # small coloured marks (cere, nostril) keep their own colour instead of averaging into the hood
    use = [c for t, c in cols if t == reg] if reg in (CERE, NOSTRIL) else [c for t, c in cols]
    col = tuple(round(sum(c[k] for c in use) / len(use)) for k in range(3))
    if empty and reg in (UPPER, UPPER_HI, LOWER):
        col = mix(col, RIM_C, P['bill']['rim'])        # soft rim so the dark claw holds on a dark terminal
        if aa:
            col = mix(col, hx(aa), 1 - cov)             # anti-alias the outline into the terminal background
    return [(reg, col, None)]

def render(W, H, scale, hx_, hy_, streak_specs):
    g = gen.sample(W, H, 2, 2, scale, hx_, hy_)
    px = 0.5 / scale
    grid = []
    for cy in range(H):
        row = []
        for cx in range(W):
            pix = []
            for dx, dy in ((0, 0), (1, 0), (0, 1), (1, 1)):
                i, j = cx * 2 + dx, cy * 2 + dy
                t, u, v = g[j][i]
                # carved gap where a wing meets the body, as on the block
                if t in (E.NEARW, E.FARW):
                    nb = [g[jj][ii][0] for ii, jj in ((i + 1, j), (i - 1, j), (i, j + 1), (i, j - 1))
                          if 0 <= jj < len(g) and 0 <= ii < len(g[0])]
                    if any(n in gen.BODY for n in nb):
                        pix.append(None); continue
                pv = bill_pixel(i, j, u, v, scale, hx_, hy_, px) if near_bill(u, v) else pixel(t, u, v, i, j, px)
                if pv == 'done':
                    pix.append(None); continue
                if isinstance(pv, list):
                    pix.append(pv[0]); continue
                # rim light where the dark head and bill meet the background
                if pv and t in RIM and P['rim'] > 0:
                    nb = [g[jj][ii][0] for ii, jj in ((i + 1, j), (i - 1, j), (i, j + 1), (i, j - 1))
                          if 0 <= jj < len(g) and 0 <= ii < len(g[0])]
                    if E.EMPTY in nb:
                        pv = (t, mix(pv[1], RIM_C, P['rim']), None)
                pix.append(pv)
            row.append(cell(pix))
        grid.append(row)
    # speed lines: dashed ╱ that fade with distance behind the bird
    step_u = math.hypot(0.5 / scale, 1.0 / scale)
    for v, u0, u1, dash, gap in streak_specs:
        r, c = gen.to_cell(u0, v, scale, hx_, hy_)
        k, u = 0, u0
        while u <= u1:
            if 0 <= r < H and 0 <= c < W and k % (dash + gap) < dash and grid[r][c][0] == ' ' and grid[r][c][2] is None:
                fade = (u - u0) / max(u1 - u0, 1e-6)
                grid[r][c] = ('╱', mix(STREAK[0], STREAK[1], fade), None)
            r -= 1; c += 1; k += 1; u += step_u
    return grid

def emit(grid):
    lines = []
    for row in grid:
        out, cur = [], (None, None)
        last = max((k for k, cel in enumerate(row) if cel[0] != ' ' or cel[2] is not None), default=-1)
        for cel in row[:last + 1]:
            ch, f, b = cel
            if (f, b) != cur:
                out.append(RESET + (fg(f) if f else '') + (bg(b) if b else ''))
                cur = (f, b)
            out.append(ch)
        out.append(RESET)
        lines.append(''.join(out) if last >= 0 else '')
    while lines and not lines[-1]: lines.pop()
    while lines and not lines[0]: lines.pop(0)
    return '\n'.join(lines) + '\n'

if __name__ == '__main__':
    cfg = json.loads(sys.argv[1])
    P.update(dict(beak=1.0, beak_base=0.028, gape_yellow=True, gape_w=0.0035, rim=0.0, flat=False, cere=True, bill=dict(base=-0.40, tip=(0.82, 0.50), c1=(0.45, -0.48), c2=(1.00, -0.22), i1=(0.80, 0.40), i2=(0.74, 0.30), notch=(0.68, 0.21), ridge=0.08, rim=0.25, dark=0.68, aa_bg='#171717', turn=0.0), stipple=True, grain=0.15, shade='░'))
    bill = dict(P['bill']); bill.update(cfg.get('P', {}).pop('bill', {})) if 'bill' in cfg.get('P', {}) else None
    P.update(cfg.get('P', {})); P['bill'] = bill
    gen.build()
    base_classify = gen.classify
    UP, LO = beak_polys()
    if P.get('face') and P['face'].get('chin'):
        # smooth throat line from under the lower mandible back to the head outline
        L = 0.066 * P['beak']; ub = P['beak_base']
        la, lb0, lb1 = P['bill']['lower']
        x0 = (ub - 0.9 * la * L, lb1 * L * 0.85)
        head = [(uu, gen.body_r(uu)) for uu in (0.012, 0.025, 0.04, 0.06)]
        CHIN[:] = [(ub - 0.95 * la * L, lb0 * L), x0] + bez(x0, (x0[0] + 0.012, x0[1] + 0.02), (head[0][0], head[0][1]), head[1], 8)[1:] + head[2:] + [(0.06, 0.0), (ub - 0.95 * la * L, 0.0)]
    # drop the old blunt beak and route sampling through the detailed one
    gen.BEAK = [(9, 9), (9.1, 9), (9, 9.1)]
    gen.classify = classify
    if P['bill'].get('screen'):
        screen_bill()
        gen.classify = classify_screen
    MODE['c256'] = cfg.get('c256', False)
    grid = render(cfg['W'], cfg['H'], cfg['scale'], cfg['hx'], cfg['hy'], cfg.get('streaks', []))
    if 'wordmark' in cfg:
        import wordmark
        top, left = cfg['wordmark']
        rows = wordmark.word('PEREGRINE', gap=2)
        width = max(len(r) for r in rows)
        for k, line in enumerate(rows):
            r = top + k
            while len(grid) <= r:
                grid.append([(' ', None, None)] * len(grid[0]))
            for c, ch in enumerate(line):
                if ch == ' ':
                    continue
                x = left + c
                while len(grid[r]) <= x:
                    grid[r].append((' ', None, None))
                # slate blue through to the falcon's eye-ring yellow, brighter on the top row
                col = mix(hx('#7f8fa0'), hx('#f2c94c'), (c / width) ** 1.6)
                grid[r][x] = (ch, mix(col, (255, 255, 255), 0.12 * (2 - k)), None)
    sys.stdout.write(emit(grid))
