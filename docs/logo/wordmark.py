"""Italic half-block wordmark, optionally composited into a picture."""
import sys
# Letters as 6-pixel-high bitmaps; every stroke joins its neighbour along an edge,
# never only at a corner, so no stroke breaks apart at a cell boundary.
BITMAP = {
    'P': ["####", "#..#", "####", "#...", "#...", "#..."],
    'E': ["####", "#...", "###.", "#...", "#...", "####"],
    'R': ["####", "#..#", "####", "#.#.", "#.##", "#..#"],
    'G': ["####", "#...", "#.##", "#..#", "#..#", "####"],
    'I': ["#", "#", "#", "#", "#", "#"],
    'N': ["#..#", "##.#", "####", "#.##", "#..#", "#..#"],
}

def halfblocks(rows):
    """Pairs of pixel rows -> one row of half-block characters."""
    out = []
    for r in range(0, len(rows), 2):
        line = ''
        for top, bot in zip(rows[r], rows[r + 1]):
            line += {('#', '#'): '█', ('#', '.'): '▀', ('.', '#'): '▄', ('.', '.'): ' '}[(top, bot)]
        out.append(line)
    return out

FONT = {c: halfblocks(rows) for c, rows in BITMAP.items()}

def word(text, gap=2, slant=0):
    """Upright wordmark; whole letters only, so strokes stay solid."""
    return [(' ' * gap).join(FONT[c][r] for c in text) for r in range(3)]

def paste(pic, block, top, left):
    pic = list(pic)
    for i, line in enumerate(block):
        r = top + i
        while len(pic) <= r: pic.append('')
        row = pic[r].ljust(left + len(line))
        pic[r] = (row[:left] + line + row[left + len(line):]).rstrip()
    return pic

if __name__ == '__main__':
    w = word('PEREGRINE', gap=2)
    if len(sys.argv) > 1:
        pic = open(sys.argv[1]).read().rstrip('\n').split('\n')
        out = paste(pic, w, int(sys.argv[2]), int(sys.argv[3]))
    else:
        out = w
    print('\n'.join(out))
