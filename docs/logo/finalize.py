"""Trim blank rows and the common left margin; report size."""
import sys
lines = [l.rstrip() for l in open(sys.argv[1]).read().split('\n')]
while lines and not lines[0].strip(): lines.pop(0)
while lines and not lines[-1].strip(): lines.pop()
m = min(len(l) - len(l.lstrip()) for l in lines if l.strip())
lines = [l[m:] for l in lines]
open(sys.argv[2], 'w').write('\n'.join(lines) + '\n')
print(sys.argv[2], 'cols', max(len(l) for l in lines), 'rows', len(lines), file=sys.stderr)
