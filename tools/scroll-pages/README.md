# Measuring the scrolling joins

Two generators that draw pages with real fonts, scroll them and check what `mdcap_model::join`
says of every picture. They run on Linux, need no screen, and are not part of the workspace.
Paths of fonts are at the top of the Python files. The model is taken from `crates/mdcap-model`
of the checkout they lie in, so use them on a branch that has scrolling capture.

- `fix/`: used while the joins were fixed. `python3 pages.py DIR 0 8`, then `cargo run --release -- DIR`.
- `review/`: the third review's, with its raw results. `python3 draw.py DIR 0 8`, then
  `cargo run --release -- DIR -m wheel,notch -s none,hover,lag -l`. `-x` adds what moves by itself;
  the variable `EX` picks which: `s` scroll bar, `h` sticky section heads, `b` a floating button.

## State at 7e0a96d (2026-12-23), third review stopped before its report

Complete pages of all runs. No wrong join, false word or silent end was reported in these runs.

| Pages | Complete |
|---|---|
| Plain, ordinary wheel | 320/320 smooth, 318/320 by notches |
| Plain, other ways | Page Down 154/160, drag 160/160, long jumps 81/160 |
| A row shaded under the pointer | 290/320 smooth, 280/320 by notches |
| With a scroll bar alone | 45/45 |
| With sticky section heads | 37/45 (settings and lesson lists 1/5 each) |
| With a round floating button at the lower right | 16/45 |

Open:

1. **A floating button inside the region stops the capture on most pages** ("Lost the place"). With
   scroll bar, section heads and button together 34 of 60 pages complete; the code before the last
   fixes (74d7994) completed 53 of 60. So the last fixes made this worse. It is said, not silent.
2. **Photo grids and product cards under the pointer**: about 1 page in 4 completes (thumbs
   4/16, products 5/16 by smooth wheel).
3. **Page Down with a shaded row** completes 107/160, long jumps 66/160.
4. Wide regions take 43 to 48 ms a picture at 3440 x 1440, over the 33 ms pace.
