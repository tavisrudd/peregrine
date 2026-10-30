# peregrine logo

A truecolor peregrine falcon in a stoop with an upright slate-to-gold
"PEREGRINE" wordmark, drawn in terminal cells.

- `peregrine-large-wordmark-color.ans` is the main logo; `.png` is its render
  for the repository README.
- `peregrine-{large,medium,small}-color.ans` are the falcon alone at three sizes.
- `*-256.ans` are 256-colour fallbacks, and `*.txt` are monochrome versions.

`gen.py` holds the body and wing geometry and `gen_color.py` the beak, palettes
and shading. `gen_color.py` takes one of the `*_c.json` settings files as its
JSON argument (`hero_c.json` for large, `med_c.json` for medium,
`small_c.json` for small; `hero_cw.json` leaves room for the wordmark).
`wordmark.py` adds the wordmark, `finalize.py` trims margins and `toascii.py`
maps a render to plain ASCII.
