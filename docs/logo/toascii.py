"""Map quadrant blocks to pure ASCII by pixel pattern."""
import sys
M = {' ': ' ', '▘': "'", '▝': "'", '▀': '"', '▖': '.', '▌': '[', '▞': '/', '▛': 'P',
     '▗': '.', '▚': '\\', '▐': ']', '▜': '9', '▄': 'o', '▙': 'b', '▟': 'd', '█': '#', '╱': '/'}
src = open(sys.argv[1]).read()
open(sys.argv[2], 'w').write(''.join(M.get(c, c) for c in src))
