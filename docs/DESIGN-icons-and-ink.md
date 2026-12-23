# Design: stop the false two-image splits

Status: BUILT 2026-12-10 (approved by Phil, ASK-1557). Acceptance (section 3d) is still open.

## 1. The problem

A 3840x2400 screen fits in one Claude-sized image when the smallest text allows a scale of
0.548 or less. winshot picks the scale from the smallest text OCR finds. When it gets that
height wrong on the low side, it makes two images for a screen that needed one.

On 2026-12-10 three of five hotkey presses on the same kind of screen split. The hotkey log
shows two different reasons:

| Press | Result | What set the scale |
|---|---|---|
| 09:26:18 | 1 image, x0.500 | lowercase text, 18 px |
| 09:26:42 | 2 images, x0.597 | capitals read as 12 px (4 lines) |
| 09:27:18 | 1 image, x0.500 | lowercase text, 18 px |
| 09:27:43 | 2 images, x0.923 | the "SQL" inside 8 file icons, 8 px |
| 09:29:23 | 2 images, x0.597 | capitals read as 12 px (4 lines) |

## 2. What we've tried, and where each one failed

| Date | Fix | Where it failed |
|---|---|---|
| 11-30 | Drop a short word as an icon badge when it repeats on 5+ lines AND is at most 0.6 of the smallest other text. Split a badge glued to a file name at a repeated column. | 12-08 12:25. OCR read some badges alone and some glued, so the count came up short. |
| 12-08 am | Pool lone and glued badges into one count. | Didn't touch the 0.6 test, which failed on 12-10 (below). |
| 12-08 pm | Measure the height of capitals from the pixels ("ink") when the line has a comma, bracket or quote. Trust the reading only inside a band around the OCR box, otherwise fall back to the worst-case guess (box / 1.45). | 12-10. The band rejects a correct reading whenever OCR draws a tight box. |

The two failures on 12-10, from the numbers:

1. **Capitals read as 12 px.** I captured the same screen at 09:30 and dumped it. Eight lines
   in that font all measure 17 px of ink, so they're really 18.9 px. OCR's box around them
   varies from 18 to 25 px from line to line and capture to capture. On the two lines where
   the box was 18, the reading sat within 10% of the box, the band refused it, and the code
   fell back to 18 / 1.45 = 12.4 px. The pixels were right and the code threw them away.
2. **File icons at 8 px.** The badge needs to be at most 0.6 of the smallest other text.
   0.6 x 12.4 = 7.4, and the badge is 7.6, so failure 1 made the icons look like text. That
   frame also had 8 icons, 24 characters, exactly the minimum for a group to count. At 09:30
   there were 6, so the same mistake did nothing. I don't have the 09:27 frame, so this is
   arithmetic from the log, not a replay.

**The pattern behind all three attempts:**

- Every rule decides from the OCR box, or from another line's estimate. Both move between
  captures of the same screen.
- Every rule has a cliff: one pixel of difference flips it to a worst-case guess.
- The scale comes from the smallest line, so one line on the wrong side of one cliff splits
  the whole screen.
- Each fix was proven on one capture, which was then deleted because it shows client data.
  Nothing tested the next capture's jitter.

## 3. The design

Four rules.

1. **Pixels decide, OCR only locates.** OCR says where a word is and what characters it has.
   Height and "is this an icon" come from the pixels.
2. **No line's verdict depends on another line's estimate.**
3. **A guess never causes a split.** Two images only when a measured height needs it.
4. **Every press leaves a record, and a fix is accepted on many records with jitter added.**

### 3a. Icon fingerprint (your idea, measured)

A file icon is a small frame with letters inside. Around the three lone "SQL" words on the
09:30 capture (box 27x11 px), measured from the pixels:

```
 ┌──────────────────────┐    bar 6 px above the word, 24 px wide, corners turn down
 │                      │
   S  Q  L                   word box 27 x 11
 │                      │
 └──────────────────────┘    bar 5 px below the word, 24 px wide, corners turn up
```

All three icons gave the same numbers. Of the other 180 or so short words on that screen
(row numbers, "OK", column types), none has a bar on both sides this close. The nearest
miss has a bar on one side only, twice as wide as the word. Most have nothing within three
word-heights.

**The check, `framed(frame, word_rect) -> bool`:** for a word of at most 4 letters or digits,
standing alone or first on its line:

- look at the pixels within one word-height of the box, with the same ink test the height
  measurement already uses;
- find the nearest row above the box where ink covers at least 80% of the word's width;
- it counts as a frame bar when it's within 0.75 of the word's height, its run is 0.7 to 1.6
  times the word's width, and both ends turn toward the word for at least 2 rows;
- the same must hold below.

The corner test is what keeps stacked text out: a digit above another digit shows its bottom
edge to the word, and its ends turn away. A table border or underline is far wider than 1.6
times the word.

A framed word is dropped from sizing, wherever it sits and however many there are. It needs
no repeat count, no column, no comparison with other text. Cost: a few hundred pixels per
short word, well under a millisecond a screen.

The old repeat-count rule stays for now, since it can only drop more. The records (3d) will
show whether it ever fires where the fingerprint didn't. If it doesn't, it gets deleted.

**Consequence:** up to 4 characters inside a tight frame are treated as decoration and may
be too small to read in the output. A small "NEW" or "BETA" chip with a border that hugs it
would count. A normal button doesn't: its border is much wider than its label.

### 3b. Heights: keep the measurement, drop the cliff

When a line has an ink reading, its height is the reading, held between the old worst-case
guess and the box:

```
height = clamp(ink / plain, box / 1.45, box / plain)
```

The band and its fallback go away. A reading can't be taller than the box, so the box is the
only upper limit. Today's lines: ink 17, box 18 gives 18.9 px, where the current code says 12.4.
A reading below the worst-case guess can't be the capitals (it measured something else, such
as an icon's letters), so that line counts as a guess.

What still protects against a reading that's too tall: wide ink (highlights, fills,
underlines) is already ignored, and each word is measured separately with the lower middle
reading used. And since the smallest line sets the scale, one line read too tall changes
nothing unless it was the only small text on the screen.

### 3c. A guess never splits the screen

Every Caps or Digits line with a bracket, comma or similar mark that has no pixel reading
still gets the worst-case guess. That covers lines under 6 letters or digits, and longer
ones whose reading failed (too little contrast). With this rule, winshot works out the image count twice: once with every
line, once with guessed lines at their plain height. If only the guesses force a second
image, it makes one image and says so in the log. Repeated icon badges are dropped at their
worst-case height before the guesses are relaxed.

**Consequence:** a Caps or Digits line with brackets that has no pixel reading (a short
label under 6 characters, or a longer line whose reading failed) could come out up to 1.6
times smaller than safe. A line is measured when its reading lands at or above the worst-case guess (a reading taller than the box is capped at the box).

### 3d. Records and jitter replay

This is what was missing every time.

- **Record:** each hotkey press writes a small text file to
  `%LOCALAPPDATA%\winshot\records\`: every OCR word's box, its character classes (letters
  become A or a, digits become 9, punctuation stays), its ink reading and its frame numbers.
  No pixels and no readable text. The newest 200 are kept. They stay on this machine and
  never go into the repo, which is public.
- **Replay:** `winshot replay <record>` recomputes the scale and image count from a record
  alone. So when you report a split, I can reproduce it without your screen.
- **Jitter:** `winshot replay --jitter` reports each record's margin: how many pixels of
  box movement (1 to 4, both signs, and alternating lines) change the image count. A
  robust decision has a big margin. It moves each line's box height, not its ink reading, so
  `+N` can turn a measured capitals line into a guess (its reading falls under the raised
  floor), which makes the margin a little pessimistic. The same goes for lowercase: a box
  that shrinks under the reading / 0.80 switches the reading off.

**Acceptance:** no real press splits unless a measured line needs it, and the margins are
reviewed across a day of your real records. Today's two failures become unit tests built
from their numbers.

## 4. What this doesn't fix yet

Lowercase text now sets the scale at x0.500 against the 0.548 limit. That's a 9% margin, or
1.6 px of box error on an 18 px line, and lowercase height still comes from the OCR box.
None of today's splits came from it. The margin for 18 px lowercase is 1.0 to 1.6 px,
depending on the letters, so the jitter replay always flips it at -2. The records now carry
a pixel reading for lowercase lines too, for the 40 smallest-box lowercase lines per OCR band (a normal screen is one band)
(data only, no decision uses it). A measurement for
lowercase will be designed from that data.

## 5. Work units, after approval

Three run in parallel, each in its own file with its own tests:

| Unit | What | File |
|---|---|---|
| U1 (done) | `framed()` and its tests on drawn frames (icon, stacked digits, table cell, button, underline) | new `src/frame.rs` |
| U2 (done) | the height clamp in `Line::real()`, tests from today's numbers | `src/calibrate.rs` |
| U3 (done) | record writer and parser, `winshot replay`, `--jitter` | new `src/record.rs` |

Then one after them:

| Unit | What |
|---|---|
| U4 (done) | wiring: drop framed words after OCR, the no-split-on-a-guess pass, the log reason, the hotkey writes records |
| U5 | fold this into `docs/DESIGN.md`, update the guide and handoff |

Sonnet implementers on exact plans I write, a fresh Opus reviewer each round until nothing
at Medium or above. Then you install, use the hotkey for a day, and I run the jitter replay
over the records before anything is pushed.
