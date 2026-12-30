# Mumbl design system

How Mumbl looks, moves and is put together, described from the code as it is. When this page and the code disagree, the code wins; fix the page in the same change.

Mumbl has two surfaces:

- **The overlay**: a small dash at the bottom of the screen that grows into a recording pill. It never takes focus.
- **Settings**: one window with a sidebar, a page header and grouped rows. The first-run onboarding is a full-window scene drawn inside it.

Both are drawn with egui. There is no web view and no icon font.

## Principles

1. **Quiet by default.** A dark, flat window with one accent colour. No gradients, particles or glow; only mock windows and popups cast a soft shadow.
2. **One accent, used for meaning.** Indigo marks the current place, the main action, and live state such as recording. It is not used for decoration.
3. **Text before marks.** Every icon, dot or check sits next to words that say the same thing.
4. **Motion confirms, it does not perform.** Animations are short, ease out, and answer something the user did.
5. **Layout never jumps.** Transient notices, hover and state changes must not move other controls.

## Colour

Tokens live in `theme` in [`settings/mod.rs`](../apps/desktop/src/settings/mod.rs) and the brand colours in [`palette.rs`](../apps/desktop/src/palette.rs). Use the token, never a literal.

| Token | Value | Role |
| --- | --- | --- |
| `WINDOW` | `#111216` | Window backdrop, behind the sidebar |
| `SIDEBAR` | `#16171C` | The raised content pane |
| `CARD` | `#1D1F25` | Groups of rows, cards, mock windows |
| `CARD_STROKE` | `#2C2F38` | Card borders, rules between rows, hairlines |
| `FIELD` | `#262931` | Inputs and quiet buttons at rest |
| `FIELD_HOVER` | `#30343E` | Inputs and quiet buttons on hover |
| `TEXT` | `#E6E9EE` | Body text and titles |
| `MUTED` | `#9298A5` | Descriptions, metadata, secondary labels |
| `ACCENT` (`BRAND`) | `#4854E8` | Main action fill, selection, focus. Matches the app icon |
| `ACCENT_TEXT` (`BRAND_TEXT`) | `#9BA4FF` | Accent text on dark surfaces, live indicators |
| `BRAND_HIGHLIGHT` | `#C4CAFF` | Peaks in the overlay's processing dots |
| `ACCENT_INK` (`ON_BRAND`) | `#FFFFFF` | Text on an accent fill |
| `WARN` | `#FFB02E` | Needs attention but works |
| `DANGER` | `#F55353` | Failed, destructive or blocked |
| `INFO` | = `ACCENT_TEXT` | Neutral notices |

Rules:

- Tints of a role colour use `gamma_multiply`: selection is `ACCENT` at 0.35, the selected sidebar row `ACCENT` at 0.18, an error banner `DANGER` at 0.10.
- Text on `ACCENT` is always `ACCENT_INK`. Accent-coloured text is always `ACCENT_TEXT`, never `ACCENT`, which is too dark to read on the window.
- Disabled controls fade by egui's `disabled_alpha`; do not invent a grey.
- The overlay's pill is `hover::PILL` (`#16171C`, nearly opaque). Its idle dash is a light grey, or `#EB5B5B` when hold-to-talk is unavailable.

## Type

Inter Regular and Inter SemiBold are bundled in `apps/desktop/assets/fonts` and installed by [`fonts.rs`](../apps/desktop/src/fonts.rs). There is no other weight; use `fonts::semibold()` for emphasis, never faux bold. Chinese, Japanese and Korean text falls back to a system font that `fc-match` finds at startup, in regular weight only.

| Size (pt) | Weight | Use |
| --- | --- | --- |
| 34 | Regular, −3% tracking | Onboarding headline |
| 24 | Regular | `TextStyle::Heading`: page title in the Settings header |
| 16 | SemiBold | Brand name in the sidebar |
| 16 | Regular, `MUTED` | Onboarding sub-line under the headline |
| 14 | Regular | `Body` and `Button`: row titles, transcripts, button labels |
| 14 | SemiBold, `MUTED` | Section labels above a group |
| 13 | Regular | Sidebar items, controls, hints under the onboarding dash |
| 12 | Regular | `Small`: row descriptions, captions, mock-window chrome |
| 11–11.5 | Regular | Metadata such as timestamps |
| 10 | SemiBold, +1.6 tracking, caps | Eyebrow labels (the onboarding clock's "THIS EVENING") |
| 13.5 | Monospace | Commands, paths, key caps (12.5) |

Sentences end with a full stop in titles and captions; labels and buttons do not. Use sentence case everywhere.

## Space, size and shape

Spacing is set once in `settings::style` and by the shell in [`settings/shell.rs`](../apps/desktop/src/settings/shell.rs).

| Thing | Value |
| --- | --- |
| Item spacing | 10 horizontal, 8 vertical |
| Button padding | 14 × 7 |
| Interactive height | 32 (`interact_size.y`); buttons 34, subtle buttons 30, segmented options 28 |
| Corner radius | 8 for widgets, groups and cards; 6 for segmented options, subtle buttons and key caps; 9 for the content pane; 12 for onboarding mock windows |
| Sidebar width | 196 |
| Page header | 56 high, with a 1-pt rule under it |
| Content column | Centred, at most 800 wide, at least 16 from the pane edge |
| Group | `CARD` fill, 1-pt `CARD_STROKE`, 15 horizontal inset, rows separated by `rule` |
| Card | Same surface, 15 × 12 inset, 8 between children |
| Section label | 16 left inset, 8 above its group |
| Row | Label column at least 160 wide; the control moves under the label when both no longer fit |
| Supported windows | 620 × 480 to any larger size; 780 × 640 is the default |

## Components

All live in [`settings/widgets.rs`](../apps/desktop/src/settings/widgets.rs). Reach for these before writing a new widget; when a new one is needed, add it there.

| Component | Function | Use for |
| --- | --- | --- |
| Section label | `section` | Naming a group of rows |
| Group | `group`, `rule` | Rows that belong together |
| Card | `card` | Free-form content on the card surface |
| Setting row | `setting_row`, `control_row`, `switch_row` | A title, a description and one control |
| Primary button | `primary_button` | The one main action in a view. At most one per group |
| Enter button | `enter_button` | A primary button that Enter also triggers; shows a return key |
| Quiet button | `quiet_button` | Secondary actions: Use, Refresh, Cancel |
| Subtle button | `subtle_button` | Text-only actions that should recede, such as Remove |
| Value button | `value_button` | Opens a picker, showing its current value. A shortcut's records new keys in place: focus ring, live value in `ACCENT_TEXT`, a cross to cancel. Keys that can't be used turn the ring, the value and the reason in the row's description `DANGER`; a saved shortcut gets a status mark |
| Switch | `switch`, `toggle` | On and off settings; animated thumb |
| Segmented | `segmented` | Two to four mutually exclusive options, as one pill |
| Text field | `text_field` | Single-line input with standard padding |
| Chip | `chip` | A small tinted status label |
| Key cap | `key_cap` | Showing a key or chord: `Ctrl` `+` `Super` |
| Command | `command_cap` | A shell command the user can select and copy |
| Status mark | `status_mark` | A painted check or warning, always beside text |
| Focus ring | `focus_ring` | 1.5-pt `ACCENT_TEXT` outline on custom-drawn widgets |

### Buttons

Every button goes through one helper. egui lays it out and draws its label, so sizes and positions match egui exactly; Mumbl paints the frame underneath.

- **At rest** a primary button is an `ACCENT` fill; a quiet one a `FIELD` fill with a `CARD_STROKE` border; a subtle one is text only.
- **Hover** eases fill, border and text colour over 0.15 s. The primary fill lightens 14% toward `ACCENT_TEXT`.
- **Press** shrinks the frame to 97% over 0.1 s while the pointer is held.
- **Focus** draws the focus ring at the button's own radius.
- Buttons show a pointing-hand cursor when enabled.

## Motion

Durations and curves come from the overlay ([`overlay.rs`](../apps/desktop/src/overlay.rs)), the button helper and the onboarding ([`settings/onboarding.rs`](../apps/desktop/src/settings/onboarding.rs)).

| Curve | Definition | Use |
| --- | --- | --- |
| Ease out | quint out, about `cubic-bezier(0.23, 1, 0.32, 1)` | Anything entering or responding to the user |
| Ease in-out | quint in-out, about `cubic-bezier(0.77, 0, 0.175, 1)` | Things already on screen that move or resize |
| Linear | | Progress that tracks real time: downloads, timers |

| What | Duration |
| --- | --- |
| Button press | 0.1 s |
| Hover colour | 0.15 s |
| Text arriving (fade, 10-pt rise, from 96% scale) | 0.35 s in, 0.15 s out |
| A window leaving | 0.25 s, 48-pt slide |
| The next window settling | 0.4 s after a 0.06 s beat |
| Overlay dash to recording pill | 0.22 s |
| Recording meter | 0.05 s attack, 0.25 s release |

Rules:

- Exits are faster than entrances.
- Nothing animates from scale 0; start at 0.96 or more.
- Anything that moves draws on its own transformed layer (`ctx.set_transform_layer`) so it moves in sub-pixel steps; plain painter text snaps to whole pixels and stutters.
- Settings runs with vsync off and paces frames to 60 a second (`overlay::pace_frame`). Idle frames are never delayed, so input stays immediate.
- Never animate on a timer the user did not start, except live indicators (the recording meter, the pulsing "Listening" dot) and the onboarding's guided demonstrations.

## Patterns

### Settings page

Sidebar on the window backdrop, a raised `SIDEBAR` pane, a 56-pt header with the page title and live status on the right, then sections of groups. Messages dock in a strip at the bottom of the pane, which shortens the page's scroll area instead of moving its controls. While recording, the header's rule fills with `ACCENT_TEXT` in step with the voice.

![Dictation page](../apps/desktop/tests/settings/Dictation-780.png)

### Feedback

- One prominent recovery action per problem, as a primary button.
- Errors appear as a `DANGER` banner at 10% tint with a View error link; notices go after six seconds. Both sit in the strip under the page, so neither moves page controls.
- Busy states name the phase in words ("Writing it down…") beside a mark.

![Error banner](../apps/desktop/tests/settings/Error-620.png)

### Onboarding scene

A full-window scene for first launch: no sidebar, a top bar, a headline, a stack of mock windows and the dash.

- **Top bar**: speech model status on the left, a centred eyebrow and the local time with three hairline progress segments, Skip on the right.
- **Headline**: 34-pt Regular with tight tracking. One key word is `ACCENT_TEXT` with a soft `ACCENT` highlighter stroke behind its lower third that sweeps in once the line lands. Mark the key word with asterisks in `Act::captions`.
- **Mock windows**: `CARD` with a soft shadow, 12-pt corners. Waiting windows sit behind, smaller and dimmed by a veil, never transparent.
- **Hint row**: under the dash; uses the shared buttons, with `enter_button` wherever Enter does the same thing.

![Onboarding reply](../apps/desktop/tests/settings/Onboarding%20reply-1280.png)

### Overlay

The dash is 72 × 22 at rest and grows into a 116 × 40 recording pill with a live ribbon, a 112 × 42 processing pill with three dots, or a 192 × 44 notice. Only the visible pill takes input; the rest of the overlay window lets clicks through. The overlay is hidden while the onboarding is open.

## Accessibility

- Every custom widget reports `widget_info` with its label, so screen readers and tests can find it.
- Every interactive element shows `focus_ring` when focused and works from the keyboard.
- Colour is never the only signal: pair it with text or a mark.
- Text on `CARD` and `WINDOW` uses `TEXT` or `MUTED`; both pass WCAG AA at their sizes.
- Not yet supported: a reduced-motion preference. Until then keep every animation short and non-essential.

## Checking a change

The render test draws every Settings page and onboarding step with the bundled fonts and software Mesa; see [`apps/desktop/tests/settings/README.md`](../apps/desktop/tests/settings/README.md). For any visual change:

1. Run the render test and review every changed PNG at 620, 780 and 1280 wide.
2. A change to a shared component must leave unrelated pages pixel-identical at rest, or the PR must say why not.
3. Put before-and-after screenshots in the PR.
