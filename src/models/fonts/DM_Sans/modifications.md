The variable fonts in this directory and in `frontend/fonts/DM_Sans` are based
on [DM Sans](https://github.com/googlefonts/dm-fonts) 4.004 (commit
`4412393b7d2de9fe7a92064c2dce9b5af5d7fd26`), modified to include all glyphs of
the Teletex set.

The glyphs were added with `add_teletex_glyphs.py` from
[Abacus](https://github.com/kiesraad/abacus/pull/4578), see the
[instructions](https://github.com/kiesraad/abacus/blob/9b3427cbd347afb0cd65b4d09be149883c341cc5/backend/templates/fonts/DM_Sans/modifications.md)
there:

- `DMSans.woff2` is copied from Abacus.
- `DMSans-Variable.ttf` and `DMSans-Italic-Variable.ttf` are generated from the
  upstream files in `Sans/fonts/variable`.
