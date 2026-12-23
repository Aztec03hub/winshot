# Design: size lowercase text from its pixels

Status: APPROVED by Phil 2026-12-22 (ASK-2261, option A); BUILT, with three changes from two reviews
(cut-off 0.80, word filter, descender letters excluded). Follows `DESIGN-icons-and-ink.md`
section 4, which left this open until real records existed. They exist now: 200 hotkey
presses from 2026-12-14 to 2026-12-22.

## 1. The problem, from the records

On the laptop screen (3840 wide, 161 of the 200 presses), **lowercase text sets the scale in
154 of 161**. Its height still comes from the OCR box. One image needs the smallest
lowercase line to be at least 16.4 px.

- **82 one-image presses are within 1.6 px of splitting.** That's the "one pixel from two
  images" edge you keep landing on.
- **8 presses split.** In 2 of them the pixels say the text is 18 to 19 px and the box said
  15 to 16. The other 6 have text that really is 10 to 16 px; those splits are correct.

Why the box is wrong: a line's box is divided by a ratio picked from its letters, and the
code picks the worst case. A line with a dash, bullet, bracket or underscore is treated as
spanning the full height, even when its box only reaches from the tops of the tall letters
to the baseline. So the height comes out up to 22% short.

## 2. What the pixels say

Since 2026-12-10 each record carries a pixel reading for up to 40 lowercase lines: the
height of the dense band of ink, which for lowercase is the height of letters like a, e, n
(the x-height). In the 200 records:

| Same reading | Lines | OCR box for those lines |
|---|---|---|
| 13 px | 1,187 full-height lines | 13 to 28 px, most at 23 |
| 12 px | 626 | 17 to 32 px |
| 11 px | 105 | 14 to 22 px |

The reading holds still while the box moves by 10 px or more. And it predicts the true
height: 13 / 0.556 = 23.4, which is the box on the 931 lines where OCR got it right.
(0.556 is the largest x-height share measured across the fonts tested in September, so
dividing by it gives the smallest height the text can be.)

## 3. The rule

For a lowercase line with a pixel reading:

```
height = the reading / 0.556, held between today's estimate and box / 0.778
```

- **It can only raise a height, never lower it.** Today's estimate is the floor.
- **The ceiling is box / 0.778**: the box as if it were missing its descenders. That caps
  any raise at 29% over today's estimate.
- **A reading over four fifths of the box is ignored.** It measured something taller
  than lowercase letters, such as a line that is mostly capitals. (One such line is in the
  records: reading 17 in a 17 px box.)
- **Lines of only small letters** (no tall letter, capital or digit) keep today's rule;
  their box already is the x-height.
- **Only lowercase words made mostly of small letters** (a, e, n, o and the like; not tall
  letters, not g p q y) are measured. They have no digits, and the small letters are more
  than half of all their characters. It takes the lower middle reading across the words, as
  for capitals. This keeps capitals and words like `full` or `jpg` from being read as
  lowercase height.
- **The 40 readings go to full-height lines**, the only ones a reading can raise.

Run on the recorded readings (a prototype in Python, not the real code):

| | Today | With the rule |
|---|---|---|
| One-image presses within 1.6 px of splitting | 82 | 12 |
| Presses that split | 8 | 6 |
| Raises applied, by size | | most at 1.20x, none above 1.29x |

The 6 remaining splits have real 10 to 16 px text. The 12 remaining near-misses have text
that really is close to 16.4 px; no measurement fixes those.

## 4. Consequences

- **Risk: text shrunk too far.** A line raised by mistake could come out up to 29% smaller
  than today. The floor is today's 9 px threshold, so the worst case is lowercase at about
  7 px, where Claude read 90 to 93% of words in the September test, or about 6 px when a
  bracket or underscore also makes the box taller than the letters. It needs a wrong
  reading on every small line of the screen at once: one ordinary line of that size keeps
  the scale right. In simulation over 10 fonts, text that set the scale was at worst 1.145
  times too tall (9 px aimed, 7.9 px got); no case was found in the 200 records.
- **Only 40 lines per screen have a reading** (a speed limit from 2026-12-10). They're the
  40 smallest full-height lines that have a measurable word.
- **The prototype used readings taken over all words.** The real rule measures
  all-lowercase words only, so its numbers will differ a little. The replay below is the
  real test.

## 5. How it's accepted

`winshot replay` already recomputes any press from its record. Before install: replay all
200 records with the new build and compare image counts and margins with today's. After
install: a day of presses, then the same replay on the new records, which will carry the
new readings.

Old records replay with readings from non-qualifying lines dropped, so that replay is an
estimate and acceptance is on new records.

## 6. Work

One unit, in `src/calibrate.rs`: `Line::real()` for lowercase, the word filter for the
reading, tests from the numbers above. Sonnet implementer from an exact plan, one Opus
review, no mutation rounds beyond the sizing logic itself.
